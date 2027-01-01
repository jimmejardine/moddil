//! The built C code that is kept: the `c/` directory of the per-user cache, an entry (a
//! directory) a key, with what it was made for and of beside it ([`RECORD`]), its time that of
//! its last reading. What is made is made in a directory of its maker's ([`Scratch`]) and moved
//! into place. [`sweep`] removes what nothing reads any more, and what a build that was stopped
//! left.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How long an entry nothing read is kept, and a fetched source no entry is of.
const KEPT_FOR: Duration = Duration::from_secs(14 * 24 * 60 * 60);
/// How many bytes the entries may come to: past it, those read longest ago go first.
const CEILING: u64 = 4 << 30;
/// An entry read this recently may be in use, so stays whatever the entries come to. One read
/// is marked again once its mark is as old.
const IN_USE: Duration = Duration::from_secs(60 * 60);
/// How old what a build writes as it goes is before it is a stopped one's, where nothing says
/// whether its maker still runs.
const STALE: Duration = Duration::from_secs(24 * 60 * 60);

/// The file in an entry that says what it is: `mod`, and the mod it was made for; and for each
/// fetched source it was made of, `source` and its SHA-256.
const RECORD: &str = "moddil-entry";

fn age(t: SystemTime) -> Duration {
    SystemTime::now().duration_since(t).unwrap_or_default()
}

/// When `dir` was last read: its time, which [`mark_read`] sets.
fn last_read(dir: &Path) -> SystemTime {
    std::fs::metadata(dir)
        .and_then(|m| m.modified())
        .unwrap_or_else(|_| SystemTime::now())
}

/// Marks `dir`, an entry or a fetched source, as read now. One that cannot be marked is made
/// or fetched again once it is removed, so that is no error.
pub fn mark_read(dir: &Path) {
    if age(last_read(dir)) > IN_USE {
        let _ = set_read(dir, SystemTime::now());
    }
}

fn set_read(dir: &Path, at: SystemTime) -> io::Result<()> {
    let mut how = OpenOptions::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // `FILE_WRITE_ATTRIBUTES`; and `FILE_FLAG_BACKUP_SEMANTICS`, which opens a directory.
        how.access_mode(0x100).custom_flags(0x0200_0000);
    }
    #[cfg(not(windows))]
    how.read(true);
    how.open(dir)?.set_modified(at)
}

/// `path` with `.end` after its name.
fn with_end(path: &Path, end: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".");
    name.push(end);
    path.with_file_name(name)
}

/// A directory an entry is made in: `<entry>.<process>`, beside where it goes. While its maker
/// runs it holds `<entry>.<process>.held` locked, which the OS lets go of however it ends, so a
/// sweep knows the directory of a build that was stopped. One not [kept](Scratch::keep) is
/// removed.
pub(crate) struct Scratch {
    pub(crate) dir: PathBuf,
    entry: PathBuf,
    held: Option<File>,
}

impl Scratch {
    /// An empty one for `entry`.
    pub(crate) fn new(entry: &Path) -> Result<Scratch, String> {
        let dir = with_end(entry, &std::process::id().to_string());
        let making = |e: io::Error| format!("creating {}: {e}", dir.display());
        if let Some(parent) = entry.parent() {
            std::fs::create_dir_all(parent).map_err(making)?;
        }
        let held = open_lock(&with_end(&dir, "held")).map_err(making)?;
        // Without locks (some network file systems) its age says when it is a stopped one's.
        let _ = held.lock();
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(making)?;
        Ok(Scratch {
            dir,
            entry: entry.to_path_buf(),
            held: Some(held),
        })
    }

    /// Moves it into place as the entry, made for the mod `of` from the fetched `sources`. If
    /// another run got there first, its entry is the same, and is kept: whether there is one
    /// is the caller's to see.
    pub(crate) fn keep(self, of: &str, sources: &[String]) -> Result<(), String> {
        let mut record = format!("mod {of}\n");
        for s in sources {
            record.push_str(&format!("source {s}\n"));
        }
        std::fs::write(self.dir.join(RECORD), record)
            .map_err(|e| format!("writing {}: {e}", self.dir.display()))?;
        let _ = std::fs::rename(&self.dir, &self.entry);
        Ok(())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
        drop(self.held.take());
        let _ = std::fs::remove_file(with_end(&self.dir, "held"));
    }
}

