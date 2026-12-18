//! The file system (`os.file.1`): files open in a run, by number, and the operations on paths.
//! Each gives a number of 0 or more, or one of the error codes below, less than 0
//! (`os.file.2`), which `core::os` names and `moddil/fs` reads as an `FsError`. Reads and writes
//! go straight to the OS, unbuffered: `moddil/fs` buffers.
//!
//! A path is resolved **at** a root (`os.file.root.1`): [`AMBIENT`], as the OS resolves it, or a
//! directory [`Files::root`] named, beneath which the OS keeps it. There a path is the
//! directory's own path and then the parts below it, which are opened from the directory so
//! that nothing, a `..` or a symbolic link, leads out of it: `cap-std`'s, which is `openat2`'s
//! `RESOLVE_BENEATH` on Linux 5.6 and later, `O_RESOLVE_BENEATH` on FreeBSD, and elsewhere (older
//! Linux, macOS, Windows) a walk that opens a part at a time without following it, follows a
//! link itself and refuses one that leads out. The directory itself is resolved as it was named,
//! at the root it was named at.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use cap_std::ambient_authority;
use cap_std::fs::Dir;

/// Nothing is at the path.
pub const NOT_FOUND: i64 = -1;
/// The OS does not allow it.
pub const DENIED: i64 = -2;
/// Something is already at the path.
pub const EXISTS: i64 = -3;
/// The path is a directory, where a file is wanted.
pub const IS_DIR: i64 = -4;
/// A part of the path is not a directory, where one is wanted.
pub const NOT_DIR: i64 = -5;
/// There is no file system: under a test, or in a browser.
pub const NO_FS: i64 = -6;
/// Any other failure: the device's, a directory not empty, a bad name.
pub const OTHER: i64 = -7;
/// The path leads out of the directory it is resolved beneath: by its text, or by a symbolic
/// link in it.
pub const OUTSIDE: i64 = -8;

/// The root a path is resolved at as the OS resolves it: the working directory's, for one
/// relative.
pub const AMBIENT: i64 = 0;

/// Where a seek counts from: the file's start.
pub const START: i64 = 0;
/// From the position.
pub const CURRENT: i64 = 1;
/// From the end.
pub const END: i64 = 2;

/// How many bytes [`Files::stat`] writes: seven numbers, each 8 bytes, little-endian.
pub const STAT_LEN: usize = 56;
/// What is at a path, the first number [`Files::stat`] writes: a file.
pub const KIND_FILE: i64 = 0;
/// A directory.
pub const KIND_DIR: i64 = 1;
/// A symbolic link (not followed).
pub const KIND_SYMLINK: i64 = 2;
/// Anything else: a device, a pipe, a socket.
pub const KIND_OTHER: i64 = 3;
/// A time the OS does not keep.
pub const NO_TIME: i64 = i64::MIN;
/// A Windows error: the privilege a symbolic link needs is not held.
const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;

/// A failure's code.
#[must_use]
pub fn code(e: &std::io::Error) -> i64 {
    match e.kind() {
        ErrorKind::NotFound => NOT_FOUND,
        // `cap-std`'s for a path that would lead out, where the OS's own has a number.
        ErrorKind::PermissionDenied
            if e.raw_os_error().is_none() && e.to_string().contains("outside") =>
        {
            OUTSIDE
        }
        ErrorKind::PermissionDenied => DENIED,
        ErrorKind::AlreadyExists => EXISTS,
        ErrorKind::IsADirectory => IS_DIR,
        ErrorKind::NotADirectory => NOT_DIR,
        _ if cfg!(windows) && e.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) => DENIED,
        _ => OTHER,
    }
}

fn status(r: std::io::Result<()>) -> i64 {
    r.map_or_else(|e| code(&e), |()| 0)
}

/// A file opened for reading.
pub const READ: i64 = 0;
/// For writing: created, or emptied.
pub const WRITE: i64 = 1;
/// For appending: created if missing.
pub const APPEND: i64 = 2;
/// For writing a file that must not exist yet.
pub const CREATE_NEW: i64 = 3;

/// A file open, and whether it was opened for appending, where a write at an offset is refused.
struct Open {
    file: File,
    appends: bool,
}

/// A directory paths are resolved beneath ([`Files::root`]): its path, at its own root, and
/// that path's parts.
struct Root {
    at: i64,
    path: String,
    parts: Vec<String>,
}

