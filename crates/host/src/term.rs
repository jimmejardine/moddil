//! The terminal (`os.term.1`): standard input and output as one connection of the run's, its
//! size, and raw mode.
//!
//! The connection is a real one, over the loopback: a thread copies what standard input brings
//! into it, and another writes what the program sends it to standard output. So a program
//! reads its keys as it reads a socket (`arrivals`, `take`, a `select` with a timer), nothing
//! of the sockets' is done twice, and the bytes keep their order. Standard input has one
//! reader in a process: the same thread that listens for a `stop` line while no terminal is
//! open ([`crate::net::Net::watch_signals`]).
//!
//! Standard input's reader is `crate::stdin`'s, which the program's own handle on standard
//! input shares (`os.stdio.3`).

use moddil_sched::Held as _;
use std::io::Read;
use std::net::{TcpListener, TcpStream};
use std::sync::Mutex;

use crate::sys;

/// Told once the thread that writes what the program sends the terminal to standard output
/// has written it all.
static WRITTEN: Mutex<Option<std::sync::mpsc::Receiver<()>>> = Mutex::new(None);

/// How long the end of a run waits for the terminal to take what it was sent.
const END: std::time::Duration = std::time::Duration::from_secs(2);

/// A connection over the loopback: the program's end, and the other.
fn pair() -> std::io::Result<(TcpStream, TcpStream)> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let ours = TcpStream::connect(listener.local_addr()?)?;
    let here = ours.local_addr()?;
    // Another process may connect first: only the connection just made is taken.
    let theirs = loop {
        let (s, from) = listener.accept()?;
        if from == here {
            break s;
        }
    };
    let _ = theirs.set_nodelay(true);
    Ok((ours, theirs))
}

/// Opens the terminal: the program's end of a connection whose other end is standard input
/// and standard output.
///
/// # Errors
///
/// The loopback's, if it gives no connection.
pub(crate) fn open() -> std::io::Result<TcpStream> {
    let (ours, theirs) = pair()?;
    let mut out = theirs.try_clone()?;
    crate::stdin::to_terminal(theirs);
    let (done, written) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0u8; 16384];
        while let Ok(n) = out.read(&mut buf) {
            if n == 0 {
                break;
            }
            // After what the program wrote to standard output before it (`os.stdio.1`).
            if !crate::out::write_through(&buf[..n]) {
                break;
            }
        }
        // The program closed it: standard input is the lines' again, and the terminal as it
        // was found.
        crate::stdin::terminal_closed();
        raw(false);
        let _ = done.send(());
    });
    *WRITTEN.lock().held() = Some(written);
    Ok(ours)
}

/// Waits for what the program sent the terminal to be on standard output, and the terminal
/// to be as it was found: once the program's end is closed, at the end of a run. It is put
/// back even if standard output takes nothing.
pub(crate) fn end() {
    let written = WRITTEN.lock().held().take();
    if let Some(w) = written {
        let _ = w.recv_timeout(END);
    }
    raw(false);
}

/// The terminal's size, as its columns times 65536 plus its rows: 0 if standard output is not
/// a terminal.
#[must_use]
pub fn size() -> i64 {
    sys::term::size().map_or(0, |(columns, rows)| {
        i64::from(columns) * 65536 + i64::from(rows)
    })
}

/// Puts the terminal in raw mode (`on`), where each key arrives as it is typed, unechoed, and
/// the terminal reads the escape sequences written to it; or back as it was found. Whether it
/// is done: not if standard input is not a terminal.
pub fn raw(on: bool) -> bool {
    sys::term::raw(on)
}
