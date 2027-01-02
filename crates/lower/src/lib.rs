#![doc = include_str!("../README.md")]

mod buf;
mod builtin;
mod call;
mod declared;
mod drop;
mod emit;
mod error;
mod host;
mod ir;
mod lane;
mod made;
mod num;
mod operand;
mod place;
mod rvalue;
mod step;
mod task;
mod text;

pub use buf::Bufs;
pub use builtin::{Builtins, atomic_scalar};
pub use call::{Calls, Resolved};
pub use declared::{Declared, Form, is_closure, types_of};
pub use drop::{Drops, Heap};
pub use emit::{Ctx, Emit, Given, Run, Threads};
pub use error::Errors;
pub use host::Hosted;
pub use ir::{Cmp, FloatCmp, FloatFn, Ir};
pub use lane::{Lanes, lane_type};
pub use made::Made;
pub use num::Numbers;
pub use operand::Operands;
pub use place::{Home, PlaceRef, Places, Val};
pub use rvalue::Assigns;
pub use step::Steps;
pub use task::{Catch, Tasks};
pub use text::Texts;

use moddil_mir::CompileError;
use moddil_sema::{Num, Ty};

/// For an integer of an odd width (`num.types.3`): its width.
fn odd_width(ty: &Ty) -> Option<u32> {
    match ty {
        Ty::Num(n) if n.is_odd() => Some(n.bits()),
        _ => None,
    }
}

/// Whether `ty` is a signed integer type.
pub fn signed(ty: &Ty) -> bool {
    match ty {
        Ty::Int => true,
        Ty::Num(n) => n.is_signed() && !n.is_float(),
        _ => false,
    }
}

/// Whether `ty` is a float the machine computes with.
pub fn is_float(ty: &Ty) -> bool {
    matches!(ty, Ty::Num(Num::F32 | Num::F64))
}

/// For `f16` or `bf16`: the runtime's code for it, 0 or 1. Such a float is its bits, an `i16`,
/// and its arithmetic is done on the `f64` it is, rounded back once ([`moddil_num::half`]).
fn half_code(ty: &Ty) -> Option<u32> {
    match ty {
        Ty::Num(Num::F16) => Some(0),
        Ty::Num(Num::Bf16) => Some(1),
        _ => None,
    }
}

/// A built-in function the lowering does not have for what it is called with.
fn unsupported<T>(name: &str) -> Result<T, CompileError> {
    Err(CompileError::unsupported(format!(
        "the built-in function `{name}`"
    )))
}