/// Where a path is resolved: as the OS resolves it, or beneath a directory.
enum Base {
    Ambient,
    Beneath(Dir),
}

/// The files a run has open, and the directories it resolves paths beneath.
#[derive(Default)]
pub struct Files {
    open: Vec<Option<Open>>,
    roots: Vec<Root>,
}

/// The parts of `path`, as `moddil/fs`'s `parts` makes them: between `/` or `\`, `.` dropped,
/// and `/` the first of an absolute path.
fn parts(path: &str) -> Vec<String> {
    let mut out = Vec::new();
    if path.starts_with(['/', '\\']) {
        out.push("/".to_string());
    }
    for p in path.split(['/', '\\']) {
        if !p.is_empty() && p != "." {
            out.push(p.to_string());
        }
    }
    out
}

impl Files {
    /// Names the directory at `path`, resolved at root `at`, as a root to resolve paths beneath:
    /// its number. Nothing is opened yet: the directory need not exist until a path beneath it
    /// is used. Beneath another root, `path` is within that one's, or it is `OUTSIDE`; an `at`
    /// less than 0, an error code, is given back.
    pub fn root(&mut self, at: i64, path: &str) -> i64 {
        let ps = parts(path);
        if at != AMBIENT {
            let Some(outer) = self.root_at(at) else {
                return if at < 0 { at } else { OTHER };
            };
            if ps.iter().any(|p| p == "..") || !ps.starts_with(&outer.parts) {
                return OUTSIDE;
            }
        }
        let same = |r: &Root| r.at == at && r.parts == ps;
        if let Some(i) = self.roots.iter().position(same) {
            return i as i64 + 1;
        }
        self.roots.push(Root {
            at,
            path: path.to_string(),
            parts: ps,
        });
        self.roots.len() as i64
    }

    fn root_at(&self, at: i64) -> Option<&Root> {
        usize::try_from(at - 1).ok().and_then(|i| self.roots.get(i))
    }

    /// Where `path` is resolved at root `at`, and what is left of it to resolve there.
    fn locate(&self, at: i64, path: &str) -> Result<(Base, PathBuf), i64> {
        if at == AMBIENT {
            return Ok((Base::Ambient, PathBuf::from(path)));
        }
        let Some(root) = self.root_at(at) else {
            return Err(if at < 0 { at } else { OTHER });
        };
        let ps = parts(path);
        if ps.iter().any(|p| p == "..") || !ps.starts_with(&root.parts) {
            return Err(OUTSIDE);
        }
        let rest = &ps[root.parts.len()..];
        if rest.is_empty() {
            // The directory itself, as it was named.
            return self.locate(root.at, &root.path);
        }
        let dir = self.dir(at)?;
        Ok((Base::Beneath(dir), rest.iter().collect()))
    }

    /// Root `at`'s directory, opened.
    fn dir(&self, at: i64) -> Result<Dir, i64> {
        let root = self.root_at(at).ok_or(OTHER)?;
        let opened = match self.locate(root.at, &root.path)? {
            (Base::Ambient, p) => Dir::open_ambient_dir(p, ambient_authority()),
            (Base::Beneath(d), p) => d.open_dir(p),
        };
        opened.map_err(|e| code(&e))
    }

    /// Opens the file at `path`, at root `at`, in `mode`: its number, or an error code.
    pub fn open(&mut self, at: i64, path: &str, mode: i64) -> i64 {
        let opened = match self.locate(at, path) {
            Ok((Base::Ambient, p)) => {
                let mut o = OpenOptions::new();
                match mode {
                    READ => o.read(true),
                    WRITE => o.write(true).create(true).truncate(true),
                    APPEND => o.append(true).create(true),
                    CREATE_NEW => o.write(true).create_new(true),
                    _ => return OTHER,
                };
                o.open(p)
            }
            Ok((Base::Beneath(d), p)) => {
                let mut o = cap_std::fs::OpenOptions::new();
                match mode {
                    READ => o.read(true),
                    WRITE => o.write(true).create(true).truncate(true),
                    APPEND => o.append(true).create(true),
                    CREATE_NEW => o.write(true).create_new(true),
                    _ => return OTHER,
                };
                d.open_with(p, &o).map(cap_std::fs::File::into_std)
            }
            Err(c) => return c,
        };
        match opened {
            // A directory opens for reading on some systems: refused, as everywhere.
            Ok(f) if f.metadata().is_ok_and(|m| m.is_dir()) => IS_DIR,
            Ok(file) => {
                let open = Open {
                    file,
                    appends: mode == APPEND,
                };
                let at = match self.open.iter().position(Option::is_none) {
                    Some(i) => {
                        self.open[i] = Some(open);
                        i
                    }
                    None => {
                        self.open.push(Some(open));
                        self.open.len() - 1
                    }
                };
                at as i64
            }
            Err(e) => code(&e),
        }
    }