fn open_lock(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

/// Waits until no other process builds `entry`, and keeps them out until what it gives is
/// dropped, or the process ends, however it does.
///
/// # Errors
///
/// Why its file could not be made or locked.
pub(crate) fn lock(entry: &Path) -> Result<File, String> {
    // Left when it is let go: one removed could be locked by two at once, by one that had
    // opened it before and one that made it again.
    let path = with_end(entry, "lock");
    let locked = || {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let f = open_lock(&path)?;
        f.lock()?;
        Ok(f)
    };
    locked().map_err(|e: io::Error| format!("locking {}: {e}", path.display()))
}

/// Whether the lock file at `path` is there and no process holds it.
fn let_go(path: &Path) -> bool {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .is_ok_and(|f| f.try_lock().is_ok())
}

/// A kept entry.
#[derive(Clone, Debug)]
pub struct Entry {
    /// Its directory.
    pub path: PathBuf,
    /// The mod it was made for, and the SHA-256 of each fetched source it was made of; `None`
    /// for an entry of a compiler that did not say.
    pub made: Option<(String, Vec<String>)>,
}

/// What is in `c`: the entries; the directories builds make them in; and the lock files.
fn listed(c: &Path) -> io::Result<(Vec<Entry>, Vec<PathBuf>, Vec<PathBuf>)> {
    let (mut entries, mut making, mut locks) = (Vec::new(), Vec::new(), Vec::new());
    let found = match std::fs::read_dir(c) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((entries, making, locks)),
        found => found?,
    };
    for e in found {
        let path = e?.path();
        if !path.is_dir() {
            if (path.extension()).is_some_and(|x| x == "lock" || x == "held") {
                locks.push(path);
            }
            continue;
        }
        // An entry's name has no `.`: it is a mod's, made a file's, and a key.
        if path.extension().is_some() {
            making.push(path);
            continue;
        }
        let made = std::fs::read_to_string(path.join(RECORD)).ok().map(|r| {
            let of = |what: &str| -> Vec<String> {
                let lines = r.lines().filter_map(|l| l.split_once(' '));
                lines
                    .filter(|(k, _)| *k == what)
                    .map(|(_, v)| v.to_string())
                    .collect()
            };
            (of("mod").concat(), of("source"))
        });
        entries.push(Entry { path, made });
    }
    Ok((entries, making, locks))
}

/// The entries of `c`, the directory built C code is kept in.
#[must_use]
pub fn entries(c: &Path) -> Vec<Entry> {
    listed(c).map(|l| l.0).unwrap_or_default()
}

/// The size of all under `path`, in bytes.
#[must_use]
pub fn size(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if !meta.is_dir() {
        return meta.len();
    }
    std::fs::read_dir(path)
        .map(|es| es.flatten().map(|e| size(&e.path())).sum())
        .unwrap_or(0)
}

/// Removes `dir`, whole or not at all: moved aside first, which Windows refuses while a file
/// of it is open (a library a process has loaded). Whether it is gone from its place.
fn remove(dir: &Path) -> bool {
    let aside = with_end(dir, &format!("gone.{}", std::process::id()));
    if std::fs::rename(dir, &aside).is_err() {
        return false;
    }
    let _ = std::fs::remove_dir_all(&aside);
    true
}

/// Removes from `c`, where built C code is kept, the entries nothing read for 14 days, those
/// read longest ago while the rest come to more than 4 GiB, and what stopped builds left; then
/// from `sources`, where fetched sources are, those that no entry left is of and nothing read
/// for as long (getting one again needs the network).
pub fn sweep(c: &Path, sources: &Path) {
    sweep_to(c, sources, CEILING);
}

