//! Standard input: its one reader in a process, and who it reads for.
//!
//! Three things read standard input, one at a time: the terminal (`os.term.1`), which has every
//! byte as it comes; the lines watched for `stop` while signals are wanted (`os.1`); and the
//! program's own handle on it (`os.stdio.3`), which is read **as it is asked for**. For the
//! handle nothing is read until the program takes it: one thread waits until a read would not
//! wait (readiness, on Unix; what a pipe holds, on Windows), the run is told so with a token,
//! and [`take`] then reads, once. So what the program does not take is still there for a
//! process that shares standard input, and a task cancelled while it waits has read nothing.
//! A Windows console is the exception: a line is echoed and edited only while a read of it is
//! under way, so the thread waits for a key (on the console's handle, and an event that ends
//! the wait), then reads the line, and holds what it read for [`take`]. With nothing typed
//! there is no read under way; a handle closed while a line is being typed leaves the read to
//! end with the line, which the handle opened next has.
//!
//! The token is exact: there is one when a [`take`] would give bytes at once, or would find
//! the end, and none otherwise. A `select` that waits on it is chosen only for something.

use moddil_sched::Held as _;
use std::io::Write;
use std::net::{Shutdown, TcpStream};
use std::sync::{Condvar, Mutex, MutexGuard};

use crate::sys;

/// Called with each line standard input brings while it has no other reader: whether to go on.
pub(crate) type OnLine = Box<dyn FnMut(&str) -> bool + Send>;

/// The program's handle on standard input, while it is open.
struct Handle {
    /// Wakes the run, which then asks for the handle's [`events`].
    wake: Box<dyn Fn() + Send>,
    /// A token the run has not been given yet.
    due: bool,
    /// A token was made, and nothing taken since.
    out: bool,
    /// The token was given to a turn of the run's ([`events`]), and the run has not said
    /// yet that it has it ([`delivered`]).
    flying: bool,
    /// The run was told standard input has ended.
    end_told: bool,
}

struct Input {
    /// The terminal's connection, which has what standard input brings while it is open.
    terminal: Option<TcpStream>,
    /// Who is called with each line, while neither the terminal nor the handle is open.
    on_line: Option<OnLine>,
    /// The bytes of a line not yet ended, read for `on_line`.
    line: Vec<u8>,
    /// The program's handle.
    handle: Option<Handle>,
    /// What was read and not yet taken through the handle.
    held: Vec<u8>,
    /// A read of standard input would not wait, as far as was seen: nothing was read.
    ready: bool,
    /// Standard input has ended.
    ended: bool,
    /// The thread that waits for standard input runs.
    running: bool,
}

static INPUT: Mutex<Input> = Mutex::new(Input {
    terminal: None,
    on_line: None,
    line: Vec::new(),
    handle: None,
    held: Vec::new(),
    ready: false,
    ended: false,
    running: false,
});
/// Told when who reads standard input changes, or the handle wants more.
static CHANGED: Condvar = Condvar::new();

/// How much one read of standard input takes, at most. More than the standard library's own
/// buffer for it, so that holds nothing back.
const READ: usize = 1 << 14;

fn input() -> MutexGuard<'static, Input> {
    INPUT.lock().held()
}

impl Input {
    /// Whether what standard input brings is read as it comes: for the terminal, or for the
    /// lines while the program has no handle on it.
    fn flows(&self) -> bool {
        self.terminal.is_some() || (self.on_line.is_some() && self.handle.is_none())
    }

    /// Whether the handle waits to hear that there is something to take.
    fn asks(&self) -> bool {
        self.handle.is_some() && !self.ready && self.held.is_empty()
    }

    /// Whether the thread has anything to wait for.
    fn wanted(&self) -> bool {
        !self.ended && (self.flows() || self.asks())
    }

    /// Makes the handle's token, unless one is out.
    fn token(&mut self) {
        if let Some(h) = &mut self.handle
            && !h.out
        {
            h.out = true;
            h.due = true;
            (h.wake)();
        }
    }

