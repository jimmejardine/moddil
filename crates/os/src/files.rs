//! The file system (`os.file.1`): files open in a run, by number, and the operations on paths.
//! Each gives a number of 0 or more, or one of the error codes below, less than 0
//! (`os.file.2`), which `core::os` names and `moddil/fs` reads as an `FsError`. Reads and writes
//! go straight to the OS, unbuffered: `moddil/fs` buffers. A file open is a [`Handle`], and the
//! roots named are [`Paths`]: each operation can be done on them without the table, which a
//! runtime then holds only to look them up (`os.file.5`). On Windows each file is opened for
//! overlapped I/O, so that [`crate::aio`]'s completion port can do its reads and writes, and its
//! position is this crate's.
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
use std::io::{ErrorKind, SeekFrom};
#[cfg(not(windows))]
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(windows)]
use std::sync::PoisonError;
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
/// The device has no room left, or the quota is used up.
pub const FULL: i64 = -9;
/// The task that asked is cancelled: the operation was not done, or, a write, not to its end
/// (`os.file.cancel.1`).
pub const CANCELLED: i64 = -10;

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
        // The OS ended it because this thread's call was asked to end.
        _ if interrupted(e) && crate::interrupt::asked() => CANCELLED,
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
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => FULL,
        _ if cfg!(windows) && e.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) => DENIED,
        _ => OTHER,
    }
}

/// Whether the OS says it ended the call undone: interrupted by a signal, or, on Windows,
/// cancelled.
fn interrupted(e: &std::io::Error) -> bool {
    #[cfg(windows)]
    if e.raw_os_error() == Some(crate::win::ABORTED) {
        return true;
    }
    e.kind() == ErrorKind::Interrupted
}

/// Whether a call the OS ended undone is asked of it again: unless this thread's call is
/// asked to end (`os.file.cancel.2`).
#[cfg(not(windows))]
fn again(e: &std::io::Error) -> bool {
    e.kind() == ErrorKind::Interrupted && !crate::interrupt::asked()
}

/// `step` (which writes the first of the bytes it is given, at the place of the byte whose
/// number it is given: how many) until all of `bytes` are written. One the OS interrupts is
/// asked again, unless this thread's call is asked to end: the bytes written by then are
/// written.
#[cfg(not(windows))]
fn write_all(
    bytes: &[u8],
    mut step: impl FnMut(usize, &[u8]) -> std::io::Result<usize>,
) -> std::io::Result<()> {
    let mut done = 0;
    while done < bytes.len() {
        if crate::interrupt::asked() {
            return Err(ErrorKind::Interrupted.into());
        }
        match step(done, &bytes[done..]) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(n) => done += n,
            Err(e) if again(&e) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn status(r: std::io::Result<()>) -> i64 {
    r.map_or_else(|e| code(&e), |()| 0)
}

/// What `file` is, as [`Paths::stat`] writes it to `out`: 0, or an error code.
pub fn stat_file(file: &File, out: &mut [u8]) -> i64 {
    if out.len() < STAT_LEN {
        return OTHER;
    }
    match file.metadata() {
        Ok(m) => {
            Stat::of(&m).write(out);
            0
        }
        Err(e) => code(&e),
    }
}

/// Sets the times `f` was modified and accessed, each in nanoseconds since 1970 or [`NO_TIME`]
/// for one left as it is: 0, or an error code.
fn set_times(f: &File, modified: i64, accessed: i64) -> i64 {
    let time = |n: i64| {
        let d = std::time::Duration::from_nanos(n.unsigned_abs());
        if n < 0 {
            SystemTime::UNIX_EPOCH.checked_sub(d)
        } else {
            SystemTime::UNIX_EPOCH.checked_add(d)
        }
    };
    let mut times = std::fs::FileTimes::new();
    for (n, set) in [
        (modified, std::fs::FileTimes::set_modified as fn(_, _) -> _),
        (accessed, std::fs::FileTimes::set_accessed),
    ] {
        if n != NO_TIME {
            match time(n) {
                Some(t) => times = set(times, t),
                None => return OTHER,
            }
        }
    }
    status(f.set_times(times))
}

/// Makes `f` read-only, or not: 0, or an error code.
fn set_read_only(f: &File, read_only: bool) -> i64 {
    let r = f.metadata().and_then(|m| {
        #[allow(unused_mut)]
        let mut p = m.permissions();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let bits = p.mode();
            p.set_mode(if read_only {
                bits & !0o222
            } else {
                bits | 0o200
            });
        }
        #[cfg(not(unix))]
        p.set_readonly(read_only);
        f.set_permissions(p)
    });
    status(r)
}

/// Sets `f`'s Unix mode bits: 0, or an error code; where there are none (Windows), `NO_FS`.
fn set_mode(f: &File, mode: i64) -> i64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match u32::try_from(mode) {
            Ok(bits) => status(f.set_permissions(std::fs::Permissions::from_mode(bits & 0o7777))),
            Err(_) => OTHER,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (f, mode);
        NO_FS
    }
}

