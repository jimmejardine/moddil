//! The sockets of a run, and the signals: what the OS brings as [`Event`]s.
//!
//! A [`Net`] has **reactors**, each a wait for readiness of its own (`mio`: epoll, kqueue, IOCP)
//! and the connections registered with it. There is the run's, which has the listeners and the
//! signals, and, once a runtime with worker threads [splits](Net::split) it, one a worker, which
//! new connections are then spread over. A [turn](Net::turn) of a reactor waits for its sockets,
//! reads what the ready ones received and writes what waited for room in them, and gives the
//! events to the caller while it still holds the reactor: so one reactor's events are delivered
//! in the order they came, whichever thread takes its turns. Only the sockets the OS said were
//! ready are touched, and each connection has a lock of its own, so tasks on different threads
//! read and write different connections without waiting for each other.
//!
//! The OS says a socket is ready once (`mio` is edge-triggered), so a connection that was not
//! read as far as it went is queued to be looked at **again** when what stopped the reading is
//! lifted: it begins to be watched, or the program has taken enough of what it held
//! ([`READ_BOUND`]).

use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, RwLock};
use std::time::{Duration, Instant};

use mio::net::{TcpListener, TcpStream};
use mio::{Interest, Poll, Token, Waker};

use crate::{Event, INTERRUPT, READ_BOUND, WRITE_BOUND};

/// What wakes a wait for readiness.
const WAKE: Token = Token(usize::MAX);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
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
    /// Closed, and out of its reactor.
    gone: bool,
    /// Whether it is counted among those that may still bring an event.
    expected: bool,
}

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
}

enum Slot {
    Listener(Arc<Mutex<Listener>>),
    Conn(Arc<Mutex<Conn>>),
    Closed,
}

/// A wait for readiness, and what is registered with it.
struct Reactor {
    /// The wait itself: whoever holds it has the reactor's turn.
    turn: Mutex<(Poll, mio::Events)>,
    registry: mio::Registry,
    waker: Waker,
    /// The handles to look at again, whatever the OS says of them.
    again: Mutex<Vec<usize>>,
    /// How many connections are registered with it.
    conns: AtomicUsize,
    /// Whether a thread waits in it now.
    attended: AtomicBool,
    /// When its last turn ended, in milliseconds since the [`Net`] was made.
    turned: AtomicU64,
}

impl Reactor {
    fn new() -> Reactor {
        let poll = Poll::new().expect("the OS's wait for readiness");
        let waker = Waker::new(poll.registry(), WAKE).expect("a waker");
        let registry = poll.registry().try_clone().expect("the OS's registry");
        Reactor {
            turn: Mutex::new((poll, mio::Events::with_capacity(256))),
            registry,
            waker,
            again: Mutex::new(Vec::new()),
            conns: AtomicUsize::new(0),
            attended: AtomicBool::new(false),
            turned: AtomicU64::new(0),
        }
    }

    /// Has `id` looked at in its next turn, which a wait under way ends for.
    fn again(&self, id: usize) {
        lock(&self.again).push(id);
        let _ = self.waker.wake();
    }
}

