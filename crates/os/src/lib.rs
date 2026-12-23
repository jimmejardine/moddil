//! The host's side of the `core` mod's `os` module (`reference/2027/os.md`), for the runtimes
//! written in Rust: the MIR interpreter and moddil-rt's native build.
//!
//! What the OS brings arrives as **events**, which a runtime's scheduler puts into the channels
//! a program waits on: a connection a listener accepted, bytes a connection received, its end,
//! or a signal. A scheduler with no task ready asks [`Os::poll`] for them, waiting until the next
//! timer at most: in the OS's own wait for readiness (`mio`: epoll, kqueue, IOCP), which a signal
//! wakes. Handles are numbers, so nothing here knows a program's values; bytes are copied into
//! and out of the program's buffers.
//!
//! The **files** ([`files`]) are a table of open files and the roots paths are resolved at, whose
//! operations can be done without it ([`files::Handle`], [`files::Paths`]), on another thread or
//! by the OS's asynchronous I/O ([`aio`]: `io_uring` on Linux, a completion port on Windows, none
//! on macOS and FreeBSD), while a runtime's task waits without its turn (`os.file.5`).
//!
//! A write never waits for its socket: what the socket cannot take yet waits in the connection,
//! which is then watched for room, and each poll writes on what has room, as a reactor's does
//! while tasks run. A program that writes faster than its peer reads is told how much waits
//! ([`Os::unsent`]) and when there is room again ([`Event::Room`]), so that it waits past
//! [`WRITE_BOUND`]. A connection whose program takes its bytes slower than they arrive is left
//! unread past [`READ_BOUND`], until the program has taken half of that. A connection closed with bytes still to write is closed once they are, and
//! the OS dropped at the run's end writes what is left, for [`FLUSH_AT_END`] at most.

use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use mio::net::{TcpListener, TcpStream};
use mio::{Interest, Poll, Token, Waker};

pub mod aio;
pub mod files;
#[cfg(windows)]
mod win;

/// A signal: an interrupt (Ctrl-C, or a `stop` line on standard input) or a request to end.
pub const INTERRUPT: i64 = 1;
/// A request to end (SIGTERM, or the console closing).
pub const TERMINATE: i64 = 2;

/// What the OS brought, for the channels a program waits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// A listener (the first id) accepted a connection (the second).
    Accepted(usize, usize),
    /// A connection received bytes, which [`Os::take`] gives: its id, and how many.
    Data(usize, usize),
    /// A connection has ended: nothing more arrives.
    Ended(usize),
    /// A signal: [`INTERRUPT`] or [`TERMINATE`].
    Signal(i64),
    /// A connection that held more than [`WRITE_BOUND`] bytes to write holds half that or less:
    /// there is room to write on.
    Room(usize),
}

/// How many bytes a connection holds that the program has not taken before its socket is left
/// unread, for TCP to slow the peer: a megabyte. It is read again once the program has taken
/// all but half that.
pub const READ_BOUND: usize = 1 << 20;

/// How many bytes a connection may hold that its socket has not taken before a program that
/// writes to it should wait ([`Os::unsent`]): a megabyte. A write itself never waits.
pub const WRITE_BOUND: usize = 1 << 20;

enum Handle {
    Listener { socket: TcpListener, watched: bool },
    Conn(Conn),
    Closed,
}

struct Conn {
    stream: TcpStream,
    /// What arrived and was not taken yet.
    buf: VecDeque<u8>,
    /// Whether the socket is left unread, `buf` having reached [`READ_BOUND`].
    held: bool,
    /// What was written and the socket has not taken yet, in order.
    out: VecDeque<u8>,
    /// Whether the socket is watched for room as well as for bytes: while `out` is not empty.
    for_room: bool,
    /// Whether `out` has held more than [`WRITE_BOUND`] and not yet half that or less: once it
    /// does, [`Event::Room`] says so.
    over: bool,
    /// Why the socket took no more, once it has failed: the next write's error.
    failed: Option<String>,
    /// Closed by the program with bytes still to write: closed once they are.
    closing: bool,
    /// Whether the program waits for its bytes.
    watched: bool,
    ended: bool,
}

