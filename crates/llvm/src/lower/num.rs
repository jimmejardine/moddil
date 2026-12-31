//! Numbers: scalar rvalues, the operators and their overflow checks, 16-bit float arithmetic
//! through the runtime, widening, conversions, and the numbers' built-in functions.

use moddil_layout::Shape;
use moddil_mir::{BinOp, ConvertOp, FloatOp, IntOp, Operand, Rvalue, UnOp};
use moddil_rt::RtFn;
use moddil_sema::{Num, Ty};

use super::body::{Lower, PlaceRef, Val};
use super::intrinsic::unsupported;
use super::place::{half_code, is_float, odd_width, signed};
use crate::ffi::{self, Type, Value};

impl Lower<'_, '_> {
    pub(super) fn scalar_rvalue(&mut self, r: &Rvalue) -> Result<Value, String> {
        Ok(match r {
            Rvalue::Unary(op, a) => {
                let ty = self.number_ty(a)?;
                let v = self.value(a)?;
                let ir = &self.c.ir;
                match (op, &ty) {
                    // A 16-bit float's sign is its top bit.
                    (UnOp::Neg, t) if half_code(t).is_some() => {
                        ir.xor(v, ir.const_int(ir.i16, 0x8000))
                    }
                    (UnOp::Neg, t) if is_float(t) => ir.fneg(v),
                    (UnOp::Neg, _) => ir.neg(v),
                    (UnOp::Not, Ty::Bool) => ir.xor(v, ir.i8(1)),
                    (UnOp::Not, t) => self.canonical(t, ir.not(v)),
                }
            }
            // `()` equals itself.
            Rvalue::Binary(op, a, _) if self.operand_ty(a)? == Ty::Unit => {
                let eq = matches!(op, BinOp::Eq | BinOp::Le | BinOp::Ge);
                self.c.ir.i8(u8::from(eq))
            }
            Rvalue::Binary(op, a, b) if matches!(self.operand_ty(a)?, Ty::Ref(_, ref t) if **t == Ty::Str) =>
            {
                let (p, n) = self.text(a)?;
                let (q, m) = self.text(b)?;
                let c = self
                    .rt_call(RtFn::StrCmp, &[p, n, q, m])
                    .expect("an ordering");
                let cc = match op {
                    BinOp::Eq => ffi::int::EQ,
                    BinOp::Ne => ffi::int::NE,
                    BinOp::Lt => ffi::int::SLT,
                    BinOp::Le => ffi::int::SLE,
                    BinOp::Gt => ffi::int::SGT,
                    BinOp::Ge => ffi::int::SGE,
                    op => return Err(format!("`{op:?}` on text")),
                };
                self.compare(cc, c, self.c.ir.zero(self.c.ir.type_of(c)))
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
                let o = self.overflows(*op, &ty, x, y)?;
                self.boolean(o)
            }
            Rvalue::NegOverflows(a) => {
                let ty = self.number_ty(a)?;
                let v = self.value(a)?;
                if signed(&ty) {
                    let min = self.min(&ty)?;
                    self.compare(ffi::int::EQ, v, min)
                } else {
                    self.c.ir.i8(0)
                }
            }
            Rvalue::Widen(a, to) => {
                let from = self.operand_ty(a)?;
                let v = self.value(a)?;
                self.widen(&from, to, v)?
            }
            _ => return Err(format!("this operation (`{r}`)")),
        })
    }

    /// The least value of signed integer type `ty`.
    pub(super) fn min(&mut self, ty: &Ty) -> Result<Value, String> {
        let t = self.scalar_ty(ty)?;
        let ir = &self.c.ir;
        if let Ty::Num(n) = ty
            && n.is_odd()
        {
            return Ok(ir.const_bits(t, n.int_range().0 as u128));
        }
        Ok(ir.const_bits(t, 1u128 << (ir.width(t) - 1)))
    }

    /// `y`, a shift's amount, as `x`'s type, within its width: a shift by more is checked
    /// for before it is made, and gives no value LLVM may assume anything of.
    fn shift_by(&self, x: Value, y: Value) -> Value {
        let ir = &self.c.ir;
        let t = ir.type_of(x);
        let y = ir.resize(y, t, false);
        ir.and(y, ir.const_int(t, u64::from(ir.width(t) - 1)))
    }

