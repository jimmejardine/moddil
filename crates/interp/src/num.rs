//! The sized integers and the floats (`num.types.1`): a value is its type and its bits, and the
//! operators work at the type's width. Integers wrap here; the MIR checks for overflow first.
//! Floats follow IEEE 754, and their functions come from the `libm` crate, so every platform
//! gives the same bits.

use moddil_cast::Low;
use moddil_mir::{BinOp, UnOp};
use moddil_sema::Num;

use crate::value::Value;

thread_local! {
    /// Whether the program run on this thread is for a target whose pointers are 32 bits wide:
    /// its consts, which are evaluated here, are to be what they are there (`num.types.2`).
    static NARROW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The width of a pointer on the target of the program this thread runs, until it is dropped.
pub(crate) struct Word(bool);

impl Word {
    /// That of `target`.
    pub(crate) fn of(target: &moddil_syntax::target::Target) -> Word {
        let narrow = target.arch == moddil_syntax::target::Arch::Wasm32;
        Word(NARROW.replace(narrow))
    }
}

impl Drop for Word {
    fn drop(&mut self) {
        NARROW.set(self.0);
    }
}

/// `n`, but `usize` and `isize` as the integer of a pointer's width if that is 32 bits here.
fn sized(n: Num) -> Num {
    match n {
        Num::Usize if NARROW.get() => Num::U32,
        Num::Isize if NARROW.get() => Num::I32,
        n => n,
    }
}

/// The bits that hold a value of `n`.
fn mask(n: Num) -> u128 {
    let n = sized(n);
    if n.bits() == 128 {
        u128::MAX
    } else {
        (1u128 << n.bits()) - 1
    }
}

/// An integer of type `n` with bits `bits`, as an `i128` (exact but for `u128` past `i128::MAX`).
pub(crate) fn signed(n: Num, bits: u128) -> i128 {
    let n = sized(n);
    if n.is_signed() {
        let shift = 128 - n.bits();
        (bits.cast_signed() << shift) >> shift
    } else {
        bits.cast_signed()
    }
}

/// The value of type `n` for the integer `v`, wrapped to its width.
pub(crate) fn int(n: Num, v: i128) -> Value {
    Value::Num(n, v.cast_unsigned() & mask(n))
}

/// For `f16` or `bf16`: which 16-bit float, as the runtime knows them.
pub(crate) fn half(n: Num) -> Option<moddil_mir::half::Half> {
    match n {
        Num::F16 => Some(moddil_mir::half::Half::F16),
        Num::Bf16 => Some(moddil_mir::half::Half::Bf16),
        _ => None,
    }
}

/// The `f64` a float value holds (an `f32`, `f16` or `bf16` widened exactly).
pub(crate) fn float(n: Num, bits: u128) -> f64 {
    if let Some(h) = half(n) {
        return moddil_mir::half::to_f64(h, bits.low::<u16>());
    }
    match n {
        Num::F32 => f64::from(f32::from_bits(bits.low::<u32>())),
        _ => f64::from_bits(bits.low::<u64>()),
    }
}

/// The value of float type `n` for `v`, rounded to it if it is narrower than an `f64`.
pub(crate) fn from_float(n: Num, v: f64) -> Value {
    if let Some(h) = half(n) {
        return Value::Num(n, u128::from(moddil_mir::half::from_f64(h, v)));
    }
    match n {
        Num::F32 => Value::Num(n, u128::from(moddil_cast::nearest_f32(v).to_bits())),
        _ => Value::Num(n, u128::from(v.to_bits())),
    }
}

/// `op` on an `f32`, computed in `f32` (not in `f64` and rounded: the result is the same for
/// `+ - * /`, but this says what is meant).
fn f32_op(op: BinOp, a: f32, b: f32) -> Value {
    let r = match op {
        BinOp::Add => a + b,
        BinOp::Sub => a - b,
        BinOp::Mul => a * b,
        BinOp::Div => a / b,
        BinOp::Rem => a % b,
        BinOp::Lt => return Value::Bool(a < b),
        BinOp::Le => return Value::Bool(a <= b),
        BinOp::Gt => return Value::Bool(a > b),
        BinOp::Ge => return Value::Bool(a >= b),
        BinOp::Eq => return Value::Bool(a == b),
        BinOp::Ne => return Value::Bool(a != b),
        op => unreachable!("{op:?} on floats"),
    };
    Value::Num(Num::F32, u128::from(r.to_bits()))
}

fn f64_op(op: BinOp, a: f64, b: f64) -> Value {
    let r = match op {
        BinOp::Add => a + b,
        BinOp::Sub => a - b,
        BinOp::Mul => a * b,
        BinOp::Div => a / b,
        BinOp::Rem => a % b,
        BinOp::Lt => return Value::Bool(a < b),
        BinOp::Le => return Value::Bool(a <= b),
        BinOp::Gt => return Value::Bool(a > b),
        BinOp::Ge => return Value::Bool(a >= b),
        BinOp::Eq => return Value::Bool(a == b),
        BinOp::Ne => return Value::Bool(a != b),
        op => unreachable!("{op:?} on floats"),
    };
    Value::Num(Num::F64, u128::from(r.to_bits()))
}

/// `a op b` on two values of type `n`.
pub(crate) fn binary(op: BinOp, n: Num, a: u128, b: u128) -> Value {
    match n {
        Num::F32 => {
            return f32_op(
                op,
                f32::from_bits(a.low::<u32>()),
                f32::from_bits(b.low::<u32>()),
            );
        }
        Num::F64 => {
            return f64_op(
                op,
                f64::from_bits(a.low::<u64>()),
                f64::from_bits(b.low::<u64>()),
            );
        }
        // A 16-bit float's, on the `f64`s it is, rounded once.
        n if n.is_half() => {
            return match f64_op(op, float(n, a), float(n, b)) {
                Value::Num(_, r) => from_float(n, f64::from_bits(r.low::<u64>())),
                v => v,
            };
        }
        _ => {}
    }
    // Comparisons, by the type's order.
    let cmp = if n.is_signed() {
        signed(n, a).cmp(&signed(n, b))
    } else {
        a.cmp(&b)
    };
    use std::cmp::Ordering::{Equal, Greater, Less};
    match op {
        BinOp::Eq => return Value::Bool(cmp == Equal),
        BinOp::Ne => return Value::Bool(cmp != Equal),
        BinOp::Lt => return Value::Bool(cmp == Less),
        BinOp::Le => return Value::Bool(cmp != Greater),
        BinOp::Gt => return Value::Bool(cmp == Greater),
        BinOp::Ge => return Value::Bool(cmp != Less),
        _ => {}
    }
    let m = mask(n);
    let r = if n.is_signed() {
        let (x, y) = (signed(n, a), signed(n, b));
        (match op {
            BinOp::Add => x.wrapping_add(y),
            BinOp::Sub => x.wrapping_sub(y),
            BinOp::Mul => x.wrapping_mul(y),
            BinOp::Div => x.wrapping_div(y),
            BinOp::Rem => x.wrapping_rem(y),
            BinOp::BitAnd => x & y,
            BinOp::BitOr => x | y,
            BinOp::BitXor => x ^ y,
            BinOp::Shl => x.wrapping_shl(y.low::<u32>()),
            BinOp::Shr => x.wrapping_shr(y.low::<u32>()),
            op => unreachable!("{op:?} on integers"),
        })
        .cast_unsigned()
    } else {
        match op {
            BinOp::Add => a.wrapping_add(b),
            BinOp::Sub => a.wrapping_sub(b),
            BinOp::Mul => a.wrapping_mul(b),
            BinOp::Div => a / b,
            BinOp::Rem => a % b,
            BinOp::BitAnd => a & b,
            BinOp::BitOr => a | b,
            BinOp::BitXor => a ^ b,
            BinOp::Shl => a.wrapping_shl(b.low::<u32>()),
            BinOp::Shr => a.wrapping_shr(b.low::<u32>()),
            op => unreachable!("{op:?} on integers"),
        }
    };
    Value::Num(n, r & m)
}

/// Whether `a op b` overflows type `n`, or shifts by an amount out of its width.
pub(crate) fn overflows(op: BinOp, n: Num, a: u128, b: u128) -> bool {
    if n.is_float() {
        return false;
    }
    let n = sized(n);
    let a = a & mask(n);
    let width = n.bits();
    match op {
        BinOp::Shl | BinOp::Shr => {
            let shift = if n.is_signed() {
                signed(n, b)
            } else {
                b.cast_signed()
            };
            if !(0..i128::from(width)).contains(&shift) {
                return true;
            }
            if op == BinOp::Shr {
                return false;
            }
            // `<<` overflows when bits (or the sign) are lost.
            let back = binary(
                BinOp::Shr,
                n,
                match binary(BinOp::Shl, n, a, b) {
                    Value::Num(_, r) => r,
                    _ => unreachable!("an integer"),
                },
                b,
            );
            back != Value::Num(n, a)
        }
        _ if n == Num::U128 => match op {
            BinOp::Add => a.checked_add(b).is_none(),
            BinOp::Sub => a.checked_sub(b).is_none(),
            BinOp::Mul => a.checked_mul(b).is_none(),
            _ => false,
        },
        _ if n == Num::I128 => {
            let (x, y) = (a.cast_signed(), b.cast_signed());
            match op {
                BinOp::Add => x.checked_add(y).is_none(),
                BinOp::Sub => x.checked_sub(y).is_none(),
                BinOp::Mul => x.checked_mul(y).is_none(),
                BinOp::Div => x.checked_div(y).is_none(),
                _ => false,
            }
        }
        _ => {
            // Narrower than 128 bits: in an `i128` (which an odd width past 64 bits may
            // overflow, as it overflows its own range then), then checked against the range.
            let (x, y) = (signed(n, a), signed(n, b));
            let r = match op {
                BinOp::Add => x.checked_add(y),
                BinOp::Sub => x.checked_sub(y),
                BinOp::Mul => x.checked_mul(y),
                BinOp::Div if y != 0 => x.checked_div(y),
                _ => return false,
            };
            let (lo, hi) = n.int_range();
            r.is_none_or(|r| r < lo || r > hi)
        }
    }
}

/// `op` on a value of type `n`.
pub(crate) fn unary(op: UnOp, n: Num, a: u128) -> Value {
    match (op, n) {
        (UnOp::Neg, Num::F32) => {
            Value::Num(n, u128::from((-f32::from_bits(a.low::<u32>())).to_bits()))
        }
        (UnOp::Neg, Num::F64) => {
            Value::Num(n, u128::from((-f64::from_bits(a.low::<u64>())).to_bits()))
        }
        (UnOp::Neg, Num::F16 | Num::Bf16) => Value::Num(n, a ^ 0x8000),
        (UnOp::Neg, _) => int(n, signed(n, a).wrapping_neg()),
        (UnOp::Not, _) => Value::Num(n, !a & mask(n)),
    }
}

/// Whether negating `a` of type `n` overflows: it is the least value of a signed type.
pub(crate) fn neg_overflows(n: Num, a: u128) -> bool {
    n.is_signed() && signed(n, a) == sized(n).int_range().0
}

/// How a value of type `n` is written: `3`, `-1`, `1.5`, `inf`, `NaN`.
pub(crate) fn text(n: Num, bits: u128) -> String {
    match n {
        Num::F32 => format!("{:?}", f32::from_bits(bits.low::<u32>())),
        Num::F64 => format!("{:?}", f64::from_bits(bits.low::<u64>())),
        n if n.is_half() => moddil_mir::num_text(n, bits),
        n if n.is_signed() => signed(n, bits).to_string(),
        _ => bits.to_string(),
    }
}

/// A float function of the prelude (`num.float.fn.1`), on `x` and maybe `y` of float type `n`.
pub(crate) fn float_fn(n: Num, f: moddil_mir::MathFn, x: f64, y: f64) -> Value {
    // The same `libm` functions as native code's (`moddil-rt`).
    let v = if n == Num::F32 {
        f64::from(f.of_f32(moddil_cast::nearest_f32(x), moddil_cast::nearest_f32(y)))
    } else {
        f.of_f64(x, y)
    };
    from_float(n, v)
}

/// `x.checked_to::<T>()` (as `Some` or `None`), `truncate`, `wrap` and `saturate`
/// (`num.convert.1`), from the number `x` to type `to`: [`moddil_mir::convert`], which native
/// code uses too.
pub(crate) fn convert(
    how: moddil_mir::ConvertOp,
    x: &Value,
    to: &moddil_sema::Ty,
) -> Option<Value> {
    use moddil_sema::Ty;
    let (from, bits) = match x {
        Value::Int(i) => (None, (*i).cast_unsigned() as u128),
        Value::Num(n, b) => (Some(*n), *b),
        _ => return None,
    };
    let to_num = match to {
        Ty::Int => None,
        Ty::Num(n) => Some(*n),
        _ => return None,
    };
    let out = moddil_mir::convert(how.name(), from.map(sized), bits, to_num.map(sized))?;
    Some(match to_num {
        None => Value::Int(out.low::<i64>()),
        Some(n) => Value::Num(n, out),
    })
}