/// How long the OS dropped at a run's end waits, at most, for its connections to take what was
/// written to them.
pub const FLUSH_AT_END: Duration = Duration::from_secs(10);

impl Conn {
    /// Writes what waits in `out` until the socket has no room: false if it failed.
    fn flush(&mut self) -> bool {
        while !self.out.is_empty() {
            let (front, _) = self.out.as_slices();
            match self.stream.write(front) {
                Ok(0) => return self.fail("the connection takes no more".to_string()),
                Ok(n) => {
                    self.out.drain(..n);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => return true,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return self.fail(e.to_string()),
            }
        }
        true
    }

    fn fail(&mut self, why: String) -> bool {
        self.out.clear();
        self.failed = Some(why);
        false
    }

    /// Watches the socket for room while bytes wait to be written, and not once none do.
    fn watch_room(&mut self, registry: &mio::Registry, id: usize) {
        let want = !self.out.is_empty();
        if want != self.for_room {
            let interest = if want {
                Interest::READABLE | Interest::WRITABLE
            } else {
                Interest::READABLE
            };
            if registry
                .reregister(&mut self.stream, Token(id), interest)
                .is_ok()
            {
                self.for_room = want;
            }
        }
    }

    /// Shuts the socket and leaves the registry.
    fn shut(&mut self, registry: &mio::Registry) {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
        let _ = registry.deregister(&mut self.stream);
    }
}

/// What wakes a wait for readiness: a signal came.
const WAKE: Token = Token(usize::MAX);

/// The OS, as one run sees it.
pub struct Os {
    handles: Vec<Handle>,
    signals: Option<Receiver<i64>>,
    args: Vec<String>,
    /// What the handles are registered with.
    registry: mio::Registry,
    /// The wait for readiness, unless a reactor has taken it ([`Os::take_waiter`]).
    waiter: Option<Waiter>,
    waker: Arc<Waker>,
    /// The connections with room again, for the next poll's [`Event::Room`]s.
    rooms: Vec<usize>,
    /// The files open (`os.file.1`).
    files: files::Files,
}

/// What wakes the OS's wait for readiness: a run that ends wakes its reactor so.
#[derive(Clone)]
pub struct Wake(Arc<Waker>);

impl Wake {
    /// Wakes the wait.
    pub fn wake(&self) {
        let _ = self.0.wake();
    }
}

/// The OS's wait for readiness, which a reactor waits in on a thread of its own, without the
/// [`Os`]: then [`Os::poll`] only reads what has come.
pub struct Waiter {
    poll: Poll,
    events: mio::Events,
}

impl Waiter {
    /// Waits until a handle registered is ready, a signal comes, [`Os::waker`] wakes it, or
    /// `wait` passes (never, if `None`).
    pub fn wait(&mut self, wait: Option<Duration>) {
        let _ = self.poll.poll(&mut self.events, wait);
    }
}

impl Os {
    /// The OS for a run whose program was given `args` (after its name).
    ///
    /// # Panics
    ///
    /// If the OS gives no wait for readiness.
    pub fn new(args: Vec<String>) -> Os {
        let poll = Poll::new().expect("the OS's wait for readiness");
        let waker = Arc::new(Waker::new(poll.registry(), WAKE).expect("a waker"));
        let registry = poll.registry().try_clone().expect("the OS's registry");
        Os {
            handles: Vec::new(),
            signals: None,
            args,
            rooms: Vec::new(),
            registry,
            waiter: Some(Waiter {
                poll,
                events: mio::Events::with_capacity(256),
            }),
            waker,
            files: files::Files::default(),
        }
    }

    /// The files the run has open (`os.file.1`).
    pub fn files(&mut self) -> &mut files::Files {
        &mut self.files
    }

    /// The wait for readiness, for a reactor to wait in, once.
    pub fn take_waiter(&mut self) -> Option<Waiter> {
        self.waiter.take()
    }

    /// What wakes the wait for readiness, wherever it waits.
    pub fn waker(&self) -> Wake {
        Wake(self.waker.clone())
    }

