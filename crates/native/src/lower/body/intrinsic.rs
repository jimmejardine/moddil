//! The prelude's built-in functions, inline: which one a call is, and those of slices, of
//! memory and of the log.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{self, InstBuilder, types};
use moddil_mir::{Intrinsic, LogOp, MemOp, Operand, PackedOp, Place, SliceOp, TrapClass};
use moddil_rt::RtFn;
use moddil_sema::{Num, Ty};
use moddil_syntax::TextRange;

use super::call::Run;
use super::{Lower, PlaceRef, Val};
use crate::backend::Target;
use crate::lower::clif;
use moddil_layout::{Shape, wide};

/// A built-in function native code does not compile yet.
pub(super) fn unsupported<T>(name: &str) -> Result<T, String> {
    Err(format!("the built-in function `{name}`"))
}

impl<M: Target> Lower<'_, '_, '_, M> {
    /// Built-in function `which` of the prelude, inline: its result written to `d`.
    pub(super) fn intrinsic(
        &mut self,
        which: Intrinsic,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef,
        range: TextRange,
        catch: &Option<(Place, moddil_mir::BlockId)>,
    ) -> Result<(), String> {
        let out = match which {
            Intrinsic::Runtime(op) => return self.runtime_op(op, targs, args, d, range, catch),
            Intrinsic::Ffi(op) => return self.ffi(op, targs, args, d),
            Intrinsic::Ptr(op) => return self.ptr_op(op, targs, args, d),
            // A packed struct's bits are the integer it is (`num.packed.1`).
            Intrinsic::Packed(op) => {
                let self_ty = targs.first().cloned().unwrap_or(Ty::Unit);
                let Shape::Scalar(t) = self.layout(&self_ty)?.shape else {
                    return Err("a packed struct that is not an integer".to_string());
                };
                let Val::Scalar(v) = self.operand(&args[0])? else {
                    return Err("a packed struct's bits".to_string());
                };
                Val::Scalar(match op {
                    PackedOp::ToBits => {
                        self.b
                            .ins()
                            .load(clif(t), ir::MemFlagsData::trusted(), v, 0)
                    }
                    PackedOp::FromBits => v,
                })
            }
            // `Simd` and `Mask` (`simd.*`).
            Intrinsic::Simd(op) => return self.simd(op, targs, args, d, range),
            Intrinsic::Buf(op) => return self.buf(op, targs, args, d, range),
            Intrinsic::Convert(op) => self.convert(op, targs, args, d)?,
            Intrinsic::Text(of, op) => self.display_text(of, op, args)?,
            Intrinsic::Str(op) => self.str_intrinsic(op, args, d, range)?,
            Intrinsic::Slice(op) => self.slice_intrinsic(op, args, d, range)?,
            Intrinsic::Float(n @ (Num::F32 | Num::F64), op) => self.float_intrinsic(n, op, args)?,
            Intrinsic::Float(n, op) => self.half_intrinsic(n, op, args)?,
            Intrinsic::Char(op) => self.char_intrinsic(op, args, d)?,
            Intrinsic::Int(op) => self.int_intrinsic(op, args)?,
            Intrinsic::Mem(op) => self.mem_intrinsic(op, targs, args, d)?,
            Intrinsic::Log(op) => self.log(op, args, range)?,
            // A handle's destructor, which its drop glue calls with the handle.
            Intrinsic::DropHandle(handle) => {
                let Val::Mem(at) = self.operand(&args[0])? else {
                    return unsupported(which.name());
                };
                self.native_drop(handle, at, targs)?;
                Val::Unit
            }
        };
        self.write(d, out)
    }

    /// A built-in of a slice (`expr.slice.1`).
    fn slice_intrinsic(
        &mut self,
        op: SliceOp,
        args: &[Operand],
        d: &PlaceRef,
        range: TextRange,
    ) -> Result<Val, String> {
        let flags = ir::MemFlagsData::trusted();
        let name = op.name();
        Ok(match op {
            SliceOp::Len => {
                let Val::Mem(w) = self.operand(&args[0])? else {
                    return Err("a slice without its length".to_string());
                };
                Val::Scalar(self.load_len(w, self.wide_at(wide::META)))
            }
            // The two parts of an `&mut` slice borrow, disjoint (`expr.slice.1`).
            SliceOp::SplitAtMutUnchecked => {
                // The element's type as the call has it (the impl's is a parameter).
                let Ty::Ref(_, slice) = self.operand_ty(&args[0])? else {
                    return unsupported(name);
                };
                let Ty::Slice(elem) = &*slice else {
                    return unsupported(name);
                };
                let (stride, _) = {
                    let e = self.layout(elem)?;
                    (e.size.div_ceil(e.align) * e.align, e.align)
                };
                let Val::Mem(w) = self.operand(&args[0])? else {
                    return unsupported(name);
                };
                let p = self.load_word(w, 0);
                let at = self.value(&args[1])?;
                let n = self.value(&args[2])?;
                let zero = self.b.ins().iconst(types::I64, 0);
                let lo = self.b.ins().icmp(IntCC::SignedGreaterThanOrEqual, at, zero);
                let hi = self.b.ins().icmp(IntCC::SignedLessThanOrEqual, at, n);
                let ok = self.b.ins().band(lo, hi);
                self.check(ok, TrapClass::IndexOutOfBounds, range)?;
                let a = self.addr_of(d)?;
                let l = self.layout(&d.ty)?;
                let Shape::Fields(fs) = &l.shape else {
                    return unsupported(name);
                };
                let (oa, ob) = (fs[0].0, fs[1].0);
                let off = self.b.ins().imul_imm_s(at, i64::from(stride));
                let off = self.word_of(off);
                let q = self.b.ins().iadd(p, off);
                let rest = self.b.ins().isub(n, at);
                let fa = self.offset(a, oa);
                let fb = self.offset(a, ob);
                let w = self.wb();
                self.b.ins().store(flags, p, fa, 0);
                self.store_len(at, fa, w);
                self.b.ins().store(flags, q, fb, 0);
                self.store_len(rest, fb, w);
                Val::Unit
            }
        })
    }

    /// A free built-in on memory, `swap` or `replace`; or `compile_error`.
    fn mem_intrinsic(
        &mut self,
        op: MemOp,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef,
    ) -> Result<Val, String> {
        let name = op.name();
        Ok(match op {
            MemOp::Swap => {
                let (Val::Scalar(a), Val::Scalar(b)) =
                    (self.operand(&args[0])?, self.operand(&args[1])?)
                else {
                    return unsupported(name);
                };
                let Some(t) = targs.first().cloned() else {
                    return unsupported(name);
                };
                let l = self.layout(&t)?;
                let tmp = self.slot(&l);
                self.copy(tmp, a, l.size);
                self.copy(a, b, l.size);
                self.copy(b, tmp, l.size);
                Val::Unit
            }
            // Compile-time code's error, reached when the program runs: a trap
            // (`comptime.error.1`).
            MemOp::CompileError => {
                let span = self.span;
                self.trap(TrapClass::Unreachable, span)?;
                // What follows is never reached: in a block of its own.
                let dead = self.b.create_block();
                self.b.switch_to_block(dead);
                Val::Unit
            }
            // Rebias glue's, on a part of the value: what the part's type says (`rc.task.2`).
            // `__rc_claim`'s, on the value its `Rc` shares. A `dyn` one is not looked into.
            MemOp::Shared => {
                if let (Val::Scalar(p), Some(t)) = (self.operand(&args[0])?, targs.first()) {
                    self.shared(p, t)?;
                }
                Val::Unit
            }
            MemOp::Rebias => match (self.operand(&args[0])?, targs.first()) {
                (Val::Scalar(p), Some(t)) => {
                    self.rebias(p, t)?;
                    Val::Unit
                }
                // A `dyn` value's borrow: its address and its vtable.
                (Val::Mem(w), Some(Ty::Dyn(..))) => {
                    let data = self.load_word(w, 0);
                    let vt = self.load_word(w, self.wide_at(wide::META));
                    self.rebias_dyn(data, vt)?;
                    Val::Unit
                }
                _ => return unsupported(name),
            },
            MemOp::Replace => {
                let Val::Scalar(p) = self.operand(&args[0])? else {
                    return unsupported(name);
                };
                let at = PlaceRef::at(p, d.ty.clone());
                // The old value, out first, then the new one in.
                let old = self.read(&at)?;
                let l = self.layout(&d.ty)?;
                let old = match old {
                    Val::Mem(a) => {
                        let tmp = self.slot(&l);
                        self.copy(tmp, a, l.size);
                        Val::Mem(tmp)
                    }
                    v => v,
                };
                let new = self.operand(&args[1])?;
                self.write(&at, new)?;
                old
            }
        })
    }

    /// The ambient log (`obs.log.1`): the message's text to standard error, then the message
    /// dropped.
    fn log(&mut self, op: LogOp, args: &[Operand], range: TextRange) -> Result<Val, String> {
        let items = self.c.items;
        let name = op.level();
        let msg_ty = self.operand_ty(&args[1])?;
        let Val::Mem(msg) = self.operand(&args[1])? else {
            return unsupported(name);
        };
        let as_str = (moddil_mir::Helper::StringAsStr.func(items))
            .ok_or("the prelude's `String::as_str`")?;
        let (id, params, ret) = self.c.declare_fn(as_str, &[])?;
        let l = self.layout(&ret)?;
        let w = self.slot(&l);
        let at = PlaceRef::at(w, ret.clone());
        let vals = self.pass_value(Val::Scalar(msg), &params[0])?;
        self.emit_call(Run::Direct(id, ret), vals, Some(&at), range)?;
        let p = self.load_word(w, 0);
        let n = self.load_len(w, self.wide_at(wide::META));
        let level = moddil_rt::host::LEVELS
            .iter()
            .position(|l| *l == name)
            .unwrap_or(0);
        let level = self.b.ins().iconst(types::I32, level as i64);
        self.rt_call(RtFn::Log, &[level, p, n]);
        self.drop_value(msg, &msg_ty)?;
        Ok(Val::Unit)
    }
}
