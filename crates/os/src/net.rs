//! The sockets of a run, and the signals: what the OS brings as [`Event`]s.
//!
//! A [`Net`] has **reactors**, each a wait of its own with the connections that are its. There
//! is the run's, which has the listeners and the signals, and, once a runtime with worker
//! threads [splits](Net::split) it, one a worker, which new connections are then spread over.
//! A [turn](Net::turn) of a reactor waits for its sockets, takes in what they received and
//! sends on what waited for room in them, and gives the events to the caller while it still
//! holds the reactor: so one reactor's events are delivered in the order they came, whichever
//! thread takes its turns. Only the sockets the OS named are touched, and each connection has a
//! lock of its own, so tasks on different threads read and write different connections without
//! waiting for each other.
//!
//! A connection is **moved** to the reactor of the worker whose task reads it
//! ([`Net::settle`]): a runtime that moves a task between its workers has the connection
//! follow, so that what comes for the task wakes the worker that last ran it.
//!
//! A reactor waits in one of two ways:
//!
//! - **For readiness** (`mio`: epoll, kqueue, IOCP): the OS says which sockets can be read or
//!   written, and the turn reads and writes them, a call each. A write goes straight to its
//!   socket when nothing waits before it. The OS says a socket is ready once (`mio` is
//!   edge-triggered), so a connection that was not read as far as it went is queued to be
//!   looked at **again** when what stopped the reading is lifted: it begins to be watched, or
//!   the program has taken enough of what it held ([`READ_BOUND`]). The run's reactor waits so,
//!   everywhere.
//! - **For completions** (Linux's `io_uring`, where the kernel has what [`ring`] needs): the
//!   kernel is handed each connection's receive and send, and says when each is done. What is
//!   handed over is queued, and goes to the kernel in one call with the reactor's wait, or at a
//!   [`Net::submit`]: so a worker that serves many connections between two waits makes one call
//!   for all their reads and writes, where readiness costs one each, and the runtime decides
//!   how long a write may wait for that call. Where the kernel has receives that stay asked
//!   for (6.0), a connection's is asked for once and brings each lot in a buffer of the
//!   ring's, so a connection that waits holds none of its own. It ends at the connection's
//!   bound of bytes held where the kernel counts them (6.17); elsewhere, near the bound, a
//!   connection asks for one lot at a time. A worker wakes another's ring from its own. The workers'
//!   reactors wait so, where they can;
//!   `MODDIL_NET_IO=epoll` in the environment makes them wait for readiness.

use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, RwLock};
use std::time::{Duration, Instant};

use mio::net::{TcpListener, TcpStream};
use mio::{Interest, Poll, Token, Waker};

use crate::{Event, INTERRUPT, READ_BOUND, WRITE_BOUND};

#[cfg(target_os = "linux")]
mod ring;

/// Where there is no `io_uring`: no ring is ever made.
#[cfg(not(target_os = "linux"))]
mod ring {
    use std::time::Duration;

    use super::Lent;

    pub(super) enum Ring {}

    pub(super) const MOST: usize = 0;

    pub(super) const fn again(_: i32) -> bool {
        false
    }

    pub(super) const fn refused(_: i32) -> bool {
        false
    }

    pub(super) const fn more(_: u32) -> bool {
        false
    }

    impl Ring {
        pub(super) fn new() -> Option<Ring> {
            None
        }

        pub(super) fn dirty(&self) -> bool {
            match *self {}
        }

        pub(super) fn submit(&self) {
            match *self {}
        }

        pub(super) fn wait(&self, _: Option<Duration>, _: &mut Vec<(u64, i32, u32)>) -> bool {
            match *self {}
        }

        pub(super) fn stays(&self) -> bool {
            match *self {}
        }

        pub(super) fn refuse(&self) {
            match *self {}
        }

        pub(super) fn receive_on(&self, _: i32, _: u64, _: u32) {
            match *self {}
        }

        pub(super) fn limits(&self) -> bool {
            match *self {}
        }

        pub(super) fn refuse_limit(&self) {
            match *self {}
        }

        pub(super) fn brought(&self, _: i32, _: u32, _: impl FnOnce(&[u8])) {
            match *self {}
        }

        pub(super) fn wake(&self) {
            match *self {}
        }

        pub(super) fn wake_from(&self, _: &Ring) {
            match *self {}
        }

        pub(super) fn receive(&self, _: i32, _: &mut Lent, _: u64) {
            match *self {}
        }

        pub(super) fn cancel(&self, _: u64) {
            match *self {}
        }

        pub(super) fn send(&self, _: i32, _: &mut Lent, _: usize, _: u64) {
            match *self {}
        }
    }
}

use ring::Ring;

/// How many groups of workers' reactors a run may have: one an executor with reactors.
const GROUPS: usize = 256;

/// What wakes a wait for readiness.
const WAKE: Token = Token(usize::MAX);

/// How many bytes a connection asks a ring for at a time; one that gets as many reads on.
const CHUNK: usize = 4096;

/// The most room a connection keeps for what it hands a ring to send, between sends.
const SPARE: usize = 64 << 10;

/// What a ring's completion is of, in the low bit of its `user_data` (the connection's id
/// above it): its receive or its send.
const RECV: u64 = 0;
const SEND: u64 = 1;

const fn data(id: usize, kind: u64) -> u64 {
    (id as u64) << 1 | kind
}

/// `MODDIL_NET_IO=epoll`: no reactor waits for completions.
fn readiness_asked() -> bool {
    std::env::var_os("MODDIL_NET_IO").is_some_and(|v| v == "epoll")
}

#[cfg(unix)]
fn fd(socket: &impl std::os::fd::AsRawFd) -> i32 {
    socket.as_raw_fd()
}

