//! A scalar: what a register or a memory cell holds, whatever the backend names it.

use moddil_sema::{Num, Ty};

/// A machine scalar: an integer of a width (a pointer is the integer of the target's word), or
/// a float. A backend turns it into its own type at its edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scalar {
    /// 8 bits: `i8`, `u8`, `bool`.
    I8,
    /// 16 bits: `i16`, `u16`, and the bits of an `f16` or a `bf16`.
    I16,
    /// 32 bits: `i32`, `u32`, `char`; a word on wasm32.
    I32,
    /// 64 bits: `int`, `u64`; a word on the native targets.
    I64,
    /// 128 bits: `i128`, `u128`.
    I128,
    /// `f32`.
    F32,
    /// `f64`.
    F64,
}

impl Scalar {
    /// How many bytes it is.
    #[must_use]
    pub const fn bytes(self) -> u32 {
        match self {
            Scalar::I8 => 1,
            Scalar::I16 => 2,
            Scalar::I32 | Scalar::F32 => 4,
            Scalar::I64 | Scalar::F64 => 8,
            Scalar::I128 => 16,
        }
    }

    /// How many bits it is.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.bytes() * 8
    }

    /// Whether it is a float.
    #[must_use]
    pub const fn is_float(self) -> bool {
        matches!(self, Scalar::F32 | Scalar::F64)
    }

    /// The integer of `bytes` bytes: 1, 2, 4 or 16, and 8 for anything else.
    #[must_use]
    pub const fn int(bytes: u32) -> Scalar {
        match bytes {
            1 => Scalar::I8,
            2 => Scalar::I16,
            4 => Scalar::I32,
            16 => Scalar::I128,
            _ => Scalar::I64,
        }
    }
}

/// The scalar a value of scalar type `ty` is on a target whose pointers are `word`s: `None` for
/// `()`.
///
/// # Errors
///
/// A type that is not a scalar.
pub fn scalar_of(ty: &Ty, word: Scalar) -> Result<Option<Scalar>, String> {
    Ok(Some(match ty {
        Ty::Unit | Ty::Never => return Ok(None),
        Ty::Int => Scalar::I64,
        // A borrow is a pointer, a word.
        Ty::Ref(..) | Ty::Ptr(..) | Ty::FnPtr(..) => word,
        Ty::Bool => Scalar::I8,
        Ty::Char => Scalar::I32,
        Ty::Num(n) => match n {
            Num::I8 | Num::U8 => Scalar::I8,
            // A 16-bit float is its bits: its arithmetic is the runtime's, on `f64`s.
            Num::I16 | Num::U16 | Num::F16 | Num::Bf16 => Scalar::I16,
            Num::I32 | Num::U32 => Scalar::I32,
            Num::U64 => Scalar::I64,
            // As wide as a pointer (`num.types.2`).
            Num::Usize | Num::Isize => word,
            Num::I128 | Num::U128 => Scalar::I128,
            Num::F32 => Scalar::F32,
            Num::F64 => Scalar::F64,
            // An odd width, in the next standard one (`num.types.3`).
            Num::Odd { .. } => match n.storage() {
                Some(s) => return scalar_of(&Ty::Num(s), word),
                None => Scalar::I64,
            },
        },
        t => return Err(format!("a value of type `{t}`")),
    }))
}

/// Number type `n` on a target whose pointers are `word`s: `usize` and `isize` as the
/// integers of that width (`num.types.2`), for the runtime's conversions and text.
#[must_use]
pub fn word_num(n: Num, word: Scalar) -> Num {
    match (n, word.bits()) {
        (Num::Usize, 32) => Num::U32,
        (Num::Isize, 32) => Num::I32,
        _ => n,
    }
}
