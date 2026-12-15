//! Workers asleep for want of a task, and waking one (P38's stage 3): a worker with nothing to
//! do adds itself, looks for a task once more, and only then sleeps; a task queued wakes one. So
//! a task queued after the worker last looked either is found by that look or wakes it: none
//! waits with a worker asleep. A worker whose last look finds a task takes itself off again, so
//! that a wake goes to one asleep; if a wake took it off first, it passes that wake on while a
//! task is still queued (the wake's, then, or one queued since, whose wake went elsewhere).
//!
//! Its locks and its threads' parking are [`crate::sync`]'s, which `ci.py loom` checks.

use crate::sync::{Mutex, MutexGuard, thread};

/// The workers asleep.
#[derive(Default)]
pub(crate) struct Sleepers {
    asleep: Mutex<Vec<thread::Thread>>,
}

impl Sleepers {
    /// Sleeps this thread unless `found` finds a task once it is among the sleepers: what it
    /// found, if it did. It may wake with nothing to do; the caller looks again. `queued` says
    /// whether a task is still queued, for a wake this thread was given while it found one.
    pub(crate) fn sleep<T>(
        &self,
        found: impl Fn() -> Option<T>,
        queued: impl Fn() -> bool,
    ) -> Option<T> {
        let me = thread::current();
        let id = me.id();
        {
            // Once: a wake-up that came for nothing (a park may return so) leaves it on.
            let mut asleep = self.lock();
            if !asleep.iter().any(|w| w.id() == id) {
                asleep.push(me);
            }
        }
        if let Some(t) = found() {
            let mut asleep = self.lock();
            match asleep.iter().position(|w| w.id() == id) {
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
        thread::park();
        None
    }

    fn lock(&self) -> MutexGuard<'_, Vec<thread::Thread>> {
        self.asleep
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Wakes one worker asleep: whether one was.
    pub(crate) fn wake_one(&self) -> bool {
        let w = self.lock().pop();
        w.map(|w| w.unpark()).is_some()
    }

    /// Wakes every worker asleep.
    pub(crate) fn wake_all(&self) {
        for w in self.lock().drain(..) {
            w.unpark();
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
                        if let Some(t) = take().or_else(|| sleepers.sleep(take, queued)) {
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
            s.sleep(|| None::<()>, || false);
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
        assert_eq!(sleepers.sleep(|| Some(()), || false), Some(()));
        assert!(sleepers.wake_one());
        wait.recv_timeout(Duration::from_secs(10))
            .expect("the worker asleep woken");
    }

    /// A worker woken, for a task queued, as its last look finds another: it passes the wake to
    /// one asleep, while the task is still queued.
    #[test]
    fn a_wake_taken_while_a_task_was_found_is_passed_on() {
        let sleepers = Arc::new(Sleepers::default());
        let wait = one_asleep(&sleepers);
        let found = || sleepers.wake_one().then_some(());
        assert_eq!(sleepers.sleep(found, || true), Some(()));
        wait.recv_timeout(Duration::from_secs(10))
            .expect("the worker asleep woken");
    }
}
