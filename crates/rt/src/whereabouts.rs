//! Where a task is, under the parallel runtime: waiting, queued for a worker, running, or given
//! a turn again while it runs. It changes atomically, so a worker files and resumes a task
//! without the run's lock, and a task given a turn is queued once: by the run's lock's holder
//! if it waits, or by its worker once it has suspended if it runs.

use crate::sync::AtomicU8;
use std::sync::atomic::Ordering;

/// Suspended, or not started, with no turn queued.
const IDLE: u8 = 0;
/// Given a turn, in its executor's queues once.
const QUEUED: u8 = 1;
/// On a worker, which alone touches its coroutine.
const RUNNING: u8 = 2;
/// Running, and given a turn again before it suspended.
const AGAIN: u8 = 3;

pub(crate) struct Whereabouts(AtomicU8);

impl Whereabouts {
    /// A task not started.
    pub(crate) fn new() -> Whereabouts {
        Whereabouts(AtomicU8::new(IDLE))
    }

    /// Gives the task a turn: whether the caller is to queue it. One that runs is queued again
    /// by its worker once it has suspended ([`Whereabouts::suspended`]); one queued has its turn.
    pub(crate) fn give_turn(&self) -> bool {
        loop {
            let now = self.0.load(Ordering::Acquire);
            let then = match now {
                IDLE => QUEUED,
                RUNNING => AGAIN,
                _ => return false,
            };
            if self
                .0
                .compare_exchange(now, then, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return now == IDLE;
            }
        }
    }

    /// A worker has taken the task from the queues, to run it.
    pub(crate) fn taken(&self) {
        self.0.store(RUNNING, Ordering::Release);
    }

    /// The task has suspended on its worker: whether the worker is to queue it again, as it
    /// was given a turn meanwhile.
    pub(crate) fn suspended(&self) -> bool {
        if self
            .0
            .compare_exchange(RUNNING, IDLE, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return false;
        }
        self.0.store(QUEUED, Ordering::Release);
        true
    }

    /// The task has suspended on its worker to be queued on another executor, for a blocking
    /// call, which its worker does: it holds no turn, so none is given it before the call has
    /// returned (but in an aborted run, whose tasks go on only to end).
    pub(crate) fn moved(&self) {
        self.0.store(QUEUED, Ordering::Release);
    }

    /// The task runs on without suspending, keeping its turn: a turn given it meanwhile is
    /// the one it has.
    pub(crate) fn runs_on(&self) {
        let _ = self
            .0
            .compare_exchange(AGAIN, RUNNING, Ordering::AcqRel, Ordering::Acquire);
    }
}

/// The protocol under `loom` or `shuttle`: a task's turns given by one thread (the run's lock's
/// holder) while its worker runs and suspends it. Each turn given must queue it once, and a
/// task is never in the queues twice.
#[cfg(all(test, any(moddil_loom, moddil_shuttle)))]
mod model {
    use std::sync::atomic::Ordering;

    use super::Whereabouts;
    use crate::sync::{Arc, AtomicU8, thread};

    /// A task running is given a turn while it suspends: queued once, by one of the two.
    fn a_turn_given_while_it_suspends() {
        let w = Arc::new(Whereabouts::new());
        w.give_turn();
        w.taken();
        let queued = Arc::new(AtomicU8::new(0));
        let (w2, q2) = (w.clone(), queued.clone());
        let giver = thread::spawn(move || {
            if w2.give_turn() {
                q2.fetch_add(1, Ordering::SeqCst);
            }
        });
        if w.suspended() {
            queued.fetch_add(1, Ordering::SeqCst);
        }
        giver.join().unwrap();
        assert_eq!(queued.load(Ordering::SeqCst), 1);
    }

    /// A task queued and taken by a worker, which runs it and suspends it, while the giver gives
    /// it a turn again: then it is queued once more, whichever came first.
    fn a_turn_given_again_while_it_runs() {
        let w = Arc::new(Whereabouts::new());
        let queued = Arc::new(AtomicU8::new(0));
        assert!(w.give_turn());
        let (w2, q2) = (w.clone(), queued.clone());
        let worker = thread::spawn(move || {
            w2.taken();
            if w2.suspended() {
                q2.fetch_add(1, Ordering::SeqCst);
            }
        });
        // Given again: queued, if the worker has filed it; else marked, or merged into the turn
        // it has queued.
        if w.give_turn() {
            queued.fetch_add(1, Ordering::SeqCst);
        }
        worker.join().unwrap();
        assert!(queued.load(Ordering::SeqCst) <= 1);
    }

    /// A task given a turn again while it runs, which then keeps running without suspending:
    /// its worker does not queue it once it does suspend.
    fn a_task_that_runs_on_is_not_queued_again() {
        let w = Whereabouts::new();
        w.give_turn();
        w.taken();
        w.give_turn();
        w.runs_on();
        assert!(!w.suspended());
    }

    #[test]
    fn a_turn_is_queued_once() {
        crate::sync::check(3, a_turn_given_while_it_suspends);
        crate::sync::check(3, a_turn_given_again_while_it_runs);
        crate::sync::check(3, a_task_that_runs_on_is_not_queued_again);
    }
}