/// A run's sockets and signals.
pub struct Net {
    table: RwLock<Vec<Slot>>,
    /// The run's reactor: the listeners, the signals, and the connections made before the split.
    run: Reactor,
    /// The workers' reactors, once split.
    workers: OnceLock<Box<[Reactor]>>,
    /// Which worker's reactor the next connection goes to, when none is preferred.
    next: AtomicUsize,
    signals: Mutex<Option<Receiver<i64>>>,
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
        Net {
            table: RwLock::new(Vec::new()),
            run: Reactor::new(),
            workers: OnceLock::new(),
            next: AtomicUsize::new(0),
            signals: Mutex::new(None),
            expecting: AtomicUsize::new(0),
            began: Instant::now(),
        }
    }

    /// From now on there are `n` more reactors, numbered from 1, for a runtime's workers: new
    /// connections go to them. Once; a second split changes nothing.
    pub fn split(&self, n: usize) {
        let _ = self.workers.set((0..n).map(|_| Reactor::new()).collect());
    }

    /// How many reactors there are: the run's (0), and the workers'.
    pub fn reactors(&self) -> usize {
        1 + self.workers.get().map_or(0, |w| w.len())
    }

    fn reactor(&self, k: usize) -> &Reactor {
        match (k, self.workers.get()) {
            (0, _) | (_, None) => &self.run,
            (k, Some(w)) => &w[k - 1],
        }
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
            self.run
                .registry
                .register(&mut socket, Token(id), Interest::READABLE)
                .map_err(|e| e.to_string())?;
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

    fn add_conn(&self, mut stream: TcpStream, prefer: Option<usize>) -> Result<usize, String> {
        let _ = stream.set_nodelay(true);
        let workers = self.reactors() - 1;
        let reactor = match prefer {
            _ if workers == 0 => 0,
            Some(k) if (1..=workers).contains(&k) => k,
            _ => 1 + self.next.fetch_add(1, Ordering::Relaxed) % workers,
        };
        let r = self.reactor(reactor);
        let id = self.add(|id| {
            r.registry
                .register(&mut stream, Token(id), Interest::READABLE)
                .map_err(|e| e.to_string())?;
            Ok(Slot::Conn(Arc::new(Mutex::new(Conn {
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
            }))))
        })?;
        r.conns.fetch_add(1, Ordering::AcqRel);
        Ok(id)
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
            Some(Slot::Conn(c)) => {
                let mut c = lock(c);
                c.watched = true;
                self.expect(&mut c);
                let r = c.reactor;
                drop(c);
                self.reactor(r).again(id);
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
        let net = Arc::downgrade(self);
        std::thread::spawn(move || {
            let mut line = String::new();
            while std::io::stdin().read_line(&mut line).is_ok_and(|n| n > 0) {
                if line.trim() == "stop" {
                    let Some(net) = net.upgrade() else { break };
                    if tx.send(INTERRUPT).is_err() {
                        break;
                    }
                    net.wake(0);
                }
                line.clear();
            }
        });
        *signals = Some(rx);
        self.expecting.fetch_add(1, Ordering::AcqRel);
    }

    /// Copies up to `out.len()` of the bytes connection `conn` has received into `out`; how many.
    pub fn take(&self, conn: usize, out: &mut [u8]) -> usize {
        let Some(c) = self.slot(conn) else { return 0 };
        let mut c = lock(&c);
        let n = out.len().min(c.buf.len());
        let (a, b) = c.buf.as_slices();
        let k = n.min(a.len());
        out[..k].copy_from_slice(&a[..k]);
        out[k..n].copy_from_slice(&b[..n - k]);
        c.buf.drain(..n);
        // Read on: nothing new makes the socket ready, so its reactor is told.
        if c.held && c.buf.len() <= READ_BOUND / 2 {
            c.held = false;
            let r = c.reactor;
            drop(c);
            self.reactor(r).again(conn);
        }
        n
    }

    /// Sends `bytes` on connection `conn`, all of them, without waiting: what its socket cannot
    /// take yet waits in the connection, after what waited before, for a turn to write.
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
        c.over |= c.out.len() > WRITE_BOUND;
        self.expect(&mut c);
        let r = c.reactor;
        c.watch_room(&self.reactor(r).registry, conn);
        Ok(())
    }

    /// How many bytes written to connection `conn` its socket has not taken yet: past
    /// [`WRITE_BOUND`], a program waits for [`Event::Room`] before it writes on.
    pub fn unsent(&self, conn: usize) -> usize {
        self.slot(conn).map_or(0, |c| lock(&c).out.len())
    }

    /// Closes listener or connection `id`; a connection with bytes still to write, once a turn
    /// has written them.
    pub fn close(&self, id: usize) {
        let slot = {
            let table = self.table.read().unwrap_or_else(PoisonError::into_inner);
            match table.get(id) {
                Some(Slot::Listener(l)) => Slot::Listener(l.clone()),
                Some(Slot::Conn(c)) => Slot::Conn(c.clone()),
                _ => return,
            }
        };
        match slot {
            Slot::Conn(c) => {
                let mut c = lock(&c);
                if c.gone {
                    return;
                }
                c.watched = false;
                if c.flush() && !c.out.is_empty() {
                    c.closing = true;
                    let r = c.reactor;
                    c.watch_room(&self.reactor(r).registry, id);
                    self.expect(&mut c);
                    return;
                }
                self.shut(&mut c);
            }
            Slot::Listener(l) => {
                let mut l = lock(&l);
                let _ = self.run.registry.deregister(&mut l.socket);
                if std::mem::take(&mut l.watched) {
                    self.expecting.fetch_sub(1, Ordering::AcqRel);
                }
            }
            Slot::Closed => {}
        }
        self.forget(id);
    }

    /// Shuts connection `c`'s socket and takes it out of its reactor.
    fn shut(&self, c: &mut Conn) {
        let r = self.reactor(c.reactor);
        let _ = c.stream.shutdown(std::net::Shutdown::Both);
        let _ = r.registry.deregister(&mut c.stream);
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
        let _ = self.reactor(k).waker.wake();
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

    /// A turn of reactor `k`: waits up to `wait` (forever if `None`) for a socket of its to be
    /// ready, a signal (the run's reactor), a handle to look at again or a [wake](Net::wake);
    /// then `then` is given the events, with the reactor still held. A thread that holds the
    /// turn of one reactor asks for no other's.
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
        turn: &mut (Poll, mio::Events),
        wait: Option<Duration>,
        then: impl FnOnce(Vec<Event>) -> R,
    ) -> R {
        let (poll, events) = turn;
        r.attended.store(true, Ordering::Release);
        let _ = poll.poll(events, wait);
        r.attended.store(false, Ordering::Release);
        // What to look at: what the OS said is ready, and what was queued. Whether for bytes,
        // for room, or both.
        let mut ready: Vec<(usize, bool, bool)> = std::mem::take(&mut *lock(&r.again))
            .into_iter()
            .map(|id| (id, true, true))
            .collect();
        for e in events.iter() {
            if e.token() != WAKE {
                let hup = e.is_error() || e.is_read_closed() || e.is_write_closed();
                ready.push((e.token().0, e.is_readable() || hup, e.is_writable() || hup));
            }
        }
        let mut out = Vec::new();
        // The connections that expect nothing more once these events are delivered: counted
        // until then, so that a runtime which finds every task waiting, with an event on its
        // way, still sees the OS has something for it.
        let mut settled = Vec::new();
        if k == 0
            && let Some(rx) = &*lock(&self.signals)
        {
            while let Ok(s) = rx.try_recv() {
                out.push(Event::Signal(s));
            }
        }
        for (id, readable, writable) in ready {
            let slot = {
                let table = self.table.read().unwrap_or_else(PoisonError::into_inner);
                match table.get(id) {
                    Some(Slot::Listener(l)) => Slot::Listener(l.clone()),
                    Some(Slot::Conn(c)) => Slot::Conn(c.clone()),
                    _ => continue,
                }
            };
            match slot {
                Slot::Listener(l) => {
                    let l = lock(&l);
                    if !l.watched {
                        continue;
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
                Slot::Conn(conn) => {
                    let mut c = lock(&conn);
                    let events = out.len();
                    if self.serve(id, &mut c, readable, writable, &mut out) {
                        drop(c);
                        self.forget(id);
                    } else if out.len() > events {
                        drop(c);
                        settled.push(conn);
                    } else {
                        self.expect(&mut c);
                    }
                }
                Slot::Closed => {}
            }
        }
        r.turned.store(self.now(), Ordering::Release);
        let result = then(out);
        for c in settled {
            self.expect(&mut lock(&c));
        }
        result
    }

    /// What a turn does for connection `c`: writes what waited for room, reads what came.
    /// Whether it is closed now. The caller counts it again ([`Net::expect`]), once its events
    /// are delivered.
    fn serve(
        &self,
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
            let r = c.reactor;
            c.watch_room(&self.reactor(r).registry, id);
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

    /// Writes what waits in every connection, as far as each socket takes it: whether any is
    /// left. For a run's end, when no reactor has turns any more.
    pub fn flush(&self) -> bool {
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
            if c.gone || c.out.is_empty() {
                continue;
            }
            c.flush();
            if c.closing && c.out.is_empty() {
                self.shut(&mut c);
                drop(c);
                self.forget(id);
                continue;
            }
            left |= !c.out.is_empty();
        }
        left
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The events reactor `k` brings within a few seconds, until `enough` of them.
    fn events(net: &Net, k: usize, enough: impl Fn(&[Event]) -> bool) -> Vec<Event> {
        let (mut got, began) = (Vec::new(), Instant::now());
        while !enough(&got) && began.elapsed() < Duration::from_secs(10) {
            got.extend(net.turn(k, Some(Duration::from_millis(10)), |e| e));
        }
        got
    }

    #[test]
    fn a_connection_made_after_the_split_is_its_worker_reactors_alone() {
        let peer = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = peer.local_addr().unwrap().port();
        let net = Net::new();
        let before = net.connect("127.0.0.1", port, Some(2)).unwrap();
        net.split(2);
        net.split(5);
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
        assert!(data(after)(&events(&net, 2, data(after))));
        assert!(net.turn(1, Some(Duration::ZERO), |e| e).is_empty());
        let run = events(&net, 0, data(before));
        assert!(data(before)(&run) && !data(after)(&run));
        let mut out = [0u8; 8];
        assert_eq!(net.take(after, &mut out), 5);
        assert_eq!(&out[..5], b"hello");
    }

    #[test]
    fn a_listener_spreads_its_connections_over_the_worker_reactors() {
        let net = Net::new();
        let listener = net.listen(0).unwrap();
        let port = net.port(listener).unwrap();
        net.split(2);
        net.watch(listener);
        let mut peers: Vec<_> = (0..4)
            .map(|_| std::net::TcpStream::connect(("127.0.0.1", port)).unwrap())
            .collect();
        let accepted = |e: &[Event]| e.len() == 4;
        let conns: Vec<usize> = events(&net, 0, accepted)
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
            let got = events(&net, k, two);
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
    }
}
