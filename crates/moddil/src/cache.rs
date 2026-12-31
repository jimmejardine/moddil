//! The cache of checked mods (layer 2 of `specs/build-times.md`: Cached builds): what checking
//! a mod's bodies found, kept on disk under a key of all it could depend on, so a later
//! command, in any worktree, does not check them again.
//!
//! A mod's key is a hash of this compiler (the file it runs from), the target, the mod's
//! manifest settings and files (each module's path and text, not where it is on disk) and the
//! keys of the mods it depends on. An entry is the diagnostics in the mod's files of a program
//! that was checked whole and had no errors: its warnings. A mod with an entry is one the
//! program trusts (`moddil_sema::Program::trusted`): its bodies are not checked, and the
//! entry's diagnostics are shown. What a check of the whole program finds (the items, the
//! effects, what is reached from the mods that are checked) is found either way.
//!
//! Entries are in `checked/` of the per-user cache (`moddil_project::cache_dir`), a file
//! each. One not read for [`KEPT_FOR`] is removed, and the oldest past [`KEPT_BYTES`].
//! `MODDIL_CHECKED_CACHE=off` reads and writes none.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use moddil_sema::{Code, Database, Diagnostic, Program, Severity};
use moddil_syntax::TextRange;
use sha2::{Digest, Sha256};

/// How long an entry nothing read is kept.
const KEPT_FOR: Duration = Duration::from_secs(14 * 24 * 60 * 60);
/// How much the entries may take together, in bytes.
const KEPT_BYTES: u64 = 256 << 20;
/// How often a command that stores an entry looks for those to remove.
const PRUNED_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// Where the entries are, or `None` with the cache off.
fn dir() -> Option<PathBuf> {
    if std::env::var_os("MODDIL_CHECKED_CACHE").is_some_and(|v| v == "off") {
        return None;
    }
    Some(moddil_project::cache_dir().join("checked"))
}

/// This compiler, as a key knows it: its version and the file it runs from, by its size and
/// when it was written. A compiler built again checks again.
pub(crate) fn compiler() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(identity)
}

/// [`compiler`], as the file is now.
pub(crate) fn identity() -> String {
    let file = std::env::current_exe()
        .and_then(std::fs::metadata)
        .map(|m| {
            let at = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            format!("{}/{at}", m.len())
        })
        .unwrap_or_default();
    format!("{} {file}", env!("CARGO_PKG_VERSION"))
}

/// The key of each mod of `program`, by its index.
fn keys(db: &Database, program: Program) -> Vec<String> {
    let (mods, files) = (program.mods(db), program.files(db));
    let mut keys: Vec<Option<String>> = vec![None; mods.len()];
    // A mod's key is made after those of the mods it depends on: the loader refuses a cycle,
    // and one met here anyway gets no key, so is checked.
    fn key(
        db: &Database,
        program: Program,
        m: usize,
        keys: &mut Vec<Option<String>>,
        open: &mut Vec<usize>,
    ) -> String {
        if let Some(k) = &keys[m] {
            return k.clone();
        }
        if open.contains(&m) {
            return String::new();
        }
        open.push(m);
        let (mods, files) = (program.mods(db), program.files(db));
        let mut text = format!("{}\n{:?}\n", compiler(), program.target(db));
        let mut own = mods[m].clone();
        let deps = std::mem::take(&mut own.deps);
        let _ = writeln!(text, "{own:?}");
        for (name, dep) in deps {
            let k = key(db, program, dep as usize, keys, open);
            let _ = writeln!(text, "{name}={k}");
        }
        let mut hash = Sha256::new();
        hash.update(text.as_bytes());
        for f in files.iter().filter(|f| f.mod_ as usize == m) {
            let head = format!("\0{:?} {} {:?}\0", f.module, f.exe, f.compiler_from);
            hash.update(head.as_bytes());
            let text = f.source.text(db);
            hash.update((text.len() as u64).to_le_bytes());
            hash.update(text.as_bytes());
        }
        open.pop();
        let k: String = hash.finalize().iter().fold(String::new(), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        });
        keys[m] = Some(k.clone());
        k
    }
    let _ = (mods, files);
    (0..keys.len())
        .map(|m| key(db, program, m, &mut keys, &mut Vec::new()))
        .collect()
}

/// The files of mod `m`, by their indices in the program: an entry names a file by its place
/// among them.
fn files_of(db: &Database, program: Program, m: usize) -> Vec<u32> {
    let files = program.files(db).iter().enumerate();
    files
        .filter(|(_, f)| f.mod_ as usize == m)
        .map(|(i, _)| i as u32)
        .collect()
}

fn range(v: &serde_json::Value) -> Option<TextRange> {
    Some(TextRange {
        start: u32::try_from(v.get(0)?.as_u64()?).ok()?,
        end: u32::try_from(v.get(1)?.as_u64()?).ok()?,
    })
}

/// An entry's diagnostics, in the files `files`; `None` if it is not one this compiler wrote.
fn read(text: &str, files: &[u32]) -> Option<Vec<Diagnostic>> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let mut out = Vec::new();
    for d in v.as_array()? {
        let labels = d.get("labels")?.as_array()?;
        out.push(Diagnostic {
            code: Code::of(d.get("code")?.as_str()?)?,
            severity: match d.get("severity")?.as_str()? {
                "warning" => Severity::Warning,
                _ => return None,
            },
            range: range(d.get("range")?)?,
            message: d.get("message")?.as_str()?.to_string(),
            labels: labels
                .iter()
                .map(|l| Some((range(l.get(0)?)?, l.get(1)?.as_str()?.to_string())))
                .collect::<Option<_>>()?,
            file: *files.get(usize::try_from(d.get("file")?.as_u64()?).ok()?)?,
        });
    }
    Some(out)
}

