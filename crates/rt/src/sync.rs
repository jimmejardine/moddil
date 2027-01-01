//! The locks, atomics, threads and thread locals of the runtime's protocols between threads:
//! `std`'s, or, built with `--cfg moddil_loom` or `--cfg moddil_shuttle`, `loom`'s or
//! `shuttle`'s, which check a protocol in every order its threads may run in, or in many random
//! ones (`ci.py loom`). Each protocol's models are its module's `model` tests.

#[cfg(moddil_loom)]
pub(crate) use loom::{
    sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicUsize},
    sync::{Arc, Mutex, MutexGuard, RwLock},
};

/// `loom`'s `thread_local!`, which takes a `const` initialiser as any other.
#[cfg(moddil_loom)]
macro_rules! loom_thread_local {
    ($(#[$attr:meta])* $vis:vis static $name:ident: $t:ty = const { $init:expr };) => {
        loom::thread_local!($(#[$attr])* $vis static $name: $t = $init);
    };
}
#[cfg(moddil_loom)]
pub(crate) use loom_thread_local as thread_local;

/// `loom`'s threads, parked as `std`'s are. `loom`'s own `park` loses an unpark when the thread
/// is marked as waiting for a lock it last took (another thread taking that lock marks it so):
/// `std` keeps it for the thread's next `park`. Here each thread has its unpark in a flag under a
/// lock, and waits on a condition variable, which `loom` checks as it does any.
#[cfg(moddil_loom)]
pub(crate) mod thread {
    use moddil_sched::Held as _;
    use std::sync::Arc;

    use loom::sync::{Condvar, Mutex};
    pub(crate) use loom::thread::{JoinHandle, ThreadId, spawn, yield_now};

    /// A thread's unpark, and its wait for one.
    #[derive(Default)]
    struct Parker {
        unparked: Mutex<bool>,
        woken: Condvar,
    }

    loom::thread_local! {
        // `std`'s `Arc`: `loom`'s, dropped with the thread's locals once a model has failed,
        // would panic again and abort the run before it reports.
        static PARKER: Arc<Parker> = Arc::default();
    }

    /// A thread, to unpark.
    #[derive(Clone)]
    pub(crate) struct Thread {
        id: ThreadId,
        parker: Arc<Parker>,
    }

    impl Thread {
        pub(crate) fn id(&self) -> ThreadId {
            self.id
        }

        pub(crate) fn unpark(&self) {
            *self.parker.unparked.lock().held() = true;
            self.parker.woken.notify_one();
        }
    }

    pub(crate) fn current() -> Thread {
        Thread {
            id: loom::thread::current().id(),
            parker: PARKER.with(Arc::clone),
        }
    }

    /// Waits until the thread is unparked, unless it has been since it last parked.
    pub(crate) fn park() {
        PARKER.with(|p| {
            let mut unparked = p.unparked.lock().held();
            while !*unparked {
                unparked = p.woken.wait(unparked).unwrap();
            }
            *unparked = false;
        });
    }
}

#[cfg(moddil_shuttle)]
pub(crate) use shuttle::{
    sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicUsize},
    sync::{Arc, Mutex, MutexGuard, RwLock},
    thread, thread_local,
};
// Some are used only by the models.
#[cfg(not(any(moddil_loom, moddil_shuttle)))]
#[allow(unused_imports)]
pub(crate) use std::{
    sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicUsize},
    sync::{Arc, Mutex, MutexGuard, RwLock},
    thread, thread_local,
};

/// The executors' work-stealing deques: `crossbeam-deque`'s, or, under `loom` or `shuttle`, which
/// cannot see `crossbeam-deque`'s atomics (they are `std`'s whatever the `cfg`), deques with
/// their interface over a lock, which they can. First in, first out, as the executors' are; a
/// steal never asks to be tried again, as `crossbeam-deque`'s may when another thread races it.
#[cfg(all(not(target_arch = "wasm32"), not(any(moddil_loom, moddil_shuttle))))]
pub(crate) mod deque {
    pub(crate) use crossbeam_deque::{Injector, Steal, Stealer, Worker};
}

#[cfg(any(moddil_loom, moddil_shuttle))]
pub(crate) mod deque {
    use moddil_sched::Held as _;
    use std::collections::VecDeque;
    use std::sync::Arc;

    pub(crate) use crossbeam_deque::Steal;

    use super::Mutex;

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

/// Runs `f` under the checker the runtime is built with: in every order its threads may run in
/// (`loom`, its preemptions bounded by `bound`), or in many random ones (`shuttle`).
#[cfg(all(test, any(moddil_loom, moddil_shuttle)))]
pub(crate) fn check(bound: usize, f: impl Fn() + Send + Sync + 'static) {
    #[cfg(moddil_loom)]
    {
        let mut model = loom::model::Builder::new();
        model.preemption_bound = Some(bound);
        model.check(f);
    }
    #[cfg(moddil_shuttle)]
    {
        let _ = bound;
        shuttle::check_random(f, 10_000);
    }
}