fn sweep_to(c: &Path, sources: &Path, ceiling: u64) {
    let Ok((entries, making, locks)) = listed(c) else {
        return;
    };
    let old = |p: &Path, than: Duration| age(last_read(p)) > than;
    for dir in making {
        let held = with_end(&dir, "held");
        let aside = dir.to_string_lossy().contains(".gone.");
        if aside || let_go(&held) || (!held.exists() && old(&dir, STALE)) {
            let _ = std::fs::remove_dir_all(&dir);
            let _ = std::fs::remove_file(&held);
        }
    }
    for lock in locks {
        if old(&lock, STALE) && let_go(&lock) {
            let _ = std::fs::remove_file(&lock);
        }
    }
    let (gone, mut left): (Vec<Entry>, Vec<Entry>) =
        entries.into_iter().partition(|e| old(&e.path, KEPT_FOR));
    // One that cannot be removed is still there, and so is what it is of.
    left.extend(gone.into_iter().filter(|e| !remove(&e.path)));
    let mut sized: Vec<(SystemTime, u64, Entry)> = left
        .into_iter()
        .map(|e| (last_read(&e.path), size(&e.path), e))
        .collect();
    sized.sort_by_key(|(read, _, _)| *read);
    let mut total: u64 = sized.iter().map(|(_, size, _)| size).sum();
    sized.retain(|(_, size, e)| {
        // Its time now: it may have been read since.
        let goes = total > ceiling && old(&e.path, IN_USE) && remove(&e.path);
        if goes {
            total -= size;
        }
        !goes
    });
    // An entry that does not say what it is of may be of any.
    let of: Option<HashSet<&String>> = sized
        .iter()
        .map(|(_, _, e)| e.made.as_ref().map(|(_, sources)| sources))
        .collect::<Option<Vec<_>>>()
        .map(|all| all.into_iter().flatten().collect());
    for e in std::fs::read_dir(sources).into_iter().flatten().flatten() {
        let (path, name) = (e.path(), e.file_name().to_string_lossy().into_owned());
        if name.contains('.') {
            // One being unpacked, or removed.
            if old(&path, STALE) {
                let _ = std::fs::remove_dir_all(&path);
            }
        } else if of.as_ref().is_some_and(|of| !of.contains(&name)) && old(&path, KEPT_FOR) {
            remove(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 24 * 60 * 60;

    fn cache(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let root = moddil_test_support::fresh_dir(
            std::env::temp_dir().join(format!("moddil-kept-{name}-{}", std::process::id())),
        );
        let (c, src) = (root.join("c"), root.join("src"));
        std::fs::create_dir_all(&c).expect("made");
        std::fs::create_dir_all(&src).expect("made");
        (root, c, src)
    }

    fn read_ago(dir: &Path, secs: u64) {
        set_read(dir, SystemTime::now() - Duration::from_secs(secs)).expect("its time is set");
    }

    /// An entry of `bytes` bytes and its record's, last read `days` days ago.
    fn entry(c: &Path, name: &str, bytes: usize, days: u64, sources: &[&str]) -> PathBuf {
        let path = c.join(name);
        let s = Scratch::new(&path).expect("made");
        std::fs::write(s.dir.join("lib"), vec![0u8; bytes]).expect("written");
        let sources: Vec<String> = sources.iter().map(|s| (*s).to_string()).collect();
        s.keep("a.com/m", &sources).expect("kept");
        read_ago(&path, days * DAY);
        path
    }

    #[test]
    fn an_entry_nothing_read_goes_and_a_source_once_no_entry_is_of_it() {
        let (root, c, src) = cache("age");
        let old = entry(&c, "old-1", 10, 15, &["aa"]);
        let new = entry(&c, "new-1", 10, 13, &["bb"]);
        let read = entry(&c, "read-1", 10, 15, &[]);
        for (s, days) in [("aa", 30), ("bb", 30), ("cc", 30), ("dd", 1)] {
            std::fs::create_dir(src.join(s)).expect("made");
            read_ago(&src.join(s), days * DAY);
        }
        mark_read(&read);
        sweep(&c, &src);
        assert!(!old.exists() && new.exists() && read.exists());
        let left = |s: &str| src.join(s).exists();
        // Of no entry left; of one; of none; and of none, but read since.
        assert_eq!(
            ["aa", "bb", "cc", "dd"].map(left),
            [false, true, false, true]
        );
        let made = entries(&c).into_iter().find(|e| e.path == new);
        assert_eq!(
            made.and_then(|e| e.made),
            Some(("a.com/m".to_string(), vec!["bb".to_string()]))
        );
        // An entry that does not say what it is of keeps every source.
        std::fs::create_dir(c.join("unsaid-1")).expect("made");
        read_ago(&src.join("dd"), 30 * DAY);
        sweep(&c, &src);
        assert!(left("dd"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn past_the_ceiling_the_entries_read_longest_ago_go_first() {
        let (root, c, src) = cache("ceiling");
        let a = entry(&c, "a-1", 1000, 1, &[]);
        let b = entry(&c, "b-1", 1000, 3, &[]);
        let d = entry(&c, "d-1", 1000, 2, &[]);
        sweep_to(&c, &src, 2500);
        assert!(a.exists() && !b.exists() && d.exists());
        // One that may be in use stays.
        read_ago(&a, 60);
        sweep_to(&c, &src, 0);
        assert!(a.exists() && !d.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn what_a_stopped_build_left_goes_and_what_one_that_runs_makes_stays() {
        let (root, c, src) = cache("stopped");
        let runs = Scratch::new(&c.join("runs-1")).expect("made");
        read_ago(&runs.dir, 30 * DAY);
        // Stopped: nobody holds its file. By a compiler that made no such file: by its age.
        let dir = |name: &str| {
            let d = c.join(name);
            std::fs::create_dir(&d).expect("made");
            d
        };
        let stopped = dir("stopped-1.7");
        std::fs::write(c.join("stopped-1.7.held"), "").expect("written");
        let (older, newer) = (dir("older-1.7"), dir("newer-1.7"));
        read_ago(&older, 2 * DAY);
        let locked = lock(&c.join("runs-1")).expect("locked");
        sweep(&c, &src);
        assert!(runs.dir.exists() && newer.exists() && !stopped.exists() && !older.exists());
        assert!(!c.join("stopped-1.7.held").exists() && c.join("runs-1.lock").exists());
        // None of them is an entry; and one not kept leaves nothing.
        assert!(entries(&c).is_empty());
        let made = runs.dir.clone();
        drop((runs, locked));
        assert!(!made.exists() && !with_end(&made, "held").exists());
        let _ = std::fs::remove_dir_all(root);
    }
}
