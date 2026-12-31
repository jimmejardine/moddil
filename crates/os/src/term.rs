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
//! Standard input alone (`os.stdio.3`) is such a connection too ([`open_input`]), with nothing
//! written to its other end: a task that waits for its bytes waits on a channel, so one that
//! is cancelled leaves them where they are, for the next to read.

#![allow(unsafe_code)]

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::{Mutex, Once, PoisonError};

/// Called with each line standard input brings while no terminal is open: whether to go on.
type OnLine = Box<dyn FnMut(&str) -> bool + Send>;

/// Where standard input goes: the connection open for it (the terminal's, or standard
/// input's own), if one is, and else to whoever reads lines.
struct Input {
    terminal: Option<TcpStream>,
    on_line: Option<OnLine>,
    /// The bytes of a line not yet ended, read while no connection was open: the first a
    /// connection opened then is given.
    line: Vec<u8>,
    /// Whether standard input has ended: a connection opened after has nothing to wait for.
    ended: bool,
}

static INPUT: Mutex<Input> = Mutex::new(Input {
    terminal: None,
    on_line: None,
    line: Vec::new(),
    ended: false,
});
static READER: Once = Once::new();
/// Told once the thread that writes what the program sends the terminal to standard output
/// has written it all.
static WRITTEN: Mutex<Option<std::sync::mpsc::Receiver<()>>> = Mutex::new(None);

/// How long the end of a run waits for the terminal to take what it was sent.
const END: std::time::Duration = std::time::Duration::from_secs(2);

/// Starts the one thread that reads standard input, unless it runs.
fn read_input() {
    READER.call_once(|| {
        std::thread::spawn(|| {
            let mut buf = [0u8; 4096];
            loop {
                let n = match std::io::stdin().lock().read(&mut buf) {
                    Ok(n) if n > 0 => n,
                    // Standard input ended: a terminal open is told so.
                    _ => {
                        let mut input = INPUT.lock().unwrap_or_else(PoisonError::into_inner);
                        input.ended = true;
                        if let Some(t) = input.terminal.take() {
                            let _ = t.shutdown(Shutdown::Write);
                        }
                        return;
                    }
                };
                let mut input = INPUT.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(t) = &mut input.terminal {
                    if t.write_all(&buf[..n]).is_err() {
                        input.terminal = None;
                    }
                    continue;
                }
                for &b in &buf[..n] {
                    if b != b'\n' {
                        input.line.push(b);
                        continue;
                    }
                    let text = String::from_utf8_lossy(&input.line).into_owned();
                    input.line.clear();
                    let go_on = input.on_line.as_mut().is_none_or(|f| f(&text));
                    if !go_on {
                        input.on_line = None;
                    }
                }
            }
        });
    });
}

/// Has `f` called with each line standard input brings while no terminal is open, until it
/// says to stop.
pub(crate) fn on_lines(f: OnLine) {
    INPUT.lock().unwrap_or_else(PoisonError::into_inner).on_line = Some(f);
    read_input();
}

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

/// From now on standard input's bytes go to `theirs`, first those of a line read and not yet
/// ended; if it has ended, `theirs` is told so at once.
fn route(mut theirs: TcpStream) {
    let mut input = INPUT.lock().unwrap_or_else(PoisonError::into_inner);
    let line = std::mem::take(&mut input.line);
    let taken = theirs.write_all(&line).is_ok();
    if input.ended || !taken {
        let _ = theirs.shutdown(Shutdown::Write);
        input.terminal = None;
        return;
    }
    input.terminal = Some(theirs);
    drop(input);
    read_input();
}

/// Opens standard input alone (`os.stdio.3`): the program's end of a connection whose other
/// end is standard input. What is sent to it goes nowhere.
///
/// # Errors
///
/// The loopback's, if it gives no connection.
pub(crate) fn open_input() -> std::io::Result<TcpStream> {
    let (ours, theirs) = pair()?;
    route(theirs);
    Ok(ours)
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
    route(theirs);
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
        INPUT
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .terminal = None;
        raw(false);
        let _ = done.send(());
    });
    *WRITTEN.lock().unwrap_or_else(PoisonError::into_inner) = Some(written);
    Ok(ours)
}

