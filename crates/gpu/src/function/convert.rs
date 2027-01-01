//! Conversions between a kernel's numbers (`num.convert.1`, `num.widen.1`), each as on the CPU:
//! whether the type converted to holds the value exactly, and the value. What is checked, and
//! how the value is made, follow from how the two types are held ([`Held`]) and their ranges.

use moddil_cast::{Fit, Low};
use moddil_mir::CompileError;
use moddil_mir::{CharOp, ConvertOp, Operand};
use moddil_sema::{Num, Ty};
use naga::{
    BinaryOperator as B, Expression, Handle, Literal, MathFunction, ScalarKind, UnaryOperator,
};

use super::FnLowering;

type E = Handle<Expression>;

/// 2^32, which an `f32` holds exactly.
const WORD: f32 = 4_294_967_296.0;

/// How a kernel holds a number.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Held {
    /// `int`: 64 bits, as two words.
    Wide,
    /// A signed integer of this many bits, in an `i32`.
    Signed(u32),
    /// An unsigned integer of this many bits, in a `u32`.
    Unsigned(u32),
    /// An `f32`.
    Float,
}

impl Held {
    fn of(t: &Ty) -> Result<Held, CompileError> {
        Ok(match t {
            Ty::Int => Held::Wide,
            Ty::Num(Num::F32) => Held::Float,
            Ty::Num(n @ (Num::I8 | Num::I16 | Num::I32)) => Held::Signed(n.bits()),
            Ty::Num(n @ (Num::U8 | Num::U16 | Num::U32)) => Held::Unsigned(n.bits()),
            t => {
                return Err(CompileError::unsupported(format!(
                    "a conversion of a `{t}` in a kernel"
                )));
            }
        })
    }

    /// The least and the greatest value of an integer type.
    fn range(self) -> (i128, i128) {
        match self {
            Held::Wide => (i128::from(i64::MIN), i128::from(i64::MAX)),
            Held::Signed(b) => (-(1 << (b - 1)), (1 << (b - 1)) - 1),
            Held::Unsigned(b) => (0, (1 << b) - 1),
            Held::Float => (0, 0),
        }
    }
}

/// A number converted: whether the type converted to holds it (`None` where it holds every
/// value of the type converted from), and the value, which is the conversion's where it does.
#[derive(Clone, Copy)]
pub(super) struct Converted {
    pub(super) fits: Option<E>,
    pub(super) value: E,
}

