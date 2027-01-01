//! The 16-bit floats (`num.types.1`), on their bits: `f16`, IEEE 754's binary16, and `bf16`,
//! bfloat16 (an `f32`'s top half). Each value is an `f64` exactly, so their arithmetic is done on
//! `f64`s and rounded back once: for `+ - * /` and `sqrt` that is IEEE 754's correctly rounded
//! result, as an `f64` has more than twice the digits of either. Every runner calls these, so
//! each gives the same bits.

use moddil_cast::{Fit, Low};
use std::cmp::Ordering;

/// Which 16-bit float.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Half {
    /// IEEE 754's binary16: 5 exponent bits, 10 fraction bits.
    F16,
    /// bfloat16: 8 exponent bits, 7 fraction bits.
    Bf16,
}

impl Half {
    /// The one named `name` (`f16` or `bf16`).
    pub fn of_name(name: &str) -> Option<Half> {
        match name {
            "f16" => Some(Half::F16),
            "bf16" => Some(Half::Bf16),
            _ => None,
        }
    }

    /// Its code for the runtime's functions: 0 for `f16`, 1 for `bf16`.
    pub fn of_code(code: u32) -> Half {
        if code == 0 { Half::F16 } else { Half::Bf16 }
    }

    /// Its exponent's and fraction's widths in bits.
    fn layout(self) -> (u32, u32) {
        match self {
            Half::F16 => (5, 10),
            Half::Bf16 => (8, 7),
        }
    }

    /// The exponent's bias.
    fn bias(self) -> i32 {
        (1 << (self.layout().0 - 1)) - 1
    }
}

/// 2^`n`, for `n` from -1022 to 1023.
fn pow2(n: i32) -> f64 {
    f64::from_bits((n + 1023).fit::<u64>() << 52)
}

/// The value with bits `bits`, exactly.
pub fn to_f64(h: Half, bits: u16) -> f64 {
    let (e, m) = h.layout();
    let negative = bits >> 15 == 1;
    let exp = u32::from(bits >> m) & ((1 << e) - 1);
    let frac = u64::from(bits) & ((1 << m) - 1);
    if exp == (1 << e) - 1 {
        if frac == 0 {
            return if negative {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            };
        }
        // A NaN keeps its sign and its payload, at the top of an `f64`'s fraction.
        let sign = u64::from(negative) << 63;
        return f64::from_bits(sign | (0x7ff << 52) | (frac << (52 - m)));
    }
    let v = if exp == 0 {
        frac as f64 * pow2(1 - h.bias() - m.cast_signed())
    } else {
        (frac | 1 << m) as f64 * pow2(exp.cast_signed() - h.bias() - m.cast_signed())
    };
    if negative { -v } else { v }
}

/// The bits of the value nearest `x`, a tie to the one whose last bit is 0; past the greatest
/// finite value, an infinity. A NaN stays a NaN, with its sign and its payload's top bits (and
/// quiet).
pub fn from_f64(h: Half, x: f64) -> u16 {
    let (e, m) = h.layout();
    let sign = ((x.to_bits() >> 63) as u16) << 15;
    let all_ones = ((1u16 << e) - 1) << m;
    if x.is_nan() {
        let frac = ((x.to_bits() >> (52 - m)) & ((1 << m) - 1)).low::<u16>();
        return sign | all_ones | frac | (1 << (m - 1));
    }
    let a = x.abs();
    if a == 0.0 {
        return sign;
    }
    if a.is_infinite() {
        return sign | all_ones;
    }
    let min_exp = 1 - h.bias();
    // `a` is `scaled` × 2^(k − m), `k` its exponent but no less than the least normal one.
    let mut k = (((a.to_bits() >> 52) & 0x7ff) as i32 - 1023).max(min_exp);
    let scaled = a * pow2(m.cast_signed() - k);
    let floor = scaled.floor();
    let rest = scaled - floor;
    let mut q = moddil_cast::whole::<u64>(floor);
    if rest > 0.5 || (rest == 0.5 && q % 2 == 1) {
        q += 1;
    }
    if q == 1 << (m + 1) {
        q = 1 << m;
        k += 1;
    }
    let field = if q >= 1 << m { k + h.bias() } else { 0 };
    if field >= (1 << e) - 1 {
        return sign | all_ones;
    }
    sign | (field.fit::<u16>() << m) | (q & ((1 << m) - 1)).low::<u16>()
}

/// The bits of the value nearest the decimal number `text` (`1.5`, `-2e-3`), rounded once: 0
/// for text that is not one.
pub fn from_decimal(h: Half, text: &str) -> u16 {
    let clean: String = text.chars().filter(|&c| c != '_').collect();
    let Ok(x) = clean.parse::<f64>() else {
        return 0;
    };
    let r = from_f64(h, x);
    if !x.is_finite() {
        return r;
    }
    // Rounding twice, to an `f64` and then to `h`, differs from rounding once only where the
    // `f64` is exactly halfway between two values and the decimal is not: then the side of it
    // the decimal is on decides.
    let v = to_f64(h, r);
    if v == x || !v.is_finite() {
        return r;
    }
    let other = 2.0 * x - v;
    let o = from_f64(h, other);
    if to_f64(h, o) != other {
        return r;
    }
    let toward_other = match compare_decimal(&clean, x) {
        Ordering::Equal => return r,
        Ordering::Greater => other > v,
        Ordering::Less => other < v,
    };
    if toward_other { o } else { r }
}

