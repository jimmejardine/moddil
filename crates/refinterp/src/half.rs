//! The 16-bit floats, `f16` (IEEE 754's binary16) and `bf16` (bfloat16), on their bits
//! (`num.types.1`): each value is an `f64` exactly, so their arithmetic is the `f64`'s, rounded
//! back once. Written apart from the runtime's, on integers, so the two check each other.

/// The layout of one: `bf16` if `bf`, else `f16`. Its exponent's and fraction's widths.
fn layout(bf: bool) -> (u32, u32) {
    if bf { (8, 7) } else { (5, 10) }
}

/// The value with bits `bits`, exactly.
pub(crate) fn to_f64(bf: bool, bits: u16) -> f64 {
    let (e, m) = layout(bf);
    let bias = (1i64 << (e - 1)) - 1;
    let sign = u64::from(bits >> 15) << 63;
    let field = i64::from(bits >> m) & ((1 << e) - 1);
    let frac = u64::from(bits) & ((1 << m) - 1);
    if field == (1 << e) - 1 {
        // An infinity, or a NaN with its payload at the top of the `f64`'s fraction.
        return f64::from_bits(sign | (0x7ff << 52) | (frac << (52 - m)));
    }
    if field == 0 {
        // A subnormal: `frac` units of 2^(1 − bias − m), each exact in an `f64`.
        let unit = f64::from_bits(((1 - bias - i64::from(m) + 1023) as u64) << 52);
        let v = frac as f64 * unit;
        return if sign != 0 { -v } else { v };
    }
    // A normal value: the same significand, its exponent re-biased.
    let exp = (field - bias + 1023) as u64;
    f64::from_bits(sign | (exp << 52) | (frac << (52 - m)))
}

/// The bits of the value nearest `x`, a tie to the even one; past the greatest, an infinity;
/// a NaN stays one, quiet, with its sign and payload's top bits.
pub(crate) fn round(bf: bool, x: f64) -> u16 {
    let (e, m) = layout(bf);
    let bias = (1i64 << (e - 1)) - 1;
    let raw = x.to_bits();
    let sign = ((raw >> 63) as u16) << 15;
    let inf = ((1u16 << e) - 1) << m;
    let field64 = ((raw >> 52) & 0x7ff) as i64;
    let frac64 = raw & ((1u64 << 52) - 1);
    if field64 == 0x7ff {
        if frac64 == 0 {
            return sign | inf;
        }
        return sign | inf | (1 << (m - 1)) | ((frac64 >> (52 - m)) as u16);
    }
    // `x` is `s` × 2^`p`, exactly.
    let (s, p) = if field64 == 0 {
        (frac64, -1074i64)
    } else {
        (frac64 | (1 << 52), field64 - 1075)
    };
    if s == 0 {
        return sign;
    }
    // The value's exponent, and the step at it: no finer than a subnormal's.
    let top = 63 - i64::from(s.leading_zeros()) + p;
    let step = (top - i64::from(m)).max(1 - bias - i64::from(m));
    let shift = step - p;
    let mut q = if shift <= 0 {
        // Exact already: whole steps (only when `x` is coarser than the step, so no overflow
        // past the greatest exponent matters here: it is checked below).
        if -shift >= 64 {
            u64::MAX
        } else {
            s << (-shift)
        }
    } else if shift >= 64 {
        0
    } else {
        let kept = s >> shift;
        let rest = s & ((1u64 << shift) - 1);
        let half = 1u64 << (shift - 1);
        if rest > half || (rest == half && kept & 1 == 1) {
            kept + 1
        } else {
            kept
        }
    };
    let mut step = step;
    if q >= 1 << (m + 1) {
        q >>= 1;
        step += 1;
    }
    if q < 1 << m {
        // A subnormal (or zero).
        return sign | q as u16;
    }
    let field = step + i64::from(m) + bias;
    if field >= (1 << e) - 1 {
        return sign | inf;
    }
    sign | ((field as u16) << m) | (q as u16 & ((1 << m) - 1))
}