impl FnLowering<'_, '_, '_> {
    /// `v`, of number type `from`, as the type `to` that holds it (`num.widen.1`).
    pub(super) fn widened(&mut self, v: E, from: &Ty, to: &Ty) -> Result<E, CompileError> {
        Ok(self.converted(ConvertOp::CheckedTo, v, from, to)?.value)
    }

    /// The number `args[0]` (its value `vals[0]`) converted as `how` does to the call's last
    /// type argument.
    pub(super) fn number_converted(
        &mut self,
        how: ConvertOp,
        args: &[Operand],
        vals: &[E],
        targs: &[Ty],
    ) -> Result<Converted, CompileError> {
        let to = targs.last().ok_or("a conversion's type")?;
        let from = self.operand_ty(&args[0]);
        let v = *vals.first().ok_or("a number to convert")?;
        self.converted(how, v, &from, to)
    }

    /// `v`, of number type `from`, converted to type `to` as `how` does: `checked_to` (and so
    /// `to`), `truncate`, `wrap` or `saturate`.
    fn converted(
        &mut self,
        how: ConvertOp,
        v: E,
        from: &Ty,
        to: &Ty,
    ) -> Result<Converted, CompileError> {
        let (from, to) = (self.l.types.plain(from), self.l.types.plain(to));
        let (hf, ht) = (Held::of(&from)?, Held::of(&to)?);
        let always = |value| Converted { fits: None, value };
        Ok(match (how, hf, ht) {
            (ConvertOp::CheckedTo, Held::Float, Held::Float) => always(v),
            (ConvertOp::CheckedTo, Held::Float, _) => self.float_to_int(v, ht)?,
            (ConvertOp::CheckedTo, _, Held::Float) => self.int_to_float(v, hf),
            (_, Held::Float, _) | (_, _, Held::Float) => {
                return Err(CompileError::unsupported(format!(
                    "`{}` from `{from}` to `{to}` in a kernel: it is the integers'",
                    how.name()
                )));
            }
            (ConvertOp::Truncate | ConvertOp::Wrap, ..) => always(self.int_bits(v, hf, ht)?),
            (ConvertOp::CheckedTo | ConvertOp::Saturate, ..) => {
                let fits = self.int_fits(v, hf, ht);
                let value = self.int_value(v, hf, ht)?;
                match fits {
                    // `saturate`: else the end of the range the value is past.
                    Some(fits) if how == ConvertOp::Saturate => {
                        let (least, most) = ht.range();
                        let most = self.int_lit(ht, most);
                        let end = match self.negative(v, hf) {
                            Some(negative) => {
                                let least = self.int_lit(ht, least);
                                self.select(negative, least, most)
                            }
                            None => most,
                        };
                        always(self.select(fits, value, end))
                    }
                    fits => Converted { fits, value },
                }
            }
        })
    }

    /// `condition ? accept : reject`, of scalars.
    fn select(&mut self, condition: E, accept: E, reject: E) -> E {
        self.w.emit(Expression::Select {
            condition,
            accept,
            reject,
        })
    }

    fn u32_lit(&mut self, v: u32) -> E {
        self.w.lit(Literal::U32(v))
    }

    /// `v` as a literal of a sized integer type held as `held`.
    fn int_lit(&mut self, held: Held, v: i128) -> E {
        self.w.lit(match held {
            Held::Signed(_) => Literal::I32(v.low::<i32>()),
            _ => Literal::U32(v.low::<u32>()),
        })
    }

    /// `a && b`, each `None` if it always holds.
    fn both(&mut self, a: Option<E>, b: Option<E>) -> Option<E> {
        match (a, b) {
            (Some(a), Some(b)) => Some(self.w.bin(B::LogicalAnd, a, b)),
            (a, b) => a.or(b),
        }
    }

    /// Whether integer `v`, held as `from`, is below 0: `None` for a type that has none.
    fn negative(&mut self, v: E, from: Held) -> Option<E> {
        match from {
            Held::Wide => {
                let hi = self.w.member(v, 1);
                let sign = self.u32_lit(1 << 31);
                Some(self.w.bin(B::GreaterEqual, hi, sign))
            }
            Held::Signed(_) => {
                let zero = self.w.lit(Literal::I32(0));
                Some(self.w.bin(B::Less, v, zero))
            }
            Held::Unsigned(_) | Held::Float => None,
        }
    }

    /// Whether the integer type held as `to` holds integer `v`, held as `from`: checked against
    /// the ends of `to`'s range that `from`'s goes past, so `None` where it goes past neither.
    fn int_fits(&mut self, v: E, from: Held, to: Held) -> Option<E> {
        let (least, most) = to.range();
        let (from_least, from_most) = from.range();
        if from != Held::Wide {
            // In `from`'s own type, which holds each end it goes past.
            let above = (least > from_least).then(|| {
                let least = self.int_lit(from, least);
                self.w.bin(B::GreaterEqual, v, least)
            });
            let below = (most < from_most).then(|| {
                let most = self.int_lit(from, most);
                self.w.bin(B::LessEqual, v, most)
            });
            return self.both(above, below);
        }
        // An `int`: its high word is what its low one, read as `to`'s 32 bits, widens to, and
        // the low one is in a narrower type's range.
        let (lo, hi) = (self.w.member(v, 0), self.w.member(v, 1));
        match to {
            Held::Signed(bits) => {
                let low = self.w.bits_as(lo, ScalarKind::Sint);
                let zero = self.w.lit(Literal::I32(0));
                let negative = self.w.bin(B::Less, low, zero);
                let (ones, none) = (self.u32_lit(u32::MAX), self.u32_lit(0));
                let sign = self.select(negative, ones, none);
                let mut fits = self.w.bin(B::Equal, hi, sign);
                if bits < 32 {
                    let (least, most) = (self.int_lit(to, least), self.int_lit(to, most));
                    let above = self.w.bin(B::GreaterEqual, low, least);
                    let below = self.w.bin(B::LessEqual, low, most);
                    let within = self.w.bin(B::LogicalAnd, above, below);
                    fits = self.w.bin(B::LogicalAnd, fits, within);
                }
                Some(fits)
            }
            Held::Unsigned(bits) => {
                let zero = self.u32_lit(0);
                let mut fits = self.w.bin(B::Equal, hi, zero);
                if bits < 32 {
                    let most = self.int_lit(to, most);
                    let below = self.w.bin(B::LessEqual, lo, most);
                    fits = self.w.bin(B::LogicalAnd, fits, below);
                }
                Some(fits)
            }
            Held::Wide | Held::Float => None,
        }
    }

    /// Integer `v`, held as `from`, as the integer type held as `to`, which holds its value.
    fn int_value(&mut self, v: E, from: Held, to: Held) -> Result<E, CompileError> {
        Ok(match (from, to) {
            (Held::Wide, Held::Signed(_)) => self.w.wide_i32(v),
            (Held::Wide, Held::Unsigned(_)) => self.w.member(v, 0),
            (Held::Signed(_), Held::Wide) => self.wide_of_i32(v)?,
            (Held::Unsigned(_), Held::Wide) => self.wide_of_u32(v)?,
            (Held::Signed(_), Held::Unsigned(_)) => self.w.bits_as(v, ScalarKind::Uint),
            (Held::Unsigned(_), Held::Signed(_)) => self.w.bits_as(v, ScalarKind::Sint),
            _ => v,
        })
    }

    /// `x`'s low `bits` bits.
    fn low_bits(&mut self, x: E, bits: u32) -> E {
        if bits >= 32 {
            return x;
        }
        let mask = self.u32_lit((1 << bits) - 1);
        self.w.bin(B::And, x, mask)
    }

    /// `truncate` and `wrap`: the bits of integer `v`, held as `from`, that the type held as
    /// `to` has room for, read as one of it. The bits are those of `from`'s own width.
    fn int_bits(&mut self, v: E, from: Held, to: Held) -> Result<E, CompileError> {
        let (lo, hi) = match from {
            Held::Wide => (self.w.member(v, 0), Some(self.w.member(v, 1))),
            Held::Signed(bits) => {
                let all = self.w.bits_as(v, ScalarKind::Uint);
                (self.low_bits(all, bits), None)
            }
            Held::Unsigned(_) | Held::Float => (v, None),
        };
        Ok(match to {
            Held::Wide => {
                let ty = self.l.types.wide()?;
                let hi = hi.unwrap_or_else(|| self.u32_lit(0));
                self.w.wide(ty, lo, hi)
            }
            Held::Unsigned(bits) => self.low_bits(lo, bits),
            Held::Signed(bits) if bits < 32 => {
                // Its sign is the highest of those bits.
                let up = self.u32_lit(32 - bits);
                let high = self.w.bin(B::ShiftLeft, lo, up);
                let signed = self.w.bits_as(high, ScalarKind::Sint);
                self.w.bin(B::ShiftRight, signed, up)
            }
            Held::Signed(_) | Held::Float => self.w.bits_as(lo, ScalarKind::Sint),
        })
    }

    /// One of WGSL's functions of a number.
    fn math(&mut self, fun: MathFunction, arg: E) -> E {
        self.w.emit(Expression::Math {
            fun,
            arg,
            arg1: None,
            arg2: None,
            arg3: None,
        })
    }

    /// The opposite of the 64-bit number whose words are `lo` and `hi`, two's complement.
    fn negated(&mut self, lo: E, hi: E) -> (E, E) {
        let zero = self.u32_lit(0);
        let one = self.u32_lit(1);
        let low = self.w.bin(B::Subtract, zero, lo);
        let some = self.w.bin(B::NotEqual, lo, zero);
        let borrow = self.select(some, one, zero);
        let high = self.w.bin(B::Subtract, zero, hi);
        (low, self.w.bin(B::Subtract, high, borrow))
    }

    /// Whether an `f32` holds the whole number whose words are `m` (one, or two, low first):
    /// from its highest bit set to its lowest are 24 bits or fewer.
    fn in_significand(&mut self, m: &[E]) -> E {
        let (lead, trail) = (
            MathFunction::CountLeadingZeros,
            MathFunction::CountTrailingZeros,
        );
        let (unused, room) = match *m {
            [lo, hi] => {
                let (zero, word) = (self.u32_lit(0), self.u32_lit(32));
                let high = self.w.bin(B::NotEqual, hi, zero);
                let low = self.w.bin(B::NotEqual, lo, zero);
                let (lead_hi, lead_lo) = (self.math(lead, hi), self.math(lead, lo));
                let (trail_lo, trail_hi) = (self.math(trail, lo), self.math(trail, hi));
                let past_hi = self.w.bin(B::Add, word, lead_lo);
                let past_lo = self.w.bin(B::Add, word, trail_hi);
                let leading = self.select(high, lead_hi, past_hi);
                let trailing = self.select(low, trail_lo, past_lo);
                (self.w.bin(B::Add, leading, trailing), 64 - 24)
            }
            _ => {
                let (leading, trailing) = (self.math(lead, m[0]), self.math(trail, m[0]));
                (self.w.bin(B::Add, leading, trailing), 32 - 24)
            }
        };
        let room = self.u32_lit(room);
        self.w.bin(B::GreaterEqual, unused, room)
    }

    /// Integer `v`, held as `from`, as an `f32`: exact if its size is within an `f32`'s
    /// significand, as every value of a type of 16 bits or fewer is.
    fn int_to_float(&mut self, v: E, from: Held) -> Converted {
        match from {
            Held::Wide => {
                // Of its size, so the two words are converted exactly, and their sum is.
                let (lo, hi) = (self.w.member(v, 0), self.w.member(v, 1));
                let negative = self.negative(v, from).expect("a signed type");
                let (nlo, nhi) = self.negated(lo, hi);
                let lo = self.select(negative, nlo, lo);
                let hi = self.select(negative, nhi, hi);
                let fits = self.in_significand(&[lo, hi]);
                let high = self.w.value_as(hi, ScalarKind::Float);
                let low = self.w.value_as(lo, ScalarKind::Float);
                let word = self.w.lit(Literal::F32(WORD));
                let high = self.w.bin(B::Multiply, high, word);
                let size = self.w.bin(B::Add, high, low);
                let minus = self.w.emit(Expression::Unary {
                    op: UnaryOperator::Negate,
                    expr: size,
                });
                Converted {
                    fits: Some(fits),
                    value: self.select(negative, minus, size),
                }
            }
            Held::Signed(bits) | Held::Unsigned(bits) => {
                let fits = (bits > 16).then(|| {
                    let size = match self.negative(v, from) {
                        Some(negative) => {
                            let all = self.w.bits_as(v, ScalarKind::Uint);
                            let zero = self.u32_lit(0);
                            let minus = self.w.bin(B::Subtract, zero, all);
                            self.select(negative, minus, all)
                        }
                        None => v,
                    };
                    self.in_significand(&[size])
                });
                Converted {
                    fits,
                    value: self.w.value_as(v, ScalarKind::Float),
                }
            }
            Held::Float => Converted {
                fits: None,
                value: v,
            },
        }
    }

    /// The `f32` `x` as the integer type held as `to`: exact if `x` is a whole number in its
    /// range, which a NaN and the infinities are not. Worked out from `x`'s bits, as integers,
    /// so that it is the CPU's whatever the GPU's own arithmetic makes of a float (one too
    /// small for an exponent may be 0 to it).
    fn float_to_int(&mut self, x: E, to: Held) -> Result<Converted, CompileError> {
        let bits = self.w.bits_as(x, ScalarKind::Uint);
        let lit = |f: &mut Self, v: u32| f.u32_lit(v);
        let (zero, word) = (lit(self, 0), lit(self, 32));
        let sign = lit(self, 1 << 31);
        let negative = self.w.bin(B::GreaterEqual, bits, sign);
        let rest = lit(self, !(1 << 31));
        let size = self.w.bin(B::And, bits, rest);
        let nothing = self.w.bin(B::Equal, size, zero);
        // `x` is its 24 bits of significand times 2 to its exponent less 150.
        let (by, low) = (lit(self, 23), lit(self, 0xFF));
        let exponent = self.w.bin(B::ShiftRight, size, by);
        let exponent = self.w.bin(B::And, exponent, low);
        let (fraction, one) = (lit(self, (1 << 23) - 1), lit(self, 1 << 23));
        let significand = self.w.bin(B::And, bits, fraction);
        let significand = self.w.bin(B::InclusiveOr, significand, one);
        let bias = lit(self, 150);
        let whole = self.w.bin(B::GreaterEqual, exponent, bias);
        // Times a power of two: 64 bits hold it up to 2^40. A shift is by less than 32.
        let up = self.w.bin(B::Subtract, exponent, bias);
        let most = lit(self, 31);
        let within = self.w.bin(B::And, up, most);
        let near = self.w.bin(B::Less, up, word);
        let up_lo = self.w.bin(B::ShiftLeft, significand, within);
        let (once, back) = (lit(self, 1), self.w.bin(B::Subtract, most, within));
        let half = self.w.bin(B::ShiftRight, significand, once);
        let over = self.w.bin(B::ShiftRight, half, back);
        let far = self.w.bin(B::ShiftLeft, significand, within);
        let up_lo = self.select(near, up_lo, zero);
        let up_hi = self.select(near, over, far);
        let room = lit(self, 40);
        let held = self.w.bin(B::LessEqual, up, room);
        // Over a power of two: whole if the bits shifted out are 0, which they are not past
        // the significand's 24.
        let down = self.w.bin(B::Subtract, bias, exponent);
        let down = self.w.emit(Expression::Math {
            fun: MathFunction::Min,
            arg: down,
            arg1: Some(most),
            arg2: None,
            arg3: None,
        });
        let down_lo = self.w.bin(B::ShiftRight, significand, down);
        let again = self.w.bin(B::ShiftLeft, down_lo, down);
        let kept = self.w.bin(B::Equal, again, significand);
        let lo = self.select(whole, up_lo, down_lo);
        let hi = self.select(whole, up_hi, zero);
        let exact = self.select(whole, held, kept);
        let exact = self.w.bin(B::LogicalOr, nothing, exact);
        // Zero has no significand.
        let lo = self.select(nothing, zero, lo);
        let hi = self.select(nothing, zero, hi);
        // In `to`'s range: its size is no more than the end on its side of 0.
        let (least, most) = to.range();
        let ends = [(-least).fit::<u64>(), most.fit::<u64>()];
        let [below, above] =
            ends.map(|end| (lit(self, end.low::<u32>()), lit(self, (end >> 32) as u32)));
        let end_lo = self.select(negative, below.0, above.0);
        let end_hi = self.select(negative, below.1, above.1);
        let under = self.w.bin(B::Less, hi, end_hi);
        let level = self.w.bin(B::Equal, hi, end_hi);
        let low = self.w.bin(B::LessEqual, lo, end_lo);
        let level = self.w.bin(B::LogicalAnd, level, low);
        let within = self.w.bin(B::LogicalOr, under, level);
        let fits = self.w.bin(B::LogicalAnd, exact, within);
        let (nlo, nhi) = self.negated(lo, hi);
        let lo = self.select(negative, nlo, lo);
        let hi = self.select(negative, nhi, hi);
        let value = match to {
            Held::Signed(_) => self.w.bits_as(lo, ScalarKind::Sint),
            Held::Unsigned(_) | Held::Float => lo,
            Held::Wide => {
                let ty = self.l.types.wide()?;
                self.w.wide(ty, lo, hi)
            }
        };
        Ok(Converted {
            fits: Some(fits),
            value,
        })
    }

    /// A `char`'s `code`, and `from_code`'s `char` of a code, the code an `int`: whether there
    /// is a value, and the value.
    pub(super) fn char_converted(
        &mut self,
        op: CharOp,
        vals: &[E],
    ) -> Result<Converted, CompileError> {
        let v = *vals.first().ok_or("a `char`'s method's argument")?;
        Ok(match op {
            CharOp::Code => Converted {
                fits: None,
                value: self.wide_of_u32(v)?,
            },
            // A code is a `char`'s if it is a Unicode scalar value: no surrogate, and none
            // past the last.
            CharOp::FromCode => {
                let (lo, hi) = (self.w.member(v, 0), self.w.member(v, 1));
                let (zero, last) = (self.u32_lit(0), self.u32_lit(0x10FFFF));
                let (first, after) = (self.u32_lit(0xD800), self.u32_lit(0xDFFF));
                let small = self.w.bin(B::Equal, hi, zero);
                let in_range = self.w.bin(B::LessEqual, lo, last);
                let before = self.w.bin(B::Less, lo, first);
                let past = self.w.bin(B::Greater, lo, after);
                let scalar = self.w.bin(B::LogicalOr, before, past);
                let fits = self.w.bin(B::LogicalAnd, small, in_range);
                Converted {
                    fits: Some(self.w.bin(B::LogicalAnd, fits, scalar)),
                    value: lo,
                }
            }
            // How many bytes its code takes in UTF-8.
            CharOp::LenUtf8 => {
                let mut n = self.u32_lit(4);
                for (below, bytes) in [(0x10000, 3), (0x800, 2), (0x80, 1)] {
                    let (limit, fewer) = (self.u32_lit(below), self.u32_lit(bytes));
                    let small = self.w.bin(B::Less, v, limit);
                    n = self.select(small, fewer, n);
                }
                Converted {
                    fits: None,
                    value: self.wide_of_u32(n)?,
                }
            }
            other => {
                return Err(CompileError::unsupported(format!(
                    "`{}` of a `char` in a kernel",
                    other.name()
                )));
            }
        })
    }
}
