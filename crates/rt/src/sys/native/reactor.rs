//! The parallel runtime's reactors, for a run of `main` (`os.1`): the threads that wait in the
//! OS's waits for readiness (`moddil-host`'s [`moddil_host::net`], on `mio`) without the run's
//! lock, and then, with it, put what came into the channels the program waits on and give the turns
//! that frees to the ready tasks. So the OS's events come in while tasks run; the scheduler never
//! asks for them itself ([`moddil_sched::Scheduler::set_reactor`]).
//!
//! - **The run's reactor** has a thread of its own ([`Reactor`]). It has the listeners and the
//!   signals, and it fires the timers: it waits until the earliest is due, and a timer set
//!   sooner wakes it ([`Reactor::sooner`]).
//! - **Each worker of the default executor has a reactor** once the executor has started
//!   ([`idle`]), and the connections made from then on are spread over them. So has each
//!   worker of an executor of its own (a pool, a pinned or an affine one; not one for blocking
//!   calls), which a connection comes to with a task that reads it; a pinned one that polls
//!   for work looks at its reactor as it does, and never waits in it. A worker with no
//!   task waits in its reactor, where a task queued wakes it as it would wake a thread parked
//!   ([`super::sleepers`]); what its sockets bring, it delivers itself, and the task that makes
//!   ready is queued on its own queue and wakes no other worker: bytes arriving for a task
//!   asleep cost no switch between threads. A worker that has tasks looks at its reactor every
//!   so many of them, and a task that runs on without suspending once a slice. Where the
//!   reactors wait for completions (`io_uring`), what a worker's tasks write is handed to the
//!   kernel when the worker looks at its reactor, all of it in one call; a thread that has no
//!   reactor hands over what it wrote at once.
//! - **A connection follows its task**: a task that asks for a connection's bytes, or takes
//!   them, on a worker whose reactor the connection is not with (it was accepted for another,
//!   or the task was stolen) has it moved to that worker's ([`super::net::Net::follow`]), so
//!   what comes next wakes the worker that last ran the task.
//! - **The run's reactor watches the workers'**, every [`STALE`] while they have connections:
//!   one with no thread waiting in it and no turn for that long (its worker is in a call that
//!   does not return, or runs tasks of another executor's) has a turn taken by the run's
//!   thread, and what a worker left to be handed to the kernel is.
//!
//! Under the deterministic runtime a task that has nothing to run waits in the OS's wait
//! itself, as before.

use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant};

use moddil_sched::Event;
use std::sync::Arc;

use super::net::Net;
use crate::run::{Ctx, State};

use crate::sync::AtomicBool;

/// How long a worker's reactor that has connections and no thread waiting in it goes without a
/// turn before the run's reactor takes one of it.
const STALE: Duration = Duration::from_millis(10);

/// A run's reactor: its thread, what wakes it, and whether the run has ended.
pub(crate) struct Reactor {
    thread: std::thread::JoinHandle<()>,
    net: Net,
    over: Arc<AtomicBool>,
    /// When the thread's wait ends at the latest, in nanoseconds since `began`.
    until: Arc<AtomicI64>,
    began: Instant,
}

/// The reactor's loop, until `over` is set: what to wait for (`until`, with the run's lock),
/// the wait (`wait`, without it, until a wake, an event or that time), and what came (`tick`,
/// with the lock again). A stop sets `over`, then wakes the wait, which a wake before it has
/// begun ends at once.
fn serve(
    over: &AtomicBool,
    mut until: impl FnMut() -> Option<Duration>,
    mut wait: impl FnMut(Option<Duration>),
    mut tick: impl FnMut(),
) {
    loop {
        let at = until();
        if over.load(Ordering::Acquire) {
            return;
        }
        wait(at);
        if over.load(Ordering::Acquire) {
            return;
        }
        tick();
    }
}

/// Puts `events` into the channels the program waits on, fires the timers due, and gives the
/// turns that frees to the ready tasks.
pub(crate) fn deliver(c: &Arc<Ctx>, events: Vec<Event>) {
    let mut s = c.lock();
    let st = &mut *s;
    st.sched.bring(events);
    st.sched.tick();
    if st.turns.hand_out(&mut st.sched) {
        crate::sys::baton::pass_on(c, st);
    }
}

/// What the worker whose reactor is `k` does when it has no task, and between tasks.
pub(crate) fn idle(c: &Arc<Ctx>, net: &Net, k: usize) -> crate::sys::executors::Idle {
    let wake = {
        let net = net.clone();
        Arc::new(move || net.wake(k))
    };
    let wait = {
        let (c, net) = (c.clone(), net.clone());
        Box::new(move || {
            let mut own = false;
            // What its tasks left for the kernel on other reactors; its own's goes with the wait.
            net.submit_but(k);
            net.turn(k, None, |events| {
                if events.is_empty() {
                    return;
                }
                // The first task this makes ready is this worker's next: it wakes no other.
                crate::sys::executors::taking_next(true);
                deliver(&c, events);
                own = crate::sys::executors::took_next();
            });
            own
        })
    };
    let look = {
        let (c, net) = (c.clone(), net.clone());
        Box::new(move || {
            net.submit_but(k);
            let turned = net.try_turn(k, |events| {
                if !events.is_empty() {
                    deliver(&c, events);
                }
            });
            // Another thread has its turn: what is this reactor's is not left to that.
            if !turned {
                net.submit();
            }
        })
    };
    crate::sys::executors::Idle {
        reactor: k,
        wake,
        wait,
        look,
    }
}

