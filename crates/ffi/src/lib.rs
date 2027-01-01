#![doc = include_str!("../README.md")]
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
