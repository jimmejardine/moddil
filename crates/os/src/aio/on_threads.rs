//! The OS has no file I/O that goes on while its caller does (macOS, FreeBSD): nothing is able
//! to, so nothing is ever under way, and the blocking executor does each operation.

use std::convert::Infallible;

use super::Op;
use crate::files::Handle;

/// An operation submitted ([`submit`]): none is.
pub struct Pending(Infallible);

impl Pending {
    /// Its result, once it has completed.
    #[must_use]
    pub fn result(&self) -> Option<i64> {
        match self.0 {}
    }

    /// The bytes a completed read gave, copied into `out`: its result.
    #[must_use]
    pub fn read_into(&self, _: &mut [u8]) -> i64 {
        match self.0 {}
    }

    /// Asks the OS to end the operation soon.
    pub fn cancel(&self) {
        match self.0 {}
    }

    /// What cancels it, for another thread to keep.
    #[must_use]
    pub fn canceller(&self) -> Canceller {
        match self.0 {}
    }
}

/// What cancels an operation or a walk under way: none is.
#[derive(Clone)]
pub struct Canceller(Infallible);

impl Canceller {
    /// Asks the OS to end it soon.
    pub fn cancel(&self) {
        match self.0 {}
    }
}

/// How this process does file I/O while its tasks go on.
#[must_use]
pub fn backend() -> &'static str {
    "threads"
}

/// Whether [`submit`] can do an operation on a file: never, so the caller does it on a thread
/// that may wait.
#[must_use]
pub fn able(_: &Handle, _: bool) -> bool {
    false
}

/// Submits an operation, which [`able`] said can be.
///
/// # Panics
///
/// Always: [`able`] says that none can be.
#[must_use]
pub fn submit(_: &Handle, _: Op, _: Box<dyn FnOnce() + Send>) -> Pending {
    unreachable!("nothing is able to")
}