    /// The program's arguments.
    pub fn args(&self) -> &[String] {
        &self.args
    }

    /// Listens on `port` of the local machine; its id.
    ///
    /// # Errors
    /// Why the port cannot be listened on.
    pub fn listen(&mut self, port: u16) -> Result<usize, String> {
        let socket = std::net::TcpListener::bind(("127.0.0.1", port)).map_err(|e| e.to_string())?;
        socket.set_nonblocking(true).map_err(|e| e.to_string())?;
        let mut socket = TcpListener::from_std(socket);
        let id = self.handles.len();
        self.registry
            .register(&mut socket, Token(id), Interest::READABLE)
            .map_err(|e| e.to_string())?;
        Ok(self.add(Handle::Listener {
            socket,
            watched: false,
        }))
    }

    /// A connection to `port` at `host`; its id.
    ///
    /// # Errors
    /// Why it cannot be made.
    pub fn connect(&mut self, host: &str, port: u16) -> Result<usize, String> {
        let stream = std::net::TcpStream::connect((host, port)).map_err(|e| e.to_string())?;
        stream.set_nonblocking(true).map_err(|e| e.to_string())?;
        self.add_conn(TcpStream::from_std(stream))
    }

    fn add_conn(&mut self, mut stream: TcpStream) -> Result<usize, String> {
        let _ = stream.set_nodelay(true);
        let id = self.handles.len();
        self.registry
            .register(&mut stream, Token(id), Interest::READABLE)
            .map_err(|e| e.to_string())?;
        Ok(self.add(Handle::Conn(Conn {
            stream,
            buf: VecDeque::new(),
            out: VecDeque::new(),
            held: false,
            over: false,
            for_room: false,
            failed: None,
            closing: false,
            watched: false,
            ended: false,
        })))
    }

    fn add(&mut self, h: Handle) -> usize {
        self.handles.push(h);
        self.handles.len() - 1
    }

    /// From now on, `id`'s events are wanted: a listener's connections, or a connection's bytes.
    pub fn watch(&mut self, id: usize) {
        match self.handles.get_mut(id) {
            Some(Handle::Listener { watched, .. }) => *watched = true,
            Some(Handle::Conn(c)) => c.watched = true,
            _ => {}
        }
    }

    /// From now on, signals are wanted: Ctrl-C and termination, and a `stop` line on standard
    /// input.
    pub fn watch_signals(&mut self) {
        if self.signals.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let (ctrl, waker) = (tx.clone(), self.waker.clone());
        // Only one handler can be set per process; a second run in it shares the first's.
        let _ = ctrlc::set_handler(move || {
            let _ = ctrl.send(INTERRUPT);
            let _ = waker.wake();
        });
        let waker = self.waker.clone();
        std::thread::spawn(move || {
            let mut line = String::new();
            while std::io::stdin().read_line(&mut line).is_ok_and(|n| n > 0) {
                if line.trim() == "stop" {
                    if tx.send(INTERRUPT).is_err() {
                        break;
                    }
                    let _ = waker.wake();
                }
                line.clear();
            }
        });
        self.signals = Some(rx);
    }

    /// Copies up to `out.len()` of the bytes connection `conn` has received into `out`; how many.
    pub fn take(&mut self, conn: usize, out: &mut [u8]) -> usize {
        let Some(Handle::Conn(c)) = self.handles.get_mut(conn) else {
            return 0;
        };
        let n = out.len().min(c.buf.len());
        for (o, b) in out.iter_mut().zip(c.buf.drain(..n)) {
            *o = b;
        }
        // Read on: the wait for readiness is woken, as nothing new makes the socket ready.
        if c.held && c.buf.len() <= READ_BOUND / 2 {
            c.held = false;
            let _ = self.waker.wake();
        }
        n
    }

