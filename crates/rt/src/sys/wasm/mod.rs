//! The platform of WebAssembly: one thread, on which the host resumes each task's call ([`baton`]),
//! and the host's OS.

pub(crate) mod baton;
pub(crate) mod files;
pub(crate) mod net;
pub(crate) mod os;
pub(crate) mod run;
