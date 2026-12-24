//! Vtables: a type's for a trait (its methods and supertraits in order) and an error set's,
//! as `moddil-mir` describes them.

use std::collections::HashMap;

use cranelift_codegen::ir::{self, InstBuilder};
use cranelift_module::{DataId, FuncId};
use moddil_mir::{Code, DataRef, Slot};
use moddil_sema::{Item, TraitRef, Ty};

use super::Compiler;
use super::abi::entry_block;
use super::data::{self, Addr};
use crate::backend::{Returns, Target};

impl<M: Target> Compiler<'_, M> {
    /// The methods of `tr` and its supertraits, in vtable order
    /// ([`moddil_layout::vtable::methods`]).
    pub(super) fn dyn_methods(&self, self_ty: &Ty, tr: &TraitRef) -> Vec<(u32, TraitRef)> {
        moddil_layout::vtable::methods(self.items, self_ty, tr)
    }

    /// The supertraits of `tr`, every level, in the order their vtables follow a vtable's
    /// methods ([`moddil_layout::vtable::supertraits`]).
    pub(super) fn dyn_supertraits(&self, self_ty: &Ty, tr: &TraitRef) -> Vec<TraitRef> {
        moddil_layout::vtable::supertraits(self.items, self_ty, tr)
    }

    /// The `Error` vtables of the members of error set (or error type) `errors`, as the runtime
    /// finds a suppressed error's by its id (`err.suppressed.1`; `moddil-mir`'s
    /// [`moddil_mir::Mono::error_vtables`]).
    pub(super) fn error_vtables(&mut self, errors: &Ty) -> Result<DataId, String> {
        let table = self
            .mono
            .error_vtables(errors, self.layouts.word_bytes())
            .ok_or("the prelude's `Error`")?;
        let id = data::declare(&mut self.module, None, false)?;
        let table = table.map(|of| self.addr_of(of))?;
        data::define(&mut self.module, id, &table)?;
        Ok(id)
    }

    /// The vtable of `ty` for `tr`, as `moddil-mir` describes it
    /// ([`moddil_mir::Mono::vtable`]): declared, with what its words are the addresses of,
    /// the first time it is asked for. Its number is its place in [`Compiled::dyn_types`].
    pub(super) fn vtable(&mut self, ty: &Ty, tr: &TraitRef) -> Result<DataId, String> {
        let key = (ty.clone(), tr.clone());
        if let Some(d) = self.vtables.get(&key) {
            return Ok(*d);
        }
        // Declared (and kept) before it is filled, so that a supertrait's vtable naming it
        // cannot loop.
        let id = data::declare(&mut self.module, None, false)?;
        self.vtables.insert(key, id);
        let n = self.dyn_types.len() as u64;
        self.dyn_types.push(ty.clone());
        // A slot's code returns a status if a call through the slot expects one
        // ([`Compiler::slot_fails`]). A method that does otherwise (one that cannot fail, of a
        // trait's method declared to) is there through a thunk.
        let mut through = HashMap::new();
        let methods = self.dyn_methods(ty, tr);
        for ((m, _), slot) in methods.iter().zip(self.mono.slots(ty, tr)) {
            if let Slot::Method(instance) | Slot::Closure(instance) = slot {
                let fails = self.slot_fails(*m);
                let (f, params, ret) = self.declare(&instance)?;
                if self.returns_status(f) != fails {
                    let closure = matches!(instance.item, Item::Closure(..));
                    let thunk = self.status_thunk(f, &params, &ret, closure, fails)?;
                    through.insert(instance, thunk);
                }
            }
        }
        let l = self.layouts.of(ty)?;
        let table = self
            .mono
            .vtable(ty, tr, n, &l, self.layouts.word_bytes())
            .map(|of| match of {
                DataRef::Code(Code::Item(instance)) if through.contains_key(&instance) => {
                    Ok(Addr::Func(through[&instance]))
                }
                of => self.addr_of(of),
            })?;
        data::define(&mut self.module, id, &table)?;
        Ok(id)
    }

    /// What a datum's word is the address of, declared in the module.
    fn addr_of(&mut self, of: DataRef) -> Result<Addr, String> {
        Ok(match of {
            DataRef::Vtable(ty, tr) => Addr::Data(self.vtable(&ty, &tr)?),
            DataRef::Code(Code::Item(instance)) => Addr::Func(self.declare(&instance)?.0),
            DataRef::Code(Code::Drop(ty)) => Addr::Func(self.glue(&ty)?),
            DataRef::Code(code @ Code::Rebias(_)) => Addr::Func(self.glue_fn(&code)?),
            // An anonymous impl's own method, through its thunk: a body like any other.
            DataRef::Code(code @ Code::AnonThunk(..)) => Addr::Func(self.declare_body(&code)?.0),
        })
    }

    /// Function `f` (of `params` giving a `ret`) as a vtable's slot calls it, where the two do
    /// not agree on a status: with one and the error's place if `fails`, which `f` has not
    /// (it returns 0); without, if not, for an `f` that has them and never fails.
    fn status_thunk(
        &mut self,
        f: FuncId,
        params: &[Ty],
        ret: &Ty,
        closure: bool,
        fails: bool,
    ) -> Result<FuncId, String> {
        let sig = self.signature(params, ret, closure, fails)?;
        let id = self
            .module
            .declare_anonymous_function(&sig)
            .map_err(|e| e.to_string())?;
        self.define_fn(id, sig, Returns::Moddil, |this, b| {
            let mut vals = entry_block(b);
            if fails {
                vals.pop();
            } else {
                let ptr = this.module.target_config().pointer_type();
                vals.push(b.ins().iconst(ptr, 0));
            }
            let f = this.module.declare_func_in_func(f, b.func);
            let call = b.ins().call(f, &vals);
            let mut results = b.inst_results(call).to_vec();
            if fails {
                results.insert(0, b.ins().iconst(ir::types::I8, 0));
            } else {
                results.remove(0);
            }
            b.ins().return_(&results);
            Ok(id)
        })
    }
}
