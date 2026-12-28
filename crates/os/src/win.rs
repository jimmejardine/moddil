//! Windows' overlapped I/O, which each file this crate opens is opened for
//! ([`crate::files::Paths::open`]), so that [`crate::aio`]'s completion port can do its reads and
//! writes. A file opened so has no position of the OS's, and `std`'s reads and writes refuse to
//! wait for it, so a read or write done here, where the caller waits, says where, and waits on
//! an event of its thread's: one whose low bit is set, so that no completion goes to the port.

#![allow(unsafe_code)]

use std::fs::File;
use std::io::{Error, ErrorKind, Result};
use std::os::windows::io::AsRawHandle;

use windows_sys::Win32::Foundation::{
    ERROR_HANDLE_EOF, ERROR_IO_PENDING, GetLastError, HANDLE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};

/// `FILE_FLAG_OVERLAPPED`, for `OpenOptionsExt::custom_flags`.
pub(crate) const OVERLAPPED: u32 = 0x4000_0000;

/// `FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES`, for `OpenOptionsExt::access_mode`: what
/// reading and setting a file's times and attributes needs, which a read-only file gives too.
pub(crate) const ATTRIBUTES: u32 = 0x0080 | 0x0100;

/// `FILE_FLAG_BACKUP_SEMANTICS`, for `OpenOptionsExt::custom_flags`: a directory opens too.
pub(crate) const BACKUP_SEMANTICS: u32 = 0x0200_0000;

/// The offset that writes at the end of a file.
pub(crate) const END: u64 = u64::MAX;

thread_local! {
    /// This thread's event, which its reads and writes wait on.
    static EVENT: HANDLE = {
        // SAFETY: a manual-reset event, not signalled, with no name; it lives as long as the
        // thread, and the OS closes it with the process.
        unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) }
    };
}

/// An `OVERLAPPED` for an operation at `offset`, its event `event` (0 for none).
pub(crate) fn overlapped(offset: u64, event: HANDLE) -> OVERLAPPED {
    // SAFETY: an `OVERLAPPED` of zeros is a valid one.
    let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
    ov.Anonymous.Anonymous.Offset = offset as u32;
    ov.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
    ov.hEvent = event;
    ov
}

/// Reads or writes (`write`) the `n` bytes at `p` at `offset` of `f`, waiting: how many bytes.
fn transfer(f: &File, write: bool, offset: u64, p: *mut u8, n: usize) -> Result<usize> {
    let event = EVENT.with(|e| *e);
    if event.is_null() {
        return Err(Error::last_os_error());
    }
    let h = f.as_raw_handle();
    // The low bit set: no completion is queued to a port the file is tied to.
    let mut ov = overlapped(offset, (event as usize | 1) as HANDLE);
    let n = u32::try_from(n).unwrap_or(u32::MAX);
    let mut done = 0u32;
    // SAFETY: `p` points to `n` bytes the caller holds until this returns, which it does only
    // once the operation has completed; `ov` lives as long.
    let ok = unsafe {
        if write {
            WriteFile(h, p, n, std::ptr::null_mut(), &raw mut ov)
        } else {
            ReadFile(h, p, n, std::ptr::null_mut(), &raw mut ov)
        }
    };
    // SAFETY: as above; the event is this thread's.
    unsafe {
        if ok == 0 {
            let e = GetLastError();
            if e == ERROR_HANDLE_EOF {
                return Ok(0);
            }
            if e != ERROR_IO_PENDING {
                return Err(Error::from_raw_os_error(e as i32));
            }
            if WaitForSingleObject(event, INFINITE) != WAIT_OBJECT_0 {
                return Err(Error::last_os_error());
            }
        }
        if GetOverlappedResult(h, &raw const ov, &raw mut done, 0) == 0 {
            let e = GetLastError();
            return if e == ERROR_HANDLE_EOF {
                Ok(0)
            } else {
                Err(Error::from_raw_os_error(e as i32))
            };
        }
    }
    Ok(done as usize)
}

/// Reads into `out` at `offset` of `f`: how many bytes, 0 at its end.
pub(crate) fn read_at(f: &File, offset: u64, out: &mut [u8]) -> Result<usize> {
    transfer(f, false, offset, out.as_mut_ptr(), out.len())
}

/// Writes all of `bytes` at `offset` of `f` ([`END`]: at its end).
pub(crate) fn write_all_at(f: &File, offset: u64, bytes: &[u8]) -> Result<()> {
    let mut done = 0;
    while done < bytes.len() {
        let at = if offset == END {
            END
        } else {
            offset + done as u64
        };
        let rest = &bytes[done..];
        // The OS only reads the bytes.
        match transfer(f, true, at, rest.as_ptr().cast_mut(), rest.len())? {
            0 => return Err(ErrorKind::WriteZero.into()),
            n => done += n,
        }
    }
    Ok(())
}