/// A file opened for reading.
pub const READ: i64 = 0;
/// For writing: created, or emptied.
pub const WRITE: i64 = 1;
/// For appending: created if missing.
pub const APPEND: i64 = 2;
/// For writing a file that must not exist yet.
pub const CREATE_NEW: i64 = 3;

/// A file open: the table's, and each operation's on it under way, so that the OS closes it once
/// the last of them is done, never while the OS still reads or writes it.
#[derive(Clone)]
pub struct Handle(Arc<Open>);

/// A file open, and whether it was opened for appending, where a write at an offset is refused.
pub(crate) struct Open {
    pub(crate) file: File,
    pub(crate) appends: bool,
    /// Its position, on Windows: a file opened for overlapped I/O, as each is there, has none of
    /// the OS's, so each read and write says where.
    #[cfg(windows)]
    pub(crate) pos: std::sync::Mutex<u64>,
    /// Whether it is tied to the completion port of [`crate::aio`], once asked.
    #[cfg(windows)]
    pub(crate) ported: std::sync::OnceLock<bool>,
}

/// A read's or write's result: how many bytes, or an error code.
fn count(r: std::io::Result<usize>) -> i64 {
    r.map_or_else(|e| code(&e), |n| i64::try_from(n).unwrap_or(OTHER))
}

impl Handle {
    fn new(file: File, appends: bool) -> Handle {
        Handle(Arc::new(Open {
            file,
            appends,
            #[cfg(windows)]
            pos: std::sync::Mutex::new(0),
            #[cfg(windows)]
            ported: std::sync::OnceLock::new(),
        }))
    }

    #[cfg(any(target_os = "linux", windows))]
    pub(crate) fn open(&self) -> &Open {
        &self.0
    }

    /// How many hold the file open: the table, each operation under way, and whoever else has
    /// the handle.
    #[cfg(all(test, any(target_os = "linux", windows)))]
    pub(crate) fn holders(&self) -> usize {
        Arc::strong_count(&self.0)
    }

    /// The handle of `file`, which was opened in `mode`.
    ///
    /// # Errors
    ///
    /// `IS_DIR` for a directory, which opens for reading on some systems: refused, as
    /// everywhere.
    pub fn opened(file: File, mode: i64) -> Result<Handle, i64> {
        if file.metadata().is_ok_and(|m| m.is_dir()) {
            return Err(IS_DIR);
        }
        Ok(Handle::new(file, mode == APPEND))
    }

    /// Whether the file was opened for appending.
    #[must_use]
    pub fn appends(&self) -> bool {
        self.0.appends
    }

    /// [`Paths::set_times`], of this file. On Windows one opened for reading cannot be set
    /// (`DENIED`): its handle has no right to.
    #[must_use]
    pub fn set_times(&self, modified: i64, accessed: i64) -> i64 {
        set_times(&self.0.file, modified, accessed)
    }

    /// [`Paths::set_read_only`], of this file.
    #[must_use]
    pub fn set_read_only(&self, read_only: bool) -> i64 {
        set_read_only(&self.0.file, read_only)
    }

    /// [`Paths::set_mode`], of this file.
    #[must_use]
    pub fn set_mode(&self, mode: i64) -> i64 {
        set_mode(&self.0.file, mode)
    }

    /// What the file is now, as [`Paths::stat`] writes it to `out`: 0, or an error code.
    pub fn stat(&self, out: &mut [u8]) -> i64 {
        stat_file(&self.0.file, out)
    }

    /// Reads into `out` from the position: how many bytes, 0 at the end, or an error code.
    #[must_use]
    pub fn read(&self, out: &mut [u8]) -> i64 {
        #[cfg(windows)]
        {
            let mut pos = self.0.pos.lock().unwrap_or_else(PoisonError::into_inner);
            let n = count(crate::win::read_at(&self.0.file, *pos, out));
            if n > 0 {
                *pos += n as u64;
            }
            n
        }
        #[cfg(not(windows))]
        loop {
            if crate::interrupt::asked() {
                break CANCELLED;
            }
            match (&self.0.file).read(out) {
                Err(e) if again(&e) => {}
                r => break count(r),
            }
        }
    }

