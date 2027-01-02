//! A run's sockets natively: `moddil-host`'s, which its threads use without the OS's lock.

use std::sync::Arc;

use moddil_cast::Fit;
use moddil_sched::Event;

use super::executors::reactor_here;
use super::os::events;
use crate::run::{Ctx, ctx};

/// The run's sockets, if it has the OS: `f` is given them, or the result is `none`.
fn with_net<R>(none: R, f: impl FnOnce(&Arc<Ctx>, &Net) -> R) -> R {
    let c = ctx();
    c.sys.net().map_or(none, |n| f(&c, n))
}

/// What a turn of a reactor taken by a task's thread brought.
fn brought(c: &Arc<Ctx>, events: Vec<Event>) {
    if !events.is_empty() {
        super::reactor::deliver(c, events);
    }
}

/// A connection to `port` at `host`: its handle, or -1.
pub(crate) fn connect(host: &str, port: u16) -> i64 {
    with_net(-1, |_, n| n.connect(host, port, reactor_here()))
}

/// No `fetch` natively (`os.web.2`): -1.
pub(crate) fn fetch(_: &str, _: &str, _: &str, _: &[u8]) -> i64 {
    -1
}

/// Has connection `conn` follow the running task to its worker's reactor ([`Net::follow`]),
/// without the run's lock.
pub(crate) fn follow(conn: usize) {
    with_net((), |c, n| n.follow(conn, |events| brought(c, events)));
}

/// Takes connection `conn`'s bytes into `out`: how many.
pub(crate) fn take(conn: usize, out: &mut [u8]) -> usize {
    with_net(0, |c, n| n.take(conn, out, |events| brought(c, events)))
}

/// Takes what standard input has, no further than its first line feed: how many bytes.
pub(crate) fn take_line(id: usize, out: &mut [u8]) -> usize {
    with_net(0, |_, n| n.take_line(id, out))
}

/// Writes `bytes` on connection `conn`: whether they went.
pub(crate) fn write(conn: usize, bytes: &[u8]) -> bool {
    with_net(false, |_, n| n.write(conn, bytes))
}

/// How many bytes written to connection `conn` its socket has not taken.
pub(crate) fn unsent(conn: usize) -> usize {
    with_net(0, |_, n| n.unsent(conn))
}

/// Closes connection or listener `id`.
pub(crate) fn close(id: usize) {
    with_net((), |_, n| n.close(id));
}

/// The run's sockets (`moddil-host`'s [`moddil_host::net::Net`]): each connection has a lock of
/// its own, so a task's read or write waits for no other's, and each of the parallel
/// runtime's workers has a reactor ([`super::reactor`]).
#[derive(Clone)]
pub(crate) struct Net(pub(super) Arc<moddil_host::net::Net>);

impl Net {
    /// A connection, on reactor `prefer` if that is a worker's.
    pub(crate) fn connect(&self, host: &str, port: u16, prefer: Option<usize>) -> i64 {
        self.0
            .connect(host, port, prefer)
            .map_or(-1, |h| h.fit::<i64>())
    }

    /// Has connection `conn` follow the task that reads it to this worker's reactor, if
    /// the worker has one and it is with another (`moddil_host`'s `Net::settle`): the task
    /// was moved between workers since it last read. A receive the kernel still has for
    /// it is ended by a turn of the reactor it leaves, whose events `deliver` is given.
    pub(crate) fn follow(&self, conn: usize, deliver: impl FnOnce(Vec<Event>)) {
        let Some(k) = reactor_here() else {
            return;
        };
        self.left(self.0.settle(conn, k), deliver);
    }

    /// A turn of the reactor a connection has left with a receive under way, if it has:
    /// taken by its own worker if that waits in it, which the completion wakes.
    fn left(&self, left: Option<usize>, deliver: impl FnOnce(Vec<Event>)) {
        if let Some(left) = left {
            self.0.try_turn(left, |e| deliver(events(e)));
        }
    }

    /// Takes connection `conn`'s bytes, which first [follows](Net::follow) the task.
    pub(crate) fn take(
        &self,
        conn: usize,
        out: &mut [u8],
        deliver: impl FnOnce(Vec<Event>),
    ) -> usize {
        let (n, left) = self.0.take_on(conn, out, reactor_here());
        self.left(left, deliver);
        self.did();
        n
    }

    /// Takes what standard input has, no further than its first line feed.
    pub(crate) fn take_line(&self, id: usize, out: &mut [u8]) -> usize {
        self.0.take_line(id, out)
    }

    pub(crate) fn write(&self, conn: usize, bytes: &[u8]) -> bool {
        let sent = self.0.write(conn, bytes).is_ok();
        self.did();
        sent
    }

    /// After what may have left the kernel something to be handed (`io_uring`): a worker
    /// with a reactor hands it over when it next looks at that, with what its other tasks
    /// leave till then, in one call; any other thread now.
    fn did(&self) {
        if reactor_here().is_none() {
            self.0.submit();
        }
    }

    /// Hands the kernel what waits to be.
    pub(crate) fn submit(&self) {
        self.0.submit();
    }

    /// As [`Net::submit`], but for reactor `k`, whose turn the caller takes next.
    pub(crate) fn submit_but(&self, k: usize) {
        self.0.submit_but(k);
    }

    /// Whether reactor `k` has connections.
    pub(crate) fn busy(&self, k: usize) -> bool {
        self.0.busy(k)
    }

    pub(crate) fn unsent(&self, conn: usize) -> usize {
        self.0.unsent(conn)
    }

    pub(crate) fn close(&self, id: usize) {
        self.0.close(id);
        self.did();
    }

    /// From now on there are `n` reactors for the default executor's workers, which new
    /// connections are spread over: the first's number, or 0 for none.
    pub(crate) fn split(&self, n: usize) -> usize {
        self.0.split(n)
    }

    /// From now on there are `n` more reactors, for the workers of an executor of its
    /// own: the first's number, or 0 for none.
    pub(crate) fn more(&self, n: usize) -> usize {
        self.0.more(n)
    }

    /// How many reactors there are, the run's (0) among them.
    pub(crate) fn reactors(&self) -> usize {
        self.0.reactors()
    }

    /// Wakes reactor `k`'s wait: from this worker's own, if it has one.
    pub(crate) fn wake(&self, k: usize) {
        self.0.wake_from(k, reactor_here());
    }

    /// Whether reactor `k` has connections no thread waits for, and has had no turn for
    /// `age`.
    pub(crate) fn stale(&self, k: usize, age: std::time::Duration) -> bool {
        self.0.stale(k, age)
    }

    /// A turn of reactor `k`, waiting up to `wait`: `then` is given what came, with the
    /// reactor held.
    pub(crate) fn turn(
        &self,
        k: usize,
        wait: Option<std::time::Duration>,
        then: impl FnOnce(Vec<Event>),
    ) {
        self.0.turn(k, wait, |e| then(events(e)));
    }

    /// A turn of reactor `k` that waits for nothing, unless a thread has its turn.
    pub(crate) fn try_turn(&self, k: usize, then: impl FnOnce(Vec<Event>)) -> bool {
        self.0.try_turn(k, |e| then(events(e)))
    }
}