    /// Whether `v` (a pointer, or an integer) is a pointer; as an integer if so.
    fn as_int(&self, v: Value) -> Value {
        self.as_type(v, self.c.ir.i64)
    }

    pub(super) fn binary(
        &mut self,
        op: BinOp,
        ty: &Ty,
        x: Value,
        y: Value,
    ) -> Result<Value, String> {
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
        if is_float(ty) {
            let cmp = |me: &Self, p: i32| me.boolean(me.c.ir.fcmp(p, x, y));
            let ir = &self.c.ir;
            return Ok(match op {
                BinOp::Add => ir.fadd(x, y),
                BinOp::Sub => ir.fsub(x, y),
                BinOp::Mul => ir.fmul(x, y),
                BinOp::Div => ir.fdiv(x, y),
                BinOp::Rem => {
                    let f = if *ty == Ty::Num(Num::F32) {
                        RtFn::Fmodf
                    } else {
                        RtFn::Fmod
                    };
                    self.rt_call(f, &[x, y]).expect("a float")
                }
                BinOp::Eq => cmp(self, ffi::real::OEQ),
                BinOp::Ne => cmp(self, ffi::real::UNE),
                BinOp::Lt => cmp(self, ffi::real::OLT),
                BinOp::Le => cmp(self, ffi::real::OLE),
                BinOp::Gt => cmp(self, ffi::real::OGT),
                BinOp::Ge => cmp(self, ffi::real::OGE),
                op => return Err(format!("`{op:?}` on floats")),
            });
        }
        let s = signed(ty);
        // An `i128`'s division is the runtime's: the target's own is a library's function,
        // which not every platform's C runtime has.
        if matches!(op, BinOp::Div | BinOp::Rem) && self.c.ir.type_of(x) == self.c.ir.i128 {
            let code = match (op, s) {
                (BinOp::Div, true) => 0,
                (BinOp::Div, false) => 1,
                (_, true) => 2,
                (_, false) => 3,
            };
            return Ok(self.i128_op(code, x, y, true));
        }
        let ir = &self.c.ir;
        // Addresses compare as the integers they are.
        let (x, y) = if ir.type_of(x) == ir.ptr || ir.type_of(y) == ir.ptr {
            (self.as_int(x), self.as_int(y))
        } else {
            (x, y)
        };
        let cmp = |me: &Self, signed: i32, unsigned: i32| {
            me.compare(if s { signed } else { unsigned }, x, y)
        };
        Ok(match op {
            BinOp::Add => ir.add(x, y),
            BinOp::Sub => ir.sub(x, y),
            BinOp::Mul => ir.mul(x, y),
            BinOp::Div if s => ir.sdiv(x, y),
            BinOp::Div => ir.udiv(x, y),
            BinOp::Rem if s => ir.srem(x, y),
            BinOp::Rem => ir.urem(x, y),
            BinOp::BitAnd => ir.and(x, y),
            BinOp::BitOr => ir.or(x, y),
            BinOp::BitXor => ir.xor(x, y),
            BinOp::Shl => ir.shl(x, self.shift_by(x, y)),
            BinOp::Shr if s => ir.ashr(x, self.shift_by(x, y)),
            BinOp::Shr => ir.lshr(x, self.shift_by(x, y)),
            BinOp::Eq => cmp(self, ffi::int::EQ, ffi::int::EQ),
            BinOp::Ne => cmp(self, ffi::int::NE, ffi::int::NE),
            BinOp::Lt => cmp(self, ffi::int::SLT, ffi::int::ULT),
            BinOp::Le => cmp(self, ffi::int::SLE, ffi::int::ULE),
            BinOp::Gt => cmp(self, ffi::int::SGT, ffi::int::UGT),
            BinOp::Ge => cmp(self, ffi::int::SGE, ffi::int::UGE),
        })
    }

    /// The runtime's `i128` operation `code` on `x` and `y` (`moddil_rt::num::wide`): its
    /// result as an `i128` if `both`, or just its low word.
    fn i128_op(&mut self, code: u32, x: Value, y: Value, both: bool) -> Value {
        let (xl, xh) = self.number_words(x);
        let (yl, yh) = self.number_words(y);
        let args = [self.c.ir.i32(code), xl, xh, yl, yh];
        let lo = self.rt_call(RtFn::I128Lo, &args).expect("a half");
        if !both {
            return lo;
        }
        let hi = self.rt_call(RtFn::I128Hi, &args).expect("a half");
        let ir = &self.c.ir;
        let hi = ir.shl(ir.zext(hi, ir.i128), ir.const_int(ir.i128, 64));
        ir.or(hi, ir.zext(lo, ir.i128))
    }