    /// Writes all of `bytes` at the position (at the end, for a file open for appending): 0, or
    /// an error code.
    #[must_use]
    pub fn write(&self, bytes: &[u8]) -> i64 {
        #[cfg(windows)]
        {
            let mut pos = self.0.pos.lock().unwrap_or_else(PoisonError::into_inner);
            let at = if self.0.appends {
                crate::win::END
            } else {
                *pos
            };
            let mut done = 0;
            let r = crate::win::write_all_at(&self.0.file, at, bytes, &mut done);
            // Past what is written, of a write that failed part of the way too.
            if self.0.appends {
                *pos = self.0.file.metadata().map_or(*pos, |m| m.len());
            } else {
                *pos += done as u64;
            }
            status(r)
        }
        #[cfg(not(windows))]
        status(write_all(bytes, |_, rest| (&self.0.file).write(rest)))
    }

    /// Moves the position to `offset` from `from` ([`START`], [`CURRENT`] or [`END`]): the new
    /// position, or an error code (`OTHER` before the start).
    #[must_use]
    pub fn seek(&self, offset: i64, from: i64) -> i64 {
        let to = match from {
            START => match u64::try_from(offset) {
                Ok(n) => SeekFrom::Start(n),
                Err(_) => return OTHER,
            },
            CURRENT => SeekFrom::Current(offset),
            END => SeekFrom::End(offset),
            _ => return OTHER,
        };
        #[cfg(windows)]
        {
            let mut pos = self.0.pos.lock().unwrap_or_else(PoisonError::into_inner);
            let base = match to {
                SeekFrom::Start(n) => {
                    return i64::try_from(n).map_or(OTHER, |n| {
                        *pos = n as u64;
                        n
                    });
                }
                SeekFrom::Current(_) => *pos,
                SeekFrom::End(_) => match self.0.file.metadata() {
                    Ok(m) => m.len(),
                    Err(e) => return code(&e),
                },
            };
            match i64::try_from(base).ok().and_then(|b| b.checked_add(offset)) {
                Some(n) if n >= 0 => {
                    *pos = n as u64;
                    n
                }
                _ => OTHER,
            }
        }
        #[cfg(not(windows))]
        (&self.0.file)
            .seek(to)
            .map_or_else(|e| code(&e), |n| i64::try_from(n).unwrap_or(OTHER))
    }

    /// Has the file's data, and its metadata unless `data_only`, reach the device: 0, or an
    /// error code.
    #[must_use]
    pub fn sync(&self, data_only: bool) -> i64 {
        if data_only {
            status(self.0.file.sync_data())
        } else {
            status(self.0.file.sync_all())
        }
    }

    /// Reads into `out` at `offset`, the position left where it was: how many bytes, 0 at the
    /// end, or an error code.
    #[must_use]
    pub fn read_at(&self, offset: i64, out: &mut [u8]) -> i64 {
        let Ok(offset) = u64::try_from(offset) else {
            return OTHER;
        };
        #[cfg(windows)]
        {
            count(read_at(&self.0.file, offset, out))
        }
        #[cfg(not(windows))]
        loop {
            if crate::interrupt::asked() {
                break CANCELLED;
            }
            match read_at(&self.0.file, offset, out) {
                Err(e) if again(&e) => {}
                r => break count(r),
            }
        }
    }

    /// Writes all of `bytes` at `offset`, the position left where it was: 0, or an error code
    /// (`OTHER` for a file open for appending).
    #[must_use]
    pub fn write_at(&self, offset: i64, bytes: &[u8]) -> i64 {
        let Ok(offset) = u64::try_from(offset) else {
            return OTHER;
        };
        if self.0.appends {
            return OTHER;
        }
        status(write_at(&self.0.file, offset, bytes))
    }
}

/// A directory paths are resolved beneath ([`Files::root`]): its path, at its own root, and
/// that path's parts.
#[derive(Clone)]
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

/// The roots a run has named, as they were when this was taken: what the operations on paths
/// need, so that they go on without the table.
#[derive(Clone, Default)]
pub struct Paths {
    roots: Arc<Vec<Root>>,
}

