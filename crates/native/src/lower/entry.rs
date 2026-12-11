//! The functions the host and the runtime call, in the platform's C convention: an entry
//! point's trampoline and the drop of its result, a task's code, and a type's drop glue for the
//! runtime.

use std::sync::Arc;

use cranelift_codegen::ir::{self, AbiParam, InstBuilder, types};
use cranelift_module::{FuncId, Linkage, Module};
use moddil_sema::{ClosureTy, Solver, Ty};

use super::Compiler;
use super::abi::{Pass, store_pass};

/// The name an entry's function `base` is exported as: as it is for the first entry, and with
/// the entry's number after it for the others.
fn entry_name(base: &str, k: usize) -> String {
    if k == 0 {
        base.to_string()
    } else {
        format!("{base}_{k}")
    }
}

impl<M: Module> Compiler<'_, M> {
    /// `fn(out: *mut u8, err: *mut u8) -> i8`, in the platform's C convention: calls `target`,
    /// storing its result's bytes at `out`, or its error at `err`.
    pub(super) fn trampoline(
        &mut self,
        target: FuncId,
        params: &[Ty],
        ret: &Ty,
        k: usize,
    ) -> Result<FuncId, String> {
        let ptr = self.module.target_config().pointer_type();
        let mut sig = self.module.make_signature();
        sig.params.push(AbiParam::new(ptr));
        sig.params.push(AbiParam::new(ptr));
        sig.returns.push(AbiParam::new(types::I8));
        let id = self
            .module
            .declare_function(&entry_name("moddil_entry", k), Linkage::Export, &sig)
            .map_err(|e| e.to_string())?;
        let pass = self.pass(ret)?;
        self.define_fn(id, sig, |this, b| {
            let block = b.create_block();
            b.append_block_params_for_function_params(block);
            b.switch_to_block(block);
            let out = b.block_params(block)[0];
            let err = b.block_params(block)[1];
            let f = this.module.declare_func_in_func(target, b.func);
            // Each parameter (a root capability) zero.
            let mut vals = Vec::new();
            for p in params {
                let ts = match this.pass(p)? {
                    Pass::Nothing => Vec::new(),
                    Pass::Scalar(t) => vec![t],
                    Pass::Words(ts) => ts,
                    Pass::Indirect => {
                        let l = this.layouts.of(p)?;
                        let slot = b.create_sized_stack_slot(ir::StackSlotData::new(
                            ir::StackSlotKind::ExplicitSlot,
                            l.size.max(1),
                            3,
                        ));
                        let a = b.ins().stack_addr(ptr, slot, 0);
                        let zero = b.ins().iconst(types::I8, 0);
                        for k in 0..l.size {
                            b.ins()
                                .store(ir::MemFlagsData::trusted(), zero, a, k as i32);
                        }
                        vals.push(a);
                        continue;
                    }
                };
                for t in ts {
                    vals.push(match t {
                        types::F32 => b.ins().f32const(0.0),
                        types::F64 => b.ins().f64const(0.0),
                        t => b.ins().iconst(t, 0),
                    });
                }
            }
            if pass == Pass::Indirect {
                vals.push(out);
            }
            vals.push(err);
            let call = b.ins().call(f, &vals);
            let results = b.inst_results(call).to_vec();
            store_pass(b, &pass, &results[1..], out);
            b.ins().return_(&[results[0]]);
            Ok(id)
        })
    }

    /// `fn(out: *mut u8) -> i8`, in the platform's C convention: drops the entry's result, of
    /// type `ret`, at `out`.
    pub(super) fn drop_result(&mut self, ret: &Ty, k: usize) -> Result<FuncId, String> {
        let ptr = self.module.target_config().pointer_type();
        let mut sig = self.module.make_signature();
        sig.params.push(AbiParam::new(ptr));
        sig.returns.push(AbiParam::new(types::I8));
        let id = self
            .module
            .declare_function(&entry_name("moddil_drop_result", k), Linkage::Export, &sig)
            .map_err(|e| e.to_string())?;
        let needs = Solver::new(self.items, &[]).needs_drop(ret);
        let glue = if needs { Some(self.glue(ret)?) } else { None };
        self.define_fn(id, sig, |this, b| {
            let block = b.create_block();
            b.append_block_params_for_function_params(block);
            b.switch_to_block(block);
            let out = b.block_params(block)[0];
            let status = match glue {
                Some(g) => {
                    let f = this.module.declare_func_in_func(g, b.func);
                    let null = b.ins().iconst(ptr, 0);
                    let call = b.ins().call(f, &[out, null]);
                    b.inst_results(call)[0]
                }
                None => b.ins().iconst(types::I8, 0),
            };
            b.ins().return_(&[status]);
            Ok(id)
        })
    }

    /// A task's code, for closure type `c` ([`moddil_rt::TaskFn`]): its body, given the
    /// captures and the argument (a scope's borrow, for a scope's body), its result written to
    /// `out` and an error to `err`.
    pub(super) fn task_tramp(&mut self, c: &ClosureTy) -> Result<FuncId, String> {
        let key = Ty::Closure(Arc::new(c.clone()));
        if let Some(f) = self.tramps.get(&key) {
            return Ok(*f);
        }
        let ptr = self.module.target_config().pointer_type();
        let mut sig = self.module.make_signature();
        for t in [ptr, types::I64, ptr, ptr] {
            sig.params.push(AbiParam::new(t));
        }
        sig.returns.push(AbiParam::new(types::I8));
        let id = self
            .module
            .declare_anonymous_function(&sig)
            .map_err(|e| e.to_string())?;
        self.tramps.insert(key, id);
        let (body, params, ret) = self.declare_closure(c)?;
        let arg_pass = self.pass(&params[1])?;
        let pass = self.pass(&ret)?;
        self.define_fn(id, sig, |this, b| {
            let block = b.create_block();
            b.append_block_params_for_function_params(block);
            b.switch_to_block(block);
            let ps = b.block_params(block).to_vec();
            let (captures, arg, out, err) = (ps[0], ps[1], ps[2], ps[3]);
            let mut vals = vec![captures];
            match arg_pass {
                Pass::Nothing => {}
                // A word, or anything narrower, in the 64 bits of the spec's argument.
                Pass::Scalar(t) if t != types::I64 => vals.push(b.ins().ireduce(t, arg)),
                Pass::Words(ts) if ts.len() == 1 && ts[0] != types::I64 => {
                    vals.push(b.ins().ireduce(ts[0], arg));
                }
                Pass::Scalar(_) => vals.push(arg),
                Pass::Words(ts) if ts == [types::I64] => vals.push(arg),
                _ => return Err("a task's argument".to_string()),
            }
            if pass == Pass::Indirect {
                vals.push(out);
            }
            vals.push(err);
            let f = this.module.declare_func_in_func(body, b.func);
            let call = b.ins().call(f, &vals);
            let results = b.inst_results(call).to_vec();
            store_pass(b, &pass, &results[1..], out);
            b.ins().return_(&[results[0]]);
            Ok(id)
        })
    }

    /// `fn(*mut T) -> i8` in the platform's C convention, for the runtime: `ty`'s drop glue.
    pub(super) fn c_drop(&mut self, ty: &Ty) -> Result<FuncId, String> {
        if let Some(f) = self.c_drops.get(ty) {
            return Ok(*f);
        }
        let ptr = self.module.target_config().pointer_type();
        let mut sig = self.module.make_signature();
        sig.params.push(AbiParam::new(ptr));
        sig.returns.push(AbiParam::new(types::I8));
        let id = self
            .module
            .declare_anonymous_function(&sig)
            .map_err(|e| e.to_string())?;
        self.c_drops.insert(ty.clone(), id);
        let glue = self.glue(ty)?;
        self.define_fn(id, sig, |this, b| {
            let block = b.create_block();
            b.append_block_params_for_function_params(block);
            b.switch_to_block(block);
            let at = b.block_params(block)[0];
            let f = this.module.declare_func_in_func(glue, b.func);
            let null = b.ins().iconst(ptr, 0);
            let call = b.ins().call(f, &[at, null]);
            let status = b.inst_results(call)[0];
            b.ins().return_(&[status]);
            Ok(id)
        })
    }
}