    fn file(&mut self, id: i64) -> Option<&mut Open> {
        usize::try_from(id)
            .ok()
            .and_then(|i| self.open.get_mut(i))
            .and_then(Option::as_mut)
    }

    /// Reads into `out` from file `id`: how many bytes, 0 at its end, or an error code.
    pub fn read(&mut self, id: i64, out: &mut [u8]) -> i64 {
        match self.file(id) {
            Some(o) => loop {
                match o.file.read(out) {
                    Ok(n) => break n as i64,
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    Err(e) => break code(&e),
                }
            },
            None => OTHER,
        }
    }

    /// Writes all of `bytes` to file `id`: 0, or an error code.
    pub fn write(&mut self, id: i64, bytes: &[u8]) -> i64 {
        match self.file(id) {
            Some(o) => status(o.file.write_all(bytes)),
            None => OTHER,
        }
    }

    /// Moves file `id`'s position to `offset` from `from` ([`START`], [`CURRENT`] or [`END`]):
    /// the new position, or an error code (`OTHER` before the start).
    pub fn seek(&mut self, id: i64, offset: i64, from: i64) -> i64 {
        let to = match from {
            START => match u64::try_from(offset) {
                Ok(n) => SeekFrom::Start(n),
                Err(_) => return OTHER,
            },
            CURRENT => SeekFrom::Current(offset),
            END => SeekFrom::End(offset),
            _ => return OTHER,
        };
        match self.file(id) {
            Some(o) => o
                .file
                .seek(to)
                .map_or_else(|e| code(&e), |n| i64::try_from(n).unwrap_or(OTHER)),
            None => OTHER,
        }
    }

    /// Has file `id`'s data, and its metadata unless `data_only`, reach the device: 0, or an
    /// error code.
    pub fn sync(&mut self, id: i64, data_only: bool) -> i64 {
        match self.file(id) {
            Some(o) if data_only => status(o.file.sync_data()),
            Some(o) => status(o.file.sync_all()),
            None => OTHER,
        }
    }

    /// Reads into `out` from file `id` at `offset`, its position left where it was: how many
    /// bytes, 0 at its end, or an error code.
    pub fn read_at(&mut self, id: i64, offset: i64, out: &mut [u8]) -> i64 {
        let Ok(offset) = u64::try_from(offset) else {
            return OTHER;
        };
        match self.file(id) {
            Some(o) => loop {
                match read_at(&mut o.file, offset, out) {
                    Ok(n) => break n as i64,
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    Err(e) => break code(&e),
                }
            },
            None => OTHER,
        }
    }

    /// Writes all of `bytes` to file `id` at `offset`, its position left where it was: 0, or an
    /// error code (`OTHER` for a file open for appending).
    pub fn write_at(&mut self, id: i64, offset: i64, bytes: &[u8]) -> i64 {
        let Ok(offset) = u64::try_from(offset) else {
            return OTHER;
        };
        match self.file(id) {
            Some(o) if !o.appends => status(write_at(&mut o.file, offset, bytes)),
            _ => OTHER,
        }
    }

    /// Closes file `id`: 0, or an error code. Its data is the OS's to write to the device.
    pub fn close(&mut self, id: i64) -> i64 {
        let taken = usize::try_from(id)
            .ok()
            .and_then(|i| self.open.get_mut(i))
            .and_then(Option::take);
        match taken {
            Some(mut o) => status(o.file.flush()),
            None => OTHER,
        }
    }

    /// The size in bytes of the file at `path`, or an error code (a directory's is `IS_DIR`).
    pub fn size(&self, at: i64, path: &str) -> i64 {
        match self.metadata(at, path, true) {
            Ok(m) if m.kind == KIND_DIR => IS_DIR,
            Ok(m) => m.size,
            Err(c) => c,
        }
    }

