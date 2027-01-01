//! The host's side of the `core` mod's `os` module (`reference/2027/os.md`), for the runtimes
//! written in Rust: the MIR interpreter and moddil-rt's native build.
//!
//! What the OS brings arrives as **events**, which a runtime's scheduler puts into the channels
//! a program waits on: a connection a listener accepted, bytes a connection received, its end,
//! or a signal. They come from the run's sockets ([`net`]), whose reactors each wait in the OS's
//! own wait for readiness (`mio`: epoll, kqueue, IOCP): a scheduler with no task ready takes a
//! [turn](Os::poll) of the one there is, waiting until the next timer at most, and a runtime
//! with worker threads gives each a reactor of its own ([`net::Net::split`]), which on Linux
//! hands the kernel its connections' reads and writes through an `io_uring`. Handles are
//! numbers, so nothing here knows a program's values; bytes are copied into and out of the
//! program's buffers.
//!
//! The **files** ([`files`]) are a table of open files and the roots paths are resolved at, whose
//! operations can be done without it ([`files::Handle`], [`files::Paths`]), on another thread or
//! by the OS's asynchronous I/O ([`aio`]: `io_uring` on Linux, a completion port on Windows, none
//! on macOS and FreeBSD), while a runtime's task waits without its turn (`os.file.5`). One the
//! OS does so can be cancelled ([`aio::Canceller`]: `IORING_OP_ASYNC_CANCEL`, `CancelIoEx`): its
//! own completion says whether the OS did it or ended it undone, and its bytes and its file are
//! kept until that completion has come (`os.file.cancel.2`, `os.file.cancel.3`). One a thread
//! waits in is ended by interrupting that thread's call ([`interrupt`]: a signal on Unix,
//! `CancelSynchronousIo` on Windows), and says the same.
//!
//! A write never waits for its socket: what the socket cannot take yet waits in the connection,
//! which is then watched for room, and a turn of its reactor writes on once it has some. A
//! program that writes faster than its peer reads is told how much waits ([`Os::unsent`]) and
//! when there is room again ([`Event::Room`]), so that it waits past [`WRITE_BOUND`]. A
//! connection whose program takes its bytes slower than they arrive is left unread past
//! [`READ_BOUND`], until the program has taken half of that. A connection closed with bytes
//! still to write is closed once they are, and the OS dropped at the run's end writes what is
//! left, for [`FLUSH_AT_END`] at most.
//!
//! **Standard output** is held, a buffer a process, and written a block at a time, at each line
//! to a terminal, and before anything goes to standard error ([`write_stdout`],
//! [`flush_stdout`], [`write_stderr`]: `os.stdio.1`, `os.stdio.2`); **standard input** is a
//! connection ([`Os::stdin`], `os.stdio.3`), as the terminal is ([`term`]).

use std::sync::Arc;
use std::time::Duration;

pub mod aio;
pub mod files;
pub mod interrupt;
#[cfg(all(test, any(target_os = "linux", windows)))]
mod interrupt_tests;
pub mod net;
mod out;
mod stdin;
pub mod term;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod win;

pub use out::{
    BLOCK, GONE, Kept, capture, captured, flush_stdout, keep, kept, when_gone, write_stderr,
    write_stdout,
};
pub use stdin::read_when_ready as read_stdin_when_ready;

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

/// How long the OS dropped at a run's end waits, at most, for its connections to take what was
/// written to them.
pub const FLUSH_AT_END: Duration = Duration::from_secs(10);

/// The OS, as one run sees it: its arguments, its files and its sockets.
pub struct Os {
    args: Vec<String>,
    /// The files open (`os.file.1`).
    files: files::Files,
    net: Arc<net::Net>,
}

impl Os {
    /// The OS for a run whose program was given `args` (after its name).
    ///
    /// # Panics
    ///
    /// If the OS gives no wait for readiness.
    pub fn new(args: Vec<String>) -> Os {
        Os::over(args, net::Net::new())
    }

    fn over(args: Vec<String>, net: net::Net) -> Os {
        Os {
            args,
            files: files::Files::default(),
            net: Arc::new(net),
        }
    }

    /// The files the run has open (`os.file.1`).
    pub fn files(&mut self) -> &mut files::Files {
        &mut self.files
    }

    /// The run's sockets and signals, which threads share.
    pub fn net(&self) -> &Arc<net::Net> {
        &self.net
    }

    /// The program's arguments.
    pub fn args(&self) -> &[String] {
        &self.args
    }

    /// The value of the environment's variable `name`, if it has one that is text.
    pub fn env(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }

