//! The terminal ([`crate::term`]).

#![allow(unsafe_code)]

use std::sync::Mutex;

use moddil_sched::Held as _;

/// Standard input's settings as they were found, while raw mode is on.
static FOUND: Mutex<Option<libc::termios>> = Mutex::new(None);

pub(crate) fn size() -> Option<(u16, u16)> {
    // SAFETY: `TIOCGWINSZ` writes a `winsize`, which is read only if it did.
    unsafe {
        let mut w: libc::winsize = std::mem::zeroed();
        if libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &raw mut w) != 0 {
            return None;
        }
        (w.ws_col > 0 && w.ws_row > 0).then_some((w.ws_col, w.ws_row))
    }
}

pub(crate) fn raw(on: bool) -> bool {
    let mut found = FOUND.lock().held();
    // SAFETY: the settings are read into a `termios` of ours, and set from one read.
    unsafe {
        if !on {
            if let Some(t) = found.take() {
                libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw const t);
            }
            return true;
        }
        if found.is_some() {
            return true;
        }
        let mut t: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(libc::STDIN_FILENO, &raw mut t) != 0 {
            return false;
        }
        let was = t;
        libc::cfmakeraw(&raw mut t);
        if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw const t) != 0 {
            return false;
        }
        *found = Some(was);
        true
    }
}
