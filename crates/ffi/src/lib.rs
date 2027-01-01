//! C interop for Moddil's runtimes (`reference/2027/interop.md`).
//!
//! - [`build`]: a mod's C sources (its manifest's `[c]` table) compiled by the system's C
//!   compiler, through the `cc` crate, into a static library (for `moddil build`) and a shared one
//!   (for the JIT and the MIR interpreter), cached by what went into them.
//! - [`sweep`]: what is kept of them removed, once nothing reads it.
//! - [`load`] and [`lookup`]: the C libraries a run has, and the address of a C function by its
//!   symbol, in them or in the C runtime.
//! - [`call`]: a call of a C function by its address, with arguments as words, through a
//!   trampoline per signature built with Cranelift: how the MIR interpreter calls C. How C
//!   passes a struct by value is `moddil_layout::c_abi`'s to say; [`c_signature`] makes
//!   Cranelift's signature of it.
//! - [`variadic`]: how a variadic C function is called on each target, which Cranelift has no
//!   call for: what [`call_variadic`] and native code's calls are made from.

#![allow(unsafe_code)]

mod build;
mod call;
mod includes;
mod kept;
mod libs;
pub mod variadic;

pub use build::{Built, CMake, CSpec, Part, PartKind, build};
pub use call::{
    CType, Handler, Hold, c_signature, call, call_variadic, callback, clif, with_callbacks,
};
pub use kept::{Entry, entries, mark_read, size, sweep};
pub use libs::{load, lookup};