/// The files a run has open, and the directories it resolves paths beneath. Each operation can
/// be done here at once, or on what [`Files::handle`] and [`Files::paths`] give, without the
/// table, while it is used for others.
#[derive(Default)]
pub struct Files {
    open: Vec<Option<Handle>>,
    paths: Paths,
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
            let Some(outer) = self.paths.root_at(at) else {
                return if at < 0 { at } else { OTHER };
            };
            if ps.iter().any(|p| p == "..") || !ps.starts_with(&outer.parts) {
                return OUTSIDE;
            }
        }
        let same = |r: &Root| r.at == at && r.parts == ps;
        if let Some(i) = self.paths.roots.iter().position(same) {
            return i as i64 + 1;
        }
        let roots = Arc::make_mut(&mut self.paths.roots);
        roots.push(Root {
            at,
            path: path.to_string(),
            parts: ps,
        });
        roots.len() as i64
    }

    /// The roots named so far, for operations on paths done without the table.
    #[must_use]
    pub fn paths(&self) -> Paths {
        self.paths.clone()
    }

    /// File `id`, if it is open.
    #[must_use]
    pub fn handle(&self, id: i64) -> Option<Handle> {
        usize::try_from(id)
            .ok()
            .and_then(|i| self.open.get(i))
            .and_then(Option::clone)
    }

    /// Puts a file opened into the table: its number.
    pub fn insert(&mut self, h: Handle) -> i64 {
        let at = match self.open.iter().position(Option::is_none) {
            Some(i) => {
                self.open[i] = Some(h);
                i
            }
            None => {
                self.open.push(Some(h));
                self.open.len() - 1
            }
        };
        at as i64
    }

    /// Takes file `id` out of the table, to close: it is, once each operation on it is done.
    pub fn take(&mut self, id: i64) -> Option<Handle> {
        usize::try_from(id)
            .ok()
            .and_then(|i| self.open.get_mut(i))
            .and_then(Option::take)
    }

    /// Opens the file at `path`, at root `at`, in `mode`: its number, or an error code.
    pub fn open(&mut self, at: i64, path: &str, mode: i64) -> i64 {
        match self.paths.open(at, path, mode) {
            Ok(h) => self.insert(h),
            Err(c) => c,
        }
    }

    /// Reads into `out` from file `id`: how many bytes, 0 at its end, or an error code.
    pub fn read(&mut self, id: i64, out: &mut [u8]) -> i64 {
        self.handle(id).map_or(OTHER, |h| h.read(out))
    }

    /// Writes all of `bytes` to file `id`: 0, or an error code.
    pub fn write(&mut self, id: i64, bytes: &[u8]) -> i64 {
        self.handle(id).map_or(OTHER, |h| h.write(bytes))
    }

    /// Moves file `id`'s position ([`Handle::seek`]).
    pub fn seek(&mut self, id: i64, offset: i64, from: i64) -> i64 {
        self.handle(id).map_or(OTHER, |h| h.seek(offset, from))
    }

    /// Has file `id`'s data, and its metadata unless `data_only`, reach the device: 0, or an
    /// error code.
    pub fn sync(&mut self, id: i64, data_only: bool) -> i64 {
        self.handle(id).map_or(OTHER, |h| h.sync(data_only))
    }

    /// Reads into `out` from file `id` at `offset` ([`Handle::read_at`]).
    pub fn read_at(&mut self, id: i64, offset: i64, out: &mut [u8]) -> i64 {
        self.handle(id).map_or(OTHER, |h| h.read_at(offset, out))
    }

    /// Writes all of `bytes` to file `id` at `offset` ([`Handle::write_at`]).
    pub fn write_at(&mut self, id: i64, offset: i64, bytes: &[u8]) -> i64 {
        self.handle(id).map_or(OTHER, |h| h.write_at(offset, bytes))
    }

    /// Closes file `id`: 0, or an error code. Its data is the OS's to write to the device.
    pub fn close(&mut self, id: i64) -> i64 {
        self.take(id).map_or(OTHER, |_| 0)
    }

    /// [`Paths::size`].
    pub fn size(&self, at: i64, path: &str) -> i64 {
        self.paths.size(at, path)
    }

    /// [`Paths::stat`].
    pub fn stat(&self, at: i64, path: &str, follow: bool, out: &mut [u8]) -> i64 {
        self.paths.stat(at, path, follow, out)
    }

    /// [`Paths::remove`].
    pub fn remove(&self, at: i64, path: &str) -> i64 {
        self.paths.remove(at, path)
    }

    /// [`Paths::rename`].
    pub fn rename(&self, at: i64, from: &str, to: &str) -> i64 {
        self.paths.rename(at, from, to)
    }

    /// [`Paths::create_dir`].
    pub fn create_dir(&self, at: i64, path: &str) -> i64 {
        self.paths.create_dir(at, path)
    }

    /// [`Paths::symlink`].
    pub fn symlink(&self, at: i64, target: &str, path: &str) -> i64 {
        self.paths.symlink(at, target, path)
    }

    /// [`Paths::read_link`].
    pub fn read_link(&self, at: i64, path: &str, out: &mut [u8]) -> i64 {
        self.paths.read_link(at, path, out)
    }

    /// [`Handle::stat`], of file `id`.
    pub fn stat_open(&self, id: i64, out: &mut [u8]) -> i64 {
        self.handle(id).map_or(OTHER, |h| h.stat(out))
    }

    /// [`Paths::hard_link`].
    #[must_use]
    pub fn hard_link(&self, at: i64, from: &str, to: &str) -> i64 {
        self.paths.hard_link(at, from, to)
    }

    /// [`Paths::set_times`].
    #[must_use]
    pub fn set_times(&self, at: i64, path: &str, modified: i64, accessed: i64) -> i64 {
        self.paths.set_times(at, path, modified, accessed)
    }

    /// [`Paths::set_read_only`].
    #[must_use]
    pub fn set_read_only(&self, at: i64, path: &str, read_only: bool) -> i64 {
        self.paths.set_read_only(at, path, read_only)
    }

    /// [`Paths::set_mode`].
    #[must_use]
    pub fn set_mode(&self, at: i64, path: &str, mode: i64) -> i64 {
        self.paths.set_mode(at, path, mode)
    }

    /// [`Paths::list`].
    pub fn list(&self, at: i64, path: &str, out: &mut [u8]) -> i64 {
        self.paths.list(at, path, out)
    }
}

