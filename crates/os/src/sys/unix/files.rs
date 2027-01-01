//! Files ([`crate::files`]): what a file open is, and what `std` does not ask Unix as this crate
//! needs.

#![allow(unsafe_code)]

use std::fs::{File, Metadata, OpenOptions, Permissions};
use std::io::{ErrorKind, Read, Result, Seek, SeekFrom, Write};
use std::os::unix::fs::{FileExt, PermissionsExt};
use std::path::Path;

use cap_std::fs::Dir;

use crate::files::{APPEND, OTHER, READ, WRITE, status};

/// Whether files have Unix mode bits.
pub(crate) const MODES: bool = true;

/// A file open, and whether it was opened for appending, where a write at an offset is refused.
/// Its position is the OS's.
pub(crate) struct Open {
    pub(crate) file: File,
    pub(crate) appends: bool,
}

impl Open {
    pub(crate) fn new(file: File, appends: bool) -> Open {
        Open { file, appends }
    }

    /// Reads into `out` from the position: how many bytes.
    pub(crate) fn read(&self, out: &mut [u8]) -> Result<usize> {
        until_done(|| (&self.file).read(out))
    }

    /// Writes all of `bytes` at the position, or at the end of a file open for appending.
    pub(crate) fn write(&self, bytes: &[u8]) -> Result<()> {
        write_all(bytes, |_, rest| (&self.file).write(rest))
    }

    /// Moves the position: where it is now.
    pub(crate) fn seek(&self, to: SeekFrom) -> Result<u64> {
        (&self.file).seek(to)
    }

    /// Reads into `out` at `offset`, the position left where it was: how many bytes.
    pub(crate) fn read_at(&self, offset: u64, out: &mut [u8]) -> Result<usize> {
        until_done(|| self.file.read_at(out, offset))
    }

    /// Writes all of `bytes` at `offset`, the position left where it was.
    pub(crate) fn write_at(&self, offset: u64, bytes: &[u8]) -> Result<()> {
        write_all(bytes, |done, rest| {
            self.file.write_at(rest, offset + done as u64)
        })
    }
}

/// `step`, asked again while the OS interrupts it, unless this thread's call is asked to end.
fn until_done(mut step: impl FnMut() -> Result<usize>) -> Result<usize> {
    loop {
        if crate::interrupt::asked() {
            return Err(ErrorKind::Interrupted.into());
        }
        match step() {
            Err(e) if again(&e) => {}
            r => return r,
        }
    }
}

/// Whether a call the OS ended undone is asked of it again: unless this thread's call is
/// asked to end (`os.file.cancel.2`).
fn again(e: &std::io::Error) -> bool {
    e.kind() == ErrorKind::Interrupted && !crate::interrupt::asked()
}

/// `step` (which writes the first of the bytes it is given, at the place of the byte whose
/// number it is given: how many) until all of `bytes` are written. One the OS interrupts is
/// asked again, unless this thread's call is asked to end: the bytes written by then are
/// written.
fn write_all(bytes: &[u8], mut step: impl FnMut(usize, &[u8]) -> Result<usize>) -> Result<()> {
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

/// Opens the file at `path`, as the OS resolves it, in `mode`, as `std`'s `OpenOptions` does,
/// but for an opening the OS interrupts (of a FIFO nothing has opened the other end of): it
/// is asked again unless this thread's call is asked to end, where `std` always asks again.
pub(crate) fn open_ambient(path: &Path, mode: i64) -> Result<File> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::FromRawFd;
    let flags = libc::O_CLOEXEC
        | match mode {
            READ => libc::O_RDONLY,
            WRITE => libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC,
            APPEND => libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT,
            _ => libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
        };
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::from(ErrorKind::InvalidInput))?;
    loop {
        if crate::interrupt::asked() {
            return Err(ErrorKind::Interrupted.into());
        }
        // SAFETY: the path ends with a zero; a file the OS opens is this `File`'s own.
        let fd = unsafe { libc::open(path.as_ptr(), flags, 0o666 as libc::c_uint) };
        if fd >= 0 {
            // SAFETY: as above.
            return Ok(unsafe { File::from_raw_fd(fd) });
        }
        let e = std::io::Error::last_os_error();
        if e.kind() != ErrorKind::Interrupted || crate::interrupt::asked() {
            return Err(e);
        }
    }
}

/// What a file is opened with for its reads and writes: nothing more.
pub(crate) fn for_transfers(_: &mut cap_std::fs::OpenOptions) {}

/// Has `o` open what is at a path to read and set what the OS keeps about it.
pub(crate) fn for_attributes(o: &mut OpenOptions) {
    o.read(true);
}

/// As [`for_attributes`], beneath a root.
pub(crate) fn for_attributes_beneath(o: &mut cap_std::fs::OpenOptions) {
    o.read(true);
}

/// Makes `p` read-only, its write bits all cleared, or not: its owner's set.
pub(crate) fn set_read_only(p: &mut Permissions, read_only: bool) {
    let bits = p.mode();
    p.set_mode(if read_only {
        bits & !0o222
    } else {
        bits | 0o200
    });
}

/// Sets `f`'s mode bits: 0, or an error code.
pub(crate) fn set_mode(f: &File, mode: i64) -> i64 {
    match u32::try_from(mode) {
        Ok(bits) => status(f.set_permissions(Permissions::from_mode(bits & 0o7777))),
        Err(_) => OTHER,
    }
}

/// The mode bits of what `m` is of.
pub(crate) fn mode(m: &Metadata) -> i64 {
    i64::from(m.permissions().mode() & 0o7777)
}

/// As [`mode`], of what is beneath a root.
pub(crate) fn mode_beneath(m: &cap_std::fs::Metadata) -> i64 {
    use cap_std::fs::PermissionsExt;
    i64::from(m.permissions().mode() & 0o7777)
}

/// Makes a symbolic link at `path` to `target`.
pub(crate) fn symlink(target: &str, path: &Path) -> Result<()> {
    std::os::unix::fs::symlink(target, path)
}

/// As [`symlink`], beneath the root `d`.
pub(crate) fn symlink_beneath(d: &Dir, target: &str, path: &Path) -> Result<()> {
    d.symlink(target, path)
}

/// The text of a link's target, `t` as the OS gives it.
pub(crate) fn link_text(t: &Path) -> String {
    t.to_string_lossy().into_owned()
}

/// Whether `e`, whose kind does not say so, is the OS not allowing what was asked.
pub(crate) fn denied(_: &std::io::Error) -> bool {
    false
}
