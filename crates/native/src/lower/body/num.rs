//! Numbers: scalar rvalues, the operators and their overflow checks, `i128` and 16-bit float
//! arithmetic through the runtime, widening, conversions, and the numbers' built-in functions.

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{self, InstBuilder, types};
use moddil_mir::{BinOp, ConvertOp, FloatOp, IntOp, Operand, Rvalue, UnOp};
use moddil_rt::RtFn;
use moddil_sema::{Num, Ty};

use super::intrinsic::unsupported;
use super::{Lower, PlaceRef, Val};
use crate::backend::Target;
use crate::lower::abi::{clif_type, half_code, is_float, odd_width, signed, word_num};
use moddil_layout::{Layout, Shape};

impl<M: Target> Lower<'_, '_, '_, M> {
    pub(super) fn scalar_rvalue(&mut self, r: &Rvalue) -> Result<Option<ir::Value>, String> {
        Ok(Some(match r {
            Rvalue::Unary(op, a) => {
                let ty = self.number_ty(a)?;
                let v = self.value(a)?;
                match (op, &ty) {
                    // A 16-bit float's sign is its top bit.
                    (UnOp::Neg, t) if half_code(t).is_some() => {
                        self.b.ins().bxor_imm_s(v, i64::from(i16::MIN))
                    }
                    (UnOp::Neg, t) if is_float(t) => self.b.ins().fneg(v),
                    (UnOp::Neg, _) => self.b.ins().ineg(v),
                    (UnOp::Not, Ty::Bool) => self.b.ins().bxor_imm_u(v, 1),
                    (UnOp::Not, t) => {
                        let t = t.clone();
                        let r = self.b.ins().bnot(v);
                        self.canonical(&t, r)
                    }
                }
            }
            // `()` equals itself.
            Rvalue::Binary(op, a, _) if self.operand_ty(a)? == Ty::Unit => {
                let eq = matches!(op, BinOp::Eq | BinOp::Le | BinOp::Ge);
                self.b.ins().iconst(types::I8, i64::from(eq))
            }
            Rvalue::Binary(op, a, b) if matches!(self.operand_ty(a)?, Ty::Ref(_, ref t) if **t == Ty::Str) =>
            {
                let (p, n) = self.text(a)?;
                let (q, m) = self.text(b)?;
                let c = self
                    .rt_call(RtFn::StrCmp, &[p, n, q, m])
                    .expect("an ordering");
                let cc = match op {
                    BinOp::Eq => IntCC::Equal,
                    BinOp::Ne => IntCC::NotEqual,
                    BinOp::Lt => IntCC::SignedLessThan,
                    BinOp::Le => IntCC::SignedLessThanOrEqual,
                    BinOp::Gt => IntCC::SignedGreaterThan,
                    BinOp::Ge => IntCC::SignedGreaterThanOrEqual,
                    op => return Err(format!("`{op:?}` on text")),
                };
                self.b.ins().icmp_imm_s(cc, c, 0)
            }
            Rvalue::Binary(op, a, b) => {
                let ty = self.number_ty(a)?;
                let (x, y) = (self.value(a)?, self.value(b)?);
                let r = self.binary(*op, &ty, x, y)?;
                // Wrapped at an odd width (`num.wrap.1`).
                if matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Shl) {
                    self.canonical(&ty, r)
                } else {
                    r
                }
            }
            Rvalue::Overflows(op, a, b) => {
                let ty = self.number_ty(a)?;
                let (x, y) = (self.value(a)?, self.value(b)?);
                self.overflows(*op, &ty, x, y)?
            }
            Rvalue::NegOverflows(a) => {
                let ty = self.number_ty(a)?;
                let v = self.value(a)?;
                if signed(&ty) {
                    let min = self.min(&ty)?;
                    self.b.ins().icmp(IntCC::Equal, v, min)
                } else {
                    self.b.ins().iconst(types::I8, 0)
                }
            }
            Rvalue::Widen(a, to) => {
                let from = self.operand_ty(a)?;
                let v = self.value(a)?;
                self.widen(&from, to, v)?
            }
            _ => return Err(format!("this operation (`{r}`)")),
        }))
    }

    /// The least value of signed integer type `ty`.
    pub(super) fn min(&mut self, ty: &Ty) -> Result<ir::Value, String> {
        let t = clif_type(ty, self.ptr())?.expect("an integer");
        if let Ty::Num(n) = ty
            && n.is_odd()
        {
            return Ok(self.bits_const(t, n.int_range().0 as u128));
        }
        Ok(if t == types::I128 {
            let lo = self.b.ins().iconst(types::I64, 0);
            let hi = self.b.ins().iconst(types::I64, i64::MIN);
            self.b.ins().iconcat(lo, hi)
        } else {
            let w = t.bits();
            self.b.ins().iconst(t, (1i64 << (w - 1)).wrapping_neg())
        })
    }

    pub(super) fn binary(
        &mut self,
        op: BinOp,
        ty: &Ty,
        x: ir::Value,
        y: ir::Value,
    ) -> Result<ir::Value, String> {
        // A 16-bit float's, on the `f64`s it is, rounded back once.
        if let Some(code) = half_code(ty) {
            let (a, b) = (self.half_to_f64(code, x), self.half_to_f64(code, y));
            let r = self.binary(op, &Ty::Num(Num::F64), a, b)?;
            return Ok(
                if matches!(
                    op,
                    BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem
                ) {
                    self.half_from_f64(code, r)
                } else {
                    r
                },
            );
        }
        let ins = self.b.ins();
        if is_float(ty) {
            return Ok(match op {
                BinOp::Add => ins.fadd(x, y),
                BinOp::Sub => ins.fsub(x, y),
                BinOp::Mul => ins.fmul(x, y),
                BinOp::Div => ins.fdiv(x, y),
                BinOp::Rem => {
                    let f = if *ty == Ty::Num(Num::F32) {
                        RtFn::Fmodf
                    } else {
                        RtFn::Fmod
                    };
                    self.rt_call(f, &[x, y]).expect("a float")
                }
                BinOp::Eq => ins.fcmp(FloatCC::Equal, x, y),
                BinOp::Ne => ins.fcmp(FloatCC::NotEqual, x, y),
                BinOp::Lt => ins.fcmp(FloatCC::LessThan, x, y),
                BinOp::Le => ins.fcmp(FloatCC::LessThanOrEqual, x, y),
                BinOp::Gt => ins.fcmp(FloatCC::GreaterThan, x, y),
                BinOp::Ge => ins.fcmp(FloatCC::GreaterThanOrEqual, x, y),
                op => return Err(format!("`{op:?}` on floats")),
            });
        }
        let s = signed(ty);
        if matches!(op, BinOp::Div | BinOp::Rem) && clif_type(ty, self.ptr())? == Some(types::I128)
        {
            let code = match (op, s) {
                (BinOp::Div, true) => 0,
                (BinOp::Div, false) => 1,
                (_, true) => 2,
                (_, false) => 3,
            };
            return Ok(self.i128_op(code, x, y, true));
        }
        let ins = self.b.ins();
        let cmp = |s: bool, a: IntCC, b: IntCC| if s { a } else { b };
        Ok(match op {
            BinOp::Add => ins.iadd(x, y),
            BinOp::Sub => ins.isub(x, y),
            BinOp::Mul => ins.imul(x, y),
            BinOp::Div if s => ins.sdiv(x, y),
            BinOp::Div => ins.udiv(x, y),
            BinOp::Rem if s => ins.srem(x, y),
            BinOp::Rem => ins.urem(x, y),
            BinOp::BitAnd => ins.band(x, y),
            BinOp::BitOr => ins.bor(x, y),
            BinOp::BitXor => ins.bxor(x, y),
            BinOp::Shl => ins.ishl(x, y),
            BinOp::Shr if s => ins.sshr(x, y),
            BinOp::Shr => ins.ushr(x, y),
            BinOp::Eq => ins.icmp(IntCC::Equal, x, y),
            BinOp::Ne => ins.icmp(IntCC::NotEqual, x, y),
            BinOp::Lt => ins.icmp(cmp(s, IntCC::SignedLessThan, IntCC::UnsignedLessThan), x, y),
            BinOp::Le => ins.icmp(
                cmp(
                    s,
                    IntCC::SignedLessThanOrEqual,
                    IntCC::UnsignedLessThanOrEqual,
                ),
                x,
                y,
            ),
            BinOp::Gt => ins.icmp(
                cmp(s, IntCC::SignedGreaterThan, IntCC::UnsignedGreaterThan),
                x,
                y,
            ),
            BinOp::Ge => ins.icmp(
                cmp(
                    s,
                    IntCC::SignedGreaterThanOrEqual,
                    IntCC::UnsignedGreaterThanOrEqual,
                ),
                x,
                y,
            ),
        })
    }

    /// The runtime's `i128` operation `code` on `x` and `y` (`moddil_rt::num::wide`): its
    /// result as an `i128` if `both`, or just its low word.
    fn i128_op(&mut self, code: i64, x: ir::Value, y: ir::Value, both: bool) -> ir::Value {
        let (xl, xh) = self.b.ins().isplit(x);
        let (yl, yh) = self.b.ins().isplit(y);
        let op = self.b.ins().iconst(types::I32, code);
        let args = [op, xl, xh, yl, yh];
        let lo = self.rt_call(RtFn::I128Lo, &args).expect("a half");
        if !both {
            return lo;
        }
        let hi = self.rt_call(RtFn::I128Hi, &args).expect("a half");
        self.b.ins().iconcat(lo, hi)
    }

    /// Whether `x op y` overflows, or shifts by an amount out of range (as the interpreter's
    /// `overflows`).
    pub(super) fn overflows(
        &mut self,
        op: BinOp,
        ty: &Ty,
        x: ir::Value,
        y: ir::Value,
    ) -> Result<ir::Value, String> {
        if is_float(ty) || half_code(ty).is_some() {
            return Ok(self.b.ins().iconst(types::I8, 0));
        }
        // An odd width (`num.types.3`): its storage's overflow, or a result past its range.
        if let Ty::Num(n) = ty
            && n.is_odd()
            && matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul)
        {
            let n = *n;
            let store = Ty::Num(n.storage().unwrap_or(Num::I128));
            let store = if n.storage().is_none() {
                Ty::Int
            } else {
                store
            };
            let wide = self.overflows(op, &store, x, y)?;
            let r = self.binary(op, &store, x, y)?;
            let t = clif_type(ty, self.ptr())?.expect("an integer");
            let (lo, hi) = n.int_range();
            let (lo, hi) = (
                self.bits_const(t, lo as u128),
                self.bits_const(t, hi as u128),
            );
            let s = signed(ty);
            let below = if s {
                self.b.ins().icmp(IntCC::SignedLessThan, r, lo)
            } else {
                self.b.ins().iconst(types::I8, 0)
            };
            let above = self.b.ins().icmp(
                if s {
                    IntCC::SignedGreaterThan
                } else {
                    IntCC::UnsignedGreaterThan
                },
                r,
                hi,
            );
            let out = self.b.ins().bor(below, above);
            return Ok(self.b.ins().bor(wide, out));
        }
        let s = signed(ty);
        if op == BinOp::Mul && clif_type(ty, self.ptr())? == Some(types::I128) {
            let flag = self.i128_op(if s { 4 } else { 5 }, x, y, false);
            return Ok(self.b.ins().icmp_imm_u(IntCC::NotEqual, flag, 0));
        }
        Ok(match op {
            BinOp::Add if s => self.b.ins().sadd_overflow(x, y).1,
            BinOp::Add => self.b.ins().uadd_overflow(x, y).1,
            BinOp::Sub if s => self.b.ins().ssub_overflow(x, y).1,
            BinOp::Sub => self.b.ins().usub_overflow(x, y).1,
            BinOp::Mul if s => self.b.ins().smul_overflow(x, y).1,
            BinOp::Mul => self.b.ins().umul_overflow(x, y).1,
            BinOp::Div => {
                // By zero, or the least value by -1.
                let zero = self.b.ins().icmp_imm_s(IntCC::Equal, y, 0);
                if s {
                    let min = self.min(ty)?;
                    let is_min = self.b.ins().icmp(IntCC::Equal, x, min);
                    let minus_one = self.b.ins().icmp_imm_s(IntCC::Equal, y, -1);
                    let both = self.b.ins().band(is_min, minus_one);
                    self.b.ins().bor(zero, both)
                } else {
                    zero
                }
            }
            BinOp::Shl | BinOp::Shr => {
                let t = clif_type(ty, self.ptr())?.ok_or("a shift of `()`")?;
                // An odd width's own width, not its storage's.
                let w = i64::from(odd_width(ty).unwrap_or(t.bits()));
                // Out of range: negative, or the width or more (one unsigned comparison).
                let out = self
                    .b
                    .ins()
                    .icmp_imm_s(IntCC::UnsignedGreaterThanOrEqual, y, w);
                if op == BinOp::Shr {
                    out
                } else {
                    // `<<` overflows when shifting back does not give the value (bits, or the
                    // sign, are lost).
                    let shifted = self.b.ins().ishl(x, y);
                    let shifted = self.canonical(ty, shifted);
                    let back = if s {
                        self.b.ins().sshr(shifted, y)
                    } else {
                        self.b.ins().ushr(shifted, y)
                    };
                    let lost = self.b.ins().icmp(IntCC::NotEqual, back, x);
                    self.b.ins().bor(out, lost)
                }
            }
            _ => self.b.ins().iconst(types::I8, 0),
        })
    }

    /// The `f64` the 16-bit float `v` (of runtime code `code`) is, exactly.
    fn half_to_f64(&mut self, code: i64, v: ir::Value) -> ir::Value {
        let k = self.b.ins().iconst(types::I32, code);
        let bits = self.b.ins().uextend(types::I32, v);
        self.rt_call(RtFn::HalfToF64, &[k, bits]).expect("a float")
    }

    /// The bits of the 16-bit float (of runtime code `code`) nearest the `f64` `v`.
    fn half_from_f64(&mut self, code: i64, v: ir::Value) -> ir::Value {
        let k = self.b.ins().iconst(types::I32, code);
        let bits = self.rt_call(RtFn::HalfFromF64, &[k, v]).expect("its bits");
        self.b.ins().ireduce(types::I16, bits)
    }

    /// `v` of type `from` as the wider `to` (`num.widen.1`).
    fn widen(&mut self, from: &Ty, to: &Ty, v: ir::Value) -> Result<ir::Value, String> {
        // A 16-bit float widens through the `f64` it is; a small integer to one, through the
        // `f64` it is too (both exact).
        if let Some(code) = half_code(from) {
            let x = self.half_to_f64(code, v);
            return Ok(if *to == Ty::Num(Num::F32) {
                self.b.ins().fdemote(types::F32, x)
            } else {
                x
            });
        }
        if let Some(code) = half_code(to) {
            let x = if signed(from) {
                self.b.ins().fcvt_from_sint(types::F64, v)
            } else {
                self.b.ins().fcvt_from_uint(types::F64, v)
            };
            return Ok(self.half_from_f64(code, x));
        }
        let (f, t) = (
            clif_type(from, self.ptr())?.expect("a number"),
            clif_type(to, self.ptr())?.expect("a number"),
        );
        if f == t && is_float(from) == is_float(to) {
            return Ok(v);
        }
        Ok(match (is_float(from), is_float(to)) {
            (true, true) => self.b.ins().fpromote(t, v),
            (false, true) if signed(from) => self.b.ins().fcvt_from_sint(t, v),
            (false, true) => self.b.ins().fcvt_from_uint(t, v),
            (false, false) if signed(from) => self.b.ins().sextend(t, v),
            (false, false) => self.b.ins().uextend(t, v),
            (true, false) => return Err("a float as an integer".to_string()),
        })
    }

    /// Splits scalar `v` of number type `ty` (`int` or a `Num`) into two words of bits.
    pub(super) fn number_words(&mut self, v: ir::Value, ty: &Ty) -> (ir::Value, ir::Value) {
        let flags = ir::MemFlagsData::new();
        let zero = self.b.ins().iconst(types::I64, 0);
        match self.b.func.dfg.value_type(v) {
            types::I128 => {
                let (lo, hi) = self.b.ins().isplit(v);
                (lo, hi)
            }
            types::I64 => (v, zero),
            types::F64 => (self.b.ins().bitcast(types::I64, flags, v), zero),
            types::F32 => {
                let i = self.b.ins().bitcast(types::I32, flags, v);
                (self.b.ins().uextend(types::I64, i), zero)
            }
            _ => {
                let _ = ty;
                (self.b.ins().uextend(types::I64, v), zero)
            }
        }
    }

    /// The scalar of number type `ty` with the bits in words `lo` and `hi`.
    fn number_of_words(
        &mut self,
        lo: ir::Value,
        hi: ir::Value,
        ty: &Ty,
    ) -> Result<ir::Value, String> {
        let t = clif_type(ty, self.ptr())?.ok_or("a number")?;
        let flags = ir::MemFlagsData::new();
        Ok(match t {
            types::I128 => self.b.ins().iconcat(lo, hi),
            types::I64 => lo,
            types::F64 => self.b.ins().bitcast(types::F64, flags, lo),
            types::F32 => {
                let i = self.b.ins().ireduce(types::I32, lo);
                self.b.ins().bitcast(types::F32, flags, i)
            }
            t => self.b.ins().ireduce(t, lo),
        })
        .map(|v| self.canonical(ty, v))
    }

    /// The code `host` knows a number type by.
    pub(super) fn num_code(&self, ty: &Ty) -> Option<u32> {
        match ty {
            Ty::Int => Some(moddil_mir::num_code(None)),
            Ty::Num(n) => Some(moddil_mir::num_code(Some(word_num(*n, self.ptr())))),
            _ => None,
        }
    }

    /// A number converted (`num.convert.1`), by `moddil_mir::convert` in the host.
    pub(super) fn convert(
        &mut self,
        op: ConvertOp,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef,
    ) -> Result<Val, String> {
        let flags = ir::MemFlagsData::trusted();
        let name = op.name();
        let from = self.operand_ty(&args[0])?;
        let to = targs.last().cloned().ok_or("the type converted to")?;
        let (Some(fc), Some(tc)) = (self.num_code(&from), self.num_code(&to)) else {
            return unsupported(name);
        };
        let x = self.value(&args[0])?;
        let floats = |t: &Ty| is_float(t) || half_code(t).is_some();
        let (ok, v) = if floats(&from) || floats(&to) {
            self.convert_in_host(op, x, &from, &to, (fc, tc))?
        } else {
            self.convert_int(op, x, &from, &to)?
        };
        Ok(if op != ConvertOp::CheckedTo {
            Val::Scalar(v)
        } else {
            // An `Option`: `Some` of it, or `None`.
            let l = self.layout(&d.ty)?;
            let Shape::Enum { tag, variants } = &l.shape else {
                return unsupported(name);
            };
            let (tag, payload) = (tag.clone(), variants[1][0].0);
            let a = self.addr_of(d)?;
            let some = self.b.create_block();
            let none = self.b.create_block();
            let join = self.b.create_block();
            self.b.ins().brif(ok, some, &[], none, &[]);
            self.b.switch_to_block(none);
            self.set_variant(a, &tag, 0);
            self.b.ins().jump(join, &[]);
            self.b.switch_to_block(some);
            let at = self.offset(a, payload);
            self.b.ins().store(flags, v, at, 0);
            self.set_variant(a, &tag, 1);
            self.b.ins().jump(join, &[]);
            self.b.switch_to_block(join);
            Val::Unit
        })
    }

    /// An integer `x` of type `from` converted to the integer type `to`, in the function's own
    /// code: whether `to` holds its value, and the conversion's result (for `checked_to`, the
    /// value where `to` holds it). What `moddil_rt::num::convert` gives.
    pub(super) fn convert_int(
        &mut self,
        op: ConvertOp,
        x: ir::Value,
        from: &Ty,
        to: &Ty,
    ) -> Result<(ir::Value, ir::Value), String> {
        let ct = clif_type(to, self.ptr())?.ok_or("a number")?;
        let cf = self.b.func.dfg.value_type(x);
        // `truncate` and `wrap` keep the bits `to`'s width holds, of `x`'s bits read as
        // unsigned; the others, the value `x` is, where `to` is the wider.
        let keeps_bits = matches!(op, ConvertOp::Truncate | ConvertOp::Wrap);
        let low = match cf.bits().cmp(&ct.bits()) {
            std::cmp::Ordering::Less if signed(from) && !keeps_bits => self.b.ins().sextend(ct, x),
            std::cmp::Ordering::Less => self.b.ins().uextend(ct, x),
            std::cmp::Ordering::Equal => x,
            std::cmp::Ordering::Greater => self.b.ins().ireduce(ct, x),
        };
        let low = self.canonical(to, low);
        if keeps_bits {
            let ok = self.b.ins().iconst(types::I8, 1);
            return Ok((ok, low));
        }
        // `to` holds the value if those bits, read as a `to`, are the number `x` is: the two
        // equal in the wider type, and of one sign where one type is signed and the other not.
        let wide = if cf.bits() >= ct.bits() { cf } else { ct };
        let extend = |me: &mut Self, v: ir::Value, signed: bool| {
            if me.b.func.dfg.value_type(v) == wide {
                v
            } else if signed {
                me.b.ins().sextend(wide, v)
            } else {
                me.b.ins().uextend(wide, v)
            }
        };
        let xe = extend(self, x, signed(from));
        let le = extend(self, low, signed(to));
        let mut ok = self.b.ins().icmp(IntCC::Equal, xe, le);
        if signed(from) != signed(to) {
            let zero = self.bits_const(wide, 0);
            let positive = self.b.ins().icmp(IntCC::SignedGreaterThanOrEqual, xe, zero);
            ok = self.b.ins().band(ok, positive);
        }
        if op == ConvertOp::CheckedTo {
            return Ok((ok, low));
        }
        // `saturate`: else the end of `to`'s range the value is past.
        let bits = odd_width(to).unwrap_or(ct.bits());
        let all = u128::MAX >> (128 - ct.bits());
        let (least, most) = if signed(to) {
            ((u128::MAX << (bits - 1)) & all, (1u128 << (bits - 1)) - 1)
        } else {
            (0, u128::MAX >> (128 - bits))
        };
        let (least, most) = (self.bits_const(ct, least), self.bits_const(ct, most));
        let end = if signed(from) {
            let zero = self.bits_const(wide, 0);
            let negative = self.b.ins().icmp(IntCC::SignedLessThan, xe, zero);
            self.b.ins().select(negative, least, most)
        } else {
            most
        };
        Ok((ok, self.b.ins().select(ok, low, end)))
    }

    /// A number converted by `moddil_rt::num::convert` in the host: whether it gave a value,
    /// and the value.
    fn convert_in_host(
        &mut self,
        op: ConvertOp,
        x: ir::Value,
        from: &Ty,
        to: &Ty,
        (fc, tc): (u32, u32),
    ) -> Result<(ir::Value, ir::Value), String> {
        let flags = ir::MemFlagsData::trusted();
        let name = op.name();
        let (lo, hi) = self.number_words(x, from);
        let how = moddil_rt::num::CONVERSIONS.iter().position(|h| *h == name);
        let how = self.b.ins().iconst(types::I32, how.unwrap_or(0) as i64);
        let fc = self.b.ins().iconst(types::I32, i64::from(fc));
        let tc = self.b.ins().iconst(types::I32, i64::from(tc));
        let l = Layout {
            size: 16,
            align: 8,
            shape: Shape::Wide,
            niche: None,
        };
        let out = self.slot(&l);
        let ok = self
            .rt_call(RtFn::Convert, &[how, fc, lo, hi, tc, out])
            .expect("whether");
        let lo = self.b.ins().load(types::I64, flags, out, 0);
        let hi = self.b.ins().load(types::I64, flags, out, 8);
        let v = self.number_of_words(lo, hi, to)?;
        Ok((ok, v))
    }

    /// A 16-bit float's intrinsics: its bits (`num.float.bits.1`), which it is, and the value
    /// nearest an `f64` (`__nearest`); its other functions are the prelude's, on `f64`s.
    pub(super) fn half_intrinsic(
        &mut self,
        n: Num,
        op: FloatOp,
        args: &[Operand],
    ) -> Result<Val, String> {
        let x = self.value(&args[0])?;
        Ok(match op {
            FloatOp::ToBits | FloatOp::FromBits => Val::Scalar(x),
            FloatOp::Nearest => {
                let code = half_code(&Ty::Num(n)).expect("a 16-bit float");
                Val::Scalar(self.half_from_f64(code, x))
            }
            // Its other functions are the prelude's, on `f64`s.
            FloatOp::Abs
            | FloatOp::Acos
            | FloatOp::Asin
            | FloatOp::Atan
            | FloatOp::Atan2
            | FloatOp::Ceil
            | FloatOp::Cos
            | FloatOp::Exp
            | FloatOp::Floor
            | FloatOp::IsFinite
            | FloatOp::IsNan
            | FloatOp::Ln
            | FloatOp::Log10
            | FloatOp::Log2
            | FloatOp::Max
            | FloatOp::Min
            | FloatOp::Powf
            | FloatOp::Sin
            | FloatOp::Sqrt
            | FloatOp::Tan
            | FloatOp::Trunc => return unsupported(op.name()),
        })
    }

    /// A float function (`num.float.fn.1`).
    pub(super) fn float_intrinsic(
        &mut self,
        n: Num,
        op: FloatOp,
        args: &[Operand],
    ) -> Result<Val, String> {
        let x = self.value(&args[0])?;
        Ok(match op {
            FloatOp::IsNan => Val::Scalar(self.b.ins().fcmp(FloatCC::Unordered, x, x)),
            // Exact, or correctly rounded, so the instruction gives the bits libm's does
            // (`num.float.fn.1`).
            FloatOp::Floor => Val::Scalar(self.b.ins().floor(x)),
            FloatOp::Ceil => Val::Scalar(self.b.ins().ceil(x)),
            FloatOp::Trunc => Val::Scalar(self.b.ins().trunc(x)),
            FloatOp::Abs => Val::Scalar(self.b.ins().fabs(x)),
            FloatOp::Sqrt => Val::Scalar(self.b.ins().sqrt(x)),
            // The bits, either way (`num.float.bits.1`).
            FloatOp::ToBits | FloatOp::FromBits => {
                let to = match (n, op) {
                    (Num::F32, FloatOp::ToBits) => types::I32,
                    (_, FloatOp::ToBits) => types::I64,
                    (Num::F32, _) => types::F32,
                    _ => types::F64,
                };
                Val::Scalar(self.b.ins().bitcast(to, ir::MemFlagsData::new(), x))
            }
            FloatOp::IsFinite => {
                let a = self.b.ins().fabs(x);
                let inf = if n == Num::F32 {
                    self.b.ins().f32const(f32::INFINITY)
                } else {
                    self.b.ins().f64const(f64::INFINITY)
                };
                Val::Scalar(self.b.ins().fcmp(FloatCC::LessThan, a, inf))
            }
            // A 16-bit float's.
            FloatOp::Nearest => return unsupported(op.name()),
            // The runtime's, by its number in the runtime's table.
            FloatOp::Acos
            | FloatOp::Asin
            | FloatOp::Atan
            | FloatOp::Atan2
            | FloatOp::Cos
            | FloatOp::Exp
            | FloatOp::Ln
            | FloatOp::Log10
            | FloatOp::Log2
            | FloatOp::Max
            | FloatOp::Min
            | FloatOp::Powf
            | FloatOp::Sin
            | FloatOp::Tan => {
                let name = op.name();
                let Some(k) = moddil_rt::FLOAT_FNS.iter().position(|f| *f == name) else {
                    return unsupported(name);
                };
                let y = match args.get(1) {
                    Some(a) => self.value(a)?,
                    None => x,
                };
                let k = self.b.ins().iconst(types::I32, k as i64);
                let rt = if n == Num::F32 {
                    RtFn::FloatFnF32
                } else {
                    RtFn::FloatFn
                };
                Val::Scalar(self.rt_call(rt, &[k, x, y]).expect("a float"))
            }
        })
    }

    /// A built-in of `int`: rotation.
    pub(super) fn int_intrinsic(&mut self, op: IntOp, args: &[Operand]) -> Result<Val, String> {
        Ok(match op {
            IntOp::RotateLeft => {
                let (x, y) = (self.value(&args[0])?, self.value(&args[1])?);
                let k = self.b.ins().band_imm_s(y, 63);
                Val::Scalar(self.b.ins().rotl(x, k))
            }
        })
    }
}