    /// What is at `path`, the last part's link followed if `follow`: written to `out` as
    /// [`STAT_LEN`] bytes, its kind, size, the times it was modified, accessed and created (in
    /// nanoseconds since 1970, or [`NO_TIME`]), 1 if it is read-only, and its Unix mode bits (or
    /// -1): 0, or an error code.
    pub fn stat(&self, at: i64, path: &str, follow: bool, out: &mut [u8]) -> i64 {
        if out.len() < STAT_LEN {
            return OTHER;
        }
        match self.metadata(at, path, follow) {
            Ok(m) => {
                let fields = [
                    m.kind,
                    m.size,
                    m.modified,
                    m.accessed,
                    m.created,
                    i64::from(m.read_only),
                    m.mode,
                ];
                for (k, f) in fields.into_iter().enumerate() {
                    out[k * 8..k * 8 + 8].copy_from_slice(&f.to_le_bytes());
                }
                0
            }
            Err(c) => c,
        }
    }

    fn metadata(&self, at: i64, path: &str, follow: bool) -> Result<Stat, i64> {
        match self.locate(at, path)? {
            (Base::Ambient, p) => {
                let m = if follow {
                    std::fs::metadata(p)
                } else {
                    std::fs::symlink_metadata(p)
                };
                m.map(|m| Stat::of(&m)).map_err(|e| code(&e))
            }
            (Base::Beneath(d), p) => {
                let m = if follow {
                    d.metadata(p)
                } else {
                    d.symlink_metadata(p)
                };
                m.map(|m| Stat::of_cap(&m)).map_err(|e| code(&e))
            }
        }
    }

    /// Removes the file, the symbolic link or the empty directory at `path`: 0, or an error
    /// code.
    pub fn remove(&self, at: i64, path: &str) -> i64 {
        let m = match self.metadata(at, path, false) {
            Ok(m) => m,
            Err(c) => return c,
        };
        // A link to a directory is removed as a directory on Windows.
        let link = m.kind == KIND_SYMLINK;
        let r = match self.locate(at, path) {
            Ok((Base::Ambient, p)) if m.kind == KIND_DIR => std::fs::remove_dir(p),
            Ok((Base::Ambient, p)) => std::fs::remove_file(&p).or_else(|e| {
                if link {
                    std::fs::remove_dir(&p)
                } else {
                    Err(e)
                }
            }),
            Ok((Base::Beneath(d), p)) if m.kind == KIND_DIR => d.remove_dir(p),
            Ok((Base::Beneath(d), p)) => d
                .remove_file(&p)
                .or_else(|e| if link { d.remove_dir(&p) } else { Err(e) }),
            Err(c) => return c,
        };
        status(r)
    }

    /// Renames `from` to `to`, replacing a file there: 0, or an error code.
    pub fn rename(&self, at: i64, from: &str, to: &str) -> i64 {
        let r = match (self.locate(at, from), self.locate(at, to)) {
            (Ok((Base::Ambient, f)), Ok((Base::Ambient, t))) => std::fs::rename(f, t),
            (Ok((Base::Beneath(d), f)), Ok((Base::Beneath(e), t))) => d.rename(f, &e, t),
            // A root's directory itself, to a path beneath it or from one.
            (Ok(_), Ok(_)) => return DENIED,
            (Err(c), _) | (_, Err(c)) => return c,
        };
        status(r)
    }

    /// Makes a directory at `path`, whose parent exists: 0, or an error code.
    pub fn create_dir(&self, at: i64, path: &str) -> i64 {
        match self.locate(at, path) {
            Ok((Base::Ambient, p)) => status(std::fs::create_dir(p)),
            Ok((Base::Beneath(d), p)) => status(d.create_dir(p)),
            Err(c) => c,
        }
    }

    /// Makes a symbolic link at `path` to `target`, which is text kept as it is, read relative
    /// to the link's directory. On Windows a link is to a file or to a directory: to a
    /// directory if one is at `target` now. Beneath a root, an absolute `target` is `OUTSIDE`.
    pub fn symlink(&self, at: i64, target: &str, path: &str) -> i64 {
        match self.locate(at, path) {
            Ok((Base::Ambient, p)) => status(symlink_ambient(target, &p)),
            Ok((Base::Beneath(d), p)) => status(symlink_beneath(&d, target, &p)),
            Err(c) => c,
        }
    }

