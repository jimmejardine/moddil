//! The platform of native code: tasks are coroutines on worker threads ([`baton`],
//! [`executors`]), and the OS is `moddil-host`'s.

pub(crate) mod baton;
mod deque;
mod executors;
pub(crate) mod files;
pub(crate) mod net;
mod numa;
pub(crate) mod os;
mod preempt;
mod reactor;
pub(crate) mod run;
mod sleepers;
mod whereabouts;
