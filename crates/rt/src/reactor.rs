//! The parallel runtime's reactor, for a run of `main` (`os.1`): a thread that waits in the
//! OS's wait for readiness (`moddil-os`, on `mio`) without the run's lock, until a socket is
//! ready, a signal comes or the next timer is due, and then, with the lock, delivers what came,
//! fires the timers due and gives the turns that frees to the ready tasks. So the OS's events
//! come in while tasks run; the scheduler never waits for them itself ([`moddil_sched::Scheduler::
//! set_reactor`]). Under the deterministic runtime a task that has nothing to run waits in the
//! OS's wait itself, as before.

use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::run::{Ctx, State};
use std::sync::Arc;

use crate::sync::AtomicBool;

/// A run's reactor: its thread, what wakes it, and whether the run has ended.
pub(crate) struct Reactor {
    thread: std::thread::JoinHandle<()>,
    wake: moddil_os::Wake,
    over: Arc<AtomicBool>,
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

impl Reactor {
    /// Starts run `c`'s reactor, if its tasks run in parallel and it has the OS, and it has none.
    pub(crate) fn start(c: &Arc<Ctx>, s: &mut State) {
        if s.reactor.is_some() || s.turns.slots() < 2 {
            return;
        }
        let waiter = c.os.get().and_then(|o| {
            o.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take_waiter()
        });
        let Some((mut waiter, wake)) = waiter else {
            return;
        };
        s.sched.set_reactor();
        let over = Arc::new(AtomicBool::new(false));
        let (c, done) = (c.clone(), over.clone());
        let thread = std::thread::Builder::new()
            .name("moddil-reactor".to_string())
            .spawn(move || {
                crate::run::adopt(&c);
                serve(
                    &done,
                    || c.lock().sched.until_timer(),
                    |at| waiter.wait(at),
                    || {
                        let mut s = c.lock();
                        let st = &mut *s;
                        st.sched.tick();
                        if st.turns.hand_out(&mut st.sched) {
                            crate::baton::pass_on(&c, st);
                        }
                    },
                );
            })
            .expect("the reactor's thread");
        s.reactor = Some(Reactor { thread, wake, over });
    }

    /// Wakes the reactor to look at what has come: a socket the program has just begun to watch
    /// may have been ready before.
    pub(crate) fn nudge(&self) {
        self.wake.wake();
    }

    /// Stops the reactor, once the run has ended.
    pub(crate) fn stop(self) {
        self.over.store(true, Ordering::Release);
        self.wake.wake();
        let _ = self.thread.join();
    }
}

/// The stop under `loom` or `shuttle`: a reactor whose wait a wake ends, as the OS's does
/// (`mio`'s waker: a wake before the wait ends it at once), stopped while it serves. It must
/// return, whenever the stop comes.
#[cfg(all(test, any(moddil_loom, moddil_shuttle)))]
mod model {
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
            *self.waiter.lock().unwrap() = Some(thread::current());
            while !std::mem::take(&mut *self.woken.lock().unwrap()) {
                thread::park();
            }
        }

        fn wake(&self) {
            *self.woken.lock().unwrap() = true;
            if let Some(t) = self.waiter.lock().unwrap().as_ref() {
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
