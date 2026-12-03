//! The number conversions (`num.convert.1`) and how numbers are written: `moddil-rt`'s, which
//! native code calls too, so that the interpreters and compiled code agree.
//!
//! A type is `None` for `int` (an `i64`, its bits in the low 64) or `Some` number type.

use moddil_sema::Num;

/// The code `moddil-rt` knows a number type by: 0 for `int`, then its `NUMS`' from 1.
pub fn num_code(n: Option<Num>) -> u32 {
    let name = match n {
        None => "int",
        Some(Num::I8) => "i8",
        Some(Num::I16) => "i16",
        Some(Num::I32) => "i32",
        Some(Num::I128) => "i128",
        Some(Num::U8) => "u8",
        Some(Num::U16) => "u16",
        Some(Num::U32) => "u32",
        Some(Num::U64) => "u64",
        Some(Num::U128) => "u128",
        Some(Num::F32) => "f32",
        Some(Num::F64) => "f64",
        Some(Num::Isize) => "isize",
        Some(Num::Usize) => "usize",
        Some(Num::F16) => "f16",
        Some(Num::Bf16) => "bf16",
        Some(n @ Num::Odd { .. }) => n.name(),
    };
    moddil_rt::num::code(name).expect("a number type the runtime knows")
}

/// The conversion `how` (`checked_to`, `truncate`, `wrap` or `saturate`) of the number of type
/// `from` with bits `bits` to type `to`: its bits, or `None` where `checked_to` gives `None`
/// (and `saturate` of a float, which the checker rules out).
pub fn convert(how: &str, from: Option<Num>, bits: u128, to: Option<Num>) -> Option<u128> {
    moddil_rt::num::convert(how, num_code(from), bits, num_code(to))
}

/// How a number constant of type `n` with bits `bits` is written.
pub fn num_text(n: Num, bits: u128) -> String {
    moddil_rt::num::text(num_code(Some(n)), bits)
}

/// Float `n`'s text, from its bits, with `digits` digits after the point (`expr.fmt.spec.3`).
pub fn fixed_text(n: Num, bits: u128, digits: usize) -> String {
    moddil_rt::num::float_text_of(num_code(Some(n)), bits, Some(digits), None)
}

/// The bits of the float decimal number `text` is nearest to, an `f32`'s for `f32`, correctly
/// rounded (`text.fromstr.1`), as `moddil-rt`'s `float_bits` reads it.
pub fn float_bits(f32: bool, text: &str) -> u64 {
    moddil_rt::num::float_bits(f32, text)
}

/// The bits of the 16-bit float the decimal number `text` is nearest to, rounded once: a
/// `bf16`'s for `bf16`, else an `f16`'s (`text.fromstr.1`).
pub fn half_bits(bf16: bool, text: &str) -> u16 {
    let h = if bf16 {
        moddil_rt::half::Half::Bf16
    } else {
        moddil_rt::half::Half::F16
    };
    moddil_rt::half::from_decimal(h, text)
}

/// A float's text in exponent form (`expr.fmt.spec.5`), as `moddil-rt`'s `exp_text` writes it:
/// `digits` after the point, or as many as it needs if negative.
pub fn exp_text(n: Num, bits: u128, digits: i64, upper: bool) -> String {
    let digits = usize::try_from(digits).ok();
    moddil_rt::num::float_text_of(num_code(Some(n)), bits, digits, Some(upper))
}
