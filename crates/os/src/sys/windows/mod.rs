//! What this crate asks of Windows: the functions `sys/unix` has too, each in the module of the
//! part of the crate that calls it, and overlapped I/O, which they and the completion port of
//! [`crate::aio`] share.

pub(crate) mod files;
pub(crate) mod interrupt;
pub(crate) mod overlapped;
pub(crate) mod process;
pub(crate) mod stdin;
pub(crate) mod term;