    /// Standard input has ended: the terminal and the handle are told.
    fn end(&mut self) {
        self.ended = true;
        self.ready = false;
        if let Some(t) = self.terminal.take() {
            let _ = t.shutdown(Shutdown::Write);
        }
        if let Some(h) = &self.handle {
            (h.wake)();
        }
    }

    /// Gives `bytes`, just read, to whoever reads standard input now.
    fn bring(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            self.end();
        } else if let Some(t) = &mut self.terminal {
            if t.write_all(bytes).is_err() {
                self.terminal = None;
            }
        } else if self.handle.is_some() || self.on_line.is_none() {
            // The handle's; or nobody's, a read that ended after its reader left: kept for
            // the handle opened next.
            self.held.extend_from_slice(bytes);
            self.token();
        } else {
            for &b in bytes {
                if b != b'\n' {
                    self.line.push(b);
                    continue;
                }
                let text = String::from_utf8_lossy(&self.line).into_owned();
                self.line.clear();
                if !self.on_line.as_mut().is_none_or(|f| f(&text)) {
                    self.on_line = None;
                }
            }
        }
    }

    /// Starts the thread that waits for standard input, unless it runs, and has it look at
    /// who reads now.
    fn attend(&mut self) {
        if !self.running {
            self.running = true;
            std::thread::spawn(pump);
        }
        CHANGED.notify_all();
    }
}

/// The thread that waits for standard input: while it is wanted, waits until a read would not
/// wait, then reads for whoever has it as it comes, or tells the handle.
fn pump() {
    let mut buf = vec![0u8; READ];
    loop {
        {
            let mut i = input();
            while !i.wanted() {
                if i.ended {
                    i.running = false;
                    return;
                }
                i = CHANGED.wait(i).held();
            }
        }
        // Not held while it waits: who reads may change meanwhile.
        let waited = sys::stdin::wait(&mut buf, || input().wanted());
        let mut i = input();
        match waited {
            Some(Some(n)) => i.bring(&buf[..n]),
            Some(None) if i.flows() => {
                // If another reader took it meanwhile, it is looked at again.
                if let Some(n) = sys::stdin::read(&mut buf) {
                    i.bring(&buf[..n]);
                }
            }
            Some(None) if i.asks() => {
                i.ready = true;
                i.token();
            }
            // Nobody wants it; or its reader left while it waited.
            None | Some(None) => {}
        }
    }
}

/// Has `f` called with each line standard input brings while neither the terminal nor the
/// program's handle is open, until it says to stop.
pub(crate) fn on_lines(f: OnLine) {
    let mut i = input();
    i.on_line = Some(f);
    i.attend();
}

/// From now on what standard input brings goes to `theirs`, the terminal's connection, first
/// what was read and not taken; if standard input has ended, `theirs` is told so at once. The
/// program's handle, if it is open, has ended.
pub(crate) fn to_terminal(mut theirs: TcpStream) {
    let mut i = input();
    let mut first = std::mem::take(&mut i.held);
    first.extend(std::mem::take(&mut i.line));
    i.ready = false;
    if let Some(h) = &mut i.handle {
        h.out = false;
        h.due = false;
        (h.wake)();
    }
    if theirs.write_all(&first).is_err() || i.ended {
        let _ = theirs.shutdown(Shutdown::Write);
        return;
    }
    i.terminal = Some(theirs);
    i.attend();
}

/// The terminal's connection is closed: standard input is the lines' again.
pub(crate) fn terminal_closed() {
    input().terminal = None;
}

/// Opens the program's handle on standard input (`os.stdio.3`), whose `wake` is called when
/// it has [`events`] for the run: whether it is opened, which it is not while it or the
/// terminal is open.
pub(crate) fn open(wake: Box<dyn Fn() + Send>) -> bool {
    let mut i = input();
    if i.handle.is_some() || i.terminal.is_some() {
        return false;
    }
    i.handle = Some(Handle {
        wake,
        due: false,
        out: false,
        flying: false,
        end_told: false,
    });
    // What was read of a line before it opened is its.
    let mut first = std::mem::take(&mut i.line);
    first.extend(std::mem::take(&mut i.held));
    i.held = first;
    if i.ready || !i.held.is_empty() {
        i.token();
    }
    i.attend();
    true
}