    /// The target of the symbolic link at `path`, as much as fits in `out`: how many bytes it is
    /// (more than `out` holds, if it did not fit), or an error code. Beneath a root, a link to
    /// an absolute path is `OUTSIDE`.
    pub fn read_link(&self, at: i64, path: &str, out: &mut [u8]) -> i64 {
        let target = match self.locate(at, path) {
            Ok((Base::Ambient, p)) => std::fs::read_link(p),
            Ok((Base::Beneath(d), p)) => d.read_link(p),
            Err(c) => return c,
        };
        match target {
            Ok(t) => give(t.to_string_lossy().as_bytes(), out),
            Err(e) => code(&e),
        }
    }

    /// The names in the directory at `path`, sorted, each followed by a line break, as much as
    /// fits in `out`: how many bytes they are in all (more than `out` holds, if they did not
    /// fit), or an error code.
    pub fn list(&self, at: i64, path: &str, out: &mut [u8]) -> i64 {
        let names: std::io::Result<Vec<String>> = match self.locate(at, path) {
            Ok((Base::Ambient, p)) => std::fs::read_dir(p).and_then(|d| {
                d.map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
                    .collect()
            }),
            Ok((Base::Beneath(d), p)) => d.read_dir(p).and_then(|d| {
                d.map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
                    .collect()
            }),
            Err(c) => return c,
        };
        let mut names = match names {
            Ok(n) => n,
            Err(e) => return code(&e),
        };
        names.sort();
        let mut text = String::new();
        for n in names {
            text.push_str(&n);
            text.push('\n');
        }
        give(text.as_bytes(), out)
    }
}

/// `bytes`, as much as fits in `out`: how many there are in all.
fn give(bytes: &[u8], out: &mut [u8]) -> i64 {
    let k = bytes.len().min(out.len());
    out[..k].copy_from_slice(&bytes[..k]);
    bytes.len() as i64
}

/// What [`Files::stat`] writes.
struct Stat {
    kind: i64,
    size: i64,
    modified: i64,
    accessed: i64,
    created: i64,
    read_only: bool,
    mode: i64,
}

/// A time as nanoseconds since 1970, or [`NO_TIME`].
fn nanos(t: Option<SystemTime>) -> i64 {
    let Some(t) = t else {
        return NO_TIME;
    };
    match t.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_nanos()).unwrap_or(i64::MAX),
        Err(e) => i64::try_from(e.duration().as_nanos()).map_or(i64::MIN + 1, |n| -n),
    }
}

impl Stat {
    fn of(m: &std::fs::Metadata) -> Stat {
        let t = m.file_type();
        Stat {
            kind: kind(t.is_symlink(), t.is_dir(), t.is_file()),
            size: i64::try_from(m.len()).unwrap_or(i64::MAX),
            modified: nanos(m.modified().ok()),
            accessed: nanos(m.accessed().ok()),
            created: nanos(m.created().ok()),
            read_only: m.permissions().readonly(),
            mode: mode(m),
        }
    }

    fn of_cap(m: &cap_std::fs::Metadata) -> Stat {
        let t = m.file_type();
        let std = |r: std::io::Result<cap_std::time::SystemTime>| r.ok().map(|t| t.into_std());
        Stat {
            kind: kind(t.is_symlink(), t.is_dir(), t.is_file()),
            size: i64::try_from(m.len()).unwrap_or(i64::MAX),
            modified: nanos(std(m.modified())),
            accessed: nanos(std(m.accessed())),
            created: nanos(std(m.created())),
            read_only: m.permissions().readonly(),
            mode: cap_mode(m),
        }
    }
}

fn kind(symlink: bool, dir: bool, file: bool) -> i64 {
    if symlink {
        KIND_SYMLINK
    } else if dir {
        KIND_DIR
    } else if file {
        KIND_FILE
    } else {
        KIND_OTHER
    }
}

#[cfg(unix)]
fn mode(m: &std::fs::Metadata) -> i64 {
    use std::os::unix::fs::PermissionsExt;
    i64::from(m.permissions().mode() & 0o7777)
}

#[cfg(not(unix))]
fn mode(_: &std::fs::Metadata) -> i64 {
    -1
}

#[cfg(unix)]
fn cap_mode(m: &cap_std::fs::Metadata) -> i64 {
    use cap_std::fs::PermissionsExt;
    i64::from(m.permissions().mode() & 0o7777)
}

#[cfg(not(unix))]
fn cap_mode(_: &cap_std::fs::Metadata) -> i64 {
    -1
}

#[cfg(unix)]
fn read_at(f: &mut File, offset: u64, out: &mut [u8]) -> std::io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(f, out, offset)
}

