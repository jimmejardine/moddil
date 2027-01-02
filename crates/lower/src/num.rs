//! Numbers: the operators and their overflow checks, `i128` and 16-bit float arithmetic through
//! the runtime, widening, conversions, and the numbers' built-in functions.

use moddil_cast::Fit;
use moddil_layout::{Scalar, Shape, word_num};
use moddil_mir::CompileError;
use moddil_mir::{BinOp, ConvertOp, FloatOp, IntOp, MathFn, Operand, Rvalue, UnOp};
use moddil_rt::RtFn;
use moddil_sema::{Num, Ty};

use crate::{
    Assigns, Cmp, Emit, FloatCmp, FloatFn, Operands, PlaceRef, Places, Val, half_code, is_float,
    odd_width, signed, unsupported,
};

/// Whether `ty` is a float, of 16 bits too.
fn any_float(ty: &Ty) -> bool {
    is_float(ty) || half_code(ty).is_some()
}

/// Operators and conversions.
pub trait Numbers<'a, 'db: 'a>: Emit<'a, 'db> {
    /// An operator's value, or a widening's.
    fn scalar_rvalue(&mut self, r: &Rvalue) -> Result<Self::V, CompileError> {
        Ok(match r {
            Rvalue::Unary(op, a) => {
                let ty = self.number_ty(a)?;
                let v = self.value(a)?;
                match (op, &ty) {
                    // A 16-bit float's sign is its top bit.
                    (UnOp::Neg, t) if half_code(t).is_some() => {
                        let sign = self.like(v, 0x8000);
                        self.xor(v, sign)
                    }
                    (UnOp::Neg, t) if is_float(t) => self.float_fn(FloatFn::Neg, v),
                    (UnOp::Neg, _) => self.neg(v),
                    (UnOp::Not, Ty::Bool) => {
                        let one = self.byte(1);
                        self.xor(v, one)
                    }
                    (UnOp::Not, t) => {
                        let r = self.not(v);
                        self.canonical(t, r)
                    }
                }
            }
            // `()` equals itself.
            Rvalue::Binary(op, a, _) if self.operand_ty(a)? == Ty::Unit => {
                let eq = matches!(op, BinOp::Eq | BinOp::Le | BinOp::Ge);
                self.byte(u8::from(eq))
            }
            Rvalue::Binary(op, a, b) if matches!(self.operand_ty(a)?, Ty::Ref(_, ref t) if **t == Ty::Str) =>
            {
                let (p, n) = self.text(a)?;
                let (q, m) = self.text(b)?;
                let c = self
                    .rt_call(RtFn::StrCmp, &[p, n, q, m])
                    .expect("an ordering");
                let by = match op {
                    BinOp::Eq => Cmp::Eq,
                    BinOp::Ne => Cmp::Ne,
                    BinOp::Lt => Cmp::Slt,
                    BinOp::Le => Cmp::Sle,
                    BinOp::Gt => Cmp::Sgt,
                    BinOp::Ge => Cmp::Sge,
                    op => return Err(CompileError::unsupported(format!("`{op:?}` on text"))),
                };
                let holds = self.cmp_int(by, c, 0);
                self.boolean(holds)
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
                    let is = self.cmp(Cmp::Eq, v, min);
                    self.boolean(is)
                } else {
                    self.byte(0)
                }
            }
            Rvalue::Widen(a, to) => {
                let from = self.operand_ty(a)?;
                let v = self.value(a)?;
                self.widen(&from, to, v)?
            }
            _ => return Err(CompileError::unsupported(format!("this operation (`{r}`)"))),
        })
    }

    /// The least value of signed integer type `ty`.
    fn min(&mut self, ty: &Ty) -> Result<Self::V, CompileError> {
        let s = self.scalar(ty)?;
        let least = match ty {
            Ty::Num(n) if n.is_odd() => n.int_range().0.cast_unsigned(),
            _ => 1u128 << (s.bits() - 1),
        };
        Ok(self.bits(s, least))
    }

    /// `x op y`, of values of type `ty`: a comparison's is a `bool`.
    fn binary(
        &mut self,
        op: BinOp,
        ty: &Ty,
        x: Self::V,
        y: Self::V,
    ) -> Result<Self::V, CompileError> {
        // A 16-bit float's, on the `f64`s it is, rounded back once.
        if let Some(code) = half_code(ty) {
            let (a, b) = (self.half_to_f64(code, x), self.half_to_f64(code, y));
            let r = self.binary(op, &Ty::Num(Num::F64), a, b)?;
            let arithmetic = matches!(
                op,
                BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem
            );
            return Ok(if arithmetic {
                self.half_from_f64(code, r)
            } else {
                r
            });
        }
        if is_float(ty) {
            let by = match op {
                BinOp::Add => return Ok(self.fadd(x, y)),
                BinOp::Sub => return Ok(self.fsub(x, y)),
                BinOp::Mul => return Ok(self.fmul(x, y)),
                BinOp::Div => return Ok(self.fdiv(x, y)),
                BinOp::Rem => {
                    let f = if *ty == Ty::Num(Num::F32) {
                        RtFn::Fmodf
                    } else {
                        RtFn::Fmod
                    };
                    return Ok(self.rt_call(f, &[x, y]).expect("a float"));
                }
                BinOp::Eq => FloatCmp::Eq,
                BinOp::Ne => FloatCmp::Ne,
                BinOp::Lt => FloatCmp::Lt,
                BinOp::Le => FloatCmp::Le,
                BinOp::Gt => FloatCmp::Gt,
                BinOp::Ge => FloatCmp::Ge,
                op => return Err(CompileError::unsupported(format!("`{op:?}` on floats"))),
            };
            let holds = self.fcmp(by, x, y);
            return Ok(self.boolean(holds));
        }
        let s = signed(ty);
        // An `i128`'s division is the runtime's: the target's own is a library's function,
        // which not every platform's C runtime has.
        if matches!(op, BinOp::Div | BinOp::Rem) && self.width(x) == 128 {
            let code = match (op, s) {
                (BinOp::Div, true) => 0,
                (BinOp::Div, false) => 1,
                (_, true) => 2,
                (_, false) => 3,
            };
            return Ok(self.i128_op(code, x, y, true));
        }
        let by = match op {
            BinOp::Add => return Ok(self.add(x, y)),
            BinOp::Sub => return Ok(self.sub(x, y)),
            BinOp::Mul => return Ok(self.mul(x, y)),
            BinOp::Div => return Ok(self.div(x, y, s)),
            BinOp::Rem => return Ok(self.rem(x, y, s)),
            BinOp::BitAnd => return Ok(self.and(x, y)),
            BinOp::BitOr => return Ok(self.or(x, y)),
            BinOp::BitXor => return Ok(self.xor(x, y)),
            BinOp::Shl => return Ok(self.shl_by(x, y)),
            BinOp::Shr => return Ok(self.shr_by(x, y, s)),
            BinOp::Eq => Cmp::Eq,
            BinOp::Ne => Cmp::Ne,
            BinOp::Lt if s => Cmp::Slt,
            BinOp::Lt => Cmp::Ult,
            BinOp::Le if s => Cmp::Sle,
            BinOp::Le => Cmp::Ule,
            BinOp::Gt if s => Cmp::Sgt,
            BinOp::Gt => Cmp::Ugt,
            BinOp::Ge if s => Cmp::Sge,
            BinOp::Ge => Cmp::Uge,
        };
        let holds = self.cmp(by, x, y);
        Ok(self.boolean(holds))
    }

    /// The runtime's `i128` operation `code` on `x` and `y` (`moddil_num::wide`): its
    /// result as an `i128` if `both`, or just its low word.
    fn i128_op(&mut self, code: u32, x: Self::V, y: Self::V, both: bool) -> Self::V {
        let (xl, xh) = self.split(x);
        let (yl, yh) = self.split(y);
        let args = [self.int32(code), xl, xh, yl, yh];
        let lo = self.rt_call(RtFn::I128Lo, &args).expect("a half");
        if !both {
            return lo;
        }
        let hi = self.rt_call(RtFn::I128Hi, &args).expect("a half");
        self.join(lo, hi)
    }

    /// Whether `x op y` overflows, or shifts by an amount out of range (as the interpreter's
    /// `overflows`).
    fn overflows(
        &mut self,
        op: BinOp,
        ty: &Ty,
        x: Self::V,
        y: Self::V,
    ) -> Result<Self::Cond, CompileError> {
        if any_float(ty) {
            return Ok(self.always(false));
        }
        let s = signed(ty);
        // An odd width (`num.types.3`): its storage's overflow, or a result past its range.
        if let Ty::Num(n) = ty
            && n.is_odd()
            && matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul)
        {
            let store = n.storage().map_or(Ty::Int, Ty::Num);
            let wide = self.overflows(op, &store, x, y)?;
            let r = self.binary(op, &store, x, y)?;
            let (lo, hi) = n.int_range();
            let hi = self.like(r, hi.cast_unsigned());
            let mut out = self.cmp(if s { Cmp::Sgt } else { Cmp::Ugt }, r, hi);
            if s {
                let lo = self.like(r, lo.cast_unsigned());
                let below = self.cmp(Cmp::Slt, r, lo);
                out = self.either(below, out);
            }
            return Ok(self.either(wide, out));
        }
        Ok(match op {
            BinOp::Add => self.add_overflows(x, y, s),
            BinOp::Sub => self.sub_overflows(x, y, s),
            BinOp::Mul if self.width(x) == 128 => {
                let flag = self.i128_op(if s { 4 } else { 5 }, x, y, false);
                self.cmp_int(Cmp::Ne, flag, 0)
            }
            BinOp::Mul => self.mul_overflows(x, y, s),
            BinOp::Div => {
                // By zero, or the least value by -1.
                let zero = self.cmp_int(Cmp::Eq, y, 0);
                if s {
                    let min = self.min(ty)?;
                    let is_min = self.cmp(Cmp::Eq, x, min);
                    let minus_one = self.cmp_int(Cmp::Eq, y, -1);
                    let both = self.both(is_min, minus_one);
                    self.either(zero, both)
                } else {
                    zero
                }
            }
            BinOp::Shl | BinOp::Shr => {
                // An odd width's own width, not its storage's.
                let w = odd_width(ty).unwrap_or(self.width(x));
                // Out of range: negative, or the width or more (one unsigned comparison).
                let out = self.cmp_int(Cmp::Uge, y, i64::from(w));
                if op == BinOp::Shr {
                    return Ok(out);
                }
                // `<<` overflows when shifting back does not give the value (bits, or the
                // sign, are lost).
                let shifted = self.shl_by(x, y);
                let shifted = self.canonical(ty, shifted);
                let back = self.shr_by(shifted, y, s);
                let lost = self.cmp(Cmp::Ne, back, x);
                self.either(out, lost)
            }
            _ => self.always(false),
        })
    }

    /// The `f64` the 16-bit float `v` (of runtime code `code`) is, exactly.
    fn half_to_f64(&mut self, code: u32, v: Self::V) -> Self::V {
        let k = self.int32(code);
        let bits = self.resize(v, Scalar::I32, false);
        self.rt_call(RtFn::HalfToF64, &[k, bits]).expect("a float")
    }

    /// The bits of the 16-bit float (of runtime code `code`) nearest the `f64` `v`.
    fn half_from_f64(&mut self, code: u32, v: Self::V) -> Self::V {
        let k = self.int32(code);
        let bits = self.rt_call(RtFn::HalfFromF64, &[k, v]).expect("its bits");
        self.resize(bits, Scalar::I16, false)
    }

    /// `v` of type `from` as the wider `to` (`num.widen.1`).
    fn widen(&mut self, from: &Ty, to: &Ty, v: Self::V) -> Result<Self::V, CompileError> {
        // A 16-bit float widens through the `f64` it is; a small integer to one, through the
        // `f64` it is too (both exact).
        if let Some(code) = half_code(from) {
            let x = self.half_to_f64(code, v);
            return Ok(if *to == Ty::Num(Num::F32) {
                self.float_to(x, Scalar::F32)
            } else {
                x
            });
        }
        if let Some(code) = half_code(to) {
            let x = self.float_of(v, Scalar::F64, signed(from));
            return Ok(self.half_from_f64(code, x));
        }
        let (f, t) = (self.scalar(from)?, self.scalar(to)?);
        if f == t {
            return Ok(v);
        }
        Ok(match (is_float(from), is_float(to)) {
            (true, true) => self.float_to(v, t),
            (false, true) => self.float_of(v, t, signed(from)),
            (false, false) => self.resize(v, t, signed(from)),
            (true, false) => return Err(CompileError::unsupported("a float as an integer")),
        })
    }

    /// Splits scalar `v` of type `ty`, a number, a `bool` or a `char`, into two words of bits.
    fn number_words(&mut self, v: Self::V, ty: &Ty) -> Result<(Self::V, Self::V), CompileError> {
        let lo = match self.scalar(ty)? {
            Scalar::I128 => return Ok(self.split(v)),
            Scalar::F64 => self.bitcast(v, Scalar::I64),
            Scalar::F32 => {
                let bits = self.bitcast(v, Scalar::I32);
                self.resize(bits, Scalar::I64, false)
            }
            _ => self.resize(v, Scalar::I64, false),
        };
        Ok((lo, self.int(0)))
    }

    /// The scalar of number type `ty` with the bits in words `lo` and `hi`.
    fn number_of_words(
        &mut self,
        lo: Self::V,
        hi: Self::V,
        ty: &Ty,
    ) -> Result<Self::V, CompileError> {
        let v = match self.scalar(ty)? {
            Scalar::I128 => self.join(lo, hi),
            Scalar::F64 => self.bitcast(lo, Scalar::F64),
            Scalar::F32 => {
                let bits = self.resize(lo, Scalar::I32, false);
                self.bitcast(bits, Scalar::F32)
            }
            s => self.resize(lo, s, false),
        };
        Ok(self.canonical(ty, v))
    }

    /// The code the runtime knows a number type by.
    fn num_code(&self, ty: &Ty) -> Option<u32> {
        match ty {
            Ty::Int => Some(moddil_mir::num_code(None)),
            Ty::Num(n) => {
                let n = word_num(*n, self.layouts().word());
                Some(moddil_mir::num_code(Some(n)))
            }
            _ => None,
        }
    }

    /// A number converted (`num.convert.1`).
    fn convert(
        &mut self,
        op: ConvertOp,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef<Self>,
    ) -> Result<Val<Self>, CompileError> {
        let name = op.name();
        // A refined number converts as its base's.
        let from = self.operand_ty(&args[0])?;
        let from = self.items().plain(&from);
        let to = targs.last().ok_or("the type converted to")?;
        let to = self.items().plain(to);
        let (Some(fc), Some(tc)) = (self.num_code(&from), self.num_code(&to)) else {
            return unsupported(name);
        };
        let x = self.value(&args[0])?;
        let (ok, v) = if any_float(&from) || any_float(&to) {
            self.convert_in_host(op, x, (&from, fc), (&to, tc))?
        } else {
            self.convert_int(op, x, &from, &to)?
        };
        if op != ConvertOp::CheckedTo {
            return Ok(Val::Scalar(v));
        }
        // An `Option`: `Some` of it, or `None`.
        let l = self.layout(&d.ty)?;
        let Shape::Enum { tag, variants } = &l.shape else {
            return unsupported(name);
        };
        let payload = variants[1][0].0;
        let a = self.addr_of(d)?;
        let (some, none, join) = (self.new_block(), self.new_block(), self.new_block());
        self.branch(ok, some, none);
        self.begin(none);
        self.set_variant(a, tag, 0);
        self.jump(join);
        self.begin(some);
        self.store(v, a, payload);
        self.set_variant(a, tag, 1);
        self.jump(join);
        self.begin(join);
        Ok(Val::Unit)
    }

    /// An integer `x` of type `from` converted to the integer type `to`, in the function's own
    /// code: whether `to` holds its value, and the conversion's result (for `checked_to`, the
    /// value where `to` holds it). What `moddil_num::convert` gives.
    fn convert_int(
        &mut self,
        op: ConvertOp,
        x: Self::V,
        from: &Ty,
        to: &Ty,
    ) -> Result<(Self::Cond, Self::V), CompileError> {
        let (sf, st) = (self.scalar(from)?, self.scalar(to)?);
        // `truncate` and `wrap` keep the bits `to`'s width holds, of `x`'s bits read as
        // unsigned; the others, the value `x` is, where `to` is the wider.
        let keeps_bits = matches!(op, ConvertOp::Truncate | ConvertOp::Wrap);
        let low = self.resize(x, st, signed(from) && !keeps_bits);
        let low = self.canonical(to, low);
        if keeps_bits {
            return Ok((self.always(true), low));
        }
        // `to` holds the value if those bits, read as a `to`, are the number `x` is: the two
        // equal in the wider type, and of one sign where one type is signed and the other not.
        let wide = if sf.bits() >= st.bits() { sf } else { st };
        let xe = self.resize(x, wide, signed(from));
        let le = self.resize(low, wide, signed(to));
        let mut ok = self.cmp(Cmp::Eq, xe, le);
        if signed(from) != signed(to) {
            let positive = self.cmp_int(Cmp::Sge, xe, 0);
            ok = self.both(ok, positive);
        }
        if op == ConvertOp::CheckedTo {
            return Ok((ok, low));
        }
        // `saturate`: else the end of `to`'s range the value is past.
        let bits = odd_width(to).unwrap_or(st.bits());
        let all = u128::MAX >> (128 - st.bits());
        let (least, most) = if signed(to) {
            ((u128::MAX << (bits - 1)) & all, (1u128 << (bits - 1)) - 1)
        } else {
            (0, u128::MAX >> (128 - bits))
        };
        let mut end = self.bits(st, most);
        if signed(from) {
            let least = self.bits(st, least);
            let negative = self.cmp_int(Cmp::Slt, xe, 0);
            end = self.pick(negative, least, end);
        }
        Ok((ok, self.pick(ok, low, end)))
    }

    /// The number `x` converted by `moddil_num::convert` in the host, its type and the one
    /// it is converted to with their codes: whether it gave a value, and the value.
    fn convert_in_host(
        &mut self,
        op: ConvertOp,
        x: Self::V,
        (from, fc): (&Ty, u32),
        (to, tc): (&Ty, u32),
    ) -> Result<(Self::Cond, Self::V), CompileError> {
        let name = op.name();
        let (lo, hi) = self.number_words(x, from)?;
        let how = moddil_num::CONVERSIONS.iter().position(|h| *h == name);
        let Some(how) = how else {
            return unsupported(name);
        };
        let how = self.int32(how.fit::<u32>());
        let (fc, tc) = (self.int32(fc), self.int32(tc));
        let out = self.scratch(16);
        let ok = self
            .rt_call(RtFn::Convert, &[how, fc, lo, hi, tc, out])
            .expect("whether");
        let ok = self.truth(ok);
        let lo = self.load(Scalar::I64, out, 0);
        let hi = self.load(Scalar::I64, out, 8);
        Ok((ok, self.number_of_words(lo, hi, to)?))
    }

    /// A 16-bit float's built-in functions: its bits (`num.float.bits.1`), which it is, and the
    /// value nearest an `f64` (`__nearest`); its other functions are the prelude's, on `f64`s.
    fn half_intrinsic(
        &mut self,
        n: Num,
        op: FloatOp,
        args: &[Operand],
    ) -> Result<Val<Self>, CompileError> {
        let x = self.value(&args[0])?;
        Ok(match op {
            FloatOp::ToBits | FloatOp::FromBits => Val::Scalar(x),
            FloatOp::Nearest => {
                let code = half_code(&Ty::Num(n)).ok_or("the nearest 16-bit float")?;
                Val::Scalar(self.half_from_f64(code, x))
            }
            _ => return unsupported(op.name()),
        })
    }

    /// A float's bits, and what it is (`num.float.bits.1`).
    fn float_intrinsic(
        &mut self,
        n: Num,
        op: FloatOp,
        args: &[Operand],
    ) -> Result<Val<Self>, CompileError> {
        let x = self.value(&args[0])?;
        let single = n == Num::F32;
        Ok(Val::Scalar(match op {
            FloatOp::IsNan => {
                let is = self.fcmp(FloatCmp::Unordered, x, x);
                self.boolean(is)
            }
            // The bits, either way (`num.float.bits.1`).
            FloatOp::ToBits if single => self.bitcast(x, Scalar::I32),
            FloatOp::ToBits => self.bitcast(x, Scalar::I64),
            FloatOp::FromBits if single => self.bitcast(x, Scalar::F32),
            FloatOp::FromBits => self.bitcast(x, Scalar::F64),
            FloatOp::IsFinite => {
                let a = self.float_fn(FloatFn::Abs, x);
                let inf = if single {
                    self.bits(Scalar::F32, u128::from(f32::INFINITY.to_bits()))
                } else {
                    self.bits(Scalar::F64, u128::from(f64::INFINITY.to_bits()))
                };
                let below = self.fcmp(FloatCmp::Lt, a, inf);
                self.boolean(below)
            }
            // A 16-bit float's.
            FloatOp::Nearest => return unsupported(op.name()),
        }))
    }

    /// A float function (`num.float.fn.1`): an instruction, or the runtime's.
    fn math(&mut self, n: Num, f: MathFn, args: &[Operand]) -> Result<Val<Self>, CompileError> {
        let x = self.value(&args[0])?;
        if let Some(f) = FloatFn::of(f) {
            return Ok(Val::Scalar(self.float_fn(f, x)));
        }
        let y = match args.get(1) {
            Some(a) => self.value(a)?,
            None => x,
        };
        Ok(Val::Scalar(self.host_float_fn(n, f, x, y)))
    }

    /// The runtime's float function `f` of `x` (and `y`).
    fn host_float_fn(&mut self, n: Num, f: MathFn, x: Self::V, y: Self::V) -> Self::V {
        let k = self.int32(f.number());
        let rt = if n == Num::F32 {
            RtFn::FloatFnF32
        } else {
            RtFn::FloatFn
        };
        self.rt_call(rt, &[k, x, y]).expect("a float")
    }

    /// A built-in of `int`: rotation.
    fn int_intrinsic(&mut self, op: IntOp, args: &[Operand]) -> Result<Val<Self>, CompileError> {
        Ok(match op {
            IntOp::RotateLeft => {
                let (x, y) = (self.value(&args[0])?, self.value(&args[1])?);
                Val::Scalar(self.rotl(x, y))
            }
        })
    }
}

impl<'a, 'db: 'a, E: Emit<'a, 'db>> Numbers<'a, 'db> for E {}
