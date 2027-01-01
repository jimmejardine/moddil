//! Standard input ([`crate::stdin`]).

#![allow(unsafe_code)]

/// The wait is not for anything else: who reads asks whether it is wanted once it is over.
pub(crate) fn stop() {}

/// Waits until a read of standard input would not wait: it has bytes, or has ended.
/// `Some(None)`, as nothing is read, and the descriptor is left as it was found (it may be
/// shared).
pub(crate) fn wait(_buf: &mut [u8], _wanted: impl Fn() -> bool) -> Option<Option<usize>> {
    let mut fd = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        // SAFETY: `fd` is one `pollfd` of ours.
        let n = unsafe { libc::poll(&raw mut fd, 1, -1) };
        if n >= 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return Some(None);
        }
    }
}

/// Reads standard input once: how many bytes, none at its end (or if it cannot be read);
/// `None` if it has nothing now after all.
pub(crate) fn read(buf: &mut [u8]) -> Option<usize> {
    loop {
        // SAFETY: `buf` is ours, and as long as said.
        let n = unsafe { libc::read(libc::STDIN_FILENO, buf.as_mut_ptr().cast(), buf.len()) };
        if let Ok(n) = usize::try_from(n) {
            return Some(n);
        }
        match std::io::Error::last_os_error().kind() {
            std::io::ErrorKind::Interrupted => {}
            std::io::ErrorKind::WouldBlock => return None,
            _ => return Some(0),
        }
    }
}