    /// Listens on `port` of the local machine; its id.
    ///
    /// # Errors
    /// Why the port cannot be listened on.
    pub fn listen(&self, port: u16) -> Result<usize, String> {
        self.net.listen(port)
    }

    /// The terminal as a connection ([`net::Net::terminal`]); its id.
    ///
    /// # Errors
    ///
    /// The OS's message, if the loopback gives no connection.
    pub fn terminal(&self) -> Result<usize, String> {
        self.net.terminal()
    }

    /// The program's handle on standard input ([`net::Net::stdin`]); its id.
    ///
    /// # Errors
    ///
    /// That the run has it open already, or its terminal.
    pub fn stdin(&self) -> Result<usize, String> {
        self.net.stdin()
    }

    /// A task begins to wait for what `id` brings: if that is standard input and it has
    /// nothing to take now, what standard output holds is written first, so what the program
    /// asked is there to answer (`os.stdio.3`).
    pub fn waits(&self, id: usize) {
        self.net.waits(id);
    }

    /// The run has the event that connection `id` has something for it ([`net::Net::brought`]).
    pub fn brought(&self, id: usize) {
        self.net.brought(id);
    }

    /// Copies into `out` what standard input has, no further than its first line feed
    /// ([`net::Net::take_line`]); how many bytes.
    pub fn take_line(&self, id: usize, out: &mut [u8]) -> usize {
        self.net.take_line(id, out)
    }

    /// A connection to `port` at `host`; its id.
    ///
    /// # Errors
    /// Why it cannot be made.
    pub fn connect(&self, host: &str, port: u16) -> Result<usize, String> {
        self.net.connect(host, port, None)
    }

    /// From now on, `id`'s events are wanted: a listener's connections, or a connection's bytes.
    pub fn watch(&self, id: usize) {
        self.net.watch(id);
        self.net.submit();
    }

    /// From now on, signals are wanted: Ctrl-C and termination, and a `stop` line on standard
    /// input.
    pub fn watch_signals(&self) {
        self.net.watch_signals();
    }

    /// Copies up to `out.len()` of the bytes connection `conn` has received into `out`; how many.
    pub fn take(&self, conn: usize, out: &mut [u8]) -> usize {
        let n = self.net.take(conn, out);
        self.net.submit();
        n
    }

    /// Sends `bytes` on connection `conn`, all of them, without waiting ([`net::Net::write`]).
    ///
    /// # Errors
    /// Why they cannot be sent: the connection is closed, or an earlier write failed.
    pub fn write(&self, conn: usize, bytes: &[u8]) -> Result<(), String> {
        let sent = self.net.write(conn, bytes);
        self.net.submit();
        sent
    }

    /// How many bytes written to connection `conn` its socket has not taken yet: past
    /// [`WRITE_BOUND`], a program waits for [`Event::Room`] before it writes on.
    pub fn unsent(&self, conn: usize) -> usize {
        self.net.unsent(conn)
    }

    /// Closes listener or connection `id`; a connection with bytes still to write, once they
    /// are written.
    pub fn close(&self, id: usize) {
        self.net.close(id);
        self.net.submit();
    }

    /// Whether anything watched could still bring an event.
    pub fn waiting(&self) -> bool {
        self.net.waiting()
    }

    /// The events of the run's reactor, waiting up to `wait` (forever if `None`) for one: all
    /// there are, unless a runtime has split the sockets among its workers.
    pub fn poll(&self, wait: Option<Duration>) -> Vec<Event> {
        self.net.turn(0, wait, |events| events)
    }
}