#[cfg(unix)]
fn write_at(f: &mut File, offset: u64, bytes: &[u8]) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(f, bytes, offset)
}

/// Windows reads and writes at an offset by moving the position: it is put back after.
#[cfg(windows)]
fn read_at(f: &mut File, offset: u64, out: &mut [u8]) -> std::io::Result<usize> {
    let pos = f.stream_position()?;
    let r = std::os::windows::fs::FileExt::seek_read(f, out, offset);
    f.seek(SeekFrom::Start(pos))?;
    r
}

#[cfg(windows)]
fn write_at(f: &mut File, offset: u64, bytes: &[u8]) -> std::io::Result<()> {
    let pos = f.stream_position()?;
    let mut done = 0;
    let r = loop {
        if done == bytes.len() {
            break Ok(());
        }
        match std::os::windows::fs::FileExt::seek_write(f, &bytes[done..], offset + done as u64) {
            Ok(0) => break Err(ErrorKind::WriteZero.into()),
            Ok(n) => done += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => break Err(e),
        }
    };
    f.seek(SeekFrom::Start(pos))?;
    r
}

#[cfg(unix)]
fn symlink_ambient(target: &str, path: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, path)
}

#[cfg(unix)]
fn symlink_beneath(d: &Dir, target: &str, path: &Path) -> std::io::Result<()> {
    d.symlink(target, path)
}

/// Whether `target`, read relative to the directory of a link at `path`, is a directory now.
#[cfg(windows)]
fn to_dir(path: &Path, target: &str, is_dir: impl Fn(&Path) -> bool) -> bool {
    let t = Path::new(target);
    let full = if t.has_root() {
        t.to_path_buf()
    } else {
        path.parent().unwrap_or(Path::new("")).join(t)
    };
    is_dir(&full)
}

#[cfg(windows)]
fn symlink_ambient(target: &str, path: &Path) -> std::io::Result<()> {
    if to_dir(path, target, Path::is_dir) {
        std::os::windows::fs::symlink_dir(target, path)
    } else {
        std::os::windows::fs::symlink_file(target, path)
    }
}

#[cfg(windows)]
fn symlink_beneath(d: &Dir, target: &str, path: &Path) -> std::io::Result<()> {
    if to_dir(path, target, |p| d.metadata(p).is_ok_and(|m| m.is_dir())) {
        d.symlink_dir(target, path)
    } else {
        d.symlink_file(target, path)
    }
}

#[cfg(test)]
mod tests {
    use super::{AMBIENT, CURRENT, END, Files, KIND_SYMLINK, NOT_FOUND, OUTSIDE, READ};
    use super::{STAT_LEN, WRITE};

    /// A directory of the test's own, empty.
    fn fresh(name: &str) -> String {
        let dir = std::env::temp_dir()
            .join("moddil-os-files")
            .join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a directory");
        dir.to_string_lossy().replace('\\', "/")
    }

    /// Makes a symbolic link at `path` to `target`: false if this OS does not let the test make
    /// one (Windows without developer mode), and the test is then skipped, with a note.
    fn link(f: &Files, target: &str, path: &str) -> bool {
        let r = f.symlink(AMBIENT, target, path);
        if r == super::DENIED && cfg!(windows) {
            eprintln!("skipped: this Windows makes no symbolic links without developer mode");
            return false;
        }
        assert_eq!(r, 0, "a link at {path}");
        true
    }

