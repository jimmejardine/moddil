//! What this crate asks of Unix: the functions `sys/windows` has too, each in the module of the
//! part of the crate that calls it.

pub(crate) mod files;
pub(crate) mod interrupt;
pub(crate) mod process;
pub(crate) mod stdin;
pub(crate) mod term;
