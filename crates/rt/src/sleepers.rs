//! Workers asleep for want of a task, and waking one (P38's stage 3): a worker with nothing to
//! do adds itself, looks for a task once more, and only then sleeps; a task queued wakes one. So
//! a task queued after the worker last looked either is found by that look or wakes it: none
//! waits with a worker asleep. A worker whose last look finds a task takes itself off again, so
//! that a wake goes to one asleep; if a wake took it off first, it passes that wake on while a
//! task is still queued (the wake's, then, or one queued since, whose wake went elsewhere).
//!
//! A worker sleeps by parking its thread, or, if it has a reactor ([`Wait`]), in the reactor's
//! wait for its sockets, which a wake ends as well: then it may wake for what the OS brought,
//! with no wake given it, and takes itself off the sleepers once it has; and what the OS brought
//! may have queued it a task that woke no worker ([`crate::executors::taking_next`]), so a wake
//! that took it off meanwhile, for another task, is passed on.
//!
//! A task that waited and is given a turn by a worker's running task wakes none at once: the
//! wake is put off until the running task is seen to run on, since one that waits next
//! leaves the woken task to its own worker ([`crate::executors::Queues::push_woken`]).
//!
//! Its locks and its threads' parking are [`crate::sync`]'s, which `ci.py loom` checks.

use std::sync::Arc;

use crate::sync::{Mutex, MutexGuard, thread};

/// What ends a worker's wait in its reactor, under way or the next.
pub(crate) type Wake = Arc<dyn Fn() + Send + Sync>;

/// How a worker with a reactor sleeps: what wakes it, and the wait, which says whether what
/// the OS brought queued this worker a task that woke no other.
pub(crate) type Wait<'a> = (&'a Wake, &'a dyn Fn() -> bool);

/// A worker asleep, and how it is woken.
struct Sleeper {
    id: thread::ThreadId,
    thread: thread::Thread,
    wake: Option<Wake>,
}

impl Sleeper {
    fn wake(self) {
        match self.wake {
            Some(wake) => wake(),
            None => self.thread.unpark(),
        }
    }
}

/// The workers asleep.
#[derive(Default)]
pub(crate) struct Sleepers {
    asleep: Mutex<Vec<Sleeper>>,
}

