//! Standard output and standard error (`os.stdio.1`, `os.stdio.2`).
//!
//! What a program writes to standard output is held, one buffer a process, and written when
//! there is a block of it ([`BLOCK`]), at each line if standard output is a terminal, when it
//! is flushed, and before anything is written to standard error: so the two keep the order
//! they were written in, whatever they are. Standard error is not held. A write is whole:
//! threads that write at once have their texts in some order, none inside another.
//!
//! Standard output that takes no more (a pipe whose reader is gone, a full disk) ends the
//! process, with [`GONE`]: a program that writes to nobody stops, as one a signal ends does.

use std::io::{IsTerminal, Write};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// How many bytes standard output holds before it writes them, unless it is a terminal.
pub const BLOCK: usize = 1 << 16;

/// What the process exits with when standard output takes no more: `EX_IOERR`.
pub const GONE: i32 = 74;

/// What is held for standard output.
struct Held {
    bytes: Vec<u8>,
    /// Whether standard output is a terminal, once asked.
    terminal: Option<bool>,
}

impl Held {
    /// Adds `text`: whether what is held is now to be written, to a terminal (`terminal`) at
    /// each line and elsewhere a block at a time.
    fn add(&mut self, text: &str, terminal: bool) -> bool {
        self.bytes.extend_from_slice(text.as_bytes());
        self.bytes.len() >= BLOCK || (terminal && text.contains('\n'))
    }

    /// Writes what is held to `to`, leaving none.
    fn write_to(&mut self, to: &mut dyn Write) -> std::io::Result<()> {
        if self.bytes.is_empty() {
            return Ok(());
        }
        let written = to.write_all(&self.bytes).and_then(|()| to.flush());
        self.bytes.clear();
        // What a block left of its room is given back.
        if self.bytes.capacity() > 2 * BLOCK {
            self.bytes = Vec::new();
        }
        written
    }
}

static HELD: Mutex<Held> = Mutex::new(Held {
    bytes: Vec::new(),
    terminal: None,
});

fn held() -> MutexGuard<'static, Held> {
    HELD.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Ends the process, standard output having failed with `e`: quietly if its reader is gone,
/// and saying why otherwise. The terminal is put back first, if it was raw.
fn gone(e: &std::io::Error) -> ! {
    crate::term::raw(false);
    if e.kind() != std::io::ErrorKind::BrokenPipe {
        let _ = writeln!(std::io::stderr(), "moddil: standard output: {e}");
    }
    end(GONE)
}

/// Ends the process now, with `code`, as a signal would: nothing is run on the way out. The
/// thread that finds standard output gone may be on a task's stack, which the OS's own
/// teardown of a process (`ExitProcess`, the handlers `exit` runs) is not to be run on.
#[allow(unsafe_code)]
fn end(code: i32) -> ! {
    #[cfg(windows)]
    // SAFETY: the process's own handle, which needs no closing.
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        TerminateProcess(GetCurrentProcess(), code as u32);
    }
    #[cfg(unix)]
    // SAFETY: `_exit` takes a number and does not return.
    unsafe {
        libc::_exit(code);
    }
    #[allow(unreachable_code)]
    std::process::exit(code)
}

/// A write to a pipe whose reader is gone fails, and does not end the process by a signal
/// that says nothing of why: set once, where the process is not Rust's own (a built program's
/// `main` is the runtime's).
fn no_signal() {
    #[cfg(unix)]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        // SAFETY: setting a signal's disposition, to one that runs no code.
        #[allow(unsafe_code)]
        ONCE.call_once(|| unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        });
    }
}

/// Writes what `held` holds to standard output.
fn flush(held: &mut Held) {
    if held.bytes.is_empty() {
        return;
    }
    no_signal();
    if let Err(e) = held.write_to(&mut std::io::stdout().lock()) {
        gone(&e);
    }
}

/// Writes `text` to standard output (`os.stdio.1`): held, until there is a block of it, or a
/// line if standard output is a terminal.
pub fn write_stdout(text: &str) {
    let mut held = held();
    let terminal = *held
        .terminal
        .get_or_insert_with(|| std::io::stdout().is_terminal());
    if held.add(text, terminal) {
        flush(&mut held);
    }
}

/// Writes what standard output holds (`os.stdio.1`).
pub fn flush_stdout() {
    flush(&mut held());
}

/// Writes `bytes` to standard output now, after what it holds: whether they were taken. For
/// the terminal (`os.term.1`), whose bytes go as they come.
pub(crate) fn write_through(bytes: &[u8]) -> bool {
    let mut held = held();
    flush(&mut held);
    let mut out = std::io::stdout().lock();
    out.write_all(bytes).and_then(|()| out.flush()).is_ok()
}

/// Writes `text` to standard error (`os.stdio.2`), after what standard output holds.
pub fn write_stderr(text: &str) {
    // Held across the write, so what another thread writes to standard output meanwhile
    // comes after it.
    let mut held = held();
    flush(&mut held);
    let mut e = std::io::stderr();
    let _ = e.write_all(text.as_bytes());
    let _ = e.flush();
}

#[cfg(test)]
mod tests {
    use super::{BLOCK, Held};

    fn empty() -> Held {
        Held {
            bytes: Vec::new(),
            terminal: None,
        }
    }

    #[test]
    fn a_terminal_is_written_at_each_line_and_a_pipe_a_block_at_a_time() {
        let mut h = empty();
        assert!(!h.add("no line yet", true));
        assert!(h.add(", and now one\nand more", true));
        let mut out = Vec::new();
        h.write_to(&mut out).unwrap();
        assert_eq!(out, b"no line yet, and now one\nand more");
        assert!(h.bytes.is_empty());

        let mut h = empty();
        let line = "a line\n";
        let mut adds = 0;
        while !h.add(line, false) {
            adds += 1;
        }
        assert_eq!(adds, BLOCK / line.len());
        let mut out = Vec::new();
        h.write_to(&mut out).unwrap();
        assert_eq!(out.len(), (adds + 1) * line.len());
        // Nothing held is nothing written.
        h.write_to(&mut out).unwrap();
        assert_eq!(out.len(), (adds + 1) * line.len());
    }

    #[test]
    fn what_is_held_is_let_go_when_it_cannot_be_written() {
        struct Gone;
        impl std::io::Write for Gone {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut h = empty();
        h.add("to nobody", false);
        let e = h.write_to(&mut Gone).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::BrokenPipe);
        assert!(h.bytes.is_empty());
    }
}