    /// Whether LLVM's arithmetic `name` (`sadd`, `umul`, …) of `x` and `y` overflows: an
    /// `i1`.
    fn with_overflow(&mut self, name: &str, x: Value, y: Value) -> Value {
        let t = self.c.ir.type_of(x);
        let (f, ty) = self.c.llvm_fn(&format!("llvm.{name}.with.overflow"), &[t]);
        let r = self.c.ir.call(ty, f, &[x, y]);
        self.c.ir.extract(r, 1)
    }

    /// Whether `x op y` overflows, or shifts by an amount out of range (as the interpreter's
    /// `overflows`): an `i1`.
    pub(super) fn overflows(
        &mut self,
        op: BinOp,
        ty: &Ty,
        x: Value,
        y: Value,
    ) -> Result<Value, String> {
        if is_float(ty) || half_code(ty).is_some() {
            return Ok(self.c.ir.bool(false));
        }
        // An odd width (`num.types.3`): its storage's overflow, or a result past its range.
        if let Ty::Num(n) = ty
            && n.is_odd()
            && matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul)
        {
            let n = *n;
            let store = match n.storage() {
                Some(s) => Ty::Num(s),
                None => Ty::Int,
            };
            let wide = self.overflows(op, &store, x, y)?;
            let r = self.binary(op, &store, x, y)?;
            let t = self.scalar_ty(ty)?;
            let (lo, hi) = n.int_range();
            let s = signed(ty);
            let ir = &self.c.ir;
            let (lo, hi) = (ir.const_bits(t, lo as u128), ir.const_bits(t, hi as u128));
            let below = if s {
                ir.icmp(ffi::int::SLT, r, lo)
            } else {
                ir.bool(false)
            };
            let above = ir.icmp(if s { ffi::int::SGT } else { ffi::int::UGT }, r, hi);
            return Ok(ir.or(wide, ir.or(below, above)));
        }
        let s = signed(ty);
        if op == BinOp::Mul && self.c.ir.type_of(x) == self.c.ir.i128 {
            let flag = self.i128_op(if s { 4 } else { 5 }, x, y, false);
            return Ok(self.c.ir.icmp(ffi::int::NE, flag, self.c.ir.i64(0)));
        }
        Ok(match op {
            BinOp::Add => self.with_overflow(if s { "sadd" } else { "uadd" }, x, y),
            BinOp::Sub => self.with_overflow(if s { "ssub" } else { "usub" }, x, y),
            BinOp::Mul => self.with_overflow(if s { "smul" } else { "umul" }, x, y),
            BinOp::Div => {
                // By zero, or the least value by -1.
                let t = self.c.ir.type_of(y);
                let zero = self.c.ir.icmp(ffi::int::EQ, y, self.c.ir.zero(t));
                if s {
                    let min = self.min(ty)?;
                    let ir = &self.c.ir;
                    let is_min = ir.icmp(ffi::int::EQ, x, min);
                    let minus_one = ir.icmp(ffi::int::EQ, y, ir.const_bits(t, u128::MAX));
                    ir.or(zero, ir.and(is_min, minus_one))
                } else {
                    zero
                }
            }
            BinOp::Shl | BinOp::Shr => {
                let ir = &self.c.ir;
                let (t, ty_y) = (ir.type_of(x), ir.type_of(y));
                // An odd width's own width, not its storage's.
                let w = odd_width(ty).unwrap_or(ir.width(t));
                // Out of range: negative, or the width or more (one unsigned comparison).
                let out = ir.icmp(ffi::int::UGE, y, ir.const_int(ty_y, u64::from(w)));
                if op == BinOp::Shr {
                    out
                } else {
                    // `<<` overflows when shifting back does not give the value (bits, or the
                    // sign, are lost).
                    let by = self.shift_by(x, y);
                    let shifted = self.canonical(ty, ir.shl(x, by));
                    let back = if s {
                        ir.ashr(shifted, by)
                    } else {
                        ir.lshr(shifted, by)
                    };
                    let lost = ir.icmp(ffi::int::NE, back, x);
                    ir.or(out, lost)
                }
            }
            _ => self.c.ir.bool(false),
        })
    }

    /// The `f64` the 16-bit float `v` (of runtime code `code`) is, exactly.
    fn half_to_f64(&mut self, code: u32, v: Value) -> Value {
        let ir = &self.c.ir;
        let (k, bits) = (ir.i32(code), ir.zext(v, ir.i32));
        self.rt_call(RtFn::HalfToF64, &[k, bits]).expect("a float")
    }

    /// The bits of the 16-bit float (of runtime code `code`) nearest the `f64` `v`.
    fn half_from_f64(&mut self, code: u32, v: Value) -> Value {
        let k = self.c.ir.i32(code);
        let bits = self.rt_call(RtFn::HalfFromF64, &[k, v]).expect("its bits");
        self.c.ir.trunc(bits, self.c.ir.i16)
    }

    /// `v` of type `from` as the wider `to` (`num.widen.1`).
    fn widen(&mut self, from: &Ty, to: &Ty, v: Value) -> Result<Value, String> {
        // A 16-bit float widens through the `f64` it is; a small integer to one, through the
        // `f64` it is too (both exact).
        if let Some(code) = half_code(from) {
            let x = self.half_to_f64(code, v);
            return Ok(if *to == Ty::Num(Num::F32) {
                self.c.ir.fptrunc(x, self.c.ir.f32)
            } else {
                x
            });
        }
        if let Some(code) = half_code(to) {
            let ir = &self.c.ir;
            let x = if signed(from) {
                ir.sitofp(v, ir.f64)
            } else {
                ir.uitofp(v, ir.f64)
            };
            return Ok(self.half_from_f64(code, x));
        }
        let (f, t) = (self.scalar_ty(from)?, self.scalar_ty(to)?);
        if f == t {
            return Ok(v);
        }
        let ir = &self.c.ir;
        Ok(match (is_float(from), is_float(to)) {
            (true, true) => ir.fpext(v, t),
            (false, true) if signed(from) => ir.sitofp(v, t),
            (false, true) => ir.uitofp(v, t),
            (false, false) => ir.resize(v, t, signed(from)),
            (true, false) => return Err("a float as an integer".to_string()),
        })
    }

    /// Splits scalar `v`, a number, into two words of bits.
    pub(super) fn number_words(&mut self, v: Value) -> (Value, Value) {
        let ir = &self.c.ir;
        let t = ir.type_of(v);
        let zero = ir.i64(0);
        if t == ir.i128 {
            let hi = ir.trunc(ir.lshr(v, ir.const_int(t, 64)), ir.i64);
            (ir.trunc(v, ir.i64), hi)
        } else if t == ir.f64 {
            (ir.bitcast(v, ir.i64), zero)
        } else if t == ir.f32 {
            (ir.zext(ir.bitcast(v, ir.i32), ir.i64), zero)
        } else if t == ir.ptr {
            (ir.ptrtoint(v, ir.i64), zero)
        } else {
            (ir.resize(v, ir.i64, false), zero)
        }
    }

    /// The scalar of number type `ty` with the bits in words `lo` and `hi`.
    pub(super) fn number_of_words(
        &mut self,
        lo: Value,
        hi: Value,
        ty: &Ty,
    ) -> Result<Value, String> {
        let t = self.scalar_ty(ty)?;
        let ir = &self.c.ir;
        let v = if t == ir.i128 {
            let hi = ir.shl(ir.zext(hi, t), ir.const_int(t, 64));
            ir.or(hi, ir.zext(lo, t))
        } else if t == ir.f64 {
            ir.bitcast(lo, t)
        } else if t == ir.f32 {
            ir.bitcast(ir.trunc(lo, ir.i32), t)
        } else {
            ir.resize(lo, t, false)
        };
        Ok(self.canonical(ty, v))
    }

    /// The code `host` knows a number type by.
    pub(super) fn num_code(&self, ty: &Ty) -> Option<u32> {
        match ty {
            Ty::Int => Some(moddil_mir::num_code(None)),
            Ty::Num(n) => Some(moddil_mir::num_code(Some(moddil_layout::word_num(
                *n,
                self.c.layouts.word(),
            )))),
            _ => None,
        }
    }

    /// A number converted (`num.convert.1`).
    pub(super) fn convert(
        &mut self,
        op: ConvertOp,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef,
    ) -> Result<Val, String> {
        let name = op.name();
        let from = self.operand_ty(&args[0])?;
        let to = targs.last().cloned().ok_or("the type converted to")?;
        let (Some(fc), Some(tc)) = (self.num_code(&from), self.num_code(&to)) else {
            return unsupported(name);
        };
        let x = self.value(&args[0])?;
        let floats = |t: &Ty| is_float(t) || half_code(t).is_some();
        let (ok, v) = if floats(&from) || floats(&to) {
            self.convert_in_host(op, x, &to, (fc, tc))?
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
            let (some, none, join) = (self.new_block(), self.new_block(), self.new_block());
            self.c.ir.cond_br(ok, some, none);
            self.c.ir.at(none);
            self.set_variant(a, &tag, 0);
            self.c.ir.br(join);
            self.c.ir.at(some);
            self.c
                .ir
                .store(v, self.c.ir.offset(a, u64::from(payload)), 1);
            self.set_variant(a, &tag, 1);
            self.c.ir.br(join);
            self.c.ir.at(join);
            Val::Unit
        })
    }

    /// An integer `x` of type `from` converted to the integer type `to`, in the function's
    /// own code: whether `to` holds its value (an `i1`), and the conversion's result (for
    /// `checked_to`, the value where `to` holds it). What `moddil_rt::num::convert` gives.
    pub(super) fn convert_int(
        &mut self,
        op: ConvertOp,
        x: Value,
        from: &Ty,
        to: &Ty,
    ) -> Result<(Value, Value), String> {
        let ct = self.scalar_ty(to)?;
        let ir = &self.c.ir;
        let cf = ir.type_of(x);
        let (wf, wt) = (ir.width(cf), ir.width(ct));
        // `truncate` and `wrap` keep the bits `to`'s width holds, of `x`'s bits read as
        // unsigned; the others, the value `x` is, where `to` is the wider.
        let keeps_bits = matches!(op, ConvertOp::Truncate | ConvertOp::Wrap);
        let low = ir.resize(x, ct, signed(from) && !keeps_bits);
        let low = self.canonical(to, low);
        if keeps_bits {
            return Ok((ir.bool(true), low));
        }
        // `to` holds the value if those bits, read as a `to`, are the number `x` is: the two
        // equal in the wider type, and of one sign where one type is signed and the other
        // not.
        let wide: Type = if wf >= wt { cf } else { ct };
        let xe = ir.resize(x, wide, signed(from));
        let le = ir.resize(low, wide, signed(to));
        let mut ok = ir.icmp(ffi::int::EQ, xe, le);
        if signed(from) != signed(to) {
            let positive = ir.icmp(ffi::int::SGE, xe, ir.zero(wide));
            ok = ir.and(ok, positive);
        }
        if op == ConvertOp::CheckedTo {
            return Ok((ok, low));
        }
        // `saturate`: else the end of `to`'s range the value is past.
        let bits = odd_width(to).unwrap_or(wt);
        let all = u128::MAX >> (128 - wt);
        let (least, most) = if signed(to) {
            ((u128::MAX << (bits - 1)) & all, (1u128 << (bits - 1)) - 1)
        } else {
            (0, u128::MAX >> (128 - bits))
        };
        let (least, most) = (ir.const_bits(ct, least), ir.const_bits(ct, most));
        let end = if signed(from) {
            let negative = ir.icmp(ffi::int::SLT, xe, ir.zero(wide));
            ir.select(negative, least, most)
        } else {
            most
        };
        Ok((ok, ir.select(ok, low, end)))
    }

    /// A number converted by `moddil_rt::num::convert` in the host: whether it gave a value
    /// (an `i1`), and the value.
    fn convert_in_host(
        &mut self,
        op: ConvertOp,
        x: Value,
        to: &Ty,
        (fc, tc): (u32, u32),
    ) -> Result<(Value, Value), String> {
        let name = op.name();
        let (lo, hi) = self.number_words(x);
        let how = moddil_rt::num::CONVERSIONS.iter().position(|h| *h == name);
        let ir = &self.c.ir;
        let how = ir.i32(how.unwrap_or(0) as u32);
        let (fc, tc) = (ir.i32(fc), ir.i32(tc));
        let out = self.scratch(16);
        let ok = self
            .rt_call(RtFn::Convert, &[how, fc, lo, hi, tc, out])
            .expect("whether");
        let ok = self.truth(ok);
        let lo = self.load_len(out, 0);
        let hi = self.load_len(out, 8);
        let v = self.number_of_words(lo, hi, to)?;
        Ok((ok, v))
    }

    /// A 16-bit float's intrinsics: its bits (`num.float.bits.1`), which it is, and the
    /// value nearest an `f64` (`__nearest`); its other functions are the prelude's, on
    /// `f64`s.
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
            _ => return unsupported(op.name()),
        })
    }

    /// LLVM's float function `name` (`floor`, `sqrt`, …) of `x`.
    pub(super) fn float_fn(&mut self, name: &str, x: Value) -> Value {
        let t = self.c.ir.type_of(x);
        let (f, ty) = self.c.llvm_fn(&format!("llvm.{name}"), &[t]);
        self.c.ir.call(ty, f, &[x])
    }

    /// A float function (`num.float.fn.1`).
    pub(super) fn float_intrinsic(
        &mut self,
        n: Num,
        op: FloatOp,
        args: &[Operand],
    ) -> Result<Val, String> {
        let x = self.value(&args[0])?;
        Ok(Val::Scalar(match op {
            FloatOp::IsNan => self.boolean(self.c.ir.fcmp(ffi::real::UNO, x, x)),
            // Exact, or correctly rounded, so the instruction gives the bits libm's does
            // (`num.float.fn.1`).
            FloatOp::Floor => self.float_fn("floor", x),
            FloatOp::Ceil => self.float_fn("ceil", x),
            FloatOp::Trunc => self.float_fn("trunc", x),
            FloatOp::Abs => self.float_fn("fabs", x),
            FloatOp::Sqrt => self.float_fn("sqrt", x),
            // The bits, either way (`num.float.bits.1`).
            FloatOp::ToBits | FloatOp::FromBits => {
                let ir = &self.c.ir;
                let to = match (n, op) {
                    (Num::F32, FloatOp::ToBits) => ir.i32,
                    (_, FloatOp::ToBits) => ir.i64,
                    (Num::F32, _) => ir.f32,
                    _ => ir.f64,
                };
                ir.bitcast(x, to)
            }
            FloatOp::IsFinite => {
                let a = self.float_fn("fabs", x);
                let ir = &self.c.ir;
                let inf = if n == Num::F32 {
                    ir.bitcast(ir.i32(f32::INFINITY.to_bits()), ir.f32)
                } else {
                    ir.bitcast(ir.i64(f64::INFINITY.to_bits() as i64), ir.f64)
                };
                self.boolean(ir.fcmp(ffi::real::OLT, a, inf))
            }
            // A 16-bit float's.
            FloatOp::Nearest => return unsupported(op.name()),
            // The runtime's, by its number in the runtime's table.
            _ => {
                let name = op.name();
                let Some(k) = moddil_rt::FLOAT_FNS.iter().position(|f| *f == name) else {
                    return unsupported(name);
                };
                let y = match args.get(1) {
                    Some(a) => self.value(a)?,
                    None => x,
                };
                let k = self.c.ir.i32(k as u32);
                let rt = if n == Num::F32 {
                    RtFn::FloatFnF32
                } else {
                    RtFn::FloatFn
                };
                self.rt_call(rt, &[k, x, y]).expect("a float")
            }
        }))
    }

    /// A built-in of `int`: rotation.
    pub(super) fn int_intrinsic(&mut self, op: IntOp, args: &[Operand]) -> Result<Val, String> {
        Ok(match op {
            IntOp::RotateLeft => {
                let (x, y) = (self.value(&args[0])?, self.value(&args[1])?);
                let t = self.c.ir.type_of(x);
                let (f, ty) = self.c.llvm_fn("llvm.fshl", &[t]);
                let by = self.c.ir.resize(y, t, false);
                Val::Scalar(self.c.ir.call(ty, f, &[x, x, by]))
            }
        })
    }
}