impl Drop for Os {
    /// Writes what waits in the connections, for [`FLUSH_AT_END`] at most: a program that sent
    /// bytes and ended has them sent. What standard output holds is written (`os.stdio.1`).
    fn drop(&mut self) {
        flush_stdout();
        let end = std::time::Instant::now() + FLUSH_AT_END;
        while self.net.flush() && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(1));
        }
        self.net.end_terminal();
        self.net.end_stdin();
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

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    use super::net::Net;
    use super::{Event, Os, READ_BOUND, WRITE_BOUND};

    /// More than a socket's buffers take, so a write cannot all go at once.
    const BIG: usize = 32 << 20;

    fn bytes() -> Vec<u8> {
        (0..BIG).map(|i| (i * 7 % 251) as u8).collect()
    }

    /// An OS with a connection to a peer of the test's own, which reads nothing yet: one
    /// with no worker's reactor, so the connection is the run's; one with a worker's that waits
    /// for readiness; and, where the kernel has them, one with a worker's that waits for
    /// completions.
    fn connected() -> Vec<(Os, usize, std::net::TcpStream)> {
        let mut nets = vec![Net::new()];
        nets.extend(crate::net::tests::each(1));
        nets.into_iter()
            .map(|net| {
                let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                let port = listener.local_addr().unwrap().port();
                let os = Os::over(Vec::new(), net);
                let conn = os.connect("127.0.0.1", port).unwrap();
                let (peer, _) = listener.accept().unwrap();
                (os, conn, peer)
            })
            .collect()
    }

    /// A turn of the reactor the connection is with: the last.
    fn poll(os: &Os, wait: Option<Duration>) -> Vec<Event> {
        let net = os.net();
        net.turn(net.reactors() - 1, wait, |events| events)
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
        for (os, conn, peer) in connected() {
            // Written until the socket has no room, with the peer reading nothing.
            let began = Instant::now();
            let mut chunks = 0;
            while os.unsent(conn) == 0 {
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
            while os.unsent(conn) > 0 {
                poll(&os, Some(Duration::from_millis(10)));
            }
            os.close(conn);
            let got = reader.join().unwrap();
            assert_eq!(got.len(), (chunks << 20) + 3);
            for (k, part) in got.chunks(1 << 20).take(chunks).enumerate() {
                assert!(part == chunk(k), "chunk {k} arrived changed");
            }
            assert_eq!(&got[chunks << 20..], b"end");
        }
    }

    #[test]
    fn a_connection_past_its_bound_says_when_it_has_room_again() {
        for (os, conn, peer) in connected() {
            assert_eq!(os.unsent(conn), 0);
            let mut chunks = 0;
            while os.unsent(conn) <= WRITE_BOUND {
                assert!(chunks < 1024, "the socket took 1 GiB");
                os.write(conn, &chunk(chunks)).unwrap();
                chunks += 1;
            }
            // The peer reads nothing: no room comes, and the OS still waits for it.
            assert!(!poll(&os, Some(Duration::from_millis(20))).contains(&Event::Room(conn)));
            assert!(os.waiting());
            let reader = read_all(peer);
            let began = Instant::now();
            let mut rooms = 0;
            while os.unsent(conn) > 0 {
                assert!(
                    began.elapsed() < Duration::from_secs(60),
                    "nothing was read"
                );
                let events = poll(&os, Some(Duration::from_millis(10)));
                if events.contains(&Event::Room(conn)) {
                    assert!(os.unsent(conn) <= WRITE_BOUND / 2);
                    rooms += 1;
                }
            }
            rooms += poll(&os, Some(Duration::ZERO)).len();
            assert_eq!(rooms, 1, "room is said once");
            assert!(!os.waiting());
            os.close(conn);
            assert_eq!(reader.join().unwrap().len(), chunks << 20);
            assert_eq!(os.unsent(conn), 0);
        }
    }

    #[test]
    fn a_connection_the_program_does_not_take_from_is_left_unread() {
        use std::io::Write;
        for (os, conn, mut peer) in connected() {
            os.watch(conn);
            let writer = std::thread::spawn(move || peer.write_all(&bytes()).unwrap());
            // Nothing is taken: the connection holds its bound, and no more comes.
            let (mut held, mut quiet) = (0, 0);
            let began = Instant::now();
            while quiet < 5 || held < READ_BOUND {
                assert!(
                    began.elapsed() < Duration::from_secs(60),
                    "{held} bytes came"
                );
                let got: usize = poll(&os, Some(Duration::from_millis(20)))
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
            // Taken, it all comes, and never more than the bound waits.
            let mut out = vec![0u8; 1 << 16];
            let (mut taken, mut ended) = (0, false);
            while !ended || held > taken {
                let n = os.take(conn, &mut out);
                taken += n;
                let wait = Duration::from_millis(if n > 0 { 0 } else { 10 });
                for e in poll(&os, Some(wait)) {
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
    }

    #[test]
    fn a_connection_closed_with_bytes_left_sends_them_first() {
        for (os, conn, peer) in connected() {
            os.write(conn, &bytes()).unwrap();
            os.close(conn);
            assert!(os.write(conn, b"more").is_err());
            let reader = read_all(peer);
            while os.unsent(conn) > 0 {
                poll(&os, Some(Duration::from_millis(10)));
            }
            assert_eq!(reader.join().unwrap().len(), BIG);
        }
    }

    #[test]
    fn the_os_dropped_sends_what_is_left() {
        for (os, conn, peer) in connected() {
            os.write(conn, &bytes()).unwrap();
            let reader = read_all(peer);
            drop(os);
            assert_eq!(reader.join().unwrap().len(), BIG);
        }
    }
}
