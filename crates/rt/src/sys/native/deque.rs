//! The executors' work-stealing deques: `crossbeam-deque`'s, or, under `loom` or `shuttle`, which
//! cannot see `crossbeam-deque`'s atomics (they are `std`'s whatever the `cfg`), deques with
//! their interface over a lock, which they can. First in, first out, as the executors' are; a
//! steal never asks to be tried again, as `crossbeam-deque`'s may when another thread races it.

#[cfg(not(any(moddil_loom, moddil_shuttle)))]
pub(crate) use crossbeam_deque::{Injector, Steal, Stealer, Worker};

#[cfg(any(moddil_loom, moddil_shuttle))]
pub(crate) use over_a_lock::{Injector, Steal, Stealer, Worker};

#[cfg(any(moddil_loom, moddil_shuttle))]
mod over_a_lock {
    use moddil_sched::Held as _;
    use std::collections::VecDeque;
    use std::sync::Arc;

    pub(crate) use crossbeam_deque::Steal;

    use crate::sync::Mutex;

    /// A worker's own queue.
    pub(crate) struct Worker<T>(Arc<Mutex<VecDeque<T>>>);

    /// A handle on a worker's queue, for the others to steal from.
    pub(crate) struct Stealer<T>(Arc<Mutex<VecDeque<T>>>);

    /// A queue every worker takes from.
    pub(crate) struct Injector<T>(Mutex<VecDeque<T>>);

    impl<T> Worker<T> {
        pub(crate) fn new_fifo() -> Worker<T> {
            Worker(Arc::new(Mutex::new(VecDeque::new())))
        }

        pub(crate) fn stealer(&self) -> Stealer<T> {
            Stealer(self.0.clone())
        }

        pub(crate) fn push(&self, t: T) {
            self.0.lock().held().push_back(t);
        }

        pub(crate) fn pop(&self) -> Option<T> {
            self.0.lock().held().pop_front()
        }

        pub(crate) fn is_empty(&self) -> bool {
            self.0.lock().held().is_empty()
        }
    }

    impl<T> Stealer<T> {
        pub(crate) fn is_empty(&self) -> bool {
            self.0.lock().held().is_empty()
        }

        pub(crate) fn steal(&self) -> Steal<T> {
            self.0
                .lock()
                .held()
                .pop_front()
                .map_or(Steal::Empty, Steal::Success)
        }
    }

    impl<T> Injector<T> {
        pub(crate) fn new() -> Injector<T> {
            Injector(Mutex::new(VecDeque::new()))
        }

        pub(crate) fn push(&self, t: T) {
            self.0.lock().held().push_back(t);
        }

        pub(crate) fn is_empty(&self) -> bool {
            self.0.lock().held().is_empty()
        }

        pub(crate) fn steal(&self) -> Steal<T> {
            self.0
                .lock()
                .held()
                .pop_front()
                .map_or(Steal::Empty, Steal::Success)
        }

        /// The task first in, with half the others moved to `dest`.
        pub(crate) fn steal_batch_and_pop(&self, dest: &Worker<T>) -> Steal<T> {
            let mut tasks = self.0.lock().held();
            let Some(t) = tasks.pop_front() else {
                return Steal::Empty;
            };
            let n = tasks.len().div_ceil(2);
            if n > 0 {
                dest.0.lock().held().extend(tasks.drain(..n));
            }
            Steal::Success(t)
        }
    }
}
