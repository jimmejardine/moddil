//! What Unix is asked directly, where `std` does not ask it as this crate needs.

#![allow(unsafe_code)]

use std::fs::File;
use std::io::ErrorKind;
use std::path::Path;

use crate::files::{APPEND, READ, WRITE};

/// Opens the file at `path`, as the OS resolves it, in `mode`, as `std`'s `OpenOptions` does,
/// but for an opening the OS interrupts (of a FIFO nothing has opened the other end of): it
/// is asked again unless this thread's call is asked to end, where `std` always asks again.
pub(crate) fn open_ambient(path: &Path, mode: i64) -> std::io::Result<File> {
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
