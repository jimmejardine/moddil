//! The process itself ([`crate::out`]).

#![allow(unsafe_code)]

use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};

/// Ends the process now with `code`, running nothing on the way out: `ExitProcess` would run
/// the calling thread's destructors.
pub(crate) fn end(code: i32) -> ! {
    // SAFETY: the process's own handle, which needs no closing.
    unsafe {
        TerminateProcess(GetCurrentProcess(), code.cast_unsigned());
    }
    std::process::exit(code)
}

/// No signal says that a pipe's reader is gone: the write fails.
pub(crate) fn no_signal() {}