/// How the decimal number `text` compares with `x`, exactly.
fn compare_decimal(text: &str, x: f64) -> Ordering {
    let a = Decimal::parse(text);
    let b = Decimal::parse(&format!("{x:.400e}"));
    match (a, b) {
        (Some(a), Some(b)) => a.cmp(&b),
        _ => Ordering::Equal,
    }
}

/// A decimal number: its sign, its significant digits `d₁d₂…` (no leading or trailing 0), and
/// `exp`, so that it is 0.d₁d₂… × 10^`exp`; zero has no digits.
#[derive(PartialEq, Eq)]
struct Decimal {
    negative: bool,
    digits: Vec<u8>,
    exp: i64,
}

impl Decimal {
    fn parse(text: &str) -> Option<Decimal> {
        let (negative, rest) = match text.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, text.strip_prefix('+').unwrap_or(text)),
        };
        let (mantissa, exp) = match rest.find(['e', 'E']) {
            Some(i) => (&rest[..i], rest[i + 1..].parse::<i64>().ok()?),
            None => (rest, 0),
        };
        let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        let mut digits: Vec<u8> = int.bytes().chain(frac.bytes()).map(|b| b - b'0').collect();
        let mut exp = exp + int.len().fit::<i64>();
        let lead = digits.iter().take_while(|&&d| d == 0).count();
        digits.drain(..lead);
        exp -= lead.fit::<i64>();
        while digits.last() == Some(&0) {
            digits.pop();
        }
        if digits.is_empty() {
            exp = 0;
        }
        Some(Decimal {
            negative: negative && !digits.is_empty(),
            digits,
            exp,
        })
    }

    /// How its magnitude compares with `other`'s.
    fn cmp_magnitude(&self, other: &Decimal) -> Ordering {
        match (self.digits.is_empty(), other.digits.is_empty()) {
            (true, true) => return Ordering::Equal,
            (true, false) => return Ordering::Less,
            (false, true) => return Ordering::Greater,
            _ => {}
        }
        self.exp
            .cmp(&other.exp)
            .then_with(|| self.digits.cmp(&other.digits))
    }
}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, other: &Decimal) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Decimal {
    fn cmp(&self, other: &Decimal) -> Ordering {
        match (self.negative, other.negative) {
            (false, true) => Ordering::Greater,
            (true, false) => Ordering::Less,
            (false, false) => self.cmp_magnitude(other),
            (true, true) => other.cmp_magnitude(self),
        }
    }
}

/// The shortest decimal that reads back to the value with bits `bits`, written as an `f64` is
/// (`num.float.1`): `0.1`, `1.0`, `65504.0`, `6e-8`, `inf`, `NaN`.
pub fn text(h: Half, bits: u16) -> String {
    let x = to_f64(h, bits);
    if !x.is_finite() {
        return format!("{x:?}");
    }
    for n in 0..17 {
        let s = format!("{x:.n$e}");
        if from_decimal(h, &s) == bits {
            let y: f64 = s.parse().unwrap_or(x);
            return format!("{y:?}");
        }
    }
    format!("{x:?}")
}

/// The binary operation `op` (`+`, `-`, `*`, `/`, `%`) on two values: done on `f64`s and
/// rounded once.
pub fn binary(h: Half, op: u8, a: u16, b: u16) -> u16 {
    let (x, y) = (to_f64(h, a), to_f64(h, b));
    let r = match op {
        b'+' => x + y,
        b'-' => x - y,
        b'*' => x * y,
        b'/' => x / y,
        _ => x % y,
    };
    from_f64(h, r)
}

#[cfg(test)]
mod tests {
    use super::{Half, from_decimal, from_f64, text, to_f64};

    #[test]
    fn every_value_reads_back() {
        for h in [Half::F16, Half::Bf16] {
            for bits in 0..=u16::MAX {
                let x = to_f64(h, bits);
                if x.is_nan() {
                    assert!(to_f64(h, from_f64(h, x)).is_nan());
                    continue;
                }
                assert_eq!(from_f64(h, x), bits, "{h:?} {bits:#x}");
                assert_eq!(from_decimal(h, &text(h, bits)), bits, "{h:?} {bits:#x}");
            }
        }
    }

    #[test]
    fn known_values() {
        assert_eq!(from_decimal(Half::F16, "1.0"), 0x3c00);
        assert_eq!(from_decimal(Half::F16, "65504"), 0x7bff);
        assert_eq!(from_decimal(Half::F16, "65520"), 0x7c00);
        assert_eq!(from_decimal(Half::F16, "0.1"), 0x2e66);
        assert_eq!(text(Half::F16, 0x2e66), "0.1");
        assert_eq!(text(Half::F16, 0x0001), "6e-8");
        assert_eq!(from_decimal(Half::Bf16, "1.0"), 0x3f80);
        assert_eq!(text(Half::Bf16, 0x3dcd), "0.1");
        assert_eq!(text(Half::F16, 0x8000), "-0.0");
    }

    #[test]
    fn a_decimal_just_past_a_tie_is_rounded_once() {
        // 1 + 2^-11 is halfway between 1 and the next `f16`, 1 + 2^-10; a decimal a little
        // above it rounds up, though the nearest `f64` to it is the tie, which rounds to even.
        let tie = "1.00048828125";
        assert_eq!(from_decimal(Half::F16, tie), 0x3c00);
        let above = "1.000488281250000000000000001";
        assert_eq!(from_decimal(Half::F16, above), 0x3c01);
        let below = "1.000488281249999999999999999";
        assert_eq!(from_decimal(Half::F16, below), 0x3c00);
    }
}
