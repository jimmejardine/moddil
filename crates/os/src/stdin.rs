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

#![allow(unsafe_code)]

use std::io::Write;
use std::net::{Shutdown, TcpStream};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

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
    INPUT.lock().unwrap_or_else(PoisonError::into_inner)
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
                i = CHANGED.wait(i).unwrap_or_else(PoisonError::into_inner);
            }
        }
        // Not held while it waits: who reads may change meanwhile.
        let waited = sys::wait(&mut buf, || input().wanted());
        let mut i = input();
        match waited {
            sys::Waited::Read(n) => i.bring(&buf[..n]),
            sys::Waited::Ready if i.flows() => {
                // If another reader took it meanwhile, it is looked at again.
                if let Some(n) = sys::read(&mut buf) {
                    i.bring(&buf[..n]);
                }
            }
            sys::Waited::Ready if i.asks() => {
                i.ready = true;
                i.token();
            }
            // Nobody wants it; or its reader left while it waited.
            sys::Waited::Stopped | sys::Waited::Ready => {}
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
        match sys::read(&mut buf) {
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
        sys::stop();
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
        match sys::wait(buf, &wanted) {
            sys::Waited::Stopped => return None,
            sys::Waited::Read(n) => return Some(n),
            sys::Waited::Ready if !wanted() => return None,
            sys::Waited::Ready => {
                if let Some(n) = sys::read(buf) {
                    return Some(n);
                }
            }
        }
    }
}

#[cfg(unix)]
mod sys {
    /// What a wait for standard input came to.
    pub(super) enum Waited {
        /// A read would not wait.
        Ready,
        /// Bytes were read into the buffer: how many, none at the end.
        #[allow(dead_code)]
        Read(usize),
        /// Nobody wants it any more.
        #[allow(dead_code)]
        Stopped,
    }

    pub(super) fn stop() {}

    /// Waits until a read of standard input would not wait: it has bytes, or has ended.
    /// Nothing is read, and the descriptor is left as it was found (it may be shared).
    pub(super) fn wait(_buf: &mut [u8], _wanted: impl Fn() -> bool) -> Waited {
        let mut fd = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            // SAFETY: `fd` is one `pollfd` of ours.
            let n = unsafe { libc::poll(&raw mut fd, 1, -1) };
            if n >= 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                return Waited::Ready;
            }
        }
    }

    /// Reads standard input once: how many bytes, none at its end (or if it cannot be read);
    /// `None` if it has nothing now after all.
    pub(super) fn read(buf: &mut [u8]) -> Option<usize> {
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
}

