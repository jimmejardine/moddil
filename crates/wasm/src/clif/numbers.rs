//! The operators of a function body: arithmetic, comparisons, conversions, and what loads and
//! stores a value.

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{Opcode, Value, types};
use moddil_cast::{Fit, Low};
use moddil_mir::CompileError;
use wasm_encoder::{BlockType, Instruction as I, MemArg, ValType};

use super::code::Code;
use super::{I128_OUT, Op};

fn mem(offset: u64, align: u32) -> MemArg {
    MemArg {
        offset,
        align,
        target: wasm_encoder::MemArgTarget::Memory(0),
        ordering: None,
    }
}

impl Code<'_> {
    /// `r = -x`.
    pub(super) fn ineg(&mut self, x: Value, r: Value) -> Result<(), CompileError> {
        match self.ty(x) {
            types::I128 => {
                // 0 - x: lo = -x.lo; hi = -x.hi - (x.lo != 0).
                self.e(I::I64Const(0));
                self.get_lo(x)?;
                self.e(I::I64Sub);
                self.e(I::I64Const(0));
                self.get_hi(x)?;
                self.e(I::I64Sub);
                self.get_lo(x)?;
                self.e(I::I64Const(0));
                self.e(I::I64Ne);
                self.e(I::I64ExtendI32U);
                self.e(I::I64Sub);
            }
            types::I64 => {
                self.e(I::I64Const(0));
                self.get(x)?;
                self.e(I::I64Sub);
            }
            t => {
                self.e(I::I32Const(0));
                self.get(x)?;
                self.e(I::I32Sub);
                self.canon(t);
            }
        }
        self.set(r)
    }

    /// `r = !x`.
    pub(super) fn bnot(&mut self, x: Value, r: Value) -> Result<(), CompileError> {
        match self.ty(x) {
            types::I128 => {
                self.get_lo(x)?;
                self.e(I::I64Const(-1));
                self.e(I::I64Xor);
                self.get_hi(x)?;
                self.e(I::I64Const(-1));
                self.e(I::I64Xor);
            }
            types::I64 => {
                self.get(x)?;
                self.e(I::I64Const(-1));
                self.e(I::I64Xor);
            }
            t => {
                self.get(x)?;
                self.e(I::I32Const(-1));
                self.e(I::I32Xor);
                self.canon(t);
            }
        }
        self.set(r)
    }

    /// `r` is `x`'s count `op`: its ones, or its leading or trailing zeros.
    pub(super) fn count_bits(
        &mut self,
        op: Opcode,
        x: Value,
        r: Value,
    ) -> Result<(), CompileError> {
        let t = self.ty(x);
        let w = t.bits().fit::<i32>();
        match (op, t) {
            (_, types::I128) => {
                return Err(CompileError::unsupported(format!("`{op}` on an `i128`")));
            }
            (Opcode::Popcnt, types::I64) => {
                self.get(x)?;
                self.e(I::I64Popcnt);
            }
            (Opcode::Clz, types::I64) => {
                self.get(x)?;
                self.e(I::I64Clz);
            }
            (_, types::I64) => {
                self.get(x)?;
                self.e(I::I64Ctz);
            }
            (Opcode::Popcnt, _) => {
                self.get(x)?;
                self.e(I::I32Popcnt);
            }
            (Opcode::Clz, _) => {
                self.get(x)?;
                self.e(I::I32Clz);
                self.e(I::I32Const(32 - w));
                self.e(I::I32Sub);
            }
            _ => {
                // A bit just past the value's, so that 0 counts its width.
                self.get(x)?;
                if w < 32 {
                    self.e(I::I32Const(1 << w));
                    self.e(I::I32Or);
                }
                self.e(I::I32Ctz);
            }
        }
        self.set(r)
    }

    /// `r` is `x` if `c`, else `y`.
    pub(super) fn select(
        &mut self,
        c: Value,
        x: Value,
        y: Value,
        r: Value,
    ) -> Result<(), CompileError> {
        if self.ty(x) == types::I128 {
            self.get_lo(x)?;
            self.get_lo(y)?;
            self.cond(c)?;
            self.e(I::Select);
            self.get_hi(x)?;
            self.get_hi(y)?;
            self.cond(c)?;
            self.e(I::Select);
        } else {
            self.get(x)?;
            self.get(y)?;
            self.cond(c)?;
            self.e(I::Select);
        }
        self.set(r)
    }

    /// `r` is `x` zero-extended to `r`'s type.
    pub(super) fn uextend(&mut self, x: Value, r: Value) -> Result<(), CompileError> {
        let (from, to) = (self.ty(x), self.ty(r));
        self.get(x)?;
        match (from, to) {
            (types::I64, types::I128) => self.e(I::I64Const(0)),
            (_, types::I128) => {
                self.e(I::I64ExtendI32U);
                self.e(I::I64Const(0));
            }
            (types::I64, _) => {}
            (_, types::I64) => self.e(I::I64ExtendI32U),
            // Zero-extended already.
            _ => {}
        }
        self.set(r)
    }

    /// `r` is `x` sign-extended to `r`'s type.
    pub(super) fn sextend(&mut self, x: Value, r: Value) -> Result<(), CompileError> {
        let (from, to) = (self.ty(x), self.ty(r));
        self.get_signed(x)?;
        match (from, to) {
            (_, types::I128) => {
                if from != types::I64 {
                    self.e(I::I64ExtendI32S);
                }
                let lo = self.local(ValType::I64);
                self.e(I::LocalTee(lo));
                self.e(I::LocalGet(lo));
                self.e(I::I64Const(63));
                self.e(I::I64ShrS);
            }
            (types::I64, _) => {}
            (_, types::I64) => self.e(I::I64ExtendI32S),
            (_, t) => self.canon(t),
        }
        self.set(r)
    }

    /// `r = x op y`, on floats.
    pub(super) fn float_binary(
        &mut self,
        op: Opcode,
        x: Value,
        y: Value,
        r: Value,
    ) -> Result<(), CompileError> {
        let f64_ = self.ty(r) == types::F64;
        self.get(x)?;
        self.get(y)?;
        self.e(match (op, f64_) {
            (Opcode::Fadd, true) => I::F64Add,
            (Opcode::Fsub, true) => I::F64Sub,
            (Opcode::Fmul, true) => I::F64Mul,
            (Opcode::Fdiv, true) => I::F64Div,
            (Opcode::Fmin, true) => I::F64Min,
            (Opcode::Fmax, true) => I::F64Max,
            (_, true) => I::F64Copysign,
            (Opcode::Fadd, false) => I::F32Add,
            (Opcode::Fsub, false) => I::F32Sub,
            (Opcode::Fmul, false) => I::F32Mul,
            (Opcode::Fdiv, false) => I::F32Div,
            (Opcode::Fmin, false) => I::F32Min,
            (Opcode::Fmax, false) => I::F32Max,
            _ => I::F32Copysign,
        });
        self.set(r)
    }

    /// `r = op x`, on a float.
    pub(super) fn float_unary(
        &mut self,
        op: Opcode,
        x: Value,
        r: Value,
    ) -> Result<(), CompileError> {
        let f64_ = self.ty(r) == types::F64;
        self.get(x)?;
        self.e(match (op, f64_) {
            (Opcode::Fneg, true) => I::F64Neg,
            (Opcode::Fabs, true) => I::F64Abs,
            (Opcode::Sqrt, true) => I::F64Sqrt,
            (Opcode::Ceil, true) => I::F64Ceil,
            (Opcode::Floor, true) => I::F64Floor,
            (Opcode::Trunc, true) => I::F64Trunc,
            (_, true) => I::F64Nearest,
            (Opcode::Fneg, false) => I::F32Neg,
            (Opcode::Fabs, false) => I::F32Abs,
            (Opcode::Sqrt, false) => I::F32Sqrt,
            (Opcode::Ceil, false) => I::F32Ceil,
            (Opcode::Floor, false) => I::F32Floor,
            (Opcode::Trunc, false) => I::F32Trunc,
            _ => I::F32Nearest,
        });
        self.set(r)
    }

    /// `r` is the integer `x` as a float: `op` says whether `x` is signed.
    pub(super) fn int_to_float(
        &mut self,
        op: Opcode,
        x: Value,
        r: Value,
    ) -> Result<(), CompileError> {
        let from = self.ty(x);
        let to64 = self.ty(r) == types::F64;
        let s = op == Opcode::FcvtFromSint;
        if s {
            self.get_signed(x)?;
        } else {
            self.get(x)?;
        }
        self.e(match (from, to64, s) {
            (types::I128, ..) => return Err(CompileError::unsupported("an `i128` as a float")),
            (types::I64, true, true) => I::F64ConvertI64S,
            (types::I64, true, false) => I::F64ConvertI64U,
            (types::I64, false, true) => I::F32ConvertI64S,
            (types::I64, false, false) => I::F32ConvertI64U,
            (_, true, true) => I::F64ConvertI32S,
            (_, true, false) => I::F64ConvertI32U,
            (_, false, true) => I::F32ConvertI32S,
            (_, false, false) => I::F32ConvertI32U,
        });
        self.set(r)
    }

    /// `r` is the float `x` as an integer: `op` says whether signed, and whether a value out of
    /// range saturates or traps.
    pub(super) fn float_to_int(
        &mut self,
        op: Opcode,
        x: Value,
        r: Value,
    ) -> Result<(), CompileError> {
        let from64 = self.ty(x) == types::F64;
        let to = self.ty(r);
        let s = matches!(op, Opcode::FcvtToSint | Opcode::FcvtToSintSat);
        let sat = matches!(op, Opcode::FcvtToSintSat | Opcode::FcvtToUintSat);
        self.get(x)?;
        let i = match (to, from64, s, sat) {
            (types::I64, true, true, false) => I::I64TruncF64S,
            (types::I64, true, false, false) => I::I64TruncF64U,
            (types::I64, false, true, false) => I::I64TruncF32S,
            (types::I64, false, false, false) => I::I64TruncF32U,
            (types::I64, true, true, true) => I::I64TruncSatF64S,
            (types::I64, true, false, true) => I::I64TruncSatF64U,
            (types::I64, false, true, true) => I::I64TruncSatF32S,
            (types::I64, false, false, true) => I::I64TruncSatF32U,
            (types::I32, true, true, false) => I::I32TruncF64S,
            (types::I32, true, false, false) => I::I32TruncF64U,
            (types::I32, false, true, false) => I::I32TruncF32S,
            (types::I32, false, false, false) => I::I32TruncF32U,
            (types::I32, true, true, true) => I::I32TruncSatF64S,
            (types::I32, true, false, true) => I::I32TruncSatF64U,
            (types::I32, false, true, true) => I::I32TruncSatF32S,
            (types::I32, false, false, true) => I::I32TruncSatF32U,
            (t, ..) => return Err(CompileError::unsupported(format!("a float as a `{t}`"))),
        };
        self.e(i);
        self.set(r)
    }

    /// `r` is what is at `p + offset`, read as `op` says.
    pub(super) fn load(
        &mut self,
        op: Opcode,
        p: Value,
        offset: i32,
        r: Value,
    ) -> Result<(), CompileError> {
        let t = self.ty(r);
        if t == types::I128 {
            let a = self.address_local(p, offset)?;
            self.e(I::LocalGet(a));
            self.e(I::I64Load(mem(0, 3)));
            self.e(I::LocalGet(a));
            self.e(I::I64Load(mem(8, 3)));
        } else {
            let off = self.address(p, offset)?;
            let i = match (op, t) {
                (Opcode::Uload8, types::I64) => I::I64Load8U(mem(off, 0)),
                (Opcode::Sload8, types::I64) => I::I64Load8S(mem(off, 0)),
                (Opcode::Uload16, types::I64) => I::I64Load16U(mem(off, 1)),
                (Opcode::Sload16, types::I64) => I::I64Load16S(mem(off, 1)),
                (Opcode::Load, types::I8) | (Opcode::Uload8, _) => I::I32Load8U(mem(off, 0)),
                (Opcode::Load, types::I16) | (Opcode::Uload16, _) => I::I32Load16U(mem(off, 1)),
                (Opcode::Load, types::I32) => I::I32Load(mem(off, 2)),
                (Opcode::Load, types::I64) => I::I64Load(mem(off, 3)),
                (Opcode::Load, types::F32) => I::F32Load(mem(off, 2)),
                (Opcode::Load, types::F64) => I::F64Load(mem(off, 3)),
                (Opcode::Sload8, _) => I::I32Load8S(mem(off, 0)),
                (Opcode::Sload16, _) => I::I32Load16S(mem(off, 1)),
                (Opcode::Uload32, _) => I::I64Load32U(mem(off, 2)),
                (Opcode::Sload32, _) => I::I64Load32S(mem(off, 2)),
                (op, t) => return Err(CompileError::unsupported(format!("`{op}` of a `{t}`"))),
            };
            self.e(i);
            if matches!(op, Opcode::Sload8 | Opcode::Sload16) {
                self.canon(t);
            }
        }
        self.set(r)
    }

    /// Stores `x` at `p + offset`, as `op` says.
    pub(super) fn store(
        &mut self,
        op: Opcode,
        x: Value,
        p: Value,
        offset: i32,
    ) -> Result<(), CompileError> {
        let t = self.ty(x);
        if t == types::I128 {
            let a = self.address_local(p, offset)?;
            self.e(I::LocalGet(a));
            self.get_lo(x)?;
            self.e(I::I64Store(mem(0, 3)));
            self.e(I::LocalGet(a));
            self.get_hi(x)?;
            self.e(I::I64Store(mem(8, 3)));
        } else {
            let off = self.address(p, offset)?;
            self.get(x)?;
            let i = match (op, t) {
                (Opcode::Istore8, types::I64) => I::I64Store8(mem(off, 0)),
                (Opcode::Istore16, types::I64) => I::I64Store16(mem(off, 1)),
                (Opcode::Store, types::I8) | (Opcode::Istore8, _) => I::I32Store8(mem(off, 0)),
                (Opcode::Store, types::I16) | (Opcode::Istore16, _) => I::I32Store16(mem(off, 1)),
                (Opcode::Store, types::I32) => I::I32Store(mem(off, 2)),
                (Opcode::Store, types::I64) => I::I64Store(mem(off, 3)),
                (Opcode::Store, types::F32) => I::F32Store(mem(off, 2)),
                (Opcode::Store, types::F64) => I::F64Store(mem(off, 3)),
                (Opcode::Istore32, _) => I::I64Store32(mem(off, 2)),
                (op, t) => return Err(CompileError::unsupported(format!("`{op}` of a `{t}`"))),
            };
            self.e(i);
        }
        Ok(())
    }

    pub(super) fn int_binary(
        &mut self,
        op: Opcode,
        args: &[Value],
        r: Value,
    ) -> Result<(), CompileError> {
        let t = self.ty(args[0]);
        let (x, y) = (args[0], args[1]);
        if matches!(
            op,
            Opcode::Smin | Opcode::Smax | Opcode::Umin | Opcode::Umax
        ) {
            let cc = match op {
                Opcode::Smin => IntCC::SignedLessThan,
                Opcode::Smax => IntCC::SignedGreaterThan,
                Opcode::Umin => IntCC::UnsignedLessThan,
                _ => IntCC::UnsignedGreaterThan,
            };
            if t == types::I128 {
                return Err(CompileError::unsupported(format!("`{op}` on an `i128`")));
            }
            self.get(x)?;
            self.get(y)?;
            self.icmp(cc, x, y)?;
            self.e(I::Select);
            return self.set(r);
        }
        if t == types::I128 {
            match op {
                Opcode::Iadd => {
                    self.add128(x, y)?;
                    return self.set(r);
                }
                Opcode::Isub => {
                    self.sub128(x, y)?;
                    return self.set(r);
                }
                Opcode::Band | Opcode::Bor | Opcode::Bxor => {
                    let i = match op {
                        Opcode::Band => I::I64And,
                        Opcode::Bor => I::I64Or,
                        _ => I::I64Xor,
                    };
                    self.get_lo(x)?;
                    self.get_lo(y)?;
                    self.e(i.clone());
                    self.get_hi(x)?;
                    self.get_hi(y)?;
                    self.e(i);
                    return self.set(r);
                }
                _ => {
                    let code = match op {
                        Opcode::Imul => 0,
                        Opcode::Sdiv => 1,
                        Opcode::Udiv => 2,
                        Opcode::Srem => 3,
                        _ => 4,
                    };
                    self.i128_call(code, x, y)?;
                    self.e(I::Drop);
                    self.i128_result()?;
                    return self.set(r);
                }
            }
        }
        let wide = t == types::I64;
        let signed = matches!(op, Opcode::Sdiv | Opcode::Srem);
        if signed {
            self.get_signed(x)?;
            self.get_signed(y)?;
        } else {
            self.get(x)?;
            self.get(y)?;
        }
        self.e(match (op, wide) {
            (Opcode::Iadd, true) => I::I64Add,
            (Opcode::Isub, true) => I::I64Sub,
            (Opcode::Imul, true) => I::I64Mul,
            (Opcode::Udiv, true) => I::I64DivU,
            (Opcode::Sdiv, true) => I::I64DivS,
            (Opcode::Urem, true) => I::I64RemU,
            (Opcode::Srem, true) => I::I64RemS,
            (Opcode::Band, true) => I::I64And,
            (Opcode::Bor, true) => I::I64Or,
            (_, true) => I::I64Xor,
            (Opcode::Iadd, false) => I::I32Add,
            (Opcode::Isub, false) => I::I32Sub,
            (Opcode::Imul, false) => I::I32Mul,
            (Opcode::Udiv, false) => I::I32DivU,
            (Opcode::Sdiv, false) => I::I32DivS,
            (Opcode::Urem, false) => I::I32RemU,
            (Opcode::Srem, false) => I::I32RemS,
            (Opcode::Band, false) => I::I32And,
            (Opcode::Bor, false) => I::I32Or,
            _ => I::I32Xor,
        });
        self.canon(t);
        self.set(r)
    }

    /// Pushes the shift amount `v` as a value of `x`'s wasm type.
    fn amount(&mut self, v: Value, wide: bool) -> Result<(), CompileError> {
        let t = self.ty(v);
        self.get_lo(v)?;
        let have = if t == types::I128 || t == types::I64 {
            ValType::I64
        } else {
            ValType::I32
        };
        self.convert(have, if wide { ValType::I64 } else { ValType::I32 });
        Ok(())
    }

    pub(super) fn shift(
        &mut self,
        op: Opcode,
        args: &[Value],
        r: Value,
    ) -> Result<(), CompileError> {
        let (x, y) = (args[0], args[1]);
        let t = self.ty(x);
        match t {
            types::I128 => {
                let code = match op {
                    Opcode::Ishl => 5,
                    Opcode::Ushr => 6,
                    Opcode::Sshr => 7,
                    Opcode::Rotl => 8,
                    _ => return Err(CompileError::unsupported("rotating an `i128` right")),
                };
                // The amount, as an `i128`.
                let b = self.local(ValType::I64);
                self.amount(y, true)?;
                self.e(I::LocalSet(b));
                self.e(I::I32Const(code));
                self.get(x)?;
                self.e(I::LocalGet(b));
                self.e(I::I64Const(0));
                self.e(I::GlobalGet(I128_OUT));
                self.op(Op::CallRuntime("moddil_wasm_i128"));
                self.e(I::Drop);
                self.i128_result()?;
            }
            types::I64 | types::I32 => {
                let wide = t == types::I64;
                self.get(x)?;
                self.amount(y, wide)?;
                self.e(match (op, wide) {
                    (Opcode::Ishl, true) => I::I64Shl,
                    (Opcode::Ushr, true) => I::I64ShrU,
                    (Opcode::Sshr, true) => I::I64ShrS,
                    (Opcode::Rotl, true) => I::I64Rotl,
                    (_, true) => I::I64Rotr,
                    (Opcode::Ishl, false) => I::I32Shl,
                    (Opcode::Ushr, false) => I::I32ShrU,
                    (Opcode::Sshr, false) => I::I32ShrS,
                    (Opcode::Rotl, false) => I::I32Rotl,
                    _ => I::I32Rotr,
                });
            }
            t => {
                // Narrow: by the amount modulo the width, in 32 bits.
                let w = t.bits().fit::<i32>();
                let k = self.local(ValType::I32);
                self.amount(y, false)?;
                self.e(I::I32Const(w - 1));
                self.e(I::I32And);
                self.e(I::LocalSet(k));
                match op {
                    Opcode::Ishl => {
                        self.get(x)?;
                        self.e(I::LocalGet(k));
                        self.e(I::I32Shl);
                    }
                    Opcode::Ushr => {
                        self.get(x)?;
                        self.e(I::LocalGet(k));
                        self.e(I::I32ShrU);
                    }
                    Opcode::Sshr => {
                        self.get_signed(x)?;
                        self.e(I::LocalGet(k));
                        self.e(I::I32ShrS);
                    }
                    _ => {
                        // Both ways, by `k` and by the rest of the width.
                        let (first, second) = if op == Opcode::Rotl {
                            (I::I32Shl, I::I32ShrU)
                        } else {
                            (I::I32ShrU, I::I32Shl)
                        };
                        self.get(x)?;
                        self.e(I::LocalGet(k));
                        self.e(first);
                        self.get(x)?;
                        self.e(I::I32Const(w));
                        self.e(I::LocalGet(k));
                        self.e(I::I32Sub);
                        self.e(I::I32Const(w - 1));
                        self.e(I::I32And);
                        self.e(second);
                        self.e(I::I32Or);
                    }
                }
                self.canon(t);
            }
        }
        self.set(r)
    }

    /// Calls the runtime's `i128` operation `code` on `x` and `y`: its flag on the stack, its
    /// result at [`I128_OUT`].
    fn i128_call(&mut self, code: i32, x: Value, y: Value) -> Result<(), CompileError> {
        self.e(I::I32Const(code));
        self.get(x)?;
        self.get(y)?;
        self.e(I::GlobalGet(I128_OUT));
        self.op(Op::CallRuntime("moddil_wasm_i128"));
        Ok(())
    }

    /// Pushes the `i128` at [`I128_OUT`].
    fn i128_result(&mut self) -> Result<(), CompileError> {
        self.e(I::GlobalGet(I128_OUT));
        self.e(I::I64Load(mem(0, 3)));
        self.e(I::GlobalGet(I128_OUT));
        self.e(I::I64Load(mem(8, 3)));
        Ok(())
    }

    /// Pushes `x + y` (`i128`s).
    fn add128(&mut self, x: Value, y: Value) -> Result<(), CompileError> {
        // lo = x.lo + y.lo; hi = x.hi + y.hi + (lo < x.lo).
        let lo = self.local(ValType::I64);
        self.get_lo(x)?;
        self.get_lo(y)?;
        self.e(I::I64Add);
        self.e(I::LocalTee(lo));
        self.get_hi(x)?;
        self.get_hi(y)?;
        self.e(I::I64Add);
        self.e(I::LocalGet(lo));
        self.get_lo(x)?;
        self.e(I::I64LtU);
        self.e(I::I64ExtendI32U);
        self.e(I::I64Add);
        Ok(())
    }

    /// Pushes `x - y` (`i128`s).
    fn sub128(&mut self, x: Value, y: Value) -> Result<(), CompileError> {
        // lo = x.lo - y.lo; hi = x.hi - y.hi - (x.lo < y.lo).
        self.get_lo(x)?;
        self.get_lo(y)?;
        self.e(I::I64Sub);
        self.get_hi(x)?;
        self.get_hi(y)?;
        self.e(I::I64Sub);
        self.get_lo(x)?;
        self.get_lo(y)?;
        self.e(I::I64LtU);
        self.e(I::I64ExtendI32U);
        self.e(I::I64Sub);
        Ok(())
    }

    /// Pushes whether `x cond y` holds, as an `i32` 0 or 1.
    pub(super) fn icmp(&mut self, cond: IntCC, x: Value, y: Value) -> Result<(), CompileError> {
        let t = self.ty(x);
        let signed = matches!(
            cond,
            IntCC::SignedLessThan
                | IntCC::SignedLessThanOrEqual
                | IntCC::SignedGreaterThan
                | IntCC::SignedGreaterThanOrEqual
        );
        if t == types::I128 {
            return self.icmp128(cond, x, y);
        }
        let wide = t == types::I64;
        if signed {
            self.get_signed(x)?;
            self.get_signed(y)?;
        } else {
            self.get(x)?;
            self.get(y)?;
        }
        self.e(cmp(cond, wide));
        Ok(())
    }

    fn icmp128(&mut self, cond: IntCC, x: Value, y: Value) -> Result<(), CompileError> {
        match cond {
            IntCC::Equal | IntCC::NotEqual => {
                self.get_lo(x)?;
                self.get_lo(y)?;
                self.e(I::I64Xor);
                self.get_hi(x)?;
                self.get_hi(y)?;
                self.e(I::I64Xor);
                self.e(I::I64Or);
                self.e(if cond == IntCC::Equal {
                    I::I64Eqz
                } else {
                    I::I64Const(0)
                });
                if cond == IntCC::NotEqual {
                    self.e(I::I64Ne);
                }
            }
            _ => {
                // By the high words, or, if they are equal, the low ones (unsigned).
                let low = match cond {
                    IntCC::SignedLessThan | IntCC::UnsignedLessThan => IntCC::UnsignedLessThan,
                    IntCC::SignedLessThanOrEqual | IntCC::UnsignedLessThanOrEqual => {
                        IntCC::UnsignedLessThanOrEqual
                    }
                    IntCC::SignedGreaterThan | IntCC::UnsignedGreaterThan => {
                        IntCC::UnsignedGreaterThan
                    }
                    _ => IntCC::UnsignedGreaterThanOrEqual,
                };
                let strict = match cond {
                    IntCC::SignedLessThan | IntCC::SignedLessThanOrEqual => IntCC::SignedLessThan,
                    IntCC::UnsignedLessThan | IntCC::UnsignedLessThanOrEqual => {
                        IntCC::UnsignedLessThan
                    }
                    IntCC::SignedGreaterThan | IntCC::SignedGreaterThanOrEqual => {
                        IntCC::SignedGreaterThan
                    }
                    _ => IntCC::UnsignedGreaterThan,
                };
                self.get_lo(x)?;
                self.get_lo(y)?;
                self.e(cmp(low, true));
                self.get_hi(x)?;
                self.get_hi(y)?;
                self.e(cmp(strict, true));
                self.get_hi(x)?;
                self.get_hi(y)?;
                self.e(I::I64Eq);
                self.e(I::Select);
            }
        }
        Ok(())
    }

    pub(super) fn fcmp(&mut self, cond: FloatCC, x: Value, y: Value) -> Result<(), CompileError> {
        let f64_ = self.ty(x) == types::F64;
        let op = |c: FloatCC| -> I<'static> {
            match (c, f64_) {
                (FloatCC::Equal, true) => I::F64Eq,
                (FloatCC::NotEqual, true) => I::F64Ne,
                (FloatCC::LessThan, true) => I::F64Lt,
                (FloatCC::LessThanOrEqual, true) => I::F64Le,
                (FloatCC::GreaterThan, true) => I::F64Gt,
                (_, true) => I::F64Ge,
                (FloatCC::Equal, false) => I::F32Eq,
                (FloatCC::NotEqual, false) => I::F32Ne,
                (FloatCC::LessThan, false) => I::F32Lt,
                (FloatCC::LessThanOrEqual, false) => I::F32Le,
                (FloatCC::GreaterThan, false) => I::F32Gt,
                _ => I::F32Ge,
            }
        };
        let simple = |s: &mut Self, c: FloatCC| -> Result<(), CompileError> {
            s.get(x)?;
            s.get(y)?;
            s.e(op(c));
            Ok(())
        };
        match cond {
            FloatCC::Equal
            | FloatCC::NotEqual
            | FloatCC::LessThan
            | FloatCC::LessThanOrEqual
            | FloatCC::GreaterThan
            | FloatCC::GreaterThanOrEqual => simple(self, cond)?,
            FloatCC::Ordered | FloatCC::Unordered => {
                // Each is itself (not NaN).
                self.get(x)?;
                self.get(x)?;
                self.e(op(FloatCC::Equal));
                self.get(y)?;
                self.get(y)?;
                self.e(op(FloatCC::Equal));
                self.e(I::I32And);
                if cond == FloatCC::Unordered {
                    self.e(I::I32Eqz);
                }
            }
            FloatCC::OrderedNotEqual | FloatCC::UnorderedOrEqual => {
                simple(self, FloatCC::LessThan)?;
                simple(self, FloatCC::GreaterThan)?;
                self.e(I::I32Or);
                if cond == FloatCC::UnorderedOrEqual {
                    self.e(I::I32Eqz);
                }
            }
            // Unordered, or the comparison: not the opposite ordered one.
            FloatCC::UnorderedOrLessThan => {
                simple(self, FloatCC::GreaterThanOrEqual)?;
                self.e(I::I32Eqz);
            }
            FloatCC::UnorderedOrLessThanOrEqual => {
                simple(self, FloatCC::GreaterThan)?;
                self.e(I::I32Eqz);
            }
            FloatCC::UnorderedOrGreaterThan => {
                simple(self, FloatCC::LessThanOrEqual)?;
                self.e(I::I32Eqz);
            }
            FloatCC::UnorderedOrGreaterThanOrEqual => {
                simple(self, FloatCC::LessThan)?;
                self.e(I::I32Eqz);
            }
        }
        Ok(())
    }

    /// `x op y` and whether it overflows, into `r` and `flag`.
    pub(super) fn overflow(
        &mut self,
        op: Opcode,
        x: Value,
        y: Value,
        r: Value,
        flag: Value,
    ) -> Result<(), CompileError> {
        let t = self.ty(x);
        let signed = matches!(
            op,
            Opcode::SaddOverflow | Opcode::SsubOverflow | Opcode::SmulOverflow
        );
        match t {
            types::I128 => self.overflow128(op, x, y, r, flag),
            types::I64 => self.overflow64(op, x, y, r, flag),
            _ => {
                // In 64 bits, from the operands extended as the operation's signedness says,
                // then whether the result is in range.
                let w = t.bits();
                if signed {
                    self.get_signed(x)?;
                    self.e(I::I64ExtendI32S);
                    self.get_signed(y)?;
                    self.e(I::I64ExtendI32S);
                } else {
                    self.get(x)?;
                    self.e(I::I64ExtendI32U);
                    self.get(y)?;
                    self.e(I::I64ExtendI32U);
                }
                self.e(match op {
                    Opcode::SaddOverflow | Opcode::UaddOverflow => I::I64Add,
                    Opcode::SsubOverflow | Opcode::UsubOverflow => I::I64Sub,
                    _ => I::I64Mul,
                });
                let wide = self.local(ValType::I64);
                self.e(I::LocalTee(wide));
                self.e(I::I32WrapI64);
                self.canon(t);
                self.set(r)?;
                if signed {
                    let lo = (-1i64) << (w - 1);
                    self.e(I::LocalGet(wide));
                    self.e(I::I64Const(lo));
                    self.e(I::I64LtS);
                    self.e(I::LocalGet(wide));
                    self.e(I::I64Const(-lo - 1));
                    self.e(I::I64GtS);
                    self.e(I::I32Or);
                } else {
                    // Below zero (a difference), or past the largest value.
                    self.e(I::LocalGet(wide));
                    self.e(I::I64Const(((1u128 << w) - 1).low::<i64>()));
                    self.e(I::I64GtU);
                }
                self.set(flag)
            }
        }
    }

    fn overflow64(
        &mut self,
        op: Opcode,
        x: Value,
        y: Value,
        r: Value,
        flag: Value,
    ) -> Result<(), CompileError> {
        match op {
            Opcode::SaddOverflow
            | Opcode::UaddOverflow
            | Opcode::SsubOverflow
            | Opcode::UsubOverflow => {
                let add = matches!(op, Opcode::SaddOverflow | Opcode::UaddOverflow);
                self.get(x)?;
                self.get(y)?;
                self.e(if add { I::I64Add } else { I::I64Sub });
                self.set(r)?;
                match op {
                    Opcode::UaddOverflow => {
                        // It wrapped below `x`.
                        self.get(r)?;
                        self.get(x)?;
                        self.e(I::I64LtU);
                    }
                    Opcode::UsubOverflow => {
                        self.get(x)?;
                        self.get(y)?;
                        self.e(I::I64LtU);
                    }
                    _ => {
                        // The result's sign is wrong: ((x ^ r) & (y ^ r)) < 0 for a sum,
                        // ((x ^ y) & (x ^ r)) < 0 for a difference.
                        self.get(x)?;
                        if add {
                            self.get(r)?;
                        } else {
                            self.get(y)?;
                        }
                        self.e(I::I64Xor);
                        if add {
                            self.get(y)?;
                        } else {
                            self.get(x)?;
                        }
                        self.get(r)?;
                        self.e(I::I64Xor);
                        self.e(I::I64And);
                        self.e(I::I64Const(0));
                        self.e(I::I64LtS);
                    }
                }
                self.set(flag)
            }
            _ => {
                let signed = op == Opcode::SmulOverflow;
                self.get(x)?;
                self.get(y)?;
                self.e(I::I64Mul);
                self.set(r)?;
                // `x` is not 0 and `x * y / x` is not `y`; signed, `-1 * MIN` (which division
                // cannot check) overflows too.
                self.get(x)?;
                self.e(I::I64Eqz);
                self.e(I::If(BlockType::Result(ValType::I32)));
                self.e(I::I32Const(0));
                self.e(I::Else);
                if signed {
                    self.get(x)?;
                    self.e(I::I64Const(-1));
                    self.e(I::I64Eq);
                    self.get(y)?;
                    self.e(I::I64Const(i64::MIN));
                    self.e(I::I64Eq);
                    self.e(I::I32And);
                    self.e(I::If(BlockType::Result(ValType::I32)));
                    self.e(I::I32Const(1));
                    self.e(I::Else);
                }
                self.get(r)?;
                self.get(x)?;
                self.e(if signed { I::I64DivS } else { I::I64DivU });
                self.get(y)?;
                self.e(I::I64Ne);
                if signed {
                    self.e(I::End);
                }
                self.e(I::End);
                self.set(flag)
            }
        }
    }

    fn overflow128(
        &mut self,
        op: Opcode,
        x: Value,
        y: Value,
        r: Value,
        flag: Value,
    ) -> Result<(), CompileError> {
        match op {
            Opcode::SmulOverflow | Opcode::UmulOverflow => {
                let code = if op == Opcode::SmulOverflow { 9 } else { 10 };
                self.i128_call(code, x, y)?;
                self.set(flag)?;
                self.i128_result()?;
                self.set(r)
            }
            _ => {
                let add = matches!(op, Opcode::SaddOverflow | Opcode::UaddOverflow);
                if add {
                    self.add128(x, y)?;
                } else {
                    self.sub128(x, y)?;
                }
                self.set(r)?;
                match op {
                    Opcode::UaddOverflow => self.icmp128(IntCC::UnsignedLessThan, r, x)?,
                    Opcode::UsubOverflow => self.icmp128(IntCC::UnsignedLessThan, x, y)?,
                    _ => {
                        // As for 64 bits, on the high words.
                        self.get_hi(x)?;
                        if add {
                            self.get_hi(r)?;
                        } else {
                            self.get_hi(y)?;
                        }
                        self.e(I::I64Xor);
                        if add {
                            self.get_hi(y)?;
                        } else {
                            self.get_hi(x)?;
                        }
                        self.get_hi(r)?;
                        self.e(I::I64Xor);
                        self.e(I::I64And);
                        self.e(I::I64Const(0));
                        self.e(I::I64LtS);
                    }
                }
                self.set(flag)
            }
        }
    }
}