    #[test]
    fn a_path_beneath_a_root_reads_and_writes_as_the_os_does() {
        let top = fresh("beneath");
        let mut f = Files::default();
        let at = f.root(AMBIENT, &format!("{top}/box"));
        assert!(at > 0);
        // The directory itself is resolved as it was named, so it can be made.
        assert_eq!(f.create_dir(at, &format!("{top}/box")), 0);
        let file = f.open(at, &format!("{top}/box/a.txt"), WRITE);
        assert!(file >= 0, "{file}");
        assert_eq!(f.write(file, b"hello, world"), 0);
        assert_eq!(f.write_at(file, 7, b"WORLD"), 0);
        assert_eq!(f.seek(file, 0, CURRENT), 12);
        assert_eq!(f.sync(file, false), 0);
        assert_eq!(f.close(file), 0);
        let file = f.open(at, &format!("{top}/box/a.txt"), READ);
        let mut buf = [0u8; 5];
        assert_eq!(f.read_at(file, 7, &mut buf), 5);
        assert_eq!(&buf, b"WORLD");
        assert_eq!(f.seek(file, 0, CURRENT), 0);
        assert_eq!(f.seek(file, -5, END), 7);
        assert_eq!(f.read(file, &mut buf), 5);
        assert_eq!(&buf, b"WORLD");
        assert_eq!(f.close(file), 0);
        assert_eq!(f.size(at, &format!("{top}/box/a.txt")), 12);
        let mut list = [0u8; 64];
        assert_eq!(f.list(at, &format!("{top}/box"), &mut list), 6);
        assert_eq!(f.open(at, &format!("{top}/a.txt"), READ), OUTSIDE);
        assert_eq!(f.open(at, &format!("{top}/box/../x"), READ), OUTSIDE);
        assert_eq!(f.size(at, &format!("{top}/box/missing")), NOT_FOUND);
        // A root beneath this one stays within it.
        assert_eq!(f.root(at, &top), OUTSIDE);
        assert!(f.root(at, &format!("{top}/box/in")) > at);
    }

    /// Windows without developer mode makes no symbolic links, but a junction (a link to a
    /// directory) needs no privilege: one beneath a root cannot lead out either.
    #[cfg(windows)]
    #[test]
    fn a_junction_beneath_a_root_cannot_lead_out() {
        let top = fresh("junction");
        std::fs::create_dir_all(format!("{top}/box")).expect("a directory");
        std::fs::create_dir_all(format!("{top}/outer")).expect("a directory");
        std::fs::write(format!("{top}/outer/secret"), "secret").expect("a file");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(format!("{top}/box/j").replace('/', "\\"))
            .arg(format!("{top}/outer").replace('/', "\\"))
            .output()
            .expect("cmd runs");
        assert!(made.status.success(), "{made:?}");
        let mut f = Files::default();
        let at = f.root(AMBIENT, &format!("{top}/box"));
        assert_eq!(f.size(AMBIENT, &format!("{top}/box/j/secret")), 6);
        assert_eq!(f.open(at, &format!("{top}/box/j/secret"), READ), OUTSIDE);
        assert_eq!(f.size(at, &format!("{top}/box/j/secret")), OUTSIDE);
        let mut list = [0u8; 64];
        assert_eq!(f.list(at, &format!("{top}/box/j"), &mut list), OUTSIDE);
    }

    #[test]
    fn a_symbolic_link_beneath_a_root_cannot_lead_out() {
        let top = fresh("links");
        let mut f = Files::default();
        std::fs::create_dir_all(format!("{top}/box/sub")).expect("a directory");
        std::fs::write(format!("{top}/secret"), "secret").expect("a file");
        std::fs::write(format!("{top}/box/sub/in.txt"), "in").expect("a file");
        if !link(&f, "../secret", &format!("{top}/box/out"))
            || !link(&f, "../sub", &format!("{top}/box/sub/self"))
            || !link(&f, "sub/in.txt", &format!("{top}/box/in"))
        {
            return;
        }
        let at = f.root(AMBIENT, &format!("{top}/box"));
        // Unconfined, the link leads out; beneath the root, it does not.
        assert!(f.open(AMBIENT, &format!("{top}/box/out"), READ) >= 0);
        assert_eq!(f.open(at, &format!("{top}/box/out"), READ), OUTSIDE);
        assert_eq!(f.size(at, &format!("{top}/box/out")), OUTSIDE);
        // One that stays within is followed.
        assert_eq!(f.size(at, &format!("{top}/box/in")), 2);
        assert_eq!(f.size(at, &format!("{top}/box/sub/self/in.txt")), 2);
        let mut st = [0u8; STAT_LEN];
        assert_eq!(f.stat(at, &format!("{top}/box/out"), false, &mut st), 0);
        assert_eq!(
            i64::from_le_bytes(st[..8].try_into().expect("8 bytes")),
            KIND_SYMLINK
        );
        let mut target = [0u8; 32];
        assert_eq!(f.read_link(at, &format!("{top}/box/out"), &mut target), 9);
        assert_eq!(&target[..9], b"../secret");
        // A link beneath the root to an absolute path is not made.
        assert_eq!(f.symlink(at, &top, &format!("{top}/box/abs")), OUTSIDE);
        assert_eq!(f.remove(at, &format!("{top}/box/out")), 0);
        assert!(std::path::Path::new(&format!("{top}/secret")).exists());
    }
}
