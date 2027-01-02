//! The functions the host and the runtime call, in the platform's C convention: an entry
//! point's trampoline and the drop of its result, a task's code, and a type's drop glue for the
//! runtime. Each returns a status, catching any exception from the code it calls, so that
//! unwinding never reaches the runtime's frames. What each is called, which a program needs
//! and what each does are `moddil-mir`'s to say ([`Shim`]).

use moddil_cast::Fit;
use moddil_layout::Scalar;
use moddil_mir::CompileError;
use std::sync::Arc;

use cranelift_codegen::ir::{self, InstBuilder, Signature, types};
use cranelift_module::{FuncId, Linkage};
use moddil_mir::{Does, Shim};
use moddil_sema::{ClosureTy, Ty};

use cranelift_frontend::FunctionBuilder;

use super::abi::{Pass, call_into, entry_block, scratch, zero};
use super::unwind::call_caught;
use super::{Compiler, frames};
use crate::backend::{Returns, Target};
use crate::lower::clif;

impl<M: Target> Compiler<'_, M> {
    /// Begins a shim the host, the runtime or C calls, before the first call of compiled
    /// code in it: every function of Moddil code finds its task's frames by the pinned
    /// register ([`frames`]). To be left before the shim returns.
    pub(super) fn enter(&mut self, b: &mut FunctionBuilder<'_>) -> frames::Entered {
        let f = self.rt.func(moddil_rt::RtFn::Frames);
        let f = self.module.declare_func_in_func(f, b.func);
        self.frames.enter(&mut self.module, b, f)
    }

    /// `fn(out: *mut u8, err: *mut u8) -> i8`, in the platform's C convention: calls `target`,
    /// storing its result's bytes at `out`, or its error at `err`.
    pub(super) fn trampoline(
        &mut self,
        target: FuncId,
        params: &[Ty],
        ret: &Ty,
        k: usize,
    ) -> Result<FuncId, CompileError> {
        let ptr = self.module.target_config().pointer_type();
        let sig = self.status_sig(&[ptr, ptr]);
        let shim = Shim::Entry(self.roots[k].clone(), k);
        let id = self
            .module
            .declare_function(
                &shim.symbol(self.items, self.declared.names()),
                Linkage::Export,
                &sig,
            )
            .map_err(CompileError::internal)?;
        let pass = self.pass(ret)?;
        self.define_fn(id, sig, Returns::Caught, |this, b| {
            let ps = entry_block(b);
            let (out, err) = (ps[0], ps[1]);
            let f = this.module.declare_func_in_func(target, b.func);
            // Each parameter (a root capability) zero.
            let mut vals = Vec::new();
            for p in params {
                match this.pass(p)? {
                    Pass::Nothing => {}
                    Pass::Scalar(t) => vals.push(zero(b, clif(t))),
                    Pass::Words(ts) => vals.extend(ts.into_iter().map(|t| zero(b, clif(t)))),
                    Pass::Indirect => {
                        let size = this.layouts.of(p)?.size;
                        let a = scratch(b, size, ptr);
                        let zero = b.ins().iconst(types::I8, 0);
                        for k in 0..size {
                            b.ins()
                                .store(ir::MemFlagsData::trusted(), zero, a, k.fit::<i32>());
                        }
                        vals.push(a);
                    }
                }
            }
            let entered = this.enter(b);
            let fails = this.returns_status(target);
            let status = call_into(b, f, vals, &pass, out, err, fails);
            entered.leave(b);
            b.ins().return_(&[status]);
            Ok(id)
        })
    }

    /// `fn(out: *mut u8) -> i8`, in the platform's C convention: drops the entry's result, of
    /// type `ret`, at `out`.
    pub(super) fn drop_result(&mut self, ret: &Ty, k: usize) -> Result<FuncId, CompileError> {
        let ptr = self.module.target_config().pointer_type();
        let sig = self.status_sig(&[ptr]);
        let shim = Shim::EntryDrop(ret.clone(), k);
        let id = self
            .module
            .declare_function(
                &shim.symbol(self.items, self.declared.names()),
                Linkage::Export,
                &sig,
            )
            .map_err(CompileError::internal)?;
        let glue = match self.mono.shim(&shim) {
            Does::Drop(Some(_)) => Some(self.glue(ret)?),
            _ => None,
        };
        self.define_drop(id, sig, glue)?;
        Ok(id)
    }

    /// A task's code, for closure type `c` ([`moddil_rt::TaskFn`]): its body, given the
    /// captures and the argument (a scope's borrow, for a scope's body), its result written to
    /// `out` and an error to `err`.
    pub(super) fn task_tramp(&mut self, c: &ClosureTy) -> Result<FuncId, CompileError> {
        let key = Ty::Closure(Arc::new(c.clone()));
        let shim = Shim::Task(key.clone());
        if let Some(f) = self.made.shim(&shim) {
            return Ok(f);
        }
        let ptr = self.module.target_config().pointer_type();
        let sig = self.status_sig(&[ptr, types::I64, ptr, ptr]);
        // Named after its closure's body, which is declared first.
        let (body, params, ret) = self.declare_once(c)?;
        let name = shim.symbol(self.items, self.declared.names());
        let id = self
            .module
            .declare_function(&name, Linkage::Local, &sig)
            .map_err(|e| CompileError::internal(format!("{name}: {e}")))?;
        self.made.add_shim(shim, id);
        let arg_pass = self.pass(&params[1])?;
        let pass = self.pass(&ret)?;
        // A child task's captures, moved to it, take their `Rc`s' bias as it starts
        // (`rc.task.2`).
        // And a channel's end among them is the task's from then on, and its spawner's no
        // more.
        let rebias = self.rebias_glue(&key)?;
        // A spawned task is a span a tracer is told of (`obs.span.5`): the prelude's
        // `__task_begin` before its closure, and `__task_end` after, however it returned.
        let told = if c.params.is_empty() {
            let items = self.items;
            match (
                moddil_mir::Helper::TaskBegin.func(items),
                moddil_mir::Helper::TaskEnd.func(items),
            ) {
                (Some(begin), Some(end)) => {
                    Some((self.declare_fn(begin, &[])?.0, self.declare_fn(end, &[])?.0))
                }
                _ => None,
            }
        } else {
            None
        };
        self.define_fn(id, sig, Returns::Caught, |this, b| {
            let ps = entry_block(b);
            let (captures, arg, out, err) = (ps[0], ps[1], ps[2], ps[3]);
            let entered = this.enter(b);
            if let Some(g) = rebias {
                let f = this.module.declare_func_in_func(g, b.func);
                // Claiming a bias only stores.
                b.ins().call(f, &[captures]);
            }
            let mut vals = vec![captures];
            match arg_pass {
                Pass::Nothing => {}
                // A word, or anything narrower, in the 64 bits of the spec's argument.
                Pass::Scalar(t) if t != Scalar::I64 => {
                    vals.push(b.ins().ireduce(clif(t), arg));
                }
                Pass::Words(ts) if ts.len() == 1 && ts[0] != Scalar::I64 => {
                    vals.push(b.ins().ireduce(clif(ts[0]), arg));
                }
                Pass::Scalar(_) => vals.push(arg),
                Pass::Words(ts) if ts == [Scalar::I64] => vals.push(arg),
                _ => return Err(CompileError::unsupported("a task's argument")),
            }
            if let Some((begin, _)) = told {
                let f = this.module.declare_func_in_func(begin, b.func);
                b.ins().call(f, &[]);
            }
            let f = this.module.declare_func_in_func(body, b.func);
            let fails = this.returns_status(body);
            let status = call_into(b, f, vals, &pass, out, err, fails);
            if let Some((_, end)) = told {
                let f = this.module.declare_func_in_func(end, b.func);
                b.ins().call(f, &[]);
            }
            entered.leave(b);
            b.ins().return_(&[status]);
            Ok(id)
        })
    }

    /// `fn(*mut T) -> i8` in the platform's C convention, for the runtime: `ty`'s drop glue.
    pub(super) fn c_drop(&mut self, ty: &Ty) -> Result<FuncId, CompileError> {
        let shim = Shim::Drop(ty.clone());
        if let Some(f) = self.made.shim(&shim) {
            return Ok(f);
        }
        let ptr = self.module.target_config().pointer_type();
        let sig = self.status_sig(&[ptr]);
        // Named after the type's glue, which is declared first.
        let glue = self.glue(ty)?;
        let name = shim.symbol(self.items, self.declared.names());
        let id = self
            .module
            .declare_function(&name, Linkage::Local, &sig)
            .map_err(|e| CompileError::internal(format!("{name}: {e}")))?;
        self.made.add_shim(shim, id);
        self.define_drop(id, sig, Some(glue))?;
        Ok(id)
    }

    /// Defines function `id`, a `fn(*mut T) -> i8` of signature `sig`, as a call of drop glue
    /// `glue` on the value its parameter points to: its status, or 0 for a value with nothing
    /// to drop.
    fn define_drop(
        &mut self,
        id: FuncId,
        sig: Signature,
        glue: Option<FuncId>,
    ) -> Result<(), CompileError> {
        let ptr = self.module.target_config().pointer_type();
        self.define_fn(id, sig, Returns::Caught, |this, b| {
            let at = entry_block(b)[0];
            let status = match glue {
                Some(g) => {
                    let f = this.module.declare_func_in_func(g, b.func);
                    // Glue cannot fail: its status is an exception's, or 0.
                    let entered = this.enter(b);
                    let status = call_caught(b, f, &[at], ptr, false)[0];
                    entered.leave(b);
                    status
                }
                None => b.ins().iconst(types::I8, 0),
            };
            b.ins().return_(&[status]);
            Ok(())
        })
    }
}