/// The comparison `cond` on two `i32`s, or two `i64`s.
fn cmp(cond: IntCC, wide: bool) -> I<'static> {
    match (cond, wide) {
        (IntCC::Equal, true) => I::I64Eq,
        (IntCC::NotEqual, true) => I::I64Ne,
        (IntCC::SignedLessThan, true) => I::I64LtS,
        (IntCC::SignedLessThanOrEqual, true) => I::I64LeS,
        (IntCC::SignedGreaterThan, true) => I::I64GtS,
        (IntCC::SignedGreaterThanOrEqual, true) => I::I64GeS,
        (IntCC::UnsignedLessThan, true) => I::I64LtU,
        (IntCC::UnsignedLessThanOrEqual, true) => I::I64LeU,
        (IntCC::UnsignedGreaterThan, true) => I::I64GtU,
        (_, true) => I::I64GeU,
        (IntCC::Equal, false) => I::I32Eq,
        (IntCC::NotEqual, false) => I::I32Ne,
        (IntCC::SignedLessThan, false) => I::I32LtS,
        (IntCC::SignedLessThanOrEqual, false) => I::I32LeS,
        (IntCC::SignedGreaterThan, false) => I::I32GtS,
        (IntCC::SignedGreaterThanOrEqual, false) => I::I32GeS,
        (IntCC::UnsignedLessThan, false) => I::I32LtU,
        (IntCC::UnsignedLessThanOrEqual, false) => I::I32LeU,
        (IntCC::UnsignedGreaterThan, false) => I::I32GtU,
        _ => I::I32GeU,
    }
}
