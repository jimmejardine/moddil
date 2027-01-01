#![doc = include_str!("../README.md")]

pub mod half;

use moddil_cast::{Fit, Low, whole};

/// The float functions: each one's variant, its name in the prelude, and `libm`'s functions for
/// an `f64` and an `f32`.
macro_rules! math_fns {
    (
        of one { $($(#[$about:meta])* $what:ident = $name:literal: $f64:ident, $f32:ident;)+ }
        of two { $($(#[$about2:meta])* $what2:ident = $name2:literal: $g64:ident, $g32:ident;)+ }
    ) => {
        /// A float function of the prelude (`num.float.fn.1`). Every runner computes it by
        /// [`MathFn::of_f64`] and [`MathFn::of_f32`], so all give the same bits; compiled code
        /// passes its number.
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
        #[repr(u8)]
        pub enum MathFn {
            $($(#[$about])* $what,)+
            $($(#[$about2])* $what2,)+
        }

        impl MathFn {
            /// Each, in the order of its number.
            pub const ALL: &[MathFn] = &[$(MathFn::$what,)+ $(MathFn::$what2,)+];

            /// Its name in the prelude.
            #[must_use]
            pub const fn name(self) -> &'static str {
                match self {
                    $(MathFn::$what => $name,)+
                    $(MathFn::$what2 => $name2,)+
                }
            }

            /// It of `x`, and of `y` if it takes two.
            #[must_use]
            pub fn of_f64(self, x: f64, y: f64) -> f64 {
                match self {
                    $(MathFn::$what => libm::$f64(x),)+
                    $(MathFn::$what2 => libm::$g64(x, y),)+
                }
            }

            /// [`MathFn::of_f64`] on `f32`s, by `libm`'s `f32` functions.
            #[must_use]
            pub fn of_f32(self, x: f32, y: f32) -> f32 {
                match self {
                    $(MathFn::$what => libm::$f32(x),)+
                    $(MathFn::$what2 => libm::$g32(x, y),)+
                }
            }
        }
    };
}

math_fns! {
    of one {
        /// The square root.
        Sqrt = "sqrt": sqrt, sqrtf;
        /// The sine.
        Sin = "sin": sin, sinf;
        /// The cosine.
        Cos = "cos": cos, cosf;
        /// The tangent.
        Tan = "tan": tan, tanf;
        /// The angle whose sine it is.
        Asin = "asin": asin, asinf;
        /// The angle whose cosine it is.
        Acos = "acos": acos, acosf;
        /// The angle whose tangent it is.
        Atan = "atan": atan, atanf;
        /// e to its power.
        Exp = "exp": exp, expf;
        /// The logarithm to base e.
        Ln = "ln": log, logf;
        /// The logarithm to base 2.
        Log2 = "log2": log2, log2f;
        /// The logarithm to base 10.
        Log10 = "log10": log10, log10f;
        /// The sign taken off.
        Abs = "abs": fabs, fabsf;
        /// The integer below.
        Floor = "floor": floor, floorf;
        /// The integer above.
        Ceil = "ceil": ceil, ceilf;
        /// The integer towards zero.
        Trunc = "trunc": trunc, truncf;
    }
    of two {
        /// The angle whose tangent is `x / y`, in its quadrant.
        Atan2 = "atan2": atan2, atan2f;
        /// `x` to the power `y`.
        Powf = "powf": pow, powf;
        /// The lesser.
        Min = "min": fmin, fminf;
        /// The greater.
        Max = "max": fmax, fmaxf;
    }
}

impl MathFn {
    /// Its number, as compiled code gives it.
    #[must_use]
    pub const fn number(self) -> u32 {
        self as u32
    }

    /// The one with the number `number`.
    ///
    /// # Panics
    ///
    /// If none has it: the code was compiled for another runtime.
    #[must_use]
    pub fn of(number: u32) -> MathFn {
        *(MathFn::ALL.get(number as usize))
            .unwrap_or_else(|| panic!("no float function has the number {number}"))
    }

    /// The one the prelude calls `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<MathFn> {
        MathFn::ALL.iter().copied().find(|f| f.name() == name)
    }
}

/// The sized number types, by their codes from 1: their bits, and whether each is signed or a
/// float. `usize` and `isize`, then `f16` and `bf16`, come last, so the others keep their codes; a
/// pointer is 64 bits wide on every target of this edition (`num.types.2`).
pub const NUMS: [(&str, u32, bool, bool); 15] = [
    ("i8", 8, true, false),
    ("i16", 16, true, false),
    ("i32", 32, true, false),
    ("i128", 128, true, false),
    ("u8", 8, false, false),
    ("u16", 16, false, false),
    ("u32", 32, false, false),
    ("u64", 64, false, false),
    ("u128", 128, false, false),
    ("f32", 32, true, true),
    ("f64", 64, true, true),
    ("usize", 64, false, false),
    ("isize", 64, true, false),
    ("f16", 16, true, true),
    ("bf16", 16, true, true),
];

/// The conversions, by number: `checked_to`, `truncate`, `wrap`, `saturate`.
pub const CONVERSIONS: [&str; 4] = ["checked_to", "truncate", "wrap", "saturate"];

/// The first code of an integer of an odd width (`num.types.3`): `ODD + width` for `u1` to
/// `u127`, `ODD + 128 + width` for `i1` to `i127`. Past the codes `moddil_rt_text` keeps for
/// itself (100 to 114).
pub const ODD: u32 = 1000;

/// A sized number type, by its code (`None` for `int`).
#[derive(Clone, Copy, PartialEq, Eq)]
struct N(u32);

impl N {
    fn of(code: u32) -> Option<N> {
        let odd = code
            .checked_sub(ODD)
            .is_some_and(|k| (1..128).contains(&(k % 128)) && k < 256);
        ((1..=NUMS.len().fit::<u32>()).contains(&code) || odd).then_some(N(code))
    }
    /// An integer of an odd width: whether it is signed, and its width.
    fn odd(self) -> Option<(bool, u32)> {
        let k = self.0.checked_sub(ODD)?;
        Some((k >= 128, k % 128))
    }
    fn bits(self) -> u32 {
        match self.odd() {
            Some((_, w)) => w,
            None => NUMS[self.0 as usize - 1].1,
        }
    }
    fn is_signed(self) -> bool {
        match self.odd() {
            Some((s, _)) => s,
            None => NUMS[self.0 as usize - 1].2,
        }
    }
    fn is_float(self) -> bool {
        self.odd().is_none() && NUMS[self.0 as usize - 1].3
    }
    fn is_f32(self) -> bool {
        self.is_float() && self.bits() == 32
    }
    /// For `f16` or `bf16`: which.
    fn half(self) -> Option<half::Half> {
        if self.odd().is_some() {
            return None;
        }
        half::Half::of_name(NUMS[self.0 as usize - 1].0)
    }
    fn is_u128(self) -> bool {
        !self.is_signed() && self.bits() == 128
    }
    /// The least and greatest values of an integer type.
    fn int_range(self) -> (i128, i128) {
        let b = self.bits();
        if self.is_signed() {
            if b == 128 {
                (i128::MIN, i128::MAX)
            } else {
                (-(1i128 << (b - 1)), (1i128 << (b - 1)) - 1)
            }
        } else if b == 128 {
            (0, i128::MAX)
        } else {
            // Of 127 bits at most: `1 << 127` is past an `i128`.
            (0, i128::MAX >> (127 - b))
        }
    }
}

/// The bits that hold a value of `n`.
fn mask(n: N) -> u128 {
    if n.bits() == 128 {
        u128::MAX
    } else {
        (1u128 << n.bits()) - 1
    }
}

/// An integer of type `n` with bits `bits`, as an `i128` (exact but for `u128` past `i128::MAX`).
fn signed(n: N, bits: u128) -> i128 {
    if n.is_signed() {
        let shift = 128 - n.bits();
        (bits.cast_signed() << shift) >> shift
    } else {
        bits.cast_signed()
    }
}

/// The bits of type `n` for the integer `v`, wrapped to its width.
fn int(n: N, v: i128) -> u128 {
    v.cast_unsigned() & mask(n)
}

/// The `f64` a float of type `n` holds (an `f32`, `f16` or `bf16` widened exactly).
fn float(n: N, bits: u128) -> f64 {
    if let Some(h) = n.half() {
        half::to_f64(h, bits.low::<u16>())
    } else if n.is_f32() {
        f64::from(f32::from_bits(bits.low::<u32>()))
    } else {
        f64::from_bits(bits.low::<u64>())
    }
}

/// The bits of float type `n` for `v`, rounded to it if it is narrower than an `f64`.
fn from_float(n: N, v: f64) -> u128 {
    if let Some(h) = n.half() {
        u128::from(half::from_f64(h, v))
    } else if n.is_f32() {
        u128::from(moddil_cast::nearest_f32(v).to_bits())
    } else {
        u128::from(v.to_bits())
    }
}

/// The number a value is, exactly: an integer, or a float (a NaN or an infinity has none).
enum Exact {
    Int(i128),
    /// A `u128` past `i128::MAX`.
    Big(u128),
    Float(f64),
}

fn exact(from: Option<N>, bits: u128) -> Exact {
    match from {
        None => Exact::Int(i128::from(bits.low::<i64>())),
        Some(n) if n.is_float() => Exact::Float(float(n, bits)),
        Some(n) if n.is_u128() && bits > i128::MAX as u128 => Exact::Big(bits),
        Some(n) => Exact::Int(signed(n, bits)),
    }
}

/// The bits of type `to` for the integer `v`, if it holds it exactly.
fn int_to(v: i128, to: Option<N>) -> Option<u128> {
    match to {
        None => i64::try_from(v).ok().map(|i| u128::from(i.cast_unsigned())),
        Some(n) if n.is_float() => {
            let f = v as f64;
            // Exact if it converts back to the same integer.
            let back = float(n, from_float(n, f));
            (back.is_finite() && whole::<i128>(back) == v && back == v as f64)
                .then(|| from_float(n, f))
        }
        Some(n) => {
            let (lo, hi) = n.int_range();
            (v >= lo && v <= hi).then(|| int(n, v))
        }
    }
}

/// The conversion `how` (`checked_to`, `truncate`, `wrap` or `saturate`) of the number of type
/// code `from` with bits `bits` to type code `to`: its bits, or `None` where `checked_to` gives
/// `None` (and `saturate` of a float, which the checker rules out).
pub fn convert(how: &str, from: u32, bits: u128, to: u32) -> Option<u128> {
    let (from, to) = (N::of(from), N::of(to));
    let bits = match from {
        None => u128::from(bits.low::<u64>()),
        Some(_) => bits,
    };
    match how {
        "checked_to" => match exact(from, bits) {
            Exact::Int(v) => int_to(v, to),
            Exact::Big(v) => match to {
                Some(n) if n.is_u128() => Some(v),
                Some(n) if n.is_float() => {
                    let f = v as f64;
                    (whole::<u128>(f) == v).then(|| from_float(n, f))
                }
                _ => None,
            },
            Exact::Float(f) => match to {
                Some(n) if n.is_float() => {
                    let back = float(n, from_float(n, f));
                    (back == f || f.is_nan()).then(|| from_float(n, f))
                }
                _ => {
                    (f.is_finite() && f.fract() == 0.0).then_some(())?;
                    int_to(whole(f), to).filter(|_| whole::<i128>(f) as f64 == f)
                }
            },
        },
        // The low bits, or the bits read again: both keep the bits the target's width holds.
        "truncate" | "wrap" => Some(match to {
            None => u128::from(bits.low::<u64>()),
            Some(n) => bits & mask(n),
        }),
        _ => {
            let v = match exact(from, bits) {
                Exact::Int(v) => v,
                Exact::Big(v) if to.is_some_and(N::is_u128) => return Some(v),
                Exact::Big(_) => i128::MAX,
                Exact::Float(_) => return None,
            };
            Some(match to {
                None => u128::from(
                    v.clamp(i128::from(i64::MIN), i128::from(i64::MAX))
                        .fit::<i64>()
                        .cast_unsigned(),
                ),
                Some(n) => {
                    let (lo, hi) = n.int_range();
                    int(n, v.clamp(lo, hi))
                }
            })
        }
    }
}

/// How a number of type code `code` with bits `bits` is written.
pub fn text(code: u32, bits: u128) -> String {
    match N::of(code) {
        None => (bits.low::<i64>()).to_string(),
        Some(n) if n.is_float() => {
            if let Some(h) = n.half() {
                half::text(h, bits.low::<u16>())
            } else if n.is_f32() {
                format!("{:?}", f32::from_bits(bits.low::<u32>()))
            } else {
                format!("{:?}", f64::from_bits(bits.low::<u64>()))
            }
        }
        Some(n) if n.is_signed() => signed(n, bits).to_string(),
        Some(_) => bits.to_string(),
    }
}

/// The bits of the float `text` is nearest to, correctly rounded: an `f32`'s if `f32` says so,
/// else an `f64`'s (`text.fromstr.1`). `text` is a decimal number, which the prelude's `FromStr`
/// has checked; a value too large for the type is infinite, and other text gives 0.
pub fn float_bits(f32: bool, text: &str) -> u64 {
    if f32 {
        text.parse::<f32>().map_or(0, |x| u64::from(x.to_bits()))
    } else {
        text.parse::<f64>().map_or(0, f64::to_bits)
    }
}

/// A float's text with `digits` digits after the point, rounded to the nearest
/// (`expr.fmt.spec.3`): an `f32` if `f32` says so, else an `f64`, from its bits.
pub fn fixed_text(f32: bool, bits: u64, digits: usize) -> String {
    if f32 {
        format!("{:.*}", digits, f32::from_bits(bits.low::<u32>()))
    } else {
        format!("{:.*}", digits, f64::from_bits(bits))
    }
}

/// A float's text in exponent form (`expr.fmt.spec.5`), `digits` digits after the point (as
/// many as it needs for `None`), the `e` upper-case for `upper`: an `f32` if `f32` says so.
pub fn exp_text(f32: bool, bits: u64, digits: Option<usize>, upper: bool) -> String {
    let x = if f32 {
        f64::from(f32::from_bits(bits.low::<u32>()))
    } else {
        f64::from_bits(bits)
    };
    let s = match (digits, f32) {
        (Some(d), true) => format!("{:.*e}", d, moddil_cast::nearest_f32(x)),
        (Some(d), false) => format!("{x:.d$e}"),
        (None, true) => format!("{:e}", moddil_cast::nearest_f32(x)),
        (None, false) => format!("{x:e}"),
    };
    if upper { s.replace('e', "E") } else { s }
}

/// [`fixed_text`] and [`exp_text`] for a float of any type, by its code: an `f16`'s or `bf16`'s
/// value is an `f64`'s exactly, written as one, and in exponent form with as many digits as it
/// needs, its own shortest ones (`expr.fmt.spec.3`, `expr.fmt.spec.5`).
pub fn float_text_of(code: u32, bits: u128, digits: Option<usize>, exp: Option<bool>) -> String {
    let Some(n) = N::of(code) else {
        return String::new();
    };
    let Some(h) = n.half() else {
        return match exp {
            None => fixed_text(n.is_f32(), bits.low::<u64>(), digits.unwrap_or(0)),
            Some(upper) => exp_text(n.is_f32(), bits.low::<u64>(), digits, upper),
        };
    };
    let x = half::to_f64(h, bits.low::<u16>());
    match exp {
        None => format!("{:.*}", digits.unwrap_or(0), x),
        Some(upper) => {
            let s = match digits {
                Some(d) => format!("{x:.d$e}"),
                None => {
                    let y: f64 = half::text(h, bits.low::<u16>()).parse().unwrap_or(x);
                    format!("{y:e}")
                }
            };
            if upper { s.replace('e', "E") } else { s }
        }
    }
}

/// The code of the number type named `name` (`int`, `i8`, …).
pub fn code(name: &str) -> Option<u32> {
    if name == "int" {
        return Some(0);
    }
    if let Some(k) = NUMS.iter().position(|(n, ..)| *n == name) {
        return Some(k.fit::<u32>() + 1);
    }
    // `u3`, `i24`: an odd width (`num.types.3`).
    let (signed, digits) = match name.split_at_checked(1)? {
        ("u", d) => (false, d),
        ("i", d) => (true, d),
        _ => return None,
    };
    if digits.starts_with('0') {
        return None;
    }
    let width: u32 = digits.parse().ok()?;
    let code = ODD + u32::from(signed) * 128 + width;
    ((1..128).contains(&width) && N::of(code).is_some() && !matches!(width, 8 | 16 | 32 | 64))
        .then_some(code)
}

/// An `i128` or `u128` operation native code leaves to the runtime, as Cranelift cannot compile
/// it for every target: `op` 0 is signed `/`, 1 unsigned `/`, 2 signed `%`, 3 unsigned `%`, 4
/// whether the signed product overflows (1 if so), 5 whether the unsigned one does. The operands
/// come as their low and high words. A division by zero, or of the least `i128` by -1, is checked
/// before; here it gives 0.
pub fn wide(op: u32, alo: u64, ahi: u64, blo: u64, bhi: u64) -> u128 {
    let a = u128::from(alo) | (u128::from(ahi) << 64);
    let b = u128::from(blo) | (u128::from(bhi) << 64);
    let (sa, sb) = (a.cast_signed(), b.cast_signed());
    match op {
        0 if sb != 0 => sa.wrapping_div(sb).cast_unsigned(),
        1 if b != 0 => a / b,
        2 if sb != 0 => sa.wrapping_rem(sb).cast_unsigned(),
        3 if b != 0 => a % b,
        4 => u128::from(sa.checked_mul(sb).is_none()),
        5 => u128::from(a.checked_mul(b).is_none()),
        _ => 0,
    }
}

#[cfg(test)]
mod wide_tests {
    use moddil_cast::Low;

    use super::wide;

    fn run(op: u32, a: u128, b: u128) -> u128 {
        wide(
            op,
            a.low::<u64>(),
            (a >> 64) as u64,
            b.low::<u64>(),
            (b >> 64) as u64,
        )
    }

    #[test]
    fn wide_operations() {
        let a = (-81_000_000_000_000_000_000_000_000_000_000_000_007i128).cast_unsigned();
        let b = 9_000_000_000_000_000_000u128;
        assert_eq!(run(0, a, b).cast_signed(), -9_000_000_000_000_000_000);
        assert_eq!(run(2, a, b).cast_signed(), -7);
        assert_eq!(run(1, u128::MAX, 3), u128::MAX / 3);
        assert_eq!(run(3, u128::MAX, 7), u128::MAX % 7);
        assert_eq!(run(4, i128::MAX as u128, 2), 1);
        assert_eq!(run(4, b, b), 0);
        assert_eq!(run(5, u128::MAX, 2), 1);
        assert_eq!(run(5, 1 << 64, 3), 0);
    }
}