/// Waits for what the program sent the terminal to be on standard output, and the terminal
/// to be as it was found: once the program's end is closed, at the end of a run. It is put
/// back even if standard output takes nothing.
pub(crate) fn end() {
    let written = WRITTEN
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    if let Some(w) = written {
        let _ = w.recv_timeout(END);
    }
    raw(false);
}

/// The terminal's size, as its columns times 65536 plus its rows: 0 if standard output is not
/// a terminal.
#[must_use]
pub fn size() -> i64 {
    sys::size().map_or(0, |(columns, rows)| {
        i64::from(columns) * 65536 + i64::from(rows)
    })
}

/// Puts the terminal in raw mode (`on`), where each key arrives as it is typed, unechoed, and
/// the terminal reads the escape sequences written to it; or back as it was found. Whether it
/// is done: not if standard input is not a terminal.
pub fn raw(on: bool) -> bool {
    sys::raw(on)
}

#[cfg(windows)]
mod sys {
    use std::sync::{Mutex, PoisonError};

    use windows_sys::Win32::System::Console::{
        CONSOLE_SCREEN_BUFFER_INFO, ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT,
        ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode,
        GetConsoleScreenBufferInfo, GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
        SetConsoleMode,
    };

    /// The modes of standard input and output as they were found, while raw mode is on.
    static FOUND: Mutex<Option<(u32, u32)>> = Mutex::new(None);

    pub(super) fn size() -> Option<(u16, u16)> {
        // SAFETY: the handle is the process's own, and `info` is written whole or not read.
        unsafe {
            let mut info: CONSOLE_SCREEN_BUFFER_INFO = std::mem::zeroed();
            if GetConsoleScreenBufferInfo(GetStdHandle(STD_OUTPUT_HANDLE), &raw mut info) == 0 {
                return None;
            }
            let w = info.srWindow;
            let columns = u16::try_from(w.Right - w.Left + 1).ok()?;
            let rows = u16::try_from(w.Bottom - w.Top + 1).ok()?;
            Some((columns, rows))
        }
    }

    pub(super) fn raw(on: bool) -> bool {
        let mut found = FOUND.lock().unwrap_or_else(PoisonError::into_inner);
        // SAFETY: the handles are the process's own; a mode is read into a `u32` of ours.
        unsafe {
            let (input, output) = (
                GetStdHandle(STD_INPUT_HANDLE),
                GetStdHandle(STD_OUTPUT_HANDLE),
            );
            if !on {
                if let Some((i, o)) = found.take() {
                    SetConsoleMode(input, i);
                    SetConsoleMode(output, o);
                }
                return true;
            }
            if found.is_some() {
                return true;
            }
            let (mut i, mut o) = (0u32, 0u32);
            if GetConsoleMode(input, &raw mut i) == 0 {
                return false;
            }
            // Standard output may be a file: then only the keys are raw.
            let screen = GetConsoleMode(output, &raw mut o) != 0;
            let cooked = ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT;
            if SetConsoleMode(input, (i & !cooked) | ENABLE_VIRTUAL_TERMINAL_INPUT) == 0 {
                return false;
            }
            if screen {
                SetConsoleMode(output, o | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
            }
            *found = Some((i, if screen { o } else { 0 }));
            true
        }
    }
}

#[cfg(unix)]
mod sys {
    use std::sync::{Mutex, PoisonError};

    /// Standard input's settings as they were found, while raw mode is on.
    static FOUND: Mutex<Option<libc::termios>> = Mutex::new(None);

    pub(super) fn size() -> Option<(u16, u16)> {
        // SAFETY: `TIOCGWINSZ` writes a `winsize`, which is read only if it did.
        unsafe {
            let mut w: libc::winsize = std::mem::zeroed();
            if libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &raw mut w) != 0 {
                return None;
            }
            (w.ws_col > 0 && w.ws_row > 0).then_some((w.ws_col, w.ws_row))
        }
    }

    pub(super) fn raw(on: bool) -> bool {
        let mut found = FOUND.lock().unwrap_or_else(PoisonError::into_inner);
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
}

#[cfg(not(any(windows, unix)))]
mod sys {
    pub(super) fn size() -> Option<(u16, u16)> {
        None
    }

    pub(super) fn raw(_on: bool) -> bool {
        false
    }
}