fn written(ds: &[&Diagnostic], files: &[u32]) -> String {
    let pair = |r: TextRange| serde_json::json!([r.start, r.end]);
    let all: Vec<serde_json::Value> = ds
        .iter()
        .map(|d| {
            serde_json::json!({
                "code": d.code.as_str(),
                "severity": "warning",
                "range": pair(d.range),
                "message": d.message,
                "labels": d.labels.iter().map(|(r, m)| serde_json::json!([pair(*r), m])).collect::<Vec<_>>(),
                "file": files.iter().position(|f| *f == d.file),
            })
        })
        .collect();
    serde_json::Value::Array(all).to_string()
}

/// What the cache knows of a program's mods: each one's key, and what was kept for those
/// that were checked before.
pub(crate) struct Mods {
    program: Program,
    keys: Vec<String>,
    /// For each mod, its entry's diagnostics if it has one.
    kept: Vec<Option<Vec<Diagnostic>>>,
}

impl Mods {
    /// The mods of `program`, those the cache has an entry for trusted in it from here on.
    /// A program of one file is checked as it is: nothing of it would be found again.
    pub(crate) fn trusted(db: &mut Database, program: Program) -> Mods {
        let mods = program.mods(db).len();
        let dir = dir().filter(|_| program.files(db).len() > 1);
        let Some(dir) = dir else {
            if !program.trusted(db).is_empty() {
                program.trust(db, Vec::new());
            }
            return Mods {
                program,
                keys: Vec::new(),
                kept: vec![None; mods],
            };
        };
        let keys = keys(db, program);
        let kept: Vec<Option<Vec<Diagnostic>>> = (0..mods)
            .map(|m| {
                let path = dir.join(&keys[m]);
                let found = read(
                    &std::fs::read_to_string(&path).ok()?,
                    &files_of(db, program, m),
                )?;
                // Read now: kept longer.
                if let Ok(f) = std::fs::File::options().write(true).open(&path) {
                    let _ = f.set_modified(SystemTime::now());
                }
                Some(found)
            })
            .collect();
        let trusted: Vec<u32> = (0..mods as u32)
            .filter(|m| kept[*m as usize].is_some())
            .collect();
        if *program.trusted(db) != trusted {
            program.trust(db, trusted);
        }
        Mods {
            program,
            keys,
            kept,
        }
    }

    /// How many mods had an entry, and the names of those that were checked.
    pub(crate) fn counts(&self, db: &Database) -> (usize, Vec<String>) {
        let mods = self.program.mods(db);
        let missed = (0..mods.len()).filter(|m| self.kept[*m].is_none());
        (
            self.kept.iter().flatten().count(),
            missed.map(|m| mods[m].name.clone()).collect(),
        )
    }

    /// The program's diagnostics, `found` being what checking it with its trusted mods
    /// found: with what was kept for those, in the order a check gives. If there are no
    /// errors, each mod that was checked gets its entry.
    pub(crate) fn settled(&self, db: &Database, mut found: Vec<Diagnostic>) -> Vec<Diagnostic> {
        for d in self.kept.iter().flatten().flatten() {
            if !found.contains(d) {
                found.push(d.clone());
            }
        }
        if self.kept.iter().any(Option::is_some) {
            moddil_sema::settle(&mut found);
        }
        if self.keys.is_empty() || found.iter().any(|d| d.severity == Severity::Error) {
            return found;
        }
        let Some(dir) = dir() else { return found };
        if std::fs::create_dir_all(&dir).is_err() {
            return found;
        }
        let files = self.program.files(db);
        let mut stored = false;
        for (m, _) in self.kept.iter().enumerate().filter(|(_, k)| k.is_none()) {
            let own = files_of(db, self.program, m);
            let ds: Vec<&Diagnostic> = found
                .iter()
                .filter(|d| {
                    files
                        .get(d.file as usize)
                        .is_some_and(|f| f.mod_ as usize == m)
                })
                .collect();
            // Written beside its place and moved there: a command reading meanwhile reads
            // an entry whole or none.
            let part = dir.join(format!("{}.{}", self.keys[m], std::process::id()));
            if std::fs::write(&part, written(&ds, &own)).is_ok() {
                stored |= std::fs::rename(&part, dir.join(&self.keys[m])).is_ok();
                let _ = std::fs::remove_file(&part);
            }
        }
        if stored {
            prune(&dir);
        }
        found
    }
}

/// Removes the entries nothing read for [`KEPT_FOR`], then the oldest while they take more
/// than [`KEPT_BYTES`]: once in [`PRUNED_EVERY`], as a file in the directory records.
fn prune(dir: &std::path::Path) {
    let now = SystemTime::now();
    let age = |t: SystemTime| now.duration_since(t).unwrap_or_default();
    let mark = dir.join("pruned");
    let last = std::fs::metadata(&mark).and_then(|m| m.modified());
    if last.is_ok_and(|t| age(t) < PRUNED_EVERY) {
        return;
    }
    let _ = std::fs::write(&mark, "");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut kept: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    for e in entries.flatten() {
        let Ok(meta) = e.metadata() else { continue };
        let Ok(at) = meta.modified() else { continue };
        if e.file_name() == "pruned" {
            continue;
        }
        if age(at) > KEPT_FOR {
            let _ = std::fs::remove_file(e.path());
        } else {
            kept.push((at, meta.len(), e.path()));
        }
    }
    kept.sort();
    let mut total: u64 = kept.iter().map(|k| k.1).sum();
    for (_, len, path) in kept {
        if total <= KEPT_BYTES {
            break;
        }
        let _ = std::fs::remove_file(path);
        total -= len;
    }
}