impl Paths {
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

    /// Opens the file at `path`, at root `at`, in `mode`, or gives an error code. On Windows it
    /// is opened for overlapped I/O, which the completion port of [`crate::aio`] can do.
    ///
    /// # Errors
    ///
    /// The error code, as the other operations give it.
    pub fn open(&self, at: i64, path: &str, mode: i64) -> Result<Handle, i64> {
        let opened = match self.locate(at, path) {
            Ok((Base::Ambient, p)) => {
                if !matches!(mode, READ | WRITE | APPEND | CREATE_NEW) {
                    return Err(OTHER);
                }
                open_ambient(&p, mode)
            }
            Ok((Base::Beneath(d), p)) => {
                let mut o = cap_std::fs::OpenOptions::new();
                match mode {
                    READ => o.read(true),
                    WRITE => o.write(true).create(true).truncate(true),
                    APPEND => o.append(true).create(true),
                    CREATE_NEW => o.write(true).create_new(true),
                    _ => return Err(OTHER),
                };
                #[cfg(windows)]
                cap_std::fs::OpenOptionsExt::custom_flags(&mut o, crate::win::OVERLAPPED);
                d.open_with(p, &o).map(cap_std::fs::File::into_std)
            }
            Err(c) => return Err(c),
        };
        match opened {
            Ok(file) => {
                // It is open, and made if it was to be: what is left is done.
                crate::interrupt::finish();
                Handle::opened(file, mode)
            }
            Err(e) => Err(code(&e)),
        }
    }

    /// The steps `path` is opened by at root `at`: each a path and whether it stays beneath the
    /// directory the one before opened, as [`Paths::locate`] and [`Paths::dir`] resolve it.
    #[cfg(target_os = "linux")]
    fn steps(&self, at: i64, path: &str) -> Result<Vec<(PathBuf, bool)>, i64> {
        if at == AMBIENT {
            return Ok(vec![(PathBuf::from(path), false)]);
        }
        let Some(root) = self.root_at(at) else {
            return Err(if at < 0 { at } else { OTHER });
        };
        let ps = parts(path);
        if ps.iter().any(|p| p == "..") || !ps.starts_with(&root.parts) {
            return Err(OUTSIDE);
        }
        let mut steps = self.steps(root.at, &root.path)?;
        let rest = &ps[root.parts.len()..];
        if !rest.is_empty() {
            steps.push((rest.iter().collect(), true));
        }
        Ok(steps)
    }

