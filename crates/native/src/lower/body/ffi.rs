//! Calls of C: a C function, and a C function pointer.

use cranelift_codegen::ir::{self, InstBuilder, types};
use moddil_cast::Fit;
use moddil_ffi::CType;
use moddil_mir::CompileError;
use moddil_mir::Operand;
use moddil_sema::{FnId, Ty};

use super::Lower;
use crate::backend::Target;
use crate::lower::abi::{clif_type, copy_bytes, scratch};
use crate::lower::clif;
use moddil_layout::{Shape, c_abi};
use moddil_lower::{Emit, Ir, Operands, PlaceRef, Places, Val, signed};
use moddil_rt::RtFn;

impl<M: Target> Lower<'_, '_, '_, M> {
    /// A call of C function `f` (`ffi.extern.1`) with `args`, its result into `d`. An 8- or
    /// 16-bit integer crosses widened to 32 bits, as C's callers pass them. A `#[blocking]` one's
    /// is between the runtime's `CallBegin` and `CallEnd` in a build for many threads, where the
    /// parallel runtime may run it (`ffi.blocking.1`).
    pub(super) fn call_c(
        &mut self,
        f: FnId,
        args: &[Operand],
        d: &PlaceRef<Self>,
    ) -> Result<(), CompileError> {
        let id = self.c.foreign_fn(f)?;
        let sig = &self.c.items.fns[f];
        let blocking = sig.is_blocking() && self.c.rt.preempt().is_some();
        let variadic = sig.is_variadic();
        let (params, ret): (Vec<Ty>, Ty) = (
            (sig.params.iter().map(|p| self.c.items.plain(&p.ty))).collect(),
            self.c.items.plain(&sig.ret),
        );
        let on = self.c.c_target()?;
        let cret = self.c.c_type(&ret)?;
        let mut vals = Vec::new();
        let rslot = self.c_result_room(&cret, on, &mut vals);
        // The arguments after a variadic function's parameters (`ffi.variadic.1`), of the types
        // they have.
        let mut tys = params.clone();
        for a in args.iter().skip(params.len()) {
            tys.push(self.number_ty(a)?);
        }
        for (a, ty) in args.iter().zip(&tys) {
            if let CType::Struct(l) = self.c.c_type(ty)? {
                let Val::Mem(at) = self.operand(a)? else {
                    return Err(CompileError::unsupported("a struct not in memory"));
                };
                self.c_struct_arg(at, &l, on, &mut vals);
                continue;
            }
            let v = self.value(a)?;
            let small =
                matches!(clif_type(ty, self.ptr())?, Some(t) if t == types::I8 || t == types::I16);
            vals.push(match (small, signed(ty)) {
                (true, true) => self.b.ins().sextend(types::I32, v),
                (true, false) => self.b.ins().uextend(types::I32, v),
                (false, _) => v,
            });
        }
        if blocking {
            let status = self.rt_call(RtFn::CallBegin, &[]).expect("a status");
            self.passed_on(status);
        }
        // C may call back into Moddil code, whose trap lists this frame's calls too.
        self.c.frames.calls_out(&mut self.c.module, &mut self.b);
        let call = if variadic {
            self.variadic_call(f, id, &tys, params.len(), &cret, vals)?
        } else {
            let fref = self.c.module.declare_func_in_func(id, self.b.func);
            self.b.ins().call(fref, &vals)
        };
        let results = self.b.inst_results(call).to_vec();
        if blocking {
            let status = self.rt_call(RtFn::CallEnd, &[]).expect("a status");
            self.passed_on(status);
        }
        self.c_result(&results, &ret, &cret, rslot, d)
    }

    /// Room for the struct result of a C call, if `cret` is one: given C as the hidden pointer,
    /// the first of `vals`, if C writes it there.
    fn c_result_room(
        &mut self,
        cret: &CType,
        on: c_abi::Convention,
        vals: &mut Vec<ir::Value>,
    ) -> Option<ir::Value> {
        let CType::Struct(l) = cret else {
            return None;
        };
        let ptr = self.ptr();
        let r = scratch(&mut self.b, l.padded() + 8, ptr);
        if c_abi::ret(on, l) == c_abi::Ret::Indirect {
            vals.push(r);
        }
        Some(r)
    }

    /// The struct at `at`, of layout `l`, as an argument of a C call, onto `vals`: a padded
    /// copy, which the parts are read from or C is given.
    fn c_struct_arg(
        &mut self,
        at: ir::Value,
        l: &c_abi::CLayout,
        on: c_abi::Convention,
        vals: &mut Vec<ir::Value>,
    ) {
        let flags = ir::MemFlagsData::trusted();
        let ptr = self.ptr();
        let copy = scratch(&mut self.b, l.padded() + 8, ptr);
        copy_bytes(&mut self.b, copy, at, l.size);
        match c_abi::arg(on, l) {
            c_abi::Arg::Parts(parts) => {
                for (off, t) in parts {
                    vals.push(self.b.ins().load(clif(t), flags, copy, off.fit::<i32>()));
                }
            }
            c_abi::Arg::Pointer | c_abi::Arg::Stack => vals.push(copy),
        }
    }

    /// The `results` of a C call giving `ret` (as C's `cret`), into `d`: a struct from its
    /// parts or from the room C wrote it in (`rslot`), a small integer narrowed again.
    fn c_result(
        &mut self,
        results: &[ir::Value],
        ret: &Ty,
        cret: &CType,
        rslot: Option<ir::Value>,
        d: &PlaceRef<Self>,
    ) -> Result<(), CompileError> {
        let flags = ir::MemFlagsData::trusted();
        if let (CType::Struct(l), Some(r)) = (cret, rslot) {
            let on = self.c.c_target()?;
            if let c_abi::Ret::Parts(parts) = c_abi::ret(on, l) {
                for ((off, _), v) in parts.iter().zip(results) {
                    self.b.ins().store(flags, *v, r, (*off).fit::<i32>());
                }
            }
            let at = self.addr_of(d)?;
            copy_bytes(&mut self.b, at, r, l.size);
            return Ok(());
        }
        if let Some(&r) = results.first() {
            let r = match clif_type(ret, self.ptr())? {
                Some(t) if t == types::I8 || t == types::I16 => self.b.ins().ireduce(t, r),
                _ => r,
            };
            self.write(d, Val::Scalar(r))?;
        }
        Ok(())
    }

    /// The call of variadic C function `f` (`ffi.variadic.1`), imported as `id`, with `vals`:
    /// the values of its arguments, of types `tys`, the first `fixed` its parameters' (with a
    /// struct result's hidden pointer before them). Cranelift has no variadic call: it is an
    /// indirect one, of the signature the arguments make, arranged as the target's C passes
    /// them (`moddil_ffi::variadic`).
    fn variadic_call(
        &mut self,
        f: FnId,
        id: cranelift_module::FuncId,
        tys: &[Ty],
        fixed: usize,
        cret: &CType,
        mut vals: Vec<ir::Value>,
    ) -> Result<ir::Inst, CompileError> {
        let ctys = tys
            .iter()
            .map(|t| self.c.c_type(t))
            .collect::<Result<Vec<_>, _>>()?;
        let (on, how) = (self.c.c_target()?, self.c.c_varargs()?);
        let cc = self.c.module.isa().default_call_conv();
        let (own, extras) = ctys.split_at(fixed);
        let plan = moddil_ffi::variadic::variadic(cc, on, how, own, cret, extras)?;
        let given = vals.split_off(vals.len() - extras.len());
        for t in &plan.fill {
            vals.push(moddil_ffi::variadic::zero(&mut self.b, *t));
        }
        for (v, t) in given.into_iter().zip(&plan.extras) {
            vals.push(moddil_ffi::variadic::pass(&mut self.b, v, *t));
        }
        let target = if plan.al {
            self.c.variadic_thunk(f, id)?
        } else {
            id
        };
        let fref = self.c.module.declare_func_in_func(target, self.b.func);
        let ptr = self.ptr();
        let at = self.b.ins().func_addr(ptr, fref);
        let sref = self.b.import_signature(plan.sig);
        Ok(self.b.ins().call_indirect(sref, at, &vals))
    }

    /// A call of a C function pointer (`type.fnptr.1`), `args` its value and its arguments'
    /// tuple, into `d`: C's signature for `params` and `ret`, small integers widened as C's
    /// callers do (`foreign`'s).
    pub(super) fn call_c_pointer(
        &mut self,
        params: &[Ty],
        ret: &Ty,
        args: &[Operand],
        d: &PlaceRef<Self>,
    ) -> Result<(), CompileError> {
        let flags = ir::MemFlagsData::trusted();
        let params: &[Ty] = &(params.iter().map(|p| self.c.items.plain(p))).collect::<Vec<_>>();
        let ret = &self.c.items.plain(ret);
        let f = self.value(&args[0])?;
        let on = self.c.c_target()?;
        let cret = self.c.c_type(ret)?;
        let mut vals = Vec::new();
        let rslot = self.c_result_room(&cret, on, &mut vals);
        // The arguments: the tuple's fields, or the one there is.
        let mut given: Vec<(Ty, Val<Self>)> = Vec::new();
        if let [only] = params {
            given.push((only.clone(), self.operand(&args[1])?));
        } else if !params.is_empty() {
            let tuple = Ty::tuple(params.to_vec());
            let l = self.layout(&tuple)?;
            let (Val::Mem(at), Shape::Fields(fs)) = (self.operand(&args[1])?, &l.shape) else {
                return Err(CompileError::unsupported("the arguments of a `fn` value"));
            };
            for (off, t) in fs.clone() {
                let v = match clif_type(&t, self.ptr()) {
                    Ok(Some(ct)) if !matches!(t, Ty::Adt(..)) => {
                        Val::Scalar(self.b.ins().load(ct, flags, at, off.fit::<i32>()))
                    }
                    _ => Val::Mem(self.b.ins().iadd_imm_s(at, i64::from(off))),
                };
                given.push((t, v));
            }
        }
        for (ty, v) in given {
            // The one argument of a tuple of one, in memory.
            let v = match (v, clif_type(&ty, self.ptr())) {
                (Val::Mem(at), Ok(Some(ct))) if !matches!(ty, Ty::Adt(..)) => {
                    Val::Scalar(self.b.ins().load(ct, flags, at, 0))
                }
                (v, _) => v,
            };
            match (self.c.c_type(&ty)?, v) {
                (CType::Struct(l), Val::Mem(at)) => self.c_struct_arg(at, &l, on, &mut vals),
                (CType::Struct(_) | CType::Void, _) => {
                    return Err(CompileError::unsupported("an argument of a `fn` value"));
                }
                (_, Val::Scalar(v)) => {
                    let small = matches!(clif_type(&ty, self.ptr())?,
                        Some(t) if t == types::I8 || t == types::I16);
                    vals.push(match (small, signed(&ty)) {
                        (true, true) => self.b.ins().sextend(types::I32, v),
                        (true, false) => self.b.ins().uextend(types::I32, v),
                        (false, _) => v,
                    });
                }
                _ => {
                    return Err(CompileError::unsupported(
                        "a scalar argument of a `fn` value",
                    ));
                }
            }
        }
        let sig = self.c.c_sig(params, ret)?;
        let sref = self.b.import_signature(sig);
        self.c.frames.calls_out(&mut self.c.module, &mut self.b);
        let call = self.b.ins().call_indirect(sref, f, &vals);
        let results = self.b.inst_results(call).to_vec();
        self.c_result(&results, ret, &cret, rslot, d)
    }
}