impl Sleepers {
    /// Sleeps this thread unless `found` finds a task once it is among the sleepers: what it
    /// found, if it did. It may wake with nothing to do; the caller looks again. `queued` says
    /// whether a task is still queued, for a wake this thread was given while it found one.
    pub(crate) fn sleep<T>(
        &self,
        found: impl Fn() -> Option<T>,
        queued: impl Fn() -> bool,
        wait: Option<Wait<'_>>,
    ) -> Option<T> {
        let me = thread::current();
        let id = me.id();
        {
            // Once: a wake-up that came for nothing (a park may return so) leaves it on.
            let mut asleep = self.lock();
            if !asleep.iter().any(|w| w.id == id) {
                asleep.push(Sleeper {
                    id,
                    thread: me,
                    wake: wait.map(|(wake, _)| wake.clone()),
                });
            }
        }
        if let Some(t) = found() {
            let mut asleep = self.lock();
            match asleep.iter().position(|w| w.id == id) {
                Some(i) => {
                    asleep.remove(i);
                }
                None => {
                    drop(asleep);
                    if queued() {
                        self.wake_one();
                    }
                }
            }
            return Some(t);
        }
        let Some((_, wait)) = wait else {
            thread::park();
            return None;
        };
        let own = wait();
        // Woken by what the OS brought, it is asleep no more; taken off by a wake while that
        // queued it a task of its own, another worker is owed the wake.
        let mut asleep = self.lock();
        match asleep.iter().position(|w| w.id == id) {
            Some(i) => {
                asleep.remove(i);
            }
            None => {
                drop(asleep);
                if own {
                    self.wake_one();
                }
            }
        }
        None
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Sleeper>> {
        self.asleep
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Wakes one worker asleep: whether one was.
    pub(crate) fn wake_one(&self) -> bool {
        let w = self.lock().pop();
        w.map(Sleeper::wake).is_some()
    }

    /// Wakes every worker asleep.
    pub(crate) fn wake_all(&self) {
        let all: Vec<Sleeper> = self.lock().drain(..).collect();
        for w in all {
            w.wake();
        }
    }
}

/// The protocol under `loom` or `shuttle`: workers taking tasks that others queue, each
/// sleeping when it finds none. A lost wake-up would leave a worker asleep with a task queued,
/// which they report as a deadlock.
#[cfg(all(test, any(moddil_loom, moddil_shuttle)))]
mod model {
    use std::collections::VecDeque;

    use super::Sleepers;
    use crate::sync::{Arc, Mutex, thread};

    /// Two workers take two tasks, queued by a third thread, each queued then a worker woken.
    fn two_workers_take_two_tasks() {
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let sleepers = Arc::new(Sleepers::default());
        let workers: Vec<_> = (0..2)
            .map(|_| {
                let (queue, sleepers) = (queue.clone(), sleepers.clone());
                thread::spawn(move || {
                    let take = || queue.lock().unwrap().pop_front();
                    let queued = || !queue.lock().unwrap().is_empty();
                    loop {
                        if let Some(t) = take().or_else(|| sleepers.sleep(take, queued, None)) {
                            return t;
                        }
                    }
                })
            })
            .collect();
        for t in 0..2 {
            queue.lock().unwrap().push_back(t);
            sleepers.wake_one();
        }
        let mut got: Vec<i32> = workers.into_iter().map(|w| w.join().unwrap()).collect();
        got.sort_unstable();
        assert_eq!(got, [0, 1]);
    }

    #[test]
    fn no_task_waits_with_a_worker_asleep() {
        crate::sync::check(3, two_workers_take_two_tasks);
    }

    /// A reactor's wait, which a wake ends, under way or the next (as `mio`'s waker does).
    #[derive(Default)]
    struct Reactor {
        woken: Mutex<bool>,
        waiter: Mutex<Option<thread::Thread>>,
    }

    impl Reactor {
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

    /// Two workers, each asleep in a reactor of its own, and two tasks: one queued for either,
    /// with a wake, and one the first worker's reactor brings it, which wakes no other and
    /// which it runs for good. The wake may take the first worker as its reactor wakes it: the
    /// second is then owed it, or the queued task would wait for a worker that never looks.
    fn two_workers_in_reactors_take_two_tasks() {
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let brought = Arc::new(Mutex::new(None));
        let arrived = Arc::new(Mutex::new(false));
        let left = Arc::new(Mutex::new(2));
        let sleepers = Arc::new(Sleepers::default());
        let reactors: Vec<Arc<Reactor>> = (0..2).map(|_| Arc::default()).collect();
        let workers: Vec<_> = (0..2)
            .map(|w| {
                let (queue, sleepers, left) = (queue.clone(), sleepers.clone(), left.clone());
                let (brought, reactor) = (brought.clone(), reactors[w].clone());
                let arrived = arrived.clone();
                thread::spawn(move || {
                    let own = || (w == 0).then(|| brought.lock().unwrap().take()).flatten();
                    let take = || own().or_else(|| queue.lock().unwrap().pop_front());
                    // As a worker's look: a task, or the run's end.
                    let look = || match *left.lock().unwrap() {
                        0 => Some(None),
                        _ => take().map(Some),
                    };
                    let queued = || !queue.lock().unwrap().is_empty();
                    let wake: super::Wake = {
                        let reactor = reactor.clone();
                        std::sync::Arc::new(move || reactor.wake())
                    };
                    // The worker itself brings what arrived at its reactor, in its wait.
                    let wait = || {
                        reactor.wait();
                        let came = w == 0 && std::mem::take(&mut *arrived.lock().unwrap());
                        if came {
                            *brought.lock().unwrap() = Some(1);
                        }
                        came
                    };
                    let mut taken = 0;
                    loop {
                        let found =
                            look().or_else(|| sleepers.sleep(look, queued, Some((&wake, &wait))));
                        match found {
                            Some(Some(t)) => {
                                taken += 1;
                                let mut left = left.lock().unwrap();
                                *left -= 1;
                                if *left == 0 {
                                    drop(left);
                                    sleepers.wake_all();
                                }
                                // The one its reactor brought runs for good.
                                if t == 1 {
                                    return taken;
                                }
                            }
                            Some(None) => return taken,
                            None => {}
                        }
                    }
                })
            })
            .collect();
        let os = {
            let (arrived, reactor) = (arrived.clone(), reactors[0].clone());
            thread::spawn(move || {
                *arrived.lock().unwrap() = true;
                reactor.wake();
            })
        };
        queue.lock().unwrap().push_back(0);
        sleepers.wake_one();
        os.join().unwrap();
        let taken: i32 = workers.into_iter().map(|w| w.join().unwrap()).sum();
        assert_eq!(taken, 2);
    }

    #[test]
    fn no_task_waits_with_a_worker_asleep_in_its_reactor() {
        crate::sync::check(2, two_workers_in_reactors_take_two_tasks);
    }
}

#[cfg(all(test, not(any(moddil_loom, moddil_shuttle))))]
mod tests {
    use std::sync::Arc;
    use std::sync::mpsc;
    use std::time::Duration;

    use super::Sleepers;

    /// Starts a worker that sleeps, once it is among the sleepers: the channel it reports its
    /// waking on.
    fn one_asleep(sleepers: &Arc<Sleepers>) -> mpsc::Receiver<()> {
        let (woken, wait) = mpsc::channel();
        let s = sleepers.clone();
        std::thread::spawn(move || {
            s.sleep(|| None::<()>, || false, None);
            woken.send(()).unwrap();
        });
        while sleepers.lock().is_empty() {
            std::thread::yield_now();
        }
        wait
    }

    /// A worker that finds a task once it is among the sleepers, above one asleep: the next wake
    /// goes to the one asleep, not to it.
    #[test]
    fn a_wake_goes_to_a_worker_asleep() {
        let sleepers = Arc::new(Sleepers::default());
        let wait = one_asleep(&sleepers);
        assert_eq!(sleepers.sleep(|| Some(()), || false, None), Some(()));
        assert!(sleepers.wake_one());
        wait.recv_timeout(Duration::from_secs(10))
            .expect("the worker asleep woken");
    }

    /// A worker with a reactor is woken through it, and one whose wait the OS ended, with no
    /// wake given it, is asleep no more: the next wake finds no one.
    #[test]
    fn a_worker_in_its_reactor_is_woken_through_it_and_leaves_when_the_os_wakes_it() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let sleepers = Sleepers::default();
        let woken = Arc::new(AtomicUsize::new(0));
        let wake: super::Wake = {
            let woken = woken.clone();
            Arc::new(move || {
                woken.fetch_add(1, Ordering::AcqRel);
            })
        };
        // The wait ends as a wake comes: the wake took it off.
        let wait = || {
            assert!(sleepers.wake_one());
            false
        };
        assert_eq!(
            sleepers.sleep(|| None::<()>, || false, Some((&wake, &wait))),
            None
        );
        assert_eq!(woken.load(Ordering::Acquire), 1);
        assert!(!sleepers.wake_one());
        // The wait ends for what the OS brought: it takes itself off.
        let wait = || false;
        assert_eq!(
            sleepers.sleep(|| None::<()>, || false, Some((&wake, &wait))),
            None
        );
        assert!(!sleepers.wake_one());
        assert_eq!(woken.load(Ordering::Acquire), 1);
    }

    /// A worker in its reactor that a wake took off the sleepers, as what the OS brought queued
    /// it a task of its own: another worker is owed the wake, and gets it.
    #[test]
    fn a_wake_taken_as_the_os_brought_a_task_is_passed_on() {
        let sleepers = Arc::new(Sleepers::default());
        let asleep = one_asleep(&sleepers);
        let wake: super::Wake = Arc::new(|| {});
        let wait = || {
            // The wake meant for the task another thread queued takes this worker, last on.
            assert!(sleepers.wake_one());
            true
        };
        assert_eq!(
            sleepers.sleep(|| None::<()>, || false, Some((&wake, &wait))),
            None
        );
        asleep
            .recv_timeout(Duration::from_secs(10))
            .expect("the worker asleep woken");
    }

    /// A worker woken, for a task queued, as its last look finds another: it passes the wake to
    /// one asleep, while the task is still queued.
    #[test]
    fn a_wake_taken_while_a_task_was_found_is_passed_on() {
        let sleepers = Arc::new(Sleepers::default());
        let wait = one_asleep(&sleepers);
        let found = || sleepers.wake_one().then_some(());
        assert_eq!(sleepers.sleep(found, || true, None), Some(()));
        wait.recv_timeout(Duration::from_secs(10))
            .expect("the worker asleep woken");
    }
}
