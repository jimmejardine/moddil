//! No path is opened while its caller goes on, but on Linux: no walk is ever made.

use std::convert::Infallible;

use super::Canceller;
use crate::files::{OTHER, Paths};

/// A path to open a step at a time, for [`submit_walk`]: none is made.
pub struct Walk(Infallible);

/// A walk submitted ([`submit_walk`]).
pub struct Walked(Infallible);

impl Walked {
    /// What it ended with, once.
    #[must_use]
    pub fn take(&self) -> Option<Result<std::fs::File, i64>> {
        match self.0 {}
    }

    /// Asks the kernel to end the step under way soon.
    pub fn cancel(&self) {
        match self.0 {}
    }

    /// What cancels it, for another thread to keep.
    #[must_use]
    pub fn canceller(&self) -> Canceller {
        match self.0 {}
    }
}

/// Whether [`submit_walk`] can open a path: never.
#[must_use]
pub fn able_walk() -> bool {
    false
}

/// Submits `walk`, which [`able_walk`] said can be.
#[must_use]
#[allow(clippy::needless_pass_by_value, reason = "as `walk`'s takes it")]
pub fn submit_walk(walk: Walk, _: Box<dyn FnOnce() + Send>) -> Walked {
    match walk.0 {}
}

impl Paths {
    /// [`Paths::open`], as a walk.
    ///
    /// # Errors
    ///
    /// `OTHER`, always: [`able_walk`] says that none can be.
    pub fn walk_open(&self, _: i64, _: &str, _: i64) -> Result<Walk, i64> {
        Err(OTHER)
    }

    /// [`Paths::stat`], as a walk.
    ///
    /// # Errors
    ///
    /// As [`Paths::walk_open`].
    pub fn walk_stat(&self, _: i64, _: &str, _: bool) -> Result<Walk, i64> {
        Err(OTHER)
    }
}
