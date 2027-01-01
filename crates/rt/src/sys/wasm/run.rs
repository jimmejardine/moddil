//! What a run keeps in WebAssembly beside what it keeps on every platform ([`crate::run`]):
//! nothing, as its tasks are calls the host has, on one thread.

use std::sync::Arc;

use crate::run::Ctx;
use crate::sched::SharedOs;

/// What is kept under the run's lock.
#[derive(Default)]
pub(crate) struct Locked {}

/// What needs no lock of the run's.
#[derive(Default)]
pub(crate) struct Shared {}

/// No other thread waits for what this one holds.
pub(crate) fn locking() {}

/// The host's sockets are its OS's.
pub(crate) fn has_os(_: &Shared, _: &SharedOs) {}

/// The host's events come where the run waits for them: no reactor.
pub(crate) fn start_reactor(_: &Arc<Ctx>) {}

/// One task runs at a time, whatever the run asked for.
pub(crate) fn in_parallel(_: &Arc<Ctx>) {}

/// The run waits for its earliest timer as it stands when it waits.
pub(crate) fn timer_set(_: &Locked, _: i64) {}

/// A call of the host's that waits has suspended its task, which the baton wakes.
pub(crate) fn aborted(_: &Locked) {}

/// Nothing waits for a run's end.
pub(crate) fn end() {}
