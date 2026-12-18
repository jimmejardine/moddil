//! The built-in functions of `str` and `char`, and what `Display` writes.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{self, InstBuilder, types};
use moddil_mir::{Operand, TrapClass};
use moddil_rt::RtFn;
use moddil_sema::{Num, Ty};
use moddil_syntax::TextRange;

use super::intrinsic::unsupported;
use super::{Lower, PlaceRef, Val};
use crate::backend::Target;
use crate::lower::clif;
use moddil_layout::{Layout, Scalar, Shape, Tag};

impl<M: Target> Lower<'_, '_, '_, M> {
    /// A text's address and length, from a borrow of it (or a borrow of such a borrow).
    pub(super) fn text(&mut self, o: &Operand) -> Result<(ir::Value, ir::Value), String> {
        let ty = self.operand_ty(o)?;
        let w = match (self.operand(o)?, &ty) {
            (Val::Mem(w), _) => w,
            // `&&str`: the borrow it points to.
            (Val::Scalar(p), Ty::Ref(_, inner)) if matches!(**inner, Ty::Ref(..)) => p,
            _ => return Err(format!("text from a `{ty}`")),
        };
        let p = self.load_word(w, 0);
        let n = self.load_len(w, self.wb());
        Ok((p, n))
    }

    /// A `&str` (in a new slot) of the text the host's `text` gives for `code`.
    fn host_text(
        &mut self,
        code: u32,
        lo: ir::Value,
        hi: ir::Value,
        p: ir::Value,
        n: ir::Value,
    ) -> ir::Value {
        let l = Layout {
            size: 8,
            align: 8,
            shape: Shape::Scalar(Scalar::I64),
            niche: None,
        };
        let len = self.slot(&l);
        let code = self.b.ins().iconst(types::I32, i64::from(code));
        let at = self
            .rt_call(RtFn::Text, &[code, lo, hi, p, n, len])
            .expect("an address");
        let n = self
            .b
            .ins()
            .load(types::I64, ir::MemFlagsData::trusted(), len, 0);
        self.wide(at, n)
    }

    /// A built-in of `str` (`text.string.inline.1`, `text.pos.1`, `text.bytes.1`).
    pub(super) fn str_intrinsic(
        &mut self,
        name: &str,
        args: &[Operand],
        d: &PlaceRef,
        range: TextRange,
    ) -> Result<Val, String> {
        let flags = ir::MemFlagsData::trusted();
        Ok(match name {
            "len" => {
                let (_, n) = self.text(&args[0])?;
                Val::Scalar(n)
            }
            // A byte of the text (`text.string.inline.1`).
            "byte_at" => {
                let (p, n) = self.text(&args[0])?;
                let i = self.value(&args[1])?;
                let ok = self.b.ins().icmp(IntCC::UnsignedLessThan, i, n);
                self.check(ok, TrapClass::IndexOutOfBounds, range)?;
                let i = self.word_of(i);
                let at = self.b.ins().iadd(p, i);
                Val::Scalar(self.b.ins().load(types::I8, flags, at, 0))
            }
            // The character at a byte offset, if one starts there: an `Option<char>`, whose
            // `None` is the first value past the last character (its niche).
            "char_at_byte" => {
                self.char_option(&d.ty, name)?;
                let (p, n) = self.text(&args[0])?;
                let i = self.value(&args[1])?;
                Val::Scalar(self.rt_call(RtFn::CharAtByte, &[p, n, i]).expect("a char"))
            }
            // The bits of the 16-bit float a decimal number is nearest to (`text.fromstr.1`).
            "__half_bits" => {
                let (p, n) = self.text(&args[0])?;
                let bf16 = self.value(&args[1])?;
                let bits = self
                    .rt_call(RtFn::HalfBits, &[p, n, bf16])
                    .expect("its bits");
                Val::Scalar(self.b.ins().ireduce(types::I16, bits))
            }
            // The bits of the float a decimal number is nearest to (`text.fromstr.1`).
            "__float_bits" => {
                let (p, n) = self.text(&args[0])?;
                let f32 = self.value(&args[1])?;
                Val::Scalar(
                    self.rt_call(RtFn::FloatBits, &[p, n, f32])
                        .expect("its bits"),
                )
            }
            // Whether two texts are the same text: where they are, and how long (`text.pos.1`).
            "same_text" => {
                let (p, n) = self.text(&args[0])?;
                let (q, m) = self.text(&args[1])?;
                let at = self.b.ins().icmp(IntCC::Equal, p, q);
                let len = self.b.ins().icmp(IntCC::Equal, n, m);
                Val::Scalar(self.b.ins().band(at, len))
            }
            // The text between two byte offsets (`text.pos.1`).
            "bytes_between" => {
                let (p, n) = self.text(&args[0])?;
                let (a, b) = (self.value(&args[1])?, self.value(&args[2])?);
                let ok = self
                    .rt_call(RtFn::IsBetween, &[p, n, a, b])
                    .expect("whether");
                self.check(ok, TrapClass::IndexOutOfBounds, range)?;
                let len = self.b.ins().isub(b, a);
                let a = self.word_of(a);
                let start = self.b.ins().iadd(p, a);
                Val::Mem(self.wide(start, len))
            }
            "eq" | "ne" | "cmp" | "lt" | "le" | "gt" | "ge" => {
                let (p, n) = self.text(&args[0])?;
                let (q, m) = self.text(&args[1])?;
                let c = self
                    .rt_call(RtFn::StrCmp, &[p, n, q, m])
                    .expect("an ordering");
                match name {
                    "cmp" => {
                        // `Ordering`'s variants are `Less`, `Equal` and `Greater`, in order.
                        let l = self.layout(&d.ty)?;
                        let Shape::Enum {
                            tag: Tag::Direct { offset, ty },
                            ..
                        } = &l.shape
                        else {
                            return unsupported(name);
                        };
                        let (offset, ty) = (*offset, clif(*ty));
                        let v = self.b.ins().iadd_imm_s(c, 1);
                        let v = if ty == types::I8 {
                            v
                        } else {
                            self.b.ins().sextend(ty, v)
                        };
                        let a = self.addr_of(d)?;
                        self.b.ins().store(flags, v, a, offset as i32);
                        Val::Unit
                    }
                    _ => {
                        let cc = match name {
                            "eq" => IntCC::Equal,
                            "ne" => IntCC::NotEqual,
                            "lt" => IntCC::SignedLessThan,
                            "le" => IntCC::SignedLessThanOrEqual,
                            "gt" => IntCC::SignedGreaterThan,
                            _ => IntCC::SignedGreaterThanOrEqual,
                        };
                        Val::Scalar(self.b.ins().icmp_imm_s(cc, c, 0))
                    }
                }
            }
            "quoted_text" | "upper_text" | "lower_text" | "trim" => {
                let (p, n) = self.text(&args[0])?;
                let zero = self.b.ins().iconst(types::I64, 0);
                let code = match name {
                    "quoted_text" => 103,
                    "upper_text" => 104,
                    "lower_text" => 105,
                    _ => 106,
                };
                Val::Mem(self.host_text(code, zero, zero, p, n))
            }
            // Its bytes (`text.bytes.1`): the same address and length, as a slice.
            "as_bytes" => {
                let (p, n) = self.text(&args[0])?;
                Val::Mem(self.wide(p, n))
            }
            // The first `len` bytes, which are UTF-8, as text (`text.string.inline.1`).
            "view" => {
                let Val::Mem(w) = self.operand(&args[0])? else {
                    return unsupported(name);
                };
                let p = self.load_word(w, 0);
                let n = self.value(&args[1])?;
                Val::Mem(self.wide(p, n))
            }
            _ => return unsupported(name),
        })
    }

    /// Checks that `ty` is laid out as an `Option<char>` whose `None` is the first value past the
    /// last character (its niche), as the built-ins that give one write it.
    fn char_option(&mut self, ty: &Ty, name: &str) -> Result<(), String> {
        let l = self.layout(ty)?;
        let Shape::Enum {
            tag: Tag::Niche { niche, .. },
            ..
        } = &l.shape
        else {
            return unsupported(name);
        };
        if niche.first != 0x11_0000 || niche.offset != 0 {
            return unsupported(name);
        }
        Ok(())
    }

    /// A built-in of `char`.
    pub(super) fn char_intrinsic(
        &mut self,
        name: &str,
        args: &[Operand],
        d: &PlaceRef,
    ) -> Result<Val, String> {
        Ok(match name {
            "is_alphabetic" | "is_numeric" | "is_whitespace" | "is_uppercase" | "is_lowercase" => {
                let which = match name {
                    "is_alphabetic" => 0,
                    "is_numeric" => 1,
                    "is_whitespace" => 2,
                    "is_uppercase" => 3,
                    _ => 4,
                };
                let c = self.value(&args[0])?;
                let w = self.b.ins().iconst(types::I32, which);
                Val::Scalar(self.rt_call(RtFn::CharIs, &[w, c]).expect("whether"))
            }
            // The `char` with this code, if there is one: an `Option<char>`, whose `None` is the
            // first value past the last character (its niche).
            "from_code" => {
                self.char_option(&d.ty, name)?;
                let c = self.value(&args[0])?;
                let below = self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, c, 0xD800);
                let past = self
                    .b
                    .ins()
                    .icmp_imm_s(IntCC::UnsignedGreaterThanOrEqual, c, 0xE000);
                let within = self
                    .b
                    .ins()
                    .icmp_imm_s(IntCC::UnsignedLessThan, c, 0x11_0000);
                let high = self.b.ins().band(past, within);
                let ok = self.b.ins().bor(below, high);
                let code = self.b.ins().ireduce(types::I32, c);
                let none = self.b.ins().iconst(types::I32, 0x11_0000);
                Val::Scalar(self.b.ins().select(ok, code, none))
            }
            "code" => {
                let c = self.value(&args[0])?;
                Val::Scalar(self.b.ins().uextend(types::I64, c))
            }
            "len_utf8" => {
                let c = self.value(&args[0])?;
                let mut n = self.b.ins().iconst(types::I64, 1);
                for (limit, bytes) in [(0x80, 2), (0x800, 3), (0x1_0000, 4)] {
                    let past = self
                        .b
                        .ins()
                        .icmp_imm_s(IntCC::UnsignedGreaterThanOrEqual, c, limit);
                    let k = self.b.ins().iconst(types::I64, bytes);
                    n = self.b.ins().select(past, k, n);
                }
                Val::Scalar(n)
            }
            _ => return unsupported(name),
        })
    }

    /// What `Display` writes for a number, a `bool` or a `char` (`text.display.1`), a `char`
    /// quoted, or a float with fixed digits (`expr.fmt.spec.3`): made in the host.
    pub(super) fn display_text(
        &mut self,
        self_ty: &Ty,
        name: &str,
        args: &[Operand],
    ) -> Result<Val, String> {
        let ty = self.operand_ty(&args[0])?;
        // The impl's own type: a refined number's is its base (`Small` is an `int`).
        let inner = self_ty.clone();
        let x = match self.operand(&args[0])? {
            Val::Scalar(p) if matches!(ty, Ty::Ref(..)) => {
                let at = PlaceRef::at(p, inner.clone());
                match self.read(&at)? {
                    Val::Scalar(v) => v,
                    _ => return unsupported(name),
                }
            }
            Val::Scalar(v) => v,
            _ => return unsupported(name),
        };
        let code = match (&inner, name) {
            (Ty::Char, "quoted_text") => 102,
            (Ty::Bool, _) => 100,
            (Ty::Char, _) => 101,
            (Ty::Num(Num::F32), "fixed_text") => 107,
            (Ty::Num(Num::F64), "fixed_text") => 108,
            (Ty::Num(Num::F32), "exp_text") => 109,
            (Ty::Num(Num::F64), "exp_text") => 110,
            (Ty::Num(Num::F16), "fixed_text") => 111,
            (Ty::Num(Num::Bf16), "fixed_text") => 112,
            (Ty::Num(Num::F16), "exp_text") => 113,
            (Ty::Num(Num::Bf16), "exp_text") => 114,
            (t, _) => self.num_code(t).ok_or("text of something not a number")?,
        };
        let (lo, mut hi) = self.number_words(x, &inner);
        // A float's fixed digits travel where a wide number's high word would; for its
        // exponent form, `(digits + 1) * 2 + upper`.
        if name == "fixed_text" {
            hi = self.value(&args[1])?;
        } else if name == "exp_text" {
            let digits = self.value(&args[1])?;
            let upper = self.value(&args[2])?;
            let d = self.b.ins().iadd_imm_s(digits, 1);
            let d = self.b.ins().ishl_imm_u(d, 1);
            let u = self.b.ins().uextend(types::I64, upper);
            hi = self.b.ins().bor(d, u);
        }
        let ptr = self.ptr();
        let null = self.b.ins().iconst(ptr, 0);
        let zero = self.b.ins().iconst(types::I64, 0);
        Ok(Val::Mem(self.host_text(code, lo, hi, null, zero)))
    }
}