#[cfg(windows)]
mod sys {
    use std::io::Read;
    use std::sync::atomic::{AtomicPtr, Ordering};
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_CHAR, FILE_TYPE_PIPE, GetFileType};
    use windows_sys::Win32::System::Console::{
        ENABLE_VIRTUAL_TERMINAL_INPUT, GetConsoleMode, GetStdHandle, INPUT_RECORD, KEY_EVENT,
        PeekConsoleInputW, ReadConsoleInputW, STD_INPUT_HANDLE,
    };
    use windows_sys::Win32::System::Pipes::PeekNamedPipe;
    use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects};

    /// What a wait for standard input came to.
    pub(super) enum Waited {
        /// A read would not wait.
        Ready,
        /// Bytes were read into the buffer: how many, none at the end.
        Read(usize),
        /// Nobody wants it any more.
        Stopped,
    }

    /// The event that ends a wait for the console ([`stop`]): made when first asked for, and
    /// kept for the process's life. Null if the OS gave none.
    fn cancel() -> HANDLE {
        static EVENT: AtomicPtr<core::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());
        let e = EVENT.load(Ordering::Acquire);
        if !e.is_null() {
            return e;
        }
        // SAFETY: an event of no name, which resets itself when a wait takes it.
        let new = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        match EVENT.compare_exchange(
            std::ptr::null_mut(),
            new,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => new,
            Err(first) => {
                if !new.is_null() {
                    // SAFETY: the event just made, which nobody else has.
                    unsafe {
                        windows_sys::Win32::Foundation::CloseHandle(new);
                    }
                }
                first
            }
        }
    }

    /// Ends the thread's wait for the console: nobody wants it. A read of a line that has
    /// begun is left to end with the line, which is then the next reader's: ended from
    /// here (`CancelSynchronousIo`), a line typed whole that the read was just taking would
    /// be lost with it.
    pub(super) fn stop() {
        let e = cancel();
        if !e.is_null() {
            // SAFETY: the event is the process's own.
            unsafe {
                SetEvent(e);
            }
        }
    }

    /// How long a wait for the console goes without asking whether it is still wanted: for
    /// who has no [`stop`] called for it (a runner that reads for its program).
    const ASK: u32 = 100;

    /// Whether `record` is a key that begins or adds to a line: a key down that is no
    /// modifier alone, or a character a key's release brings (one typed by its number, with
    /// Alt held). A window's focus, its size, the mouse and the rest are nothing to read.
    fn keyed(record: &INPUT_RECORD) -> bool {
        if u32::from(record.EventType) != KEY_EVENT {
            return false;
        }
        // SAFETY: a key event's record is a key's.
        let key = unsafe { record.Event.KeyEvent };
        // SAFETY: both readings of the character are 16 bits of it.
        let character = unsafe { key.uChar.UnicodeChar };
        // Shift, Ctrl, Alt (either side), Caps Lock, the Windows keys, Num Lock, Scroll Lock.
        let modifier = matches!(
            key.wVirtualKeyCode,
            0x10..=0x12 | 0x14 | 0x5B | 0x5C | 0x90 | 0x91 | 0xA0..=0xA5
        );
        character != 0 || (key.bKeyDown != 0 && !modifier)
    }

    /// Waits until the console `handle` has a key typed, while `wanted`: whether it has (or
    /// cannot be asked, which the read then says). What it has before a key that is none is
    /// taken off it, as a read of a line would. With the terminal's own input sequences on
    /// (`ENABLE_VIRTUAL_TERMINAL_INPUT`) every event may be bytes of one, so any is read.
    fn typed(handle: HANDLE, wanted: &impl Fn() -> bool) -> bool {
        let handles = [handle, cancel()];
        let count = if handles[1].is_null() { 1 } else { 2 };
        loop {
            // SAFETY: the handle is the process's own, and each call is given one record and
            // one count of ours to write.
            unsafe {
                let mut record: INPUT_RECORD = std::mem::zeroed();
                let (mut n, mut mode) = (0u32, 0u32);
                if PeekConsoleInputW(handle, &raw mut record, 1, &raw mut n) == 0
                    || GetConsoleMode(handle, &raw mut mode) == 0
                {
                    return true;
                }
                if n > 0 {
                    if mode & ENABLE_VIRTUAL_TERMINAL_INPUT != 0 || keyed(&record) {
                        return true;
                    }
                    if ReadConsoleInputW(handle, &raw mut record, 1, &raw mut n) == 0 {
                        return true;
                    }
                    continue;
                }
                match WaitForMultipleObjects(count, handles.as_ptr(), 0, ASK) {
                    WAIT_OBJECT_0 => {}
                    // Asked to stop, or time to ask: it goes on if it is wanted after all.
                    w if w == WAIT_OBJECT_0 + 1 || w == WAIT_TIMEOUT => {
                        if !wanted() {
                            return false;
                        }
                    }
                    _ => return true,
                }
            }
        }
    }

    /// Waits until a read of standard input would not wait, if that can be seen without
    /// reading it: a pipe is asked what it holds, a little later each time, while `wanted`;
    /// a file always has its bytes or its end. A console is waited for, its handle and the
    /// event that ends the wait, until a key is typed, and then read: a line of it is echoed
    /// and edited only by a read of it, so the read lasts from the line's first key to its
    /// last.
    pub(super) fn wait(buf: &mut [u8], wanted: impl Fn() -> bool) -> Waited {
        // SAFETY: the handle is the process's own, and what is written is a `u32` of ours.
        let (handle, kind, console) = unsafe {
            let h = GetStdHandle(STD_INPUT_HANDLE);
            let mut mode = 0u32;
            (h, GetFileType(h), GetConsoleMode(h, &raw mut mode) != 0)
        };
        if kind == FILE_TYPE_CHAR && console {
            if !typed(handle, &wanted) {
                return Waited::Stopped;
            }
            return Waited::Read(std::io::stdin().lock().read(buf).unwrap_or(0));
        }
        if kind != FILE_TYPE_PIPE {
            return Waited::Ready;
        }
        let mut pause = Duration::from_micros(500);
        loop {
            let mut there = 0u32;
            // SAFETY: nothing is copied, and how much the pipe holds is a `u32` of ours.
            let asked = unsafe {
                PeekNamedPipe(
                    handle,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut(),
                    &raw mut there,
                    std::ptr::null_mut(),
                )
            };
            // A pipe that cannot be asked has ended: the read says so.
            if asked == 0 || there > 0 {
                return Waited::Ready;
            }
            if !wanted() {
                return Waited::Stopped;
            }
            std::thread::sleep(pause);
            pause = (pause * 2).min(Duration::from_millis(16));
        }
    }

    /// Reads standard input once: how many bytes, none at its end (or if it cannot be read).
    pub(super) fn read(buf: &mut [u8]) -> Option<usize> {
        Some(std::io::stdin().lock().read(buf).unwrap_or(0))
    }
}

#[cfg(not(any(windows, unix)))]
mod sys {
    pub(super) enum Waited {
        Ready,
        #[allow(dead_code)]
        Read(usize),
        #[allow(dead_code)]
        Stopped,
    }

    pub(super) fn stop() {}

    pub(super) fn wait(_buf: &mut [u8], _wanted: impl Fn() -> bool) -> Waited {
        Waited::Ready
    }

    pub(super) fn read(_buf: &mut [u8]) -> Option<usize> {
        Some(0)
    }
}
