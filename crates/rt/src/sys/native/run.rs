//! What a run keeps natively for its threads, beside what it keeps on every platform
//! ([`crate::run`]), and what is done for them as it goes.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, OnceLock};

use moddil_host::interrupt::Interrupter;
use moddil_sched::Held as _;

use super::net::Net;
use super::reactor::Reactor;
use super::{executors, preempt};
use crate::run::{Ctx, ctx};
use crate::sched::SharedOs;

/// What is kept under the run's lock.
#[derive(Default)]
pub(crate) struct Locked {
    /// The parallel runtime's reactor, for a run of `main`.
    pub(super) reactor: Option<Reactor>,
    /// What ends the file function each task is in on its own thread, by its number
    /// ([`super::files`]): asked of the OS when a trap ends the run.
    pub(super) calls: HashMap<usize, Interrupter>,
}

/// What needs no lock of the run's.
#[derive(Default)]
pub(crate) struct Shared {
    /// The sockets of a run of `main`, which need no lock of the OS's: each connection has its
    /// own.
    net: OnceLock<Net>,
    /// What the run's own task waits on for its turn, on the thread that began the run.
    pub(super) turn: Condvar,
}

impl Shared {
    /// The run's sockets, if it has the OS.
    pub(super) fn net(&self) -> Option<&Net> {
        self.net.get()
    }
}

/// This thread is about to take the run's lock.
pub(crate) fn locking() {
    executors::entered();
}

/// The run has been given `os`, its first.
pub(crate) fn has_os(s: &Shared, os: &SharedOs) {
    let _ = s.net.set(os.lock().held().net());
}

/// Starts run `c`'s reactor, if it has the OS and its tasks run in parallel.
pub(crate) fn start_reactor(c: &Arc<Ctx>) {
    Reactor::start(c, &mut c.lock());
}

/// The run's tasks run in parallel from now on.
pub(crate) fn in_parallel(c: &Arc<Ctx>) {
    preempt::start();
    start_reactor(c);
}

/// A timer was set, due `nanos` from now: the reactor waits for the earliest it knew of, and this
/// one may be sooner.
pub(crate) fn timer_set(s: &Locked, nanos: i64) {
    if let Some(r) = &s.reactor {
        r.sooner(nanos);
    }
}

/// The run is aborted: a task in a file function on its own thread is not woken, so the OS is
/// asked to end the call.
pub(crate) fn aborted(s: &Locked) {
    for call in s.calls.values() {
        call.interrupt();
    }
}

/// Ends this thread's run's reactor and workers, and waits for them (a task stopped at a safe
/// point of an aborted run has given its worker back).
pub(crate) fn end() {
    if let Some(r) = crate::run::with(|s| s.sys.reactor.take()) {
        r.stop();
    }
    let threads = crate::run::with(super::baton::end_run);
    ctx().sys.turn.notify_all();
    for t in threads {
        let _ = t.join();
    }
}