    /// Sends `bytes` on connection `conn`, all of them, without waiting: what its socket cannot
    /// take yet waits in the connection, after what waited before, for a poll to write.
    ///
    /// # Errors
    /// Why they cannot be sent: the connection is closed, or an earlier write failed.
    pub fn write(&mut self, conn: usize, bytes: &[u8]) -> Result<(), String> {
        let Some(Handle::Conn(c)) = self.handles.get_mut(conn) else {
            return Err("not a connection".to_string());
        };
        if c.closing {
            return Err("the connection is closed".to_string());
        }
        if let Some(why) = &c.failed {
            return Err(why.clone());
        }
        c.out.extend(bytes);
        if !c.flush() {
            return Err(c.failed.clone().unwrap_or_default());
        }
        c.over |= c.out.len() > WRITE_BOUND;
        c.watch_room(&self.registry, conn);
        Ok(())
    }

    /// How many bytes written to connection `conn` its socket has not taken yet: past
    /// [`WRITE_BOUND`], a program waits for [`Event::Room`] before it writes on.
    pub fn unsent(&self, conn: usize) -> usize {
        match self.handles.get(conn) {
            Some(Handle::Conn(c)) => c.out.len(),
            _ => 0,
        }
    }

    /// Closes listener or connection `id`; a connection with bytes still to write, once a poll
    /// has written them.
    pub fn close(&mut self, id: usize) {
        match self.handles.get_mut(id) {
            Some(Handle::Conn(c)) => {
                c.watched = false;
                if c.flush() && !c.out.is_empty() {
                    c.closing = true;
                    return;
                }
                c.shut(&self.registry);
            }
            Some(Handle::Listener { socket, .. }) => {
                let _ = self.registry.deregister(socket);
            }
            _ => {}
        }
        if let Some(h) = self.handles.get_mut(id) {
            *h = Handle::Closed;
        }
    }

    /// Writes what waits in the connections, as far as their sockets have room; closes those
    /// closed meanwhile that have none left. Whether any still has bytes to write.
    fn flush(&mut self) -> bool {
        let mut left = false;
        for (id, h) in self.handles.iter_mut().enumerate() {
            let Handle::Conn(c) = h else { continue };
            if c.out.is_empty() && !c.over {
                continue;
            }
            c.flush();
            // Room again, or nothing left to wait for (a write that failed).
            if c.over && c.out.len() <= WRITE_BOUND / 2 {
                c.over = false;
                self.rooms.push(id);
            }
            if c.closing && c.out.is_empty() {
                c.shut(&self.registry);
                *h = Handle::Closed;
                continue;
            }
            c.watch_room(&self.registry, id);
            left |= !c.out.is_empty();
        }
        left
    }

    /// Whether anything watched could still bring an event.
    pub fn waiting(&self) -> bool {
        self.signals.is_some()
            || self.handles.iter().any(|h| match h {
                Handle::Listener { watched, .. } => *watched,
                Handle::Conn(c) => (c.watched && !c.ended) || c.over,
                Handle::Closed => false,
            })
    }

    /// The events since the last poll, waiting up to `wait` (forever if `None`) for at least
    /// one.
    pub fn poll(&mut self, wait: Option<Duration>) -> Vec<Event> {
        // What is already there: readiness a handle had before it was watched is seen only so.
        let events = self.events();
        if !events.is_empty() {
            return events;
        }
        if let Some(w) = &mut self.waiter {
            w.wait(wait);
        }
        self.events()
    }