/// What the handle has for the run since it was last asked: a token, that a [`take`] has
/// something to give, and that standard input has ended, once what was read is taken.
pub(crate) fn events() -> (bool, bool) {
    let mut i = input();
    let over = (i.ended || i.terminal.is_some()) && i.held.is_empty();
    let Some(h) = &mut i.handle else {
        return (false, false);
    };
    let token = std::mem::take(&mut h.due);
    h.flying |= token;
    let ended = over && !h.out && !h.end_told;
    h.end_told |= ended;
    (token, ended)
}

/// The run has the token [`events`] gave: on the channel it waits on now, or on none.
pub(crate) fn delivered() {
    if let Some(h) = &mut input().handle {
        h.flying = false;
    }
}

/// The run waits on the handle anew, with another channel: what it was told and has not
/// acted on, it is told again. A token on its way to the run is not made a second time: it
/// comes on the new channel, since the run takes it only after this (the run says both where
/// nothing else of it goes on). Two tokens for one arrival would have a reader wait for
/// bytes that are not coming.
pub(crate) fn rewatch() {
    let mut i = input();
    let Some(h) = &mut i.handle else {
        return;
    };
    h.due |= h.out && !h.flying;
    h.end_told = false;
    (h.wake)();
}

/// Copies into `out` the bytes standard input has, reading it once if none are held and a
/// read would not wait; up to and with the first byte `through`, if one is given. How many:
/// none if there is nothing to take now.
pub(crate) fn take(out: &mut [u8], through: Option<u8>) -> usize {
    let mut i = input();
    if i.handle.is_none() {
        return 0;
    }
    if i.held.is_empty() && std::mem::take(&mut i.ready) {
        let mut buf = vec![0u8; READ];
        match sys::stdin::read(&mut buf) {
            Some(0) => i.end(),
            Some(n) => i.held.extend_from_slice(&buf[..n]),
            None => {}
        }
    }
    let mut n = out.len().min(i.held.len());
    if let Some(b) = through
        && let Some(at) = i.held[..n].iter().position(|&x| x == b)
    {
        n = at + 1;
    }
    out[..n].copy_from_slice(&i.held[..n]);
    i.held.drain(..n);
    if let Some(h) = &mut i.handle {
        h.out = false;
    }
    if i.held.is_empty() {
        // More is asked for; or the end is the run's to hear.
        if let Some(h) = &i.handle
            && i.ended
        {
            (h.wake)();
        }
        CHANGED.notify_all();
    } else {
        i.token();
    }
    n
}

/// The program begins to wait for standard input: if there is nothing for it to take now, what
/// standard output holds is written first, so that what it asked is there to answer.
pub(crate) fn before_wait() {
    if input().asks() {
        crate::flush_stdout();
    }
}

/// Closes the program's handle: standard input is no longer waited on for it, and what was
/// read and not taken is the handle's that is opened next.
pub(crate) fn close() {
    let mut i = input();
    if i.handle.take().is_none() {
        return;
    }
    if !i.wanted() {
        sys::stdin::stop();
    }
    CHANGED.notify_all();
}

/// Reads standard input once into `buf`, as soon as a read would not wait, for a process
/// that hands its standard input on (a runner, to the program it runs) and has no run of its
/// own that reads it: how many bytes, none at its end; or `None` once `wanted` says nobody
/// wants them, where that can be asked while it waits (not on Unix, where it is asked once
/// there is something to read; nor of a Windows console once a key of a line is typed).
pub fn read_when_ready(buf: &mut [u8], wanted: impl Fn() -> bool) -> Option<usize> {
    loop {
        match sys::stdin::wait(buf, &wanted)? {
            Some(n) => return Some(n),
            None if !wanted() => return None,
            None => {
                if let Some(n) = sys::stdin::read(buf) {
                    return Some(n);
                }
            }
        }
    }
}