impl Reactor {
    /// Starts run `c`'s reactor, if its tasks run in parallel and it has the OS, and it has none.
    pub(crate) fn start(c: &Arc<Ctx>, s: &mut State) {
        if s.sys.reactor.is_some() || s.turns.slots() < 2 {
            return;
        }
        let Some(net) = c.sys.net().cloned() else {
            return;
        };
        s.sched.set_reactor();
        let over = Arc::new(AtomicBool::new(false));
        let until = Arc::new(AtomicI64::new(i64::MAX));
        let began = Instant::now();
        let (c, done, n, at) = (c.clone(), over.clone(), net.clone(), until.clone());
        let thread = std::thread::Builder::new()
            .name("moddil-reactor".to_string())
            .spawn(move || {
                // It runs no task: the run's number for none is its own's, 0.
                crate::run::enter_task(&c, 0);
                // While the workers' reactors have connections they are looked at every so
                // often: for one whose worker has stopped looking (a call that does not return),
                // and for what a worker left to be handed to the kernel.
                let watching = |n: &Net| (1..n.reactors()).any(|k| n.busy(k));
                serve(
                    &done,
                    || {
                        // Under the run's lock, as a timer is set: one set after this is
                        // compared with what is stored here.
                        let s = c.lock();
                        let mut wait = s.sched.until_timer();
                        if watching(&n) {
                            wait = Some(wait.map_or(STALE, |w| w.min(STALE)));
                        }
                        let now = i64::try_from(began.elapsed().as_nanos()).unwrap_or(i64::MAX);
                        at.store(
                            wait.map_or(i64::MAX, |w| {
                                now.saturating_add(i64::try_from(w.as_nanos()).unwrap_or(i64::MAX))
                            }),
                            Ordering::Release,
                        );
                        wait
                    },
                    |wait| n.turn(0, wait, |events| deliver(&c, events)),
                    || {
                        n.submit();
                        for k in 1..n.reactors() {
                            if n.stale(k, STALE) {
                                n.try_turn(k, |events| deliver(&c, events));
                            }
                        }
                    },
                );
            })
            .expect("the reactor's thread");
        s.sys.reactor = Some(Reactor {
            thread,
            net,
            over,
            until,
            began,
        });
    }

    /// A timer was set, due `nanos` from now: the reactor's wait is ended if it would last
    /// longer. Called with the run's lock held.
    pub(crate) fn sooner(&self, nanos: i64) {
        let now = i64::try_from(self.began.elapsed().as_nanos()).unwrap_or(i64::MAX);
        if now.saturating_add(nanos.max(0)) < self.until.load(Ordering::Acquire) {
            self.net.wake(0);
        }
    }

    /// Stops the reactor, once the run has ended.
    pub(crate) fn stop(self) {
        self.over.store(true, Ordering::Release);
        self.net.wake(0);
        let _ = self.thread.join();
    }
}

/// The stop under `loom` or `shuttle`: a reactor whose wait a wake ends, as the OS's does
/// (`mio`'s waker: a wake before the wait ends it at once), stopped while it serves. It must
/// return, whenever the stop comes.
#[cfg(all(test, any(moddil_loom, moddil_shuttle)))]
mod model {
    use moddil_sched::Held as _;
    use std::sync::atomic::Ordering;

    use super::serve;
    use crate::sync::{Arc, AtomicBool, Mutex, thread};

    /// A wake that lasts until a wait takes it.
    #[derive(Default)]
    struct Waker {
        woken: Mutex<bool>,
        waiter: Mutex<Option<thread::Thread>>,
    }

    impl Waker {
        fn wait(&self) {
            *self.waiter.lock().held() = Some(thread::current());
            while !std::mem::take(&mut *self.woken.lock().held()) {
                thread::park();
            }
        }

        fn wake(&self) {
            *self.woken.lock().held() = true;
            if let Some(t) = self.waiter.lock().held().as_ref() {
                t.unpark();
            }
        }
    }

    fn a_stop_ends_the_reactor() {
        let over = Arc::new(AtomicBool::new(false));
        let waker = Arc::new(Waker::default());
        let (o, w) = (over.clone(), waker.clone());
        let reactor = thread::spawn(move || serve(&o, || None, |_| w.wait(), || {}));
        over.store(true, Ordering::Release);
        waker.wake();
        reactor.join().unwrap();
    }

    #[test]
    fn a_stop_ends_the_reactor_whenever_it_comes() {
        crate::sync::check(3, a_stop_ends_the_reactor);
    }
}
