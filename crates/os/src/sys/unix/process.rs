//! The process itself ([`crate::out`]).

#![allow(unsafe_code)]

/// Ends the process now with `code`, running nothing on the way out.
pub(crate) fn end(code: i32) -> ! {
    // SAFETY: `_exit` takes a number and does not return.
    unsafe { libc::_exit(code) }
}

/// A write to a pipe whose reader is gone fails from now on, and does not end the process by a
/// signal (`SIGPIPE`).
pub(crate) fn no_signal() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: setting a signal's disposition, to one that runs no code.
    ONCE.call_once(|| unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    });
}