    /// [`Paths::open`], as a walk the ring of [`crate::aio`] does: what it opens is
    /// [`Handle::opened`]'s to check.
    ///
    /// # Errors
    ///
    /// The error code, as [`Paths::open`] gives it.
    #[cfg(target_os = "linux")]
    pub fn walk_open(&self, at: i64, path: &str, mode: i64) -> Result<crate::aio::Walk, i64> {
        let flags = match mode {
            READ => libc::O_RDONLY,
            WRITE => libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC,
            APPEND => libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT,
            CREATE_NEW => libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
            _ => return Err(OTHER),
        };
        crate::aio::Walk::new(&self.steps(at, path)?, flags | libc::O_CLOEXEC).ok_or(OTHER)
    }

    /// [`Paths::stat`], as a walk the ring of [`crate::aio`] does: it opens what is at the
    /// path, not to read or write it, for [`stat_file`].
    ///
    /// # Errors
    ///
    /// The error code, as [`Paths::stat`] gives it.
    #[cfg(target_os = "linux")]
    pub fn walk_stat(&self, at: i64, path: &str, follow: bool) -> Result<crate::aio::Walk, i64> {
        let link = if follow { 0 } else { libc::O_NOFOLLOW };
        let flags = libc::O_PATH | libc::O_CLOEXEC | link;
        crate::aio::Walk::new(&self.steps(at, path)?, flags).ok_or(OTHER)
    }

