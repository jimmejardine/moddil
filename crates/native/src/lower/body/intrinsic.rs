//! The prelude's built-in functions, inline: which one a call is, and those of slices, of
//! memory and of the log.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{self, InstBuilder, types};
use cranelift_module::Module;
use moddil_mir::{Operand, Place, TrapClass};
use moddil_rt::RtFn;
use moddil_sema::{Num, Src, Ty};
use moddil_syntax::TextRange;

use super::call::Run;
use super::{Lower, PlaceRef, Val};
use crate::layout::Shape;

/// A built-in function native code does not compile yet.
pub(super) fn unsupported<T>(name: &str) -> Result<T, String> {
    Err(format!("the built-in function `{name}`"))
}

impl<M: Module> Lower<'_, '_, '_, M> {
    /// One of the prelude's built-in functions, inline: its result written to `d`.
    pub(super) fn intrinsic(
        &mut self,
        f: u32,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef,
        range: TextRange,
        catch: &Option<(Place, moddil_mir::BlockId)>,
    ) -> Result<(), String> {
        let items = self.c.items;
        if let Some(op) = moddil_mir::runtime_op(items, f) {
            return self.runtime_op(op, targs, args, d, range, catch);
        }
        let sig = &items.fns[f as usize];
        if sig.src == Src::Prelude && items.modules[sig.module as usize].path == ["gpu"] {
            return self.gpu(sig.name.as_str(), targs, args, d);
        }
        if sig.src == Src::Prelude && items.modules[sig.module as usize].path == ["ffi"] {
            return self.ffi(sig.name.as_str(), targs, args, d);
        }
        if sig.src == Src::Prelude
            && items.modules[sig.module as usize].path == ["ptr"]
            && sig.name != "cast_mut"
        {
            return self.ptr_op(sig.name.as_str(), targs, args, d);
        }
        let self_ty = match sig.container {
            moddil_sema::Container::Impl(k) => items.impls[k as usize].self_ty.clone(),
            // A trait's own built-in method: for its `Self`, the first type argument.
            moddil_sema::Container::Trait(_) => targs.first().cloned().unwrap_or(Ty::Unit),
            moddil_sema::Container::Free => Ty::Unit,
        };
        let name = sig.name.as_str();
        // A packed struct's bits are the integer it is (`num.packed.1`).
        if items.is_packed(&self_ty) && matches!(name, "to_bits" | "from_bits") {
            let Shape::Scalar(t) = self.layout(&self_ty)?.shape else {
                return Err("a packed struct that is not an integer".to_string());
            };
            let Val::Scalar(v) = self.operand(&args[0])? else {
                return Err("a packed struct's bits".to_string());
            };
            let v = if name == "to_bits" {
                self.b.ins().load(t, ir::MemFlagsData::trusted(), v, 0)
            } else {
                v
            };
            return self.write(d, Val::Scalar(v));
        }
        // `Simd` and `Mask` (`simd.*`).
        if let Ty::Adt(a, ..) = &self_ty
            && items.adts[*a as usize].src == Src::Prelude
            && matches!(items.adts[*a as usize].name.as_str(), "Simd" | "Mask")
        {
            let mask = items.adts[*a as usize].name == "Mask";
            return self.simd(name, mask, targs, args, d, range);
        }
        let out = match (&self_ty, name) {
            (Ty::Buf(_), _) => return self.buf(name, targs, args, d, range),
            (Ty::Int | Ty::Num(_), "checked_to" | "truncate" | "wrap" | "saturate") => {
                self.convert(name, targs, args, d)?
            }
            (Ty::Int | Ty::Num(_) | Ty::Bool | Ty::Char, "text")
            | (Ty::Char, "quoted_text")
            | (Ty::Num(Num::F16 | Num::Bf16 | Num::F32 | Num::F64), "fixed_text" | "exp_text") => {
                self.display_text(&self_ty, name, args)?
            }
            (Ty::Str, _) => self.str_intrinsic(name, args, d, range)?,
            (Ty::Slice(_), _) => self.slice_intrinsic(name, args, d, range)?,
            (Ty::Num(n @ (Num::F32 | Num::F64)), _) => self.float_intrinsic(*n, name, args)?,
            (Ty::Num(Num::F16 | Num::Bf16), _) => self.half_intrinsic(&self_ty, name, args)?,
            (Ty::Char, _) => self.char_intrinsic(name, args, d)?,
            (Ty::Int, _) => self.int_intrinsic(name, args)?,
            (Ty::Unit, _) => self.mem_intrinsic(name, targs, args, d)?,
            (Ty::Adt(a, ..), "stderr_debug" | "stderr_info" | "stderr_warn" | "stderr_error")
                if items.adts[*a as usize].name == "Log" =>
            {
                self.log(&name["stderr_".len()..], args, range)?
            }
            _ => return unsupported(name),
        };
        self.write(d, out)
    }

    /// A built-in of a slice (`expr.slice.1`).
    fn slice_intrinsic(
        &mut self,
        name: &str,
        args: &[Operand],
        d: &PlaceRef,
        range: TextRange,
    ) -> Result<Val, String> {
        let flags = ir::MemFlagsData::trusted();
        Ok(match name {
            "len" => {
                let Val::Mem(w) = self.operand(&args[0])? else {
                    return Err("a slice without its length".to_string());
                };
                Val::Scalar(self.load_len(w, self.wb()))
            }
            // The two parts of an `&mut` slice borrow, disjoint (`expr.slice.1`).
            "split_at_mut_unchecked" => {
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
            _ => return unsupported(name),
        })
    }

    /// A free built-in on memory: `swap`, `replace`, and `cast_mut` (`core.ptr.1`).
    fn mem_intrinsic(
        &mut self,
        name: &str,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef,
    ) -> Result<Val, String> {
        Ok(match name {
            "swap" => {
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
            // The same pointer, to change through (`core.ptr.1`).
            "cast_mut" => self.operand(&args[0])?,
            // Compile-time code's error, reached when the program runs: a trap
            // (`comptime.error.1`).
            "compile_error" => {
                let span = self.span;
                self.trap(TrapClass::Unreachable, span)?;
                // What follows is never reached: in a block of its own.
                let dead = self.b.create_block();
                self.b.switch_to_block(dead);
                Val::Unit
            }
            "replace" => {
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
            _ => return unsupported(name),
        })
    }

    /// The ambient log (`obs.log.1`): the message's text to standard error, then the message
    /// dropped.
    fn log(&mut self, name: &str, args: &[Operand], range: TextRange) -> Result<Val, String> {
        let items = self.c.items;
        let msg_ty = self.operand_ty(&args[1])?;
        let Val::Mem(msg) = self.operand(&args[1])? else {
            return unsupported(name);
        };
        let as_str = items
            .builtin_method(&items.string_ty(), "as_str")
            .ok_or("the prelude's `String::as_str`")?;
        let (id, params, ret) = self.c.declare_fn(as_str, &[])?;
        let l = self.layout(&ret)?;
        let w = self.slot(&l);
        let at = PlaceRef::at(w, ret.clone());
        let vals = self.pass_value(Val::Scalar(msg), &params[0])?;
        self.emit_call(Run::Direct(id, ret), vals, Some(&at), range)?;
        let p = self.load_word(w, 0);
        let n = self.load_len(w, self.wb());
        let level = moddil_rt::host::LEVELS
            .iter()
            .position(|l| *l == name)
            .unwrap_or(0);
        let level = self.b.ins().iconst(types::I32, level as i64);
        let f = self
            .c
            .module
            .declare_func_in_func(self.c.rt.func(RtFn::Log), self.b.func);
        self.b.ins().call(f, &[level, p, n]);
        self.drop_value(msg, &msg_ty)?;
        Ok(Val::Unit)
    }
}