    fn events(&mut self) -> Vec<Event> {
        self.flush();
        let mut out: Vec<Event> = self.rooms.drain(..).map(Event::Room).collect();
        if let Some(rx) = &self.signals {
            while let Ok(s) = rx.try_recv() {
                out.push(Event::Signal(s));
            }
        }
        let mut accepted = Vec::new();
        for (id, h) in self.handles.iter_mut().enumerate() {
            match h {
                Handle::Listener {
                    socket,
                    watched: true,
                } => {
                    while let Ok((stream, _)) = socket.accept() {
                        accepted.push((id, stream));
                    }
                }
                Handle::Conn(c) if c.watched && !c.ended => {
                    let mut chunk = [0u8; 4096];
                    let mut n = 0;
                    c.held = false;
                    loop {
                        // What the program does not take is left with the OS, whose buffers
                        // fill, so the peer is slowed.
                        if c.buf.len() >= READ_BOUND {
                            c.held = true;
                            break;
                        }
                        match c.stream.read(&mut chunk) {
                            Ok(0) => {
                                c.ended = true;
                                break;
                            }
                            Ok(k) => {
                                c.buf.extend(&chunk[..k]);
                                n += k;
                            }
                            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                            Err(e) if e.kind() == ErrorKind::Interrupted => {}
                            Err(_) => {
                                c.ended = true;
                                break;
                            }
                        }
                    }
                    if n > 0 {
                        out.push(Event::Data(id, n));
                    }
                    if c.ended {
                        out.push(Event::Ended(id));
                    }
                }
                _ => {}
            }
        }
        for (listener, stream) in accepted {
            if let Ok(conn) = self.add_conn(stream) {
                out.push(Event::Accepted(listener, conn));
            }
        }
        out
    }
}

impl Drop for Os {
    /// Writes what waits in the connections, for [`FLUSH_AT_END`] at most: a program that sent
    /// bytes and ended has them sent.
    fn drop(&mut self) {
        let end = std::time::Instant::now() + FLUSH_AT_END;
        while self.flush() && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// The system's real time, in nanoseconds since 1970-01-01T00:00:00 UTC; before it, negative.
pub fn wall_clock() -> i64 {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_nanos()).unwrap_or(i64::MAX),
        Err(e) => i64::try_from(e.duration().as_nanos()).map_or(i64::MIN, |n| -n),
    }
}

/// A random number from the OS's CSPRNG (`getrandom` on Linux, `BCryptGenRandom` on Windows,
/// `getentropy` on macOS): 63 random bits, so never negative.
///
/// # Panics
///
/// If the OS gives no randomness, which a program cannot go on safely without.
pub fn random() -> i64 {
    let mut b = [0u8; 8];
    random_bytes(&mut b);
    (u64::from_le_bytes(b) >> 1) as i64
}

/// Fills `out` from the OS's CSPRNG.
///
/// # Panics
///
/// If the OS gives no randomness.
pub fn random_bytes(out: &mut [u8]) {
    getrandom::fill(out).expect("the OS gives randomness");
}

/// Writes `text` to standard error.
pub fn write_stderr(text: &str) {
    let mut e = std::io::stderr();
    let _ = e.write_all(text.as_bytes());
    let _ = e.flush();
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    use super::{Event, Os, READ_BOUND, WRITE_BOUND};

    /// More than a socket's buffers take, so a write cannot all go at once.
    const BIG: usize = 32 << 20;

    fn bytes() -> Vec<u8> {
        (0..BIG).map(|i| (i * 7 % 251) as u8).collect()
    }

    /// An OS with a connection to a peer of the test's own, which reads nothing yet.
    fn connected() -> (Os, usize, std::net::TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut os = Os::new(Vec::new());
        let conn = os.connect("127.0.0.1", port).unwrap();
        let (peer, _) = listener.accept().unwrap();
        (os, conn, peer)
    }

    /// The peer reads to the connection's end, on a thread of its own.
    fn read_all(mut peer: std::net::TcpStream) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let mut got = Vec::new();
            peer.read_to_end(&mut got).unwrap();
            got
        })
    }

    /// Chunk `k` of a stream: 1 MiB, each chunk's bytes its own.
    fn chunk(k: usize) -> Vec<u8> {
        (0..1 << 20).map(|i| ((i + k * 13) % 251) as u8).collect()
    }

    #[test]
    fn a_write_the_socket_cannot_take_waits_for_polls_to_write_it() {
        let (mut os, conn, peer) = connected();
        // Written until the socket has no room, with the peer reading nothing.
        let began = Instant::now();
        let mut chunks = 0;
        while !os.flush() {
            assert!(chunks < 1024, "the socket took 1 GiB");
            os.write(conn, &chunk(chunks)).unwrap();
            chunks += 1;
        }
        os.write(conn, b"end").unwrap();
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "the writes waited for the peer"
        );
        let reader = read_all(peer);
        while os.flush() {
            os.poll(Some(Duration::from_millis(10)));
        }
        os.close(conn);
        let got = reader.join().unwrap();
        assert_eq!(got.len(), (chunks << 20) + 3);
        for (k, part) in got.chunks(1 << 20).take(chunks).enumerate() {
            assert!(part == chunk(k), "chunk {k} arrived changed");
        }
        assert_eq!(&got[chunks << 20..], b"end");
    }

    #[test]
    fn a_connection_past_its_bound_says_when_it_has_room_again() {
        let (mut os, conn, peer) = connected();
        assert_eq!(os.unsent(conn), 0);
        let mut chunks = 0;
        while os.unsent(conn) <= WRITE_BOUND {
            assert!(chunks < 1024, "the socket took 1 GiB");
            os.write(conn, &chunk(chunks)).unwrap();
            chunks += 1;
        }
        // The peer reads nothing: no room comes, and the OS still waits for it.
        assert!(
            !os.poll(Some(Duration::from_millis(20)))
                .contains(&Event::Room(conn))
        );
        assert!(os.waiting());
        let reader = read_all(peer);
        let began = Instant::now();
        let mut rooms = 0;
        while os.flush() {
            assert!(
                began.elapsed() < Duration::from_secs(60),
                "nothing was read"
            );
            let events = os.poll(Some(Duration::from_millis(10)));
            if events.contains(&Event::Room(conn)) {
                assert!(os.unsent(conn) <= WRITE_BOUND / 2);
                rooms += 1;
            }
        }
        rooms += os.poll(Some(Duration::ZERO)).len();
        assert_eq!(rooms, 1, "room is said once");
        assert!(!os.waiting());
        os.close(conn);
        assert_eq!(reader.join().unwrap().len(), chunks << 20);
        assert_eq!(os.unsent(conn), 0);
    }

    #[test]
    fn a_connection_the_program_does_not_take_from_is_left_unread() {
        use std::io::Write;
        let (mut os, conn, mut peer) = connected();
        os.watch(conn);
        let writer = std::thread::spawn(move || peer.write_all(&bytes()).unwrap());
        // Nothing is taken: the connection holds its bound, and no more comes.
        let (mut held, mut quiet) = (0, 0);
        while quiet < 5 {
            let got: usize = os
                .poll(Some(Duration::from_millis(20)))
                .iter()
                .map(|e| match e {
                    Event::Data(_, n) => *n,
                    _ => 0,
                })
                .sum();
            quiet = if got == 0 { quiet + 1 } else { 0 };
            held += got;
            assert!(held < READ_BOUND + 4096, "{held} bytes were read");
        }
        assert!(held >= READ_BOUND);
        // Taken, it all comes, and never more than the bound waits.
        let mut out = vec![0u8; 1 << 16];
        let (mut taken, mut ended) = (0, false);
        while !ended || held > taken {
            taken += os.take(conn, &mut out);
            for e in os.poll(Some(Duration::from_millis(10))) {
                match e {
                    Event::Data(_, n) => held += n,
                    Event::Ended(_) => ended = true,
                    _ => {}
                }
            }
            assert!(held - taken < READ_BOUND + 4096);
        }
        writer.join().unwrap();
        assert_eq!(taken, BIG);
    }

    #[test]
    fn a_connection_closed_with_bytes_left_sends_them_first() {
        let (mut os, conn, peer) = connected();
        os.write(conn, &bytes()).unwrap();
        os.close(conn);
        assert!(os.write(conn, b"more").is_err());
        let reader = read_all(peer);
        while os.flush() {
            os.poll(Some(Duration::from_millis(10)));
        }
        assert_eq!(reader.join().unwrap().len(), BIG);
    }

    #[test]
    fn the_os_dropped_sends_what_is_left() {
        let (mut os, conn, peer) = connected();
        os.write(conn, &bytes()).unwrap();
        let reader = read_all(peer);
        drop(os);
        assert_eq!(reader.join().unwrap().len(), BIG);
    }
}
