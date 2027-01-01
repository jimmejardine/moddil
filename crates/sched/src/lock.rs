//! The one way the runtimes take a lock.

use std::sync::LockResult;

/// What a lock guards, whatever became of the thread that held it last.
pub trait Held<G> {
    /// The guard of a lock just taken (`m.lock().held()`), or just waited with. A thread that
    /// panicked with the lock leaves it poisoned, and what it guards as it was: the runtimes
    /// change it in steps that each leave it whole, and a run that has gone wrong in one thread
    /// still has its report to write and its files to close in another.
    fn held(self) -> G;
}

impl<G> Held<G> for LockResult<G> {
    fn held(self) -> G {
        self.unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}