/// No ring is made here, so no socket's number is asked for.
#[cfg(not(unix))]
fn fd<T>(_: &T) -> i32 {
    -1
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Bytes a ring's kernel reads or writes while an operation is under way: lent with the
/// operation, and the connection's again once its completion has come ([`Lent::back`]).
/// Dropped while lent (a run that ends with operations under way), they are left to the kernel
/// and never freed.
struct Lent {
    bytes: Vec<u8>,
    lent: bool,
}

impl Lent {
    const fn new() -> Lent {
        Lent {
            bytes: Vec::new(),
            lent: false,
        }
    }

    /// The bytes, which the kernel does not have.
    fn bytes(&mut self) -> &mut Vec<u8> {
        assert!(!self.lent, "the kernel has them");
        &mut self.bytes
    }

    const fn len(&self) -> usize {
        self.bytes.len()
    }

    /// The completion of the operation they were lent for has come.
    const fn back(&mut self) {
        self.lent = false;
    }
}

impl Drop for Lent {
    fn drop(&mut self) {
        if self.lent {
            std::mem::forget(std::mem::take(&mut self.bytes));
        }
    }
}

struct Listener {
    socket: TcpListener,
    watched: bool,
}

struct Conn {
    stream: TcpStream,
    /// Which reactor its socket is registered with.
    reactor: usize,
    /// What arrived and was not taken yet.
    buf: VecDeque<u8>,
    /// Whether the socket is left unread, `buf` having reached [`READ_BOUND`].
    held: bool,
    /// What was written and the socket has not taken yet, in order.
    out: VecDeque<u8>,
    /// Whether the socket is watched for room as well as for bytes: while `out` is not empty.
    for_room: bool,
    /// Whether more than [`WRITE_BOUND`] has waited unsent, and not yet half that or less:
    /// once it does, [`Event::Room`] says so.
    over: bool,
    /// Why the socket took no more, once it has failed: the next write's error.
    failed: Option<String>,
    /// Closed by the program with bytes still to write: closed once they are.
    closing: bool,
    /// Whether the program waits for its bytes.
    watched: bool,
    ended: bool,
    /// Closed, and out of its reactor.
    gone: bool,
    /// Whether it is counted among those that may still bring an event.
    expected: bool,
    /// Where a ring receives to, while `receiving`, unless the receive stays asked for
    /// (`staying`), which brings each lot in a buffer of the ring's.
    chunk: Lent,
    receiving: bool,
    staying: bool,
    /// How many bytes the receive that stays asked for ends after, where the kernel counts
    /// them: what its bound left room for. 0 where it does not.
    limit: usize,
    /// Whether the receive that stays asked for was cancelled, and its last completion has
    /// not come.
    stopping: bool,
    /// What a ring was handed to send, before `out`, of which `sent` bytes are sent; the rest
    /// is with the kernel while `handing`.
    sending: Lent,
    sent: usize,
    handing: bool,
}

impl Conn {
    fn new(stream: TcpStream, reactor: usize) -> Conn {
        Conn {
            stream,
            reactor,
            buf: VecDeque::new(),
            held: false,
            out: VecDeque::new(),
            for_room: false,
            over: false,
            failed: None,
            closing: false,
            watched: false,
            ended: false,
            gone: false,
            expected: false,
            chunk: Lent::new(),
            receiving: false,
            staying: false,
            limit: 0,
            stopping: false,
            sending: Lent::new(),
            sent: 0,
            handing: false,
        }
    }

    /// How many bytes written to it its socket has not taken.
    fn unsent(&self) -> usize {
        self.out.len() + (self.sending.len() - self.sent)
    }

    /// Whether a ring has an operation of its under way.
    const fn flying(&self) -> bool {
        self.receiving || self.handing
    }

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
        if !self.handing {
            self.sending.bytes().clear();
            self.sent = 0;
        }
        self.failed = Some(why);
        false
    }

    /// Watches the socket for room while bytes wait to be written, and not once none do.
    fn watch_room(&mut self, r: &Reactor, id: usize) {
        let Back::Ready { registry, .. } = &r.back else {
            return;
        };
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

    /// Reads what the socket has, up to [`READ_BOUND`] held: how many bytes.
    fn fill(&mut self) -> usize {
        let mut chunk = [0u8; 4096];
        let mut n = 0;
        self.held = false;
        loop {
            // What the program does not take is left with the OS, whose buffers fill, so the
            // peer is slowed.
            if self.buf.len() >= READ_BOUND {
                self.held = true;
                break;
            }
            match self.stream.read(&mut chunk) {
                Ok(0) => {
                    self.ended = true;
                    break;
                }
                Ok(k) => {
                    self.buf.extend(&chunk[..k]);
                    n += k;
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => {
                    self.ended = true;
                    break;
                }
            }
        }
        n
    }

    /// Asks `ring` for the bytes that come next, unless it is asked already, the program does
    /// not wait for them, or it holds its bound of them.
    fn receive(&mut self, ring: &Ring, id: usize) {
        if self.receiving || self.gone || self.ended || !self.watched {
            return;
        }
        self.held = self.buf.len() >= READ_BOUND;
        if self.held {
            return;
        }
        // Where the kernel ends it at the bound itself, it stays asked for up to there.
        self.limit = if ring.limits() {
            READ_BOUND - self.buf.len()
        } else {
            0
        };
        self.staying = self.limit > 0 || (ring.stays() && self.far_from_bound());
        self.stopping = false;
        if self.staying {
            // No buffer of its own while the ring's serve.
            if self.chunk.len() > 0 {
                *self.chunk.bytes() = Vec::new();
            }
            let limit = u32::try_from(self.limit).unwrap_or(0);
            ring.receive_on(fd(&self.stream), data(id, RECV), limit);
        } else {
            if self.chunk.len() == 0 {
                self.chunk.bytes().resize(CHUNK, 0);
            }
            ring.receive(fd(&self.stream), &mut self.chunk, data(id, RECV));
        }
        self.receiving = true;
    }

    /// Whether it holds so few bytes that a receive that stays asked for cannot take it past
    /// [`READ_BOUND`]: such a receive brings up to [`ring::MOST`] before its turn, and as much
    /// again before a cancellation reaches the kernel. Nearer its bound, a connection asks
    /// for one lot at a time.
    fn far_from_bound(&self) -> bool {
        self.buf.len() + 2 * ring::MOST <= READ_BOUND
    }

    /// Hands `ring` the bytes to send next, unless it has some: the rest of what it was
    /// handed before, or else all that was written since, which changes places with it.
    fn send(&mut self, ring: &Ring, id: usize) {
        if self.handing || self.gone {
            return;
        }
        if self.sent == self.sending.len() {
            let mut spare = std::mem::take(self.sending.bytes());
            spare.clear();
            if spare.capacity() > SPARE {
                spare = Vec::new();
            }
            let out = std::mem::replace(&mut self.out, VecDeque::from(spare));
            *self.sending.bytes() = Vec::from(out);
            self.sent = 0;
        }
        if self.sending.len() > 0 {
            ring.send(
                fd(&self.stream),
                &mut self.sending,
                self.sent,
                data(id, SEND),
            );
            self.handing = true;
        }
    }
}

enum Slot {
    Listener(Arc<Mutex<Listener>>),
    Conn(Arc<Mutex<Conn>>),
    /// The program's handle on standard input (`os.stdio.3`), which [`crate::stdin`] has.
    Stdin,
    Closed,
}

/// A reactor's wait: whoever holds it has the reactor's turn.
enum Wait {
    Ready(Poll, mio::Events),
    /// A ring's completions, as a turn takes them.
    Ring(Vec<(u64, i32, u32)>),
}

/// What a reactor's sockets are registered with, or handed to.
enum Back {
    Ready {
        registry: mio::Registry,
        waker: Waker,
    },
    Ring(Box<Ring>),
}

/// What a turn looks at a handle for.
enum Look {
    /// It was queued to be looked at again.
    Again,
    /// The OS said it could be read, written, or both.
    Ready(bool, bool),
    /// A ring's operation on it is done: which, its result and its flags.
    Done(u64, i32, u32),
}

/// Reactors made together, for one executor's workers: the first's number, and each.
type Group = (usize, Box<[Reactor]>);

/// A wait, and what is registered with it.
struct Reactor {
    turn: Mutex<Wait>,
    back: Back,
    /// The handles to look at again, whatever the OS says of them.
    again: Mutex<Vec<usize>>,
    /// How many connections are registered with it.
    conns: AtomicUsize,
    /// Whether a thread waits in it now.
    attended: AtomicBool,
    /// Whether it was woken since a turn last waited in it: the next turn that would wait
    /// does not. What the OS says of a wake may be taken by a turn that waits for nothing,
    /// another thread's, and the wake is not for that one.
    woken: AtomicBool,
    /// When its last turn ended, in milliseconds since the [`Net`] was made.
    turned: AtomicU64,
}

impl Reactor {
    /// A reactor that waits for completions, if `completions` and the kernel has them, and
    /// else for readiness.
    fn new(completions: bool) -> Reactor {
        let (turn, back) = match completions.then(Ring::new).flatten() {
            Some(ring) => (Wait::Ring(Vec::new()), Back::Ring(Box::new(ring))),
            None => {
                let poll = Poll::new().expect("the OS's wait for readiness");
                let waker = Waker::new(poll.registry(), WAKE).expect("a waker");
                let registry = poll.registry().try_clone().expect("the OS's registry");
                (
                    Wait::Ready(poll, mio::Events::with_capacity(256)),
                    Back::Ready { registry, waker },
                )
            }
        };
        Reactor {
            turn: Mutex::new(turn),
            back,
            again: Mutex::new(Vec::new()),
            conns: AtomicUsize::new(0),
            attended: AtomicBool::new(false),
            woken: AtomicBool::new(false),
            turned: AtomicU64::new(0),
        }
    }

    const fn ring(&self) -> Option<&Ring> {
        match &self.back {
            Back::Ring(ring) => Some(ring),
            Back::Ready { .. } => None,
        }
    }

    /// Ends its wait, under way or the next.
    fn wake(&self) {
        self.wake_from(None);
    }

    /// As [`Reactor::wake`], by the thread whose own reactor is `from`, if it has one: from
    /// ring to ring, where both wait for completions.
    fn wake_from(&self, from: Option<&Reactor>) {
        self.woken.store(true, Ordering::SeqCst);
        match &self.back {
            Back::Ready { waker, .. } => {
                let _ = waker.wake();
            }
            Back::Ring(ring) => match from.and_then(Reactor::ring) {
                Some(from) => ring.wake_from(from),
                None => ring.wake(),
            },
        }
    }

    /// Has `id` looked at in its next turn, which a wait under way ends for.
    fn again(&self, id: usize) {
        lock(&self.again).push(id);
        self.wake();
    }
}

/// A run's sockets and signals.
pub struct Net {
    table: RwLock<Vec<Slot>>,
    /// The run's reactor: the listeners, the signals, and the connections made before the split.
    run: Reactor,
    /// The workers' reactors, a group for each [`Net::split`] and [`Net::more`] in the order
    /// made, each with the number of its first: the groups made come first.
    groups: Box<[OnceLock<Group>]>,
    /// How many workers' reactors there are.
    count: AtomicUsize,
    /// Held while a group is made.
    adding: Mutex<()>,
    /// The reactors new connections are spread over: the first's number, and how many.
    spread: OnceLock<(usize, usize)>,
    /// Whether the workers' reactors wait for completions, where the kernel has them.
    completions: bool,
    /// Which worker's reactor the next connection goes to, when none is preferred.
    next: AtomicUsize,
    signals: Mutex<Option<Receiver<i64>>>,
    /// The terminal's connection (`os.term.1`), once opened.
    terminal: Mutex<Option<usize>>,
    /// The program's handle on standard input (`os.stdio.3`), while it is open: its id, and
    /// whether it is counted among the handles that may still bring an event.
    stdin: Mutex<Option<(usize, bool)>>,
    /// How many handles may still bring an event: the listeners watched, and the connections
    /// watched and not ended, or waiting for room.
    expecting: AtomicUsize,
    began: Instant,
}

impl Default for Net {
    fn default() -> Net {
        Net::new()
    }
}

impl Net {
    /// A run's sockets, with one reactor.
    ///
    /// # Panics
    ///
    /// If the OS gives no wait for readiness.
    pub fn new() -> Net {
        Net::waiting_for(!readiness_asked())
    }

    /// Sockets whose workers' reactors wait for completions, if `completions` and the kernel
    /// has them.
    pub(crate) fn waiting_for(completions: bool) -> Net {
        Net {
            table: RwLock::new(Vec::new()),
            run: Reactor::new(false),
            groups: (0..GROUPS).map(|_| OnceLock::new()).collect(),
            count: AtomicUsize::new(0),
            adding: Mutex::new(()),
            spread: OnceLock::new(),
            completions,
            next: AtomicUsize::new(0),
            signals: Mutex::new(None),
            terminal: Mutex::new(None),
            stdin: Mutex::new(None),
            expecting: AtomicUsize::new(0),
            began: Instant::now(),
        }
    }

    /// Whether its workers' reactors wait for completions.
    #[cfg(test)]
    pub(crate) fn completes(&self) -> bool {
        self.reactors() > 1 && self.reactor(1).ring().is_some()
    }

    /// Whether its workers' reactors' receives stay asked for.
    #[cfg(test)]
    pub(crate) fn stays(&self) -> bool {
        self.completes() && self.reactor(1).ring().is_some_and(Ring::stays)
    }

    /// From now on there are `n` more reactors, for a runtime's workers that take any task:
    /// new connections are spread over them. The number of the first, which the others
    /// follow. Once: a second split makes none, and gives the first's again.
    pub fn split(&self, n: usize) -> usize {
        if let Some(&(first, _)) = self.spread.get() {
            return first;
        }
        let first = self.more(n);
        if first == 0 {
            return 0;
        }
        self.spread.get_or_init(|| (first, n)).0
    }

    /// From now on there are `n` more reactors, for workers of a runtime that are given
    /// their tasks (an executor of its own): a connection comes to one when a task of its
    /// worker reads it ([`Net::settle`]). The number of the first, which the others follow; 0
    /// if there are none (`n` is 0, or there are as many groups as there can be).
    pub fn more(&self, n: usize) -> usize {
        let _held = lock(&self.adding);
        let first = self.reactors();
        let Some(group) = self.groups.iter().find(|g| g.get().is_none()) else {
            return 0;
        };
        if n == 0 {
            return 0;
        }
        let made = (0..n).map(|_| Reactor::new(self.completions)).collect();
        let _ = group.set((first, made));
        self.count.fetch_add(n, Ordering::AcqRel);
        first
    }

    /// How many reactors there are: the run's (0), and the workers'.
    pub fn reactors(&self) -> usize {
        1 + self.count.load(Ordering::Acquire)
    }

    fn reactor(&self, k: usize) -> &Reactor {
        if k == 0 {
            return &self.run;
        }
        for group in &self.groups {
            let Some((first, reactors)) = group.get() else {
                break;
            };
            if let Some(r) = k.checked_sub(*first).and_then(|i| reactors.get(i)) {
                return r;
            }
        }
        &self.run
    }

    fn slot(&self, id: usize) -> Option<Arc<Mutex<Conn>>> {
        match self
            .table
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
        {
            Some(Slot::Conn(c)) => Some(c.clone()),
            _ => None,
        }
    }

    fn add(&self, slot: impl FnOnce(usize) -> Result<Slot, String>) -> Result<usize, String> {
        let mut table = self.table.write().unwrap_or_else(PoisonError::into_inner);
        let id = table.len();
        table.push(slot(id)?);
        Ok(id)
    }

    /// Counts `c` among the handles that may still bring an event, or no longer.
    fn expect(&self, c: &mut Conn) {
        let now = !c.gone && ((c.watched && !c.ended) || c.over);
        if now != c.expected {
            c.expected = now;
            if now {
                self.expecting.fetch_add(1, Ordering::AcqRel);
            } else {
                self.expecting.fetch_sub(1, Ordering::AcqRel);
            }
        }
    }

    /// Listens on `port` of the local machine; its id.
    ///
    /// # Errors
    /// Why the port cannot be listened on.
    pub fn listen(&self, port: u16) -> Result<usize, String> {
        let socket = std::net::TcpListener::bind(("127.0.0.1", port)).map_err(|e| e.to_string())?;
        socket.set_nonblocking(true).map_err(|e| e.to_string())?;
        let mut socket = TcpListener::from_std(socket);
        self.add(|id| {
            // The run's reactor waits for readiness.
            if let Back::Ready { registry, .. } = &self.run.back {
                registry
                    .register(&mut socket, Token(id), Interest::READABLE)
                    .map_err(|e| e.to_string())?;
            }
            Ok(Slot::Listener(Arc::new(Mutex::new(Listener {
                socket,
                watched: false,
            }))))
        })
    }

    /// The port listener `id` listens on (the one the OS chose, for port 0).
    pub fn port(&self, id: usize) -> Option<u16> {
        match self
            .table
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
        {
            Some(Slot::Listener(l)) => lock(l).socket.local_addr().ok().map(|a| a.port()),
            _ => None,
        }
    }

    /// A connection to `port` at `host`, on reactor `prefer` if that is a worker's; its id.
    ///
    /// # Errors
    /// Why it cannot be made.
    pub fn connect(&self, host: &str, port: u16, prefer: Option<usize>) -> Result<usize, String> {
        let stream = std::net::TcpStream::connect((host, port)).map_err(|e| e.to_string())?;
        stream.set_nonblocking(true).map_err(|e| e.to_string())?;
        self.add_conn(TcpStream::from_std(stream), prefer)
    }

    /// The terminal (`os.term.1`), as a connection: what standard input brings arrives on it,
    /// and what is sent to it is written to standard output; its id.
    ///
    /// # Errors
    ///
    /// The OS's message, if the loopback gives no connection.
    pub fn terminal(&self) -> Result<usize, String> {
        let stream = crate::term::open().map_err(|e| e.to_string())?;
        stream.set_nonblocking(true).map_err(|e| e.to_string())?;
        let id = self.add_conn(TcpStream::from_std(stream), None)?;
        *lock(&self.terminal) = Some(id);
        Ok(id)
    }

    /// The program's handle on standard input (`os.stdio.3`); its id. Watched, it brings
    /// [`Event::Data`] each time a [`Net::take`] has something to give, and [`Event::Ended`]
    /// once standard input has ended and what was read is taken.
    ///
    /// # Errors
    ///
    /// That the run has it open already, or its terminal, which reads standard input too.
    pub fn stdin(self: &Arc<Net>) -> Result<usize, String> {
        let mut stdin = lock(&self.stdin);
        let net = Arc::downgrade(self);
        let wake = Box::new(move || {
            if let Some(net) = net.upgrade() {
                net.wake(0);
            }
        });
        if stdin.is_some() || lock(&self.terminal).is_some() || !crate::stdin::open(wake) {
            return Err("standard input has a reader".to_string());
        }
        let id = self.add(|_| Ok(Slot::Stdin))?;
        *stdin = Some((id, false));
        Ok(id)
    }

    /// Copies into `out` what standard input has, as [`Net::take`] does for its handle `id`,
    /// but no further than its first line feed; how many bytes. Nothing, for another handle.
    pub fn take_line(&self, id: usize, out: &mut [u8]) -> usize {
        match *lock(&self.stdin) {
            Some((s, _)) if s == id => crate::stdin::take(out, Some(b'\n')),
            _ => 0,
        }
    }

    /// A task begins to wait for what `id` brings ([`crate::Os::waits`]).
    pub(crate) fn waits(&self, id: usize) {
        if matches!(*lock(&self.stdin), Some((s, _)) if s == id) {
            crate::stdin::before_wait();
        }
    }

    /// The run has the event that connection `id` has something for it: of standard input,
    /// its token.
    pub(crate) fn brought(&self, id: usize) {
        if matches!(*lock(&self.stdin), Some((s, _)) if s == id) {
            crate::stdin::delivered();
        }
    }

    /// Closes the program's handle on standard input, if it is open: for the end of a run.
    pub(crate) fn end_stdin(&self) {
        let id = lock(&self.stdin).map(|(id, _)| id);
        if let Some(id) = id {
            self.close(id);
        }
    }

    /// Ends the terminal, if it was opened: what the program sent it is on standard output,
    /// and the terminal is as it was found, when this returns. For the end of a run, once
    /// the connections have sent what they held.
    pub(crate) fn end_terminal(&self) {
        let Some(id) = lock(&self.terminal).take() else {
            return;
        };
        self.close(id);
        self.submit();
        crate::term::end();
    }

    fn add_conn(&self, mut stream: TcpStream, prefer: Option<usize>) -> Result<usize, String> {
        let _ = stream.set_nodelay(true);
        let reactor = match (prefer, self.spread.get()) {
            (Some(k), _) if (1..self.reactors()).contains(&k) => k,
            (_, Some(&(first, n))) => first + self.next.fetch_add(1, Ordering::Relaxed) % n,
            _ => 0,
        };
        let r = self.reactor(reactor);
        let id = self.add(|id| {
            // A ring is asked for its bytes once it is watched.
            if let Back::Ready { registry, .. } = &r.back {
                registry
                    .register(&mut stream, Token(id), Interest::READABLE)
                    .map_err(|e| e.to_string())?;
            }
            Ok(Slot::Conn(Arc::new(Mutex::new(Conn::new(stream, reactor)))))
        })?;
        r.conns.fetch_add(1, Ordering::AcqRel);
        Ok(id)
    }

    /// Moves connection `conn` to worker reactor `k`, unless it is there: from now on its bytes
    /// come in that reactor's turns, and what it writes waits for room there. Called by the
    /// thread whose reactor `k` is, for a connection its task reads.
    ///
    /// Where reactors wait for completions, a receive the kernel was handed for the
    /// connection is cancelled, and it is asked for again of `k`'s ring when that one's
    /// completion has come in a turn of the reactor it was on: with the bytes, if they came
    /// first. A send under way ends where it is, and what follows goes to `k`'s. The result is
    /// then the reactor left, a turn of which brings the move about at once
    /// ([`Net::try_turn`]); left alone, its next turn does.
    pub fn settle(&self, conn: usize, k: usize) -> Option<usize> {
        let c = self.slot(conn)?;
        self.settled(conn, &mut lock(&c), k)
    }

    fn settled(&self, conn: usize, c: &mut Conn, k: usize) -> Option<usize> {
        if c.reactor == k || k == 0 || k >= self.reactors() || c.gone || c.closing {
            return None;
        }
        let was = c.reactor;
        let (from, to) = (self.reactor(was), self.reactor(k));
        let mut under_way = None;
        match (&from.back, &to.back) {
            (Back::Ready { registry: old, .. }, Back::Ready { registry: new, .. }) => {
                let interest = if c.for_room {
                    Interest::READABLE | Interest::WRITABLE
                } else {
                    Interest::READABLE
                };
                let _ = old.deregister(&mut c.stream);
                if new.register(&mut c.stream, Token(conn), interest).is_err() {
                    // It stays where it was.
                    let _ = old.register(&mut c.stream, Token(conn), interest);
                    from.again(conn);
                    return None;
                }
            }
            (Back::Ready { registry: old, .. }, Back::Ring(_)) => {
                let _ = old.deregister(&mut c.stream);
                c.for_room = false;
            }
            (Back::Ring(ring), Back::Ring(_)) => {
                if c.receiving {
                    ring.cancel(data(conn, RECV));
                    ring.submit();
                    under_way = Some(was);
                }
            }
            // The workers' reactors wait alike, and the run's for readiness.
            (Back::Ring(_), Back::Ready { .. }) => return None,
        }
        from.conns.fetch_sub(1, Ordering::AcqRel);
        to.conns.fetch_add(1, Ordering::AcqRel);
        c.reactor = k;
        match to.ring() {
            Some(ring) => {
                c.receive(ring, conn);
                c.send(ring, conn);
            }
            // What its socket had before it was registered is seen only so.
            None => to.again(conn),
        }
        under_way
    }

    /// Which reactor connection `conn` is with.
    pub fn reactor_of(&self, conn: usize) -> Option<usize> {
        self.slot(conn).map(|c| lock(&c).reactor)
    }

    /// From now on, `id`'s events are wanted: a listener's connections, or a connection's bytes.
    pub fn watch(&self, id: usize) {
        let table = self.table.read().unwrap_or_else(PoisonError::into_inner);
        match table.get(id) {
            Some(Slot::Listener(l)) => {
                let mut l = lock(l);
                if !l.watched {
                    l.watched = true;
                    self.expecting.fetch_add(1, Ordering::AcqRel);
                }
                drop(l);
                // What came before it was watched is seen only so.
                self.run.again(id);
            }
            Some(Slot::Stdin) => {
                if let Some((_, counted)) = &mut *lock(&self.stdin)
                    && !std::mem::replace(counted, true)
                {
                    self.expecting.fetch_add(1, Ordering::AcqRel);
                }
                // What it was told before this watch, it is told again.
                crate::stdin::rewatch();
            }
            Some(Slot::Conn(c)) => {
                let mut c = lock(c);
                c.watched = true;
                self.expect(&mut c);
                let r = self.reactor(c.reactor);
                match r.ring() {
                    Some(ring) => c.receive(ring, id),
                    None => {
                        drop(c);
                        r.again(id);
                    }
                }
            }
            _ => {}
        }
    }

    /// From now on, signals are wanted: Ctrl-C and termination, and a `stop` line on standard
    /// input.
    pub fn watch_signals(self: &Arc<Net>) {
        let mut signals = lock(&self.signals);
        if signals.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let (ctrl, net) = (tx.clone(), Arc::downgrade(self));
        // Only one handler can be set per process; a second run in it shares the first's.
        let _ = ctrlc::set_handler(move || {
            let _ = ctrl.send(INTERRUPT);
            if let Some(net) = net.upgrade() {
                net.wake(0);
            }
        });
        // Standard input's lines, while no terminal is open (`os.term.1`).
        let net = Arc::downgrade(self);
        crate::stdin::on_lines(Box::new(move |line| {
            if line.trim() != "stop" {
                return true;
            }
            let Some(net) = net.upgrade() else {
                return false;
            };
            if tx.send(INTERRUPT).is_err() {
                return false;
            }
            net.wake(0);
            true
        }));
        *signals = Some(rx);
        self.expecting.fetch_add(1, Ordering::AcqRel);
    }

    /// Copies up to `out.len()` of the bytes connection `conn` has received into `out`; how many.
    pub fn take(&self, conn: usize, out: &mut [u8]) -> usize {
        self.take_on(conn, out, None).0
    }

    /// As [`Net::take`], by a task of the worker whose reactor is `here`, where the connection
    /// is first [moved](Net::settle): with how many bytes, what that gave.
    pub fn take_on(
        &self,
        conn: usize,
        out: &mut [u8],
        here: Option<usize>,
    ) -> (usize, Option<usize>) {
        let Some(c) = self.slot(conn) else {
            let stdin = matches!(*lock(&self.stdin), Some((s, _)) if s == conn);
            let n = if stdin {
                crate::stdin::take(out, None)
            } else {
                0
            };
            return (n, None);
        };
        let mut c = lock(&c);
        let left = here.and_then(|k| self.settled(conn, &mut c, k));
        let n = out.len().min(c.buf.len());
        let (a, b) = c.buf.as_slices();
        let k = n.min(a.len());
        out[..k].copy_from_slice(&a[..k]);
        out[k..n].copy_from_slice(&b[..n - k]);
        c.buf.drain(..n);
        // Read on: nothing new makes the socket ready, so its reactor is told.
        if c.held && c.buf.len() <= READ_BOUND / 2 {
            let r = self.reactor(c.reactor);
            match r.ring() {
                Some(ring) => c.receive(ring, conn),
                None => {
                    c.held = false;
                    drop(c);
                    r.again(conn);
                }
            }
        }
        (n, left)
    }

    /// Sends `bytes` on connection `conn`, all of them, without waiting: what its socket cannot
    /// take yet waits in the connection, after what waited before, for a turn to write. On a
    /// reactor that waits for completions they are sent at its next wait, or at a
    /// [`Net::submit`].
    ///
    /// # Errors
    /// Why they cannot be sent: the connection is closed, or an earlier write failed.
    pub fn write(&self, conn: usize, bytes: &[u8]) -> Result<(), String> {
        let Some(c) = self.slot(conn) else {
            return Err("not a connection".to_string());
        };
        let mut c = lock(&c);
        if c.closing || c.gone {
            return Err("the connection is closed".to_string());
        }
        if let Some(why) = &c.failed {
            return Err(why.clone());
        }
        let r = self.reactor(c.reactor);
        if let Some(ring) = r.ring() {
            c.out.extend(bytes);
            c.send(ring, conn);
        } else {
            // Straight to the socket, when nothing waits before them.
            let mut bytes = bytes;
            if c.out.is_empty() {
                loop {
                    match c.stream.write(bytes) {
                        Ok(0) if !bytes.is_empty() => {
                            c.fail("the connection takes no more".to_string());
                            return Err(c.failed.clone().unwrap_or_default());
                        }
                        Ok(n) => {
                            bytes = &bytes[n..];
                            if bytes.is_empty() {
                                return Ok(());
                            }
                        }
                        Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                        Err(e) if e.kind() == ErrorKind::Interrupted => {}
                        Err(e) => {
                            c.fail(e.to_string());
                            return Err(c.failed.clone().unwrap_or_default());
                        }
                    }
                }
            }
            c.out.extend(bytes);
            if !c.flush() {
                return Err(c.failed.clone().unwrap_or_default());
            }
            c.watch_room(r, conn);
        }
        c.over |= c.unsent() > WRITE_BOUND;
        self.expect(&mut c);
        Ok(())
    }

    /// How many bytes written to connection `conn` its socket has not taken yet: past
    /// [`WRITE_BOUND`], a program waits for [`Event::Room`] before it writes on.
    pub fn unsent(&self, conn: usize) -> usize {
        self.slot(conn).map_or(0, |c| lock(&c).unsent())
    }

    /// Closes listener or connection `id`; a connection with bytes still to write, once a turn
    /// has written them.
    pub fn close(&self, id: usize) {
        let slot = {
            let table = self.table.read().unwrap_or_else(PoisonError::into_inner);
            match table.get(id) {
                Some(Slot::Listener(l)) => Slot::Listener(l.clone()),
                Some(Slot::Conn(c)) => Slot::Conn(c.clone()),
                Some(Slot::Stdin) => Slot::Stdin,
                _ => return,
            }
        };
        match slot {
            Slot::Stdin => {
                crate::stdin::close();
                if let Some((_, true)) = lock(&self.stdin).take() {
                    self.expecting.fetch_sub(1, Ordering::AcqRel);
                }
            }
            Slot::Conn(c) => {
                let mut c = lock(&c);
                if c.gone {
                    return;
                }
                c.watched = false;
                let r = self.reactor(c.reactor);
                let left = match r.ring() {
                    Some(ring) => {
                        c.send(ring, id);
                        c.unsent() > 0
                    }
                    None => c.flush() && !c.out.is_empty(),
                };
                if left {
                    c.closing = true;
                    c.watch_room(r, id);
                    self.expect(&mut c);
                    return;
                }
                self.shut(&mut c);
                // With a ring's operation under way, it is kept until that is done.
                if c.flying() {
                    return;
                }
            }
            Slot::Listener(l) => {
                let mut l = lock(&l);
                if let Back::Ready { registry, .. } = &self.run.back {
                    let _ = registry.deregister(&mut l.socket);
                }
                if std::mem::take(&mut l.watched) {
                    self.expecting.fetch_sub(1, Ordering::AcqRel);
                }
            }
            Slot::Closed => {}
        }
        self.forget(id);
    }

    /// Shuts connection `c`'s socket and takes it out of its reactor. What a ring has under
    /// way for it ends at once.
    fn shut(&self, c: &mut Conn) {
        let r = self.reactor(c.reactor);
        let _ = c.stream.shutdown(std::net::Shutdown::Both);
        if let Back::Ready { registry, .. } = &r.back {
            let _ = registry.deregister(&mut c.stream);
        }
        r.conns.fetch_sub(1, Ordering::AcqRel);
        c.gone = true;
        c.over = false;
        self.expect(c);
    }

    fn forget(&self, id: usize) {
        if let Some(s) = self
            .table
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(id)
        {
            *s = Slot::Closed;
        }
    }

    /// Whether anything watched could still bring an event.
    pub fn waiting(&self) -> bool {
        self.expecting.load(Ordering::Acquire) > 0
    }

    /// Wakes reactor `k`'s wait, under way or the next.
    pub fn wake(&self, k: usize) {
        self.reactor(k).wake();
    }

    /// As [`Net::wake`], by the thread whose own reactor is `from` (a worker's, and not the
    /// run's): where both wait for completions the wake goes from ring to ring, with what
    /// that thread's tasks left for the kernel.
    pub fn wake_from(&self, k: usize, from: Option<usize>) {
        let from = from
            .filter(|&f| f != 0 && f != k && f < self.reactors())
            .map(|f| self.reactor(f));
        self.reactor(k).wake_from(from);
    }

    /// Hands the kernel what the reactors that wait for completions were given since their
    /// last waits: the writes, and the connections to receive for. A thread that will not take
    /// a turn of a reactor soon calls it after what it did.
    pub fn submit(&self) {
        for k in 0..self.reactors() {
            if let Some(ring) = self.reactor(k).ring() {
                ring.submit();
            }
        }
    }

    /// As [`Net::submit`], but for reactor `k`, whose turn the caller is about to take: its
    /// wait hands over what is its.
    pub fn submit_but(&self, k: usize) {
        for other in (0..self.reactors()).filter(|&other| other != k) {
            if let Some(ring) = self.reactor(other).ring() {
                ring.submit();
            }
        }
    }

    /// Whether a [`Net::submit`] would hand the kernel anything.
    pub fn unsubmitted(&self) -> bool {
        (0..self.reactors()).any(|k| self.reactor(k).ring().is_some_and(Ring::dirty))
    }

    /// Whether reactor `k` has connections that no thread waits for, and has had no turn for
    /// `age`: what a runtime's watch looks for, to take a turn of it.
    pub fn stale(&self, k: usize, age: Duration) -> bool {
        let r = self.reactor(k);
        r.conns.load(Ordering::Acquire) > 0
            && !r.attended.load(Ordering::Acquire)
            && self.now().saturating_sub(r.turned.load(Ordering::Acquire))
                >= u64::try_from(age.as_millis()).unwrap_or(u64::MAX)
    }

    /// Whether reactor `k` has connections.
    pub fn busy(&self, k: usize) -> bool {
        self.reactor(k).conns.load(Ordering::Acquire) > 0
    }

    fn now(&self) -> u64 {
        u64::try_from(self.began.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// A turn of reactor `k`: waits up to `wait` (forever if `None`) for a socket of its, a
    /// signal (the run's reactor), a handle to look at again or a [wake](Net::wake); then
    /// `then` is given the events, with the reactor still held. A thread that holds the turn of
    /// one reactor asks for no other's.
    pub fn turn<R>(
        &self,
        k: usize,
        wait: Option<Duration>,
        then: impl FnOnce(Vec<Event>) -> R,
    ) -> R {
        let r = self.reactor(k);
        let mut turn = lock(&r.turn);
        self.turned(k, r, &mut turn, wait, then)
    }

    /// A turn of reactor `k` that waits for nothing, unless a thread has its turn: whether it
    /// was taken.
    pub fn try_turn(&self, k: usize, then: impl FnOnce(Vec<Event>)) -> bool {
        let r = self.reactor(k);
        let Ok(mut turn) = r.turn.try_lock() else {
            return false;
        };
        self.turned(k, r, &mut turn, Some(Duration::ZERO), then);
        true
    }

    fn turned<R>(
        &self,
        k: usize,
        r: &Reactor,
        turn: &mut Wait,
        wait: Option<Duration>,
        then: impl FnOnce(Vec<Event>) -> R,
    ) -> R {
        let mut out = Vec::new();
        // The connections that expect nothing more once these events are delivered: counted
        // until then, so that a runtime which finds every task waiting, with an event on its
        // way, still sees the OS has something for it.
        let mut settled = Vec::new();
        // Standard input, likewise, once its end is among the events.
        let mut stdin_settled = false;
        let waits = wait != Some(Duration::ZERO);
        loop {
            // Woken since its last wait: this one is for nothing, and the caller looks again.
            let mut woken = waits && r.woken.swap(false, Ordering::SeqCst);
            let wait = if woken { Some(Duration::ZERO) } else { wait };
            r.attended.store(true, Ordering::Release);
            // What the OS named: the sockets ready, or the operations done.
            let mut named: Vec<(usize, Look)> = Vec::new();
            // Whether to wait on if nothing comes of this: a wait with no limit that ended
            // for completions alone (a send's, which is no event), and not for a wake.
            let mut on = false;
            match turn {
                Wait::Ready(poll, events) => {
                    let _ = poll.poll(events, wait);
                    for e in events.iter() {
                        if e.token() != WAKE {
                            let hup = e.is_error() || e.is_read_closed() || e.is_write_closed();
                            let look = Look::Ready(e.is_readable() || hup, e.is_writable() || hup);
                            named.push((e.token().0, look));
                        }
                    }
                }
                Wait::Ring(done) => {
                    woken |= r.ring().is_some_and(|ring| ring.wait(wait, done));
                    on = wait.is_none() && !done.is_empty();
                    for (d, res, flags) in done.drain(..) {
                        named.push(((d >> 1) as usize, Look::Done(d & 1, res, flags)));
                    }
                }
            }
            r.attended.store(false, Ordering::Release);
            // A wake during the wait is this turn's, which returns for it.
            woken |= waits && r.woken.swap(false, Ordering::SeqCst);
            // First what was queued to be looked at, whatever the OS says of it.
            let again = std::mem::take(&mut *lock(&r.again));
            on &= !woken && again.is_empty();
            let looks = again.into_iter().map(|id| (id, Look::Again)).chain(named);
            if k == 0
                && let Some(rx) = &*lock(&self.signals)
            {
                while let Ok(s) = rx.try_recv() {
                    out.push(Event::Signal(s));
                }
            }
            if k == 0
                && let Some((id, counted)) = &mut *lock(&self.stdin)
            {
                let (token, ended) = crate::stdin::events();
                if token {
                    out.push(Event::Data(*id, 1));
                }
                if ended {
                    out.push(Event::Ended(*id));
                    // Nothing more comes of it, once the run has this.
                    stdin_settled |= std::mem::take(counted);
                }
            }
            for (id, look) in looks {
                let slot = {
                    let table = self.table.read().unwrap_or_else(PoisonError::into_inner);
                    match table.get(id) {
                        Some(Slot::Listener(l)) => Slot::Listener(l.clone()),
                        Some(Slot::Conn(c)) => Slot::Conn(c.clone()),
                        _ => continue,
                    }
                };
                match slot {
                    Slot::Listener(l) => self.accept(id, &l, &mut out),
                    Slot::Conn(conn) => {
                        let mut c = lock(&conn);
                        let events = out.len();
                        // The reactor it is with now: what this one says of a connection
                        // that has moved on is done there ([`Net::settle`]).
                        let its = self.reactor(c.reactor);
                        let closed = match (its.ring(), look) {
                            (Some(ring), Look::Done(kind, res, flags)) => {
                                // The buffers are those of the ring whose turn this is.
                                let here = r.ring().unwrap_or(ring);
                                self.done((here, ring), id, &mut c, (kind, res, flags), &mut out)
                            }
                            (Some(ring), _) => {
                                c.receive(ring, id);
                                c.send(ring, id);
                                false
                            }
                            (None, Look::Ready(readable, writable)) => {
                                self.serve(its, id, &mut c, readable, writable, &mut out)
                            }
                            (None, Look::Again) => {
                                self.serve(its, id, &mut c, true, true, &mut out)
                            }
                            (None, Look::Done(..)) => false,
                        };
                        if closed {
                            drop(c);
                            self.forget(id);
                        } else if out.len() > events {
                            drop(c);
                            settled.push(conn);
                        } else {
                            self.expect(&mut c);
                        }
                    }
                    Slot::Closed | Slot::Stdin => {}
                }
            }
            if !(on && out.is_empty()) {
                break;
            }
        }
        r.turned.store(self.now(), Ordering::Release);
        let result = then(out);
        for c in settled {
            self.expect(&mut lock(&c));
        }
        if stdin_settled {
            self.expecting.fetch_sub(1, Ordering::AcqRel);
        }
        result
    }

    /// Accepts what listener `l` has, if it is watched.
    fn accept(&self, id: usize, l: &Mutex<Listener>, out: &mut Vec<Event>) {
        let l = lock(l);
        if !l.watched {
            return;
        }
        let mut accepted = Vec::new();
        while let Ok((stream, _)) = l.socket.accept() {
            accepted.push(stream);
        }
        drop(l);
        for stream in accepted {
            if let Ok(conn) = self.add_conn(stream, None) {
                out.push(Event::Accepted(id, conn));
            }
        }
    }

    /// What a turn does for connection `c` of a reactor that waits for readiness: writes what
    /// waited for room, reads what came. Whether it is closed now. The caller counts it again
    /// ([`Net::expect`]), once its events are delivered.
    fn serve(
        &self,
        r: &Reactor,
        id: usize,
        c: &mut Conn,
        readable: bool,
        writable: bool,
        out: &mut Vec<Event>,
    ) -> bool {
        if c.gone {
            return false;
        }
        if writable && (!c.out.is_empty() || c.over) {
            c.flush();
            // Room again, or nothing left to wait for (a write that failed).
            if c.over && c.out.len() <= WRITE_BOUND / 2 {
                c.over = false;
                out.push(Event::Room(id));
            }
            if c.closing && c.out.is_empty() {
                self.shut(c);
                return true;
            }
            c.watch_room(r, id);
        }
        if readable && c.watched && !c.ended {
            let n = c.fill();
            if n > 0 {
                out.push(Event::Data(id, n));
            }
            if c.ended {
                out.push(Event::Ended(id));
            }
        }
        false
    }

    /// A ring's operation `kind` for connection `c` is done, with `res` and `flags`: the bytes
    /// received or sent, or an error (negative). `here` is the ring whose completion it is,
    /// and `ring` the one the connection is with, which what follows is asked of. Whether the
    /// connection is closed and nothing of its is under way any more.
    fn done(
        &self,
        (here, ring): (&Ring, &Ring),
        id: usize,
        c: &mut Conn,
        (kind, res, flags): (u64, i32, u32),
        out: &mut Vec<Event>,
    ) -> bool {
        let n = usize::try_from(res).unwrap_or(0);
        if kind == RECV {
            let staying = c.staying;
            // One that stays asked for is under way until a completion says no more come.
            let on = staying && ring::more(flags);
            if !staying {
                c.chunk.back();
            } else if !on && ring::refused(res) {
                // A kernel with no such receive: asked for below as one it has.
                if c.limit > 0 {
                    here.refuse_limit();
                } else {
                    here.refuse();
                }
            }
            c.receiving = on;
            // What comes for a connection the program has closed is dropped.
            let wanted = !c.gone && c.watched;
            let mut got = 0;
            if staying {
                here.brought(res, flags, |bytes| {
                    if wanted {
                        c.buf.extend(bytes);
                        got = bytes.len();
                    }
                });
                // Near its bound of bytes held: it is ended, and one lot at a time asked for.
                if on && c.limit == 0 && !c.stopping && !c.far_from_bound() {
                    c.stopping = true;
                    here.cancel(data(id, RECV));
                }
            }
            if wanted && !ring::again(res) && !(staying && ring::refused(res)) {
                if staying {
                    // Nothing brought and no more to come is the end, unless it is the
                    // kernel's word that the bytes it was to end after have come.
                    c.ended = n == 0 && !(c.limit > 0 && c.buf.len() >= READ_BOUND);
                } else if n > 0 {
                    let chunk = c.chunk.bytes().as_slice();
                    let all = n == chunk.len();
                    c.buf.extend(&chunk[..n]);
                    got = n;
                    // As much as was asked for: there may be more.
                    if all {
                        got += c.fill();
                    }
                } else {
                    c.ended = true;
                }
                if got > 0 {
                    out.push(Event::Data(id, got));
                }
                if c.ended {
                    out.push(Event::Ended(id));
                }
            }
            c.receive(ring, id);
        } else {
            debug_assert_eq!(kind, SEND);
            c.sending.back();
            c.handing = false;
            if !c.gone {
                if n > 0 {
                    c.sent += n;
                } else if !ring::again(res) {
                    c.fail(if res == 0 {
                        "the connection takes no more".to_string()
                    } else {
                        std::io::Error::from_raw_os_error(-res).to_string()
                    });
                }
                c.send(ring, id);
                // Room again, or nothing left to wait for (a write that failed).
                if c.over && c.unsent() <= WRITE_BOUND / 2 {
                    c.over = false;
                    out.push(Event::Room(id));
                }
                if c.closing && c.unsent() == 0 {
                    self.shut(c);
                }
            }
        }
        c.gone && !c.flying()
    }

    /// Writes what waits in every connection, as far as each socket takes it: whether any is
    /// left. For a run's end, when no reactor has turns any more.
    pub fn flush(&self) -> bool {
        // What a ring has is moved on by a turn of it, whose events nobody waits for.
        for k in 0..self.reactors() {
            if self.reactor(k).ring().is_some() {
                self.try_turn(k, |_| {});
            }
        }
        let conns: Vec<(usize, Arc<Mutex<Conn>>)> = self
            .table
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .enumerate()
            .filter_map(|(id, s)| match s {
                Slot::Conn(c) => Some((id, c.clone())),
                _ => None,
            })
            .collect();
        let mut left = false;
        for (id, c) in conns {
            let mut c = lock(&c);
            if c.gone || c.unsent() == 0 {
                continue;
            }
            if self.reactor(c.reactor).ring().is_none() {
                c.flush();
                if c.closing && c.out.is_empty() {
                    self.shut(&mut c);
                    drop(c);
                    self.forget(id);
                    continue;
                }
            }
            left |= c.unsent() > 0;
        }
        left
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The events reactor `k` brings within a few seconds, until `enough` of them.
    fn events(net: &Net, k: usize, enough: impl Fn(&[Event]) -> bool) -> Vec<Event> {
        let (mut got, began) = (Vec::new(), Instant::now());
        while !enough(&got) && began.elapsed() < Duration::from_secs(10) {
            got.extend(net.turn(k, Some(Duration::from_millis(10)), |e| e));
        }
        got
    }

    /// Sockets whose `workers` reactors wait for readiness, and, where the kernel has them,
    /// others whose wait for completions.
    pub(crate) fn each(workers: usize) -> Vec<Net> {
        let nets = [false, true].map(|completions| {
            let net = Net::waiting_for(completions);
            net.split(workers);
            net
        });
        assert!(!nets[0].completes());
        let [ready, ring] = nets;
        std::iter::once(ready)
            .chain(Some(ring).filter(Net::completes))
            .collect()
    }

    #[test]
    fn a_connection_made_after_the_split_is_its_worker_reactors_alone() {
        for completions in [false, true] {
            after_the_split(&Net::waiting_for(completions));
        }
    }

    fn after_the_split(net: &Net) {
        let peer = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = peer.local_addr().unwrap().port();
        let before = net.connect("127.0.0.1", port, Some(2)).unwrap();
        assert_eq!(net.split(2), 1);
        assert_eq!(net.split(5), 1);
        assert_eq!(net.reactors(), 3);
        let after = net.connect("127.0.0.1", port, Some(2)).unwrap();
        let mut peers: Vec<_> = (0..2).map(|_| peer.accept().unwrap().0).collect();
        net.watch(before);
        net.watch(after);
        assert!(net.busy(0) && net.busy(2) && !net.busy(1));
        for p in &mut peers {
            p.write_all(b"hello").unwrap();
        }
        // Each one's bytes come in a turn of its reactor, and of no other.
        let data = |id| move |e: &[Event]| e.contains(&Event::Data(id, 5));
        assert!(data(after)(&events(net, 2, data(after))));
        assert!(net.turn(1, Some(Duration::ZERO), |e| e).is_empty());
        let run = events(net, 0, data(before));
        assert!(data(before)(&run) && !data(after)(&run));
        let mut out = [0u8; 8];
        assert_eq!(net.take(after, &mut out), 5);
        assert_eq!(&out[..5], b"hello");
    }

    #[test]
    fn a_listener_spreads_its_connections_over_the_worker_reactors() {
        each(2).iter().for_each(spread);
    }

    fn spread(net: &Net) {
        let listener = net.listen(0).unwrap();
        let port = net.port(listener).unwrap();
        net.watch(listener);
        let mut peers: Vec<_> = (0..4)
            .map(|_| std::net::TcpStream::connect(("127.0.0.1", port)).unwrap())
            .collect();
        let accepted = |e: &[Event]| e.len() == 4;
        let conns: Vec<usize> = events(net, 0, accepted)
            .into_iter()
            .map(|e| match e {
                Event::Accepted(l, conn) if l == listener => conn,
                e => panic!("{e:?}"),
            })
            .collect();
        assert_eq!(conns.len(), 4);
        for &c in &conns {
            net.watch(c);
        }
        for p in &mut peers {
            p.write_all(b"x").unwrap();
        }
        // Two to each worker's reactor, none to the run's.
        for k in 1..=2 {
            let two = |e: &[Event]| e.len() == 2;
            let got = events(net, k, two);
            assert!(
                got.len() == 2 && got.iter().all(|e| matches!(e, Event::Data(_, 1))),
                "{got:?}"
            );
        }
        assert!(net.turn(0, Some(Duration::ZERO), |e| e).is_empty());
        // A reactor with connections and no turn for a while is stale; one in a turn is not.
        std::thread::sleep(Duration::from_millis(5));
        assert!(net.stale(1, Duration::from_millis(2)));
        assert!(!net.stale(1, Duration::from_secs(60)));
        assert!(!net.stale(0, Duration::ZERO));
        // A wake ends a wait under way, and one taken is not taken again.
        std::thread::scope(|s| {
            s.spawn(|| net.wake(1));
            assert!(net.turn(1, Some(Duration::from_secs(10)), |e| e).is_empty());
        });
        assert!(net.try_turn(2, |e| assert!(e.is_empty())));
        // A listener closed listens no more, whatever waited for it.
        net.close(listener);
        net.turn(0, Some(Duration::ZERO), |_| ());
        let began = Instant::now();
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            assert!(began.elapsed() < Duration::from_secs(10), "it listens on");
            net.turn(0, Some(Duration::from_millis(1)), |_| ());
        }
    }

    /// What is written to a reactor that waits for completions goes to the kernel at a
    /// submission, with no turn of it; many connections' writes in one.
    #[test]
    fn what_is_written_is_sent_at_a_submission() {
        use std::io::Read as _;
        let net = Net::waiting_for(true);
        net.split(1);
        if !net.completes() {
            return;
        }
        let peer = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = peer.local_addr().unwrap().port();
        let conns: Vec<usize> = (0..8)
            .map(|_| net.connect("127.0.0.1", port, None).unwrap())
            .collect();
        let mut peers: Vec<_> = (0..8).map(|_| peer.accept().unwrap().0).collect();
        assert!(!net.unsubmitted());
        for &c in &conns {
            net.write(c, b"hello").unwrap();
            assert_eq!(net.unsent(c), 5);
        }
        assert!(net.unsubmitted());
        net.submit();
        assert!(!net.unsubmitted());
        for p in &mut peers {
            let mut got = [0u8; 5];
            p.read_exact(&mut got).unwrap();
            assert_eq!(&got, b"hello");
        }
        // A turn sees they were taken.
        net.turn(1, Some(Duration::ZERO), |e| assert!(e.is_empty()));
        assert!(conns.iter().all(|&c| net.unsent(c) == 0));
        // A connection closed with a receive under way is forgotten once that has ended.
        net.watch(conns[0]);
        net.submit();
        net.close(conns[0]);
        let mut end = [0u8; 1];
        assert_eq!(peers[0].read(&mut end).unwrap(), 0);
        let began = Instant::now();
        while net.slot(conns[0]).is_some() {
            assert!(began.elapsed() < Duration::from_secs(10), "it is kept");
            net.turn(1, Some(Duration::from_millis(1)), |e| assert!(e.is_empty()));
        }
    }
    /// An executor of its own has reactors after those connections are spread over: none
    /// comes to one unasked, and one a task of its worker reads moves there, and back.
    #[test]
    fn more_reactors_take_only_the_connections_moved_to_them() {
        for net in each(2) {
            let first = net.more(2);
            assert_eq!((first, net.reactors()), (3, 5));
            assert_eq!(net.more(0), 0);
            let peer = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = peer.local_addr().unwrap().port();
            let conns: Vec<usize> = (0..6)
                .map(|_| net.connect("127.0.0.1", port, None).unwrap())
                .collect();
            let mut peers: Vec<_> = (0..6).map(|_| peer.accept().unwrap().0).collect();
            assert!(net.busy(1) && net.busy(2) && !net.busy(3) && !net.busy(4));
            let conn = conns[0];
            net.watch(conn);
            net.submit();
            if let Some(left) = net.settle(conn, 4) {
                net.turn(left, Some(Duration::from_millis(50)), |e| {
                    assert!(e.is_empty());
                });
            }
            assert_eq!(net.reactor_of(conn), Some(4));
            net.submit();
            peers[0].write_all(b"hello").unwrap();
            let data = |e: &[Event]| e.contains(&Event::Data(conn, 5));
            assert!(data(&events(&net, 4, data)));
            let mut out = [0u8; 8];
            assert_eq!(net.take_on(conn, &mut out, Some(1)).0, 5);
            assert_eq!(net.reactor_of(conn), Some(1));
            // One made where a worker of its own asks for it is that worker's.
            let own = net.connect("127.0.0.1", port, Some(3)).unwrap();
            assert_eq!(net.reactor_of(own), Some(3));
        }
    }

    /// A connection moved to another worker's reactor brings its bytes there from then on,
    /// and none are lost or come twice: with nothing under way, with a receive under way,
    /// and with bytes that came before the move.
    #[test]
    fn a_connection_moved_brings_its_bytes_to_its_new_reactor() {
        each(3).iter().for_each(moved);
    }

    fn moved(net: &Net) {
        let peer = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = peer.local_addr().unwrap().port();
        let conn = net.connect("127.0.0.1", port, Some(1)).unwrap();
        let (mut peer, _) = peer.accept().unwrap();
        let data = |n| move |e: &[Event]| e.contains(&Event::Data(conn, n));
        let mut out = [0u8; 16];
        // Not watched yet: nothing is under way.
        assert_eq!(net.settle(conn, 2), None);
        assert_eq!(net.reactor_of(conn), Some(2));
        assert!(!net.busy(1) && net.busy(2));
        assert_eq!(net.settle(conn, 2), None);
        net.watch(conn);
        peer.write_all(b"one").unwrap();
        assert!(data(3)(&events(net, 2, data(3))));
        assert_eq!(net.take(conn, &mut out), 3);
        // Watched, with a receive under way where the kernel has them: the reactor it leaves
        // has a turn, and no events of it.
        if let Some(left) = net.settle(conn, 3) {
            assert_eq!(left, 2);
            assert!(net.completes());
        }
        net.submit();
        assert!(
            net.turn(2, Some(Duration::from_millis(50)), |e| e)
                .is_empty()
        );
        peer.write_all(b"two!").unwrap();
        assert!(data(4)(&events(net, 3, data(4))));
        assert!(net.turn(2, Some(Duration::ZERO), |e| e).is_empty());
        assert_eq!(net.take(conn, &mut out), 4);
        assert_eq!(&out[..4], b"two!");
        // Bytes that came before the move are brought by one reactor or the other, once.
        peer.write_all(b"three").unwrap();
        std::thread::sleep(Duration::from_millis(50));
        net.settle(conn, 1);
        net.submit();
        let mut got = net.turn(3, Some(Duration::from_millis(50)), |e| e);
        if got.is_empty() {
            got = events(net, 1, data(5));
        }
        assert_eq!(got, [Event::Data(conn, 5)]);
        assert_eq!(net.take(conn, &mut out), 5);
        assert_eq!(&out[..5], b"three");
        // What it writes goes from where it is, and what follows comes to it.
        net.write(conn, b"back").unwrap();
        net.submit();
        let mut back = [0u8; 4];
        peer.set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        peer.read_exact(&mut back).unwrap();
        assert_eq!(&back, b"back");
        net.turn(3, Some(Duration::from_millis(20)), |e| {
            assert!(e.is_empty());
        });
        peer.write_all(b"four").unwrap();
        assert!(data(4)(&events(net, 1, data(4))));
        drop(peer);
        let ended = |e: &[Event]| e.contains(&Event::Ended(conn));
        assert!(ended(&events(net, 1, ended)));
    }

    /// Where the kernel has receives that stay asked for, a connection's one brings each lot
    /// that comes, in the ring's buffers and none of its own; more at once than those hold
    /// all comes, in order; and near its bound of bytes held it asks for one lot at a time.
    #[test]
    fn a_receive_that_stays_asked_for_brings_each_lot() {
        let net = Net::waiting_for(true);
        net.split(1);
        if !net.stays() {
            eprintln!("no receive that stays asked for here");
            return;
        }
        let peer = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = peer.local_addr().unwrap().port();
        let conn = net.connect("127.0.0.1", port, None).unwrap();
        let (mut peer, _) = peer.accept().unwrap();
        net.watch(conn);
        let state = |net: &Net| {
            let c = net.slot(conn).unwrap();
            let c = lock(&c);
            (c.receiving, c.staying, c.chunk.len())
        };
        let mut out = vec![0u8; 1 << 16];
        for lot in [&b"one"[..], b"two!", b"three"] {
            peer.write_all(lot).unwrap();
            let data = |e: &[Event]| e.contains(&Event::Data(conn, lot.len()));
            assert!(data(&events(&net, 1, data)));
            assert_eq!(net.take(conn, &mut out), lot.len());
            assert_eq!(&out[..lot.len()], lot);
            // Asked for once: still under way, with no buffer of the connection's.
            assert_eq!(state(&net), (true, true, 0));
        }
        // Twice what the ring's buffers hold, written at once.
        let all: Vec<u8> = (0..2 * ring::MOST).map(|i| (i % 251) as u8).collect();
        let writer = {
            let (mut peer, all) = (peer.try_clone().unwrap(), all.clone());
            std::thread::spawn(move || peer.write_all(&all).unwrap())
        };
        let mut got: Vec<u8> = Vec::new();
        let began = Instant::now();
        while got.len() < all.len() {
            assert!(
                began.elapsed() < Duration::from_secs(20),
                "{} came",
                got.len()
            );
            net.turn(1, Some(Duration::from_millis(10)), |_| ());
            let n = net.take(conn, &mut out);
            got.extend(&out[..n]);
        }
        writer.join().unwrap();
        assert!(got == all, "the bytes, in order");
        // Left untaken to its bound, it asks for none at it: the kernel ends the receive
        // there where it counts the bytes, and elsewhere one lot at a time is asked for from
        // near it.
        let more = vec![7u8; 1 << 16];
        peer.set_nonblocking(true).unwrap();
        let (mut held, mut quiet) = (0, 0);
        while quiet < 10 {
            let _ = peer.write(&more);
            let events = net.turn(1, Some(Duration::from_millis(10)), |e| e);
            assert!(!events.contains(&Event::Ended(conn)), "it has not ended");
            let came: usize = events
                .iter()
                .map(|e| match e {
                    Event::Data(_, n) => *n,
                    _ => 0,
                })
                .sum();
            held += came;
            quiet = if came == 0 { quiet + 1 } else { 0 };
            assert!(held <= READ_BOUND + CHUNK, "{held} bytes are held");
        }
        assert!(held >= READ_BOUND, "{held} bytes are held");
        let limited = net.reactor(1).ring().is_some_and(Ring::limits);
        assert!(!limited || held == READ_BOUND, "{held} bytes are held");
        assert!(!state(&net).0, "none is asked for");
        // Taken, more comes: it is asked for again.
        let mut taken = 0;
        while taken < held {
            taken += net.take(conn, &mut out);
        }
        let data = |e: &[Event]| e.iter().any(|e| matches!(e, Event::Data(..)));
        let events = events(&net, 1, data);
        assert!(data(&events) && !events.contains(&Event::Ended(conn)));
    }

    /// A wake from another worker's reactor ends a wait, under way or the next, as a wake
    /// from any thread does; and many at once are one.
    #[test]
    fn a_wake_from_another_reactor_ends_a_wait() {
        for net in each(2) {
            // The next wait: it returns at once, with nothing.
            net.wake_from(1, Some(2));
            net.wake_from(1, Some(2));
            let began = Instant::now();
            assert!(net.turn(1, Some(Duration::from_secs(10)), |e| e).is_empty());
            assert!(began.elapsed() < Duration::from_secs(5));
            // One under way.
            std::thread::scope(|s| {
                let waiter = s.spawn(|| {
                    let began = Instant::now();
                    net.turn(1, Some(Duration::from_secs(10)), |_| ());
                    began.elapsed()
                });
                std::thread::sleep(Duration::from_millis(50));
                net.wake_from(1, Some(2));
                assert!(waiter.join().unwrap() < Duration::from_secs(5));
            });
            // And it waits again after: the wake was taken.
            let began = Instant::now();
            net.turn(1, Some(Duration::from_millis(30)), |_| ());
            assert!(began.elapsed() >= Duration::from_millis(25));
            // Its own, the run's and one there is not are a wake like any.
            for from in [Some(1), Some(0), Some(9), None] {
                net.wake_from(1, from);
                let began = Instant::now();
                net.turn(1, Some(Duration::from_secs(10)), |_| ());
                assert!(began.elapsed() < Duration::from_secs(5), "{from:?}");
            }
        }
    }

    /// A write handed to the kernel as the reactor's own thread begins a wait is sent: neither
    /// thread takes the other to have handed it over.
    #[test]
    fn a_write_submitted_as_its_reactor_begins_to_wait_is_sent() {
        use std::io::Read as _;
        let net = Net::waiting_for(true);
        net.split(1);
        if !net.completes() {
            return;
        }
        let peer = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = peer.local_addr().unwrap().port();
        let conn = net.connect("127.0.0.1", port, None).unwrap();
        let (mut peer, _) = peer.accept().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let over = AtomicBool::new(false);
        std::thread::scope(|s| {
            // The reactor's thread waits, and waits again whatever ended the wait.
            s.spawn(|| {
                while !over.load(Ordering::Acquire) {
                    net.turn(1, None, |_| ());
                }
            });
            let mut got = [0u8; 1];
            for i in 0..20_000 {
                let byte = (i % 251) as u8;
                // The reactor's thread is sent round to its wait again, and the write comes
                // some time into that.
                net.wake(1);
                for _ in 0..i % 2048 {
                    std::hint::spin_loop();
                }
                net.write(conn, &[byte]).unwrap();
                net.submit();
                let read = peer.read_exact(&mut got);
                if read.is_err() {
                    // Not left waiting, so that the test ends.
                    over.store(true, Ordering::Release);
                    net.wake(1);
                }
                read.expect("the byte, sent");
                assert_eq!(got[0], byte);
            }
            over.store(true, Ordering::Release);
            net.wake(1);
        });
    }
}
