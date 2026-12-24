//! Vtables: a type's for a trait (its methods and supertraits in order) and an error set's,
//! as `moddil-mir` describes them.

use cranelift_module::DataId;
use moddil_mir::{Code, DataRef};
use moddil_sema::{TraitRef, Ty};

use super::Compiler;
use super::data::{self, Addr};
use crate::backend::Target;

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
        let l = self.layouts.of(ty)?;
        let table = self
            .mono
            .vtable(ty, tr, n, &l, self.layouts.word_bytes())
            .map(|of| self.addr_of(of))?;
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
}