    /// The size in bytes of the file at `path`, or an error code (a directory's is `IS_DIR`).
    #[must_use]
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
                m.write(out);
                0
            }
            Err(c) => c,
        }
    }

    /// Makes `to` another name of the file at `from`, a hard link: 0, or an error code. A
    /// symbolic link at `from` is not followed.
    #[must_use]
    pub fn hard_link(&self, at: i64, from: &str, to: &str) -> i64 {
        let r = match (self.locate(at, from), self.locate(at, to)) {
            (Ok((Base::Ambient, f)), Ok((Base::Ambient, t))) => std::fs::hard_link(f, t),
            (Ok((Base::Beneath(d), f)), Ok((Base::Beneath(e), t))) => d.hard_link(f, &e, t),
            (Ok(_), Ok(_)) => return DENIED,
            (Err(c), _) | (_, Err(c)) => return c,
        };
        status(r)
    }

    /// What is at `path`, a link followed, opened to change what the OS keeps about it: its
    /// times and permissions.
    fn attrs(&self, at: i64, path: &str) -> Result<File, i64> {
        let opened = match self.locate(at, path)? {
            (Base::Ambient, p) => {
                let mut o = OpenOptions::new();
                #[cfg(not(windows))]
                o.read(true);
                #[cfg(windows)]
                {
                    use std::os::windows::fs::OpenOptionsExt;
                    o.access_mode(crate::win::ATTRIBUTES)
                        .custom_flags(crate::win::BACKUP_SEMANTICS);
                }
                o.open(p)
            }
            (Base::Beneath(d), p) => {
                let mut o = cap_std::fs::OpenOptions::new();
                #[cfg(not(windows))]
                o.read(true);
                #[cfg(windows)]
                {
                    use cap_std::fs::OpenOptionsExt;
                    o.access_mode(crate::win::ATTRIBUTES)
                        .custom_flags(crate::win::BACKUP_SEMANTICS);
                }
                d.open_with(p, &o).map(cap_std::fs::File::into_std)
            }
        };
        opened.map_err(|e| code(&e))
    }

    /// Sets the times what is at `path` was modified and accessed, each in nanoseconds since
    /// 1970, or [`NO_TIME`] for one left as it is: 0, or an error code.
    #[must_use]
    pub fn set_times(&self, at: i64, path: &str, modified: i64, accessed: i64) -> i64 {
        match self.attrs(at, path) {
            Ok(f) => set_times(&f, modified, accessed),
            Err(c) => c,
        }
    }

    /// Makes what is at `path` read-only, or not: 0, or an error code. On Unix that is its
    /// write bits: all cleared, or its owner's set.
    #[must_use]
    pub fn set_read_only(&self, at: i64, path: &str, read_only: bool) -> i64 {
        match self.attrs(at, path) {
            Ok(f) => set_read_only(&f, read_only),
            Err(c) => c,
        }
    }

    /// Sets the Unix mode bits of what is at `path`: 0, or an error code; where there are none
    /// (Windows), `NO_FS`.
    #[must_use]
    pub fn set_mode(&self, at: i64, path: &str, mode: i64) -> i64 {
        if cfg!(not(unix)) {
            return match self.locate(at, path) {
                Ok(_) => NO_FS,
                Err(c) => c,
            };
        }
        match self.attrs(at, path) {
            Ok(f) => set_mode(&f, mode),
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
    #[must_use]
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
    #[must_use]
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
    #[must_use]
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
    #[must_use]
    pub fn symlink(&self, at: i64, target: &str, path: &str) -> i64 {
        match self.locate(at, path) {
            Ok((Base::Ambient, p)) => status(symlink_ambient(target, &p)),
            Ok((Base::Beneath(d), p)) => status(symlink_beneath(&d, target, &p)),
            Err(c) => c,
        }
    }

    /// The target of the symbolic link at `path`, as much as fits in `out`: how many bytes it is
    /// (more than `out` holds, if it did not fit), or an error code. Beneath a root, a link to
    /// an absolute path is `OUTSIDE`. On Windows a relative target is given with `/` for each
    /// `\`: as it was written, of a link made here ([`windows_target`]).
    pub fn read_link(&self, at: i64, path: &str, out: &mut [u8]) -> i64 {
        let target = match self.locate(at, path) {
            Ok((Base::Ambient, p)) => std::fs::read_link(p),
            Ok((Base::Beneath(d), p)) => d.read_link(p),
            Err(c) => return c,
        };
        match target {
            #[cfg(windows)]
            Ok(t) if t.is_relative() => {
                give(t.to_string_lossy().replace('\\', "/").as_bytes(), out)
            }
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
    /// As [`STAT_LEN`] bytes: seven numbers, each little-endian.
    fn write(&self, out: &mut [u8]) {
        let fields = [
            self.kind,
            self.size,
            self.modified,
            self.accessed,
            self.created,
            i64::from(self.read_only),
            self.mode,
        ];
        for (k, f) in fields.into_iter().enumerate() {
            out[k * 8..k * 8 + 8].copy_from_slice(&f.to_le_bytes());
        }
    }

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

/// Opens the file at `path`, as the OS resolves it, in `mode`, for overlapped I/O.
#[cfg(windows)]
fn open_ambient(path: &Path, mode: i64) -> std::io::Result<File> {
    let mut o = OpenOptions::new();
    match mode {
        READ => o.read(true),
        WRITE => o.write(true).create(true).truncate(true),
        APPEND => o.append(true).create(true),
        _ => o.write(true).create_new(true),
    };
    std::os::windows::fs::OpenOptionsExt::custom_flags(&mut o, crate::win::OVERLAPPED);
    o.open(path)
}

#[cfg(unix)]
use crate::unix::open_ambient;

#[cfg(unix)]
fn read_at(f: &File, offset: u64, out: &mut [u8]) -> std::io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(f, out, offset)
}

#[cfg(unix)]
fn write_at(f: &File, offset: u64, bytes: &[u8]) -> std::io::Result<()> {
    write_all(bytes, |done, rest| {
        std::os::unix::fs::FileExt::write_at(f, rest, offset + done as u64)
    })
}

/// Windows reads and writes at an offset with overlapped I/O, which leaves the position (this
/// crate's own) where it was.
#[cfg(windows)]
fn read_at(f: &File, offset: u64, out: &mut [u8]) -> std::io::Result<usize> {
    crate::win::read_at(f, offset, out)
}

#[cfg(windows)]
fn write_at(f: &File, offset: u64, bytes: &[u8]) -> std::io::Result<()> {
    crate::win::write_all_at(f, offset, bytes, &mut 0)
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

/// `target` as Windows keeps a link's: with `\` for each `/`, which it does not follow a
/// link's target through.
#[cfg(windows)]
fn windows_target(target: &str) -> String {
    target.replace('/', "\\")
}

#[cfg(windows)]
fn symlink_ambient(target: &str, path: &Path) -> std::io::Result<()> {
    let kept = windows_target(target);
    if to_dir(path, target, Path::is_dir) {
        std::os::windows::fs::symlink_dir(kept, path)
    } else {
        std::os::windows::fs::symlink_file(kept, path)
    }
}

#[cfg(windows)]
fn symlink_beneath(d: &Dir, target: &str, path: &Path) -> std::io::Result<()> {
    let kept = windows_target(target);
    if to_dir(path, target, |p| d.metadata(p).is_ok_and(|m| m.is_dir())) {
        d.symlink_dir(kept, path)
    } else {
        d.symlink_file(kept, path)
    }
}

#[cfg(test)]
mod tests {
    #[cfg(not(unix))]
    use super::NO_FS;
    use super::{AMBIENT, CURRENT, END, Files, KIND_SYMLINK, NOT_FOUND, OUTSIDE, READ};
    use super::{APPEND, DENIED, EXISTS, KIND_FILE, NO_TIME, OTHER, STAT_LEN, WRITE};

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
        if r == DENIED && cfg!(windows) {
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

    /// An open file's metadata, a second name for a file, and its times and permissions set:
    /// beneath a root, and as the OS resolves the path.
    #[test]
    fn a_file_is_linked_and_its_times_and_permissions_set() {
        let top = fresh("attrs");
        std::fs::create_dir_all(format!("{top}/box")).expect("a directory");
        let mut f = Files::default();
        let root = f.root(AMBIENT, &format!("{top}/box"));
        let field = |b: &[u8], k: usize| {
            i64::from_le_bytes(b[k * 8..k * 8 + 8].try_into().expect("eight bytes"))
        };
        for at in [root, AMBIENT] {
            let name = |n: &str| format!("{top}/box/{at}-{n}");
            let file = f.open(at, &name("a"), WRITE);
            assert_eq!(f.write(file, b"hello"), 0);
            let mut st = [0u8; STAT_LEN];
            assert_eq!(f.stat_open(file, &mut st), 0);
            assert_eq!((field(&st, 0), field(&st, 1)), (KIND_FILE, 5));
            assert_eq!(f.close(file), 0);
            assert_eq!(f.stat_open(file, &mut st), OTHER);
            // Another name for the same file: what one writes the other reads.
            assert_eq!(f.hard_link(at, &name("a"), &name("b")), 0);
            assert_eq!(f.hard_link(at, &name("a"), &name("b")), EXISTS);
            assert_eq!(f.hard_link(at, &name("none"), &name("c")), NOT_FOUND);
            let file = f.open(at, &name("b"), APPEND);
            assert_eq!(f.write(file, b", world"), 0);
            assert_eq!(f.close(file), 0);
            assert_eq!(f.size(at, &name("a")), 12);
            assert_eq!(f.remove(at, &name("a")), 0);
            assert_eq!(f.size(at, &name("b")), 12);
            // One time set, the other left.
            let (t1, t2) = (1_600_000_000_000_000_000, 1_500_000_000_000_000_000);
            assert_eq!(f.set_times(at, &name("b"), t1, t2), 0);
            assert_eq!(f.stat(at, &name("b"), true, &mut st), 0);
            assert_eq!((field(&st, 2), field(&st, 3)), (t1, t2));
            assert_eq!(f.set_times(at, &name("b"), NO_TIME, t1), 0);
            assert_eq!(f.stat(at, &name("b"), true, &mut st), 0);
            assert_eq!((field(&st, 2), field(&st, 3)), (t1, t1));
            assert_eq!(f.set_times(at, &name("none"), t1, t1), NOT_FOUND);
            // Read-only, and back: its times can still be set meanwhile.
            assert_eq!(f.set_read_only(at, &name("b"), true), 0);
            assert_eq!(f.stat(at, &name("b"), true, &mut st), 0);
            assert_eq!(field(&st, 5), 1);
            assert_eq!(f.open(at, &name("b"), APPEND), DENIED);
            assert_eq!(f.set_times(at, &name("b"), t2, NO_TIME), 0);
            assert_eq!(f.set_read_only(at, &name("b"), false), 0);
            assert_eq!(f.stat(at, &name("b"), true, &mut st), 0);
            assert_eq!((field(&st, 2), field(&st, 5)), (t2, 0));
            #[cfg(unix)]
            {
                assert_eq!(f.set_mode(at, &name("b"), 0o640), 0);
                assert_eq!(f.stat(at, &name("b"), true, &mut st), 0);
                assert_eq!(field(&st, 6), 0o640);
            }
            #[cfg(not(unix))]
            assert_eq!(f.set_mode(at, &name("b"), 0o640), NO_FS);
        }
        // A second name outside the root is refused.
        assert_eq!(
            f.hard_link(root, &format!("{top}/box/{root}-b"), &format!("{top}/out")),
            OUTSIDE
        );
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

    #[test]
    fn a_device_with_no_room_left_has_its_own_code() {
        use std::io::{Error, ErrorKind};
        assert_eq!(
            super::code(&Error::from(ErrorKind::StorageFull)),
            super::FULL
        );
        assert_eq!(
            super::code(&Error::from(ErrorKind::QuotaExceeded)),
            super::FULL
        );
        #[cfg(unix)]
        assert_eq!(super::code(&Error::from_raw_os_error(28)), super::FULL);
    }
}