/// The bits of the value nearest the decimal `text`, rounded once.
pub(crate) fn parse(bf: bool, text: &str) -> u16 {
    let clean: String = text.chars().filter(|&c| c != '_').collect();
    let Ok(x) = clean.parse::<f64>() else {
        return 0;
    };
    let r = round(bf, x);
    let v = to_f64(bf, r);
    if !x.is_finite() || !v.is_finite() || v == x {
        return r;
    }
    // Where the `f64` is a tie between `r` and its neighbour, the decimal itself decides.
    let other = 2.0 * x - v;
    let o = round(bf, other);
    if to_f64(bf, o) != other {
        return r;
    }
    let exact = format!("{x:.400e}");
    // An exact tie stays rounded to even.
    match decimal_cmp(&clean, &exact) {
        std::cmp::Ordering::Greater if other > v => o,
        std::cmp::Ordering::Less if other < v => o,
        _ => r,
    }
}

/// How two decimal numbers compare: each made its sign, its digits and the power of ten of its
/// first digit.
fn decimal_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    fn parts(s: &str) -> (bool, Vec<u8>, i64) {
        let neg = s.starts_with('-');
        let s = s.trim_start_matches(['-', '+']);
        let (mant, exp) = match s.find(['e', 'E']) {
            Some(i) => (&s[..i], s[i + 1..].parse::<i64>().unwrap_or(0)),
            None => (s, 0),
        };
        let point = mant.find('.').unwrap_or(mant.len()) as i64;
        let mut digits: Vec<u8> = mant.bytes().filter(|b| b.is_ascii_digit()).collect();
        let lead = digits.iter().take_while(|&&d| d == b'0').count();
        digits.drain(..lead);
        while digits.last() == Some(&b'0') {
            digits.pop();
        }
        let first = point - lead as i64 + exp;
        let zero = digits.is_empty();
        (neg && !zero, digits, if zero { 0 } else { first })
    }
    let (na, da, ea) = parts(a);
    let (nb, db, eb) = parts(b);
    let mag = |d1: &Vec<u8>, e1: i64, d2: &Vec<u8>, e2: i64| match (d1.is_empty(), d2.is_empty()) {
        (true, true) => std::cmp::Ordering::Equal,
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => e1.cmp(&e2).then_with(|| d1.cmp(d2)),
    };
    match (na, nb) {
        (false, true) => std::cmp::Ordering::Greater,
        (true, false) => std::cmp::Ordering::Less,
        (false, false) => mag(&da, ea, &db, eb),
        (true, true) => mag(&db, eb, &da, ea),
    }
}

/// The shortest decimal that reads back to it, written as an `f64` is (`num.float.1`).
pub(crate) fn text(bf: bool, bits: u16) -> String {
    let x = to_f64(bf, bits);
    if x.is_finite() {
        for digits in 0..17 {
            let s = format!("{x:.digits$e}");
            if parse(bf, &s) == bits {
                return format!("{:?}", s.parse::<f64>().unwrap_or(x));
            }
        }
    }
    format!("{x:?}")
}

#[cfg(test)]
mod tests {
    use super::{parse, round, text, to_f64};

    #[test]
    fn every_value_reads_back() {
        for bf in [false, true] {
            for bits in 0..=u16::MAX {
                let x = to_f64(bf, bits);
                if x.is_nan() {
                    continue;
                }
                assert_eq!(round(bf, x), bits, "{bf} {bits:#x}");
                assert_eq!(parse(bf, &text(bf, bits)), bits, "{bf} {bits:#x}");
            }
        }
    }

    #[test]
    fn rounding() {
        assert_eq!(text(false, round(false, 0.1 + 0.2)), "0.3");
        assert_eq!(round(false, 65520.0), 0x7c00);
        assert_eq!(round(false, 65519.99), 0x7bff);
        assert_eq!(round(true, 1.0 / 3.0), 0x3eab);
        assert_eq!(parse(false, "1.000488281250000000000000001"), 0x3c01);
    }
}
