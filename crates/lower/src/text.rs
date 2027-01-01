//! The built-in functions of `str` and `char`, and what `Display` writes.

use moddil_layout::{Scalar, Shape, Tag};
use moddil_mir::CompileError;
use moddil_mir::{CharOp, Operand, Prim, StrOp, TextOp, TrapClass};
use moddil_rt::RtFn;
use moddil_sema::{Num, Ty};
use moddil_syntax::TextRange;

use crate::{Cmp, Emit, Numbers, Operands, PlaceRef, Places, Val, unsupported};

/// What an `Option<char>` that is `None` holds: the first value past the last character, its
/// niche.
const NO_CHAR: u32 = 0x11_0000;

/// Text and characters.
pub trait Texts<'a, 'db: 'a>: Emit<'a, 'db> {
    /// A `&str` (in a new slot) of the text the host's `text` gives for `code`.
    fn host_text(
        &mut self,
        code: u32,
        lo: Self::V,
        hi: Self::V,
        p: Self::V,
        n: Self::V,
    ) -> Self::V {
        let len = self.scratch(8);
        let code = self.int32(code);
        let at = self
            .rt_call(RtFn::Text, &[code, lo, hi, p, n, len])
            .expect("an address");
        let n = self.load(Scalar::I64, len, 0);
        self.wide(at, n)
    }

    /// A built-in of `str` (`text.string.inline.1`, `text.pos.1`, `text.bytes.1`).
    fn str_intrinsic(
        &mut self,
        op: StrOp,
        args: &[Operand],
        d: &PlaceRef<Self>,
        range: TextRange,
    ) -> Result<Val<Self>, CompileError> {
        let name = op.name();
        let (p, n) = self.text(&args[0])?;
        Ok(match op {
            StrOp::Len => Val::Scalar(n),
            // A byte of the text (`text.string.inline.1`).
            StrOp::ByteAt => {
                let i = self.value(&args[1])?;
                let ok = self.cmp(Cmp::Ult, i, n);
                self.check(ok, TrapClass::IndexOutOfBounds, range);
                let at = self.index(p, i);
                Val::Scalar(self.load(Scalar::I8, at, 0))
            }
            // The character at a byte offset, if one starts there: an `Option<char>`.
            StrOp::CharAtByte => {
                self.char_option(&d.ty, name)?;
                let i = self.value(&args[1])?;
                Val::Scalar(self.rt_call(RtFn::CharAtByte, &[p, n, i]).expect("a char"))
            }
            // The bits of the 16-bit float a decimal number is nearest to (`text.fromstr.1`).
            StrOp::HalfBits => {
                let bf16 = self.value(&args[1])?;
                let bits = self
                    .rt_call(RtFn::HalfBits, &[p, n, bf16])
                    .expect("its bits");
                Val::Scalar(self.resize(bits, Scalar::I16, false))
            }
            // The bits of the float a decimal number is nearest to (`text.fromstr.1`).
            StrOp::FloatBits => {
                let f32 = self.value(&args[1])?;
                Val::Scalar(
                    self.rt_call(RtFn::FloatBits, &[p, n, f32])
                        .expect("its bits"),
                )
            }
            // Whether two texts are the same text: where they are, and how long (`text.pos.1`).
            StrOp::SameText => {
                let (q, m) = self.text(&args[1])?;
                let at = self.cmp(Cmp::Eq, p, q);
                let len = self.cmp(Cmp::Eq, n, m);
                let same = self.both(at, len);
                Val::Scalar(self.boolean(same))
            }
            // The text between two byte offsets (`text.pos.1`).
            StrOp::BytesBetween => {
                let (a, b) = (self.value(&args[1])?, self.value(&args[2])?);
                let ok = self
                    .rt_call(RtFn::IsBetween, &[p, n, a, b])
                    .expect("whether");
                let ok = self.truth(ok);
                self.check(ok, TrapClass::IndexOutOfBounds, range);
                let len = self.sub(b, a);
                let start = self.index(p, a);
                Val::Mem(self.wide(start, len))
            }
            StrOp::Eq | StrOp::Cmp => {
                let (q, m) = self.text(&args[1])?;
                let c = self
                    .rt_call(RtFn::StrCmp, &[p, n, q, m])
                    .expect("an ordering");
                if op == StrOp::Eq {
                    let same = self.cmp_int(Cmp::Eq, c, 0);
                    return Ok(Val::Scalar(self.boolean(same)));
                }
                // `Ordering`'s variants are `Less`, `Equal` and `Greater`, in order; `c` is -1,
                // 0 or 1.
                let l = self.layout(&d.ty)?;
                let Shape::Enum {
                    tag: Tag::Direct { offset, ty },
                    ..
                } = &l.shape
                else {
                    return unsupported(name);
                };
                let v = self.add_int(c, 1);
                let v = self.resize(v, *ty, true);
                let a = self.addr_of(d)?;
                self.store(v, a, *offset);
                Val::Unit
            }
            StrOp::QuotedText | StrOp::UpperText | StrOp::LowerText | StrOp::Trim => {
                let zero = self.int(0);
                let code = match op {
                    StrOp::QuotedText => 103,
                    StrOp::UpperText => 104,
                    StrOp::LowerText => 105,
                    _ => 106,
                };
                Val::Mem(self.host_text(code, zero, zero, p, n))
            }
            // Its bytes (`text.bytes.1`): the same address and length, as a slice.
            StrOp::AsBytes => Val::Mem(self.wide(p, n)),
            // The first `len` bytes, which are UTF-8, as text (`text.string.inline.1`).
            StrOp::View => {
                let n = self.value(&args[1])?;
                Val::Mem(self.wide(p, n))
            }
        })
    }

    /// Checks that `ty` is laid out as an `Option<char>` whose `None` is [`NO_CHAR`], as the
    /// built-ins that give one write it.
    fn char_option(&mut self, ty: &Ty, name: &str) -> Result<(), CompileError> {
        match &self.layout(ty)?.shape {
            Shape::Enum {
                tag: Tag::Niche { niche, .. },
                ..
            } if niche.first == u128::from(NO_CHAR) && niche.offset == 0 => Ok(()),
            _ => unsupported(name),
        }
    }

    /// A built-in of `char`.
    fn char_intrinsic(
        &mut self,
        op: CharOp,
        args: &[Operand],
        d: &PlaceRef<Self>,
    ) -> Result<Val<Self>, CompileError> {
        let c = self.value(&args[0])?;
        let which = match op {
            CharOp::IsAlphabetic => 0,
            CharOp::IsNumeric => 1,
            CharOp::IsWhitespace => 2,
            CharOp::IsUppercase => 3,
            CharOp::IsLowercase => 4,
            // The `char` with this code, if there is one: an `Option<char>`.
            CharOp::FromCode => {
                self.char_option(&d.ty, op.name())?;
                let below = self.cmp_int(Cmp::Ult, c, 0xD800);
                let past = self.cmp_int(Cmp::Uge, c, 0xE000);
                let within = self.cmp_int(Cmp::Ult, c, i64::from(NO_CHAR));
                let high = self.both(past, within);
                let ok = self.either(below, high);
                let code = self.resize(c, Scalar::I32, false);
                let none = self.int32(NO_CHAR);
                return Ok(Val::Scalar(self.pick(ok, code, none)));
            }
            CharOp::Code => return Ok(Val::Scalar(self.resize(c, Scalar::I64, false))),
            CharOp::LenUtf8 => {
                let mut n = self.int(1);
                for (limit, bytes) in [(0x80, 2), (0x800, 3), (0x1_0000, 4)] {
                    let past = self.cmp_int(Cmp::Uge, c, limit);
                    let k = self.int(bytes);
                    n = self.pick(past, k, n);
                }
                return Ok(Val::Scalar(n));
            }
        };
        let which = self.int32(which);
        Ok(Val::Scalar(
            self.rt_call(RtFn::CharIs, &[which, c]).expect("whether"),
        ))
    }

    /// What `Display` writes for a number, a `bool` or a `char` (`text.display.1`), a `char`
    /// quoted, or a float with fixed digits (`expr.fmt.spec.3`): made in the host.
    fn display_text(
        &mut self,
        of: Prim,
        op: TextOp,
        args: &[Operand],
    ) -> Result<Val<Self>, CompileError> {
        let name = op.name();
        let ty = self.operand_ty(&args[0])?;
        // The impl's own type: a refined number's is its base (`Small` is an `int`).
        let inner = of.ty();
        let mut v = self.operand(&args[0])?;
        if let (Val::Scalar(p), Ty::Ref(..)) = (v, &ty) {
            let p = self.as_ptr(p);
            v = self.read(&PlaceRef::at(p, inner.clone()))?;
        }
        let Val::Scalar(x) = v else {
            return unsupported(name);
        };
        let code = match (&inner, op) {
            (Ty::Char, TextOp::Quoted) => 102,
            (Ty::Bool, _) => 100,
            (Ty::Char, _) => 101,
            (Ty::Num(Num::F32), TextOp::Fixed) => 107,
            (Ty::Num(Num::F64), TextOp::Fixed) => 108,
            (Ty::Num(Num::F32), TextOp::Exp) => 109,
            (Ty::Num(Num::F64), TextOp::Exp) => 110,
            (Ty::Num(Num::F16), TextOp::Fixed) => 111,
            (Ty::Num(Num::Bf16), TextOp::Fixed) => 112,
            (Ty::Num(Num::F16), TextOp::Exp) => 113,
            (Ty::Num(Num::Bf16), TextOp::Exp) => 114,
            (t, _) => self.num_code(t).ok_or("text of something not a number")?,
        };
        let (lo, mut hi) = self.number_words(x, &inner)?;
        // A float's fixed digits travel where a wide number's high word would; for its
        // exponent form, `(digits + 1) * 2 + upper`.
        if op == TextOp::Fixed {
            hi = self.value(&args[1])?;
        } else if op == TextOp::Exp {
            let digits = self.value(&args[1])?;
            let upper = self.value(&args[2])?;
            let more = self.add_int(digits, 1);
            let twice = self.shl(more, 1);
            let upper = self.resize(upper, Scalar::I64, false);
            hi = self.or(twice, upper);
        }
        let (null, zero) = (self.null(), self.int(0));
        Ok(Val::Mem(self.host_text(code, lo, hi, null, zero)))
    }
}

impl<'a, 'db: 'a, E: Emit<'a, 'db>> Texts<'a, 'db> for E {}
