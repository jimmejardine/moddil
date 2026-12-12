//! Values a task drops in another (`__drop_in`): what an `Rc` dropped by a task other than the
//! one its counts are biased to hands that task, to merge the counts (`specs/memory.md`: Biased
//! reference counting, the merge queue).
//!
//! Each task of a run has a queue from its start to its end. A value dropped in a task that may
//! be running at once (under the parallel runtime, a task other than the dropping one, not yet
//! ended) waits in its queue until the task drains it: when it resumes, and at its end. Any other
//! is dropped at once: one task of a run runs at a time, or the task it is for has ended, and
//! neither then changes what the value's glue reads.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::baton::{self, DropFn};

/// A value to drop, with its glue.
type Value = (DropFn, Vec<u8>);

/// A run's queues, one a task from its start to its end.
#[derive(Default)]
pub(crate) struct Deferred {
    queues: Mutex<HashMap<usize, Vec<Value>>>,
    /// How many values wait in all the queues: a resuming task with none to drain takes no lock.
    waiting: AtomicUsize,
}

impl Deferred {
    fn queues(&self) -> std::sync::MutexGuard<'_, HashMap<usize, Vec<Value>>> {
        self.queues
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Task `t` has started: values may be queued to it until it ends.
    pub(crate) fn open(&self, t: usize) {
        self.queues().insert(t, Vec::new());
    }

    /// Queues the value of `n` bytes at `v`, with glue `drop`, to task `t`, if `t` has not ended:
    /// whether it did. If it did not, the value is still the caller's.
    pub(crate) fn queue(&self, t: usize, v: *const u8, n: u64, drop: DropFn) -> bool {
        let mut q = self.queues();
        let Some(values) = q.get_mut(&t) else {
            return false;
        };
        values.push((drop, crate::run::bytes(v, n)));
        self.waiting.fetch_add(1, Ordering::Release);
        true
    }

    /// Whether any value waits in a queue.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn waiting(&self) -> bool {
        self.waiting.load(Ordering::Acquire) != 0
    }

    /// Drops the values queued to task `t`, which runs now (on this thread), until none is left:
    /// 0, or the status of a trap in one's destructor (the rest are left).
    pub(crate) fn drain(&self, t: usize) -> u8 {
        while self.waiting.load(Ordering::Acquire) != 0 {
            let values = match self.queues().get_mut(&t) {
                Some(values) if !values.is_empty() => std::mem::take(values),
                _ => return 0,
            };
            self.waiting.fetch_sub(values.len(), Ordering::Relaxed);
            let status = drop_each(values);
            if status != 0 {
                return status;
            }
        }
        0
    }

    /// Task `t` ends: what was queued to it is dropped now, and what would be later is dropped
    /// where it is let go. 0, or the status of a trap in a destructor.
    pub(crate) fn close(&self, t: usize) -> u8 {
        let Some(values) = self.queues().remove(&t) else {
            return 0;
        };
        self.waiting.fetch_sub(values.len(), Ordering::Relaxed);
        drop_each(values)
    }
}

/// Drops `values` in order: 0, or the status of the first trap (the rest are left).
fn drop_each(values: Vec<Value>) -> u8 {
    for (d, mut v) in values {
        let status = baton::call_drop(d, v.as_mut_ptr());
        if status != 0 {
            return status as u8;
        }
    }
    0
}
