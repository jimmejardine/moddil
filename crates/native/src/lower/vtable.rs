//! Vtables: a type's for a trait (its methods and supertraits in order), an error set's, and
//! the thunks an anonymous impl's methods are called through.

use cranelift_codegen::ir::InstBuilder;
use cranelift_module::{DataId, FuncId};
use moddil_mir::{Code, DataRef};
use moddil_sema::{TraitRef, Ty};

use super::Compiler;
use super::abi::{copy_bytes, entry_block, load_pass, stack_slot, store_pass};
use super::data::{self, Addr};
use crate::backend::{Returns, Target};
use moddil_layout::{Pass, Shape, pass_of};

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
            // An anonymous impl's own method, through a thunk.
            DataRef::AnonThunk(ty, k) => Addr::Func(self.anon_thunk(&ty, k)?),
        })
    }

    /// A trait method's code for method `k` of anonymous impl type `anon`, as a vtable calls it:
    /// given `self` and the method's other arguments, it calls the method's closure with its
    /// captures (`self`'s field) and the arguments as a tuple.
    fn anon_thunk(&mut self, anon: &Ty, k: usize) -> Result<FuncId, String> {
        let Ty::Anon(a) = anon else {
            return Err("an anonymous impl".to_string());
        };
        let Ty::Closure(c) = a.methods[k].1.clone() else {
            return Err("an anonymous impl's method".to_string());
        };
        let (body, cparams, ret) = self.declare_closure(&c)?;
        let elems: Vec<Ty> = match &cparams[1] {
            Ty::Tuple(ts) => ts.to_vec(),
            Ty::Unit => Vec::new(),
            t => vec![t.clone()],
        };
        // `&self` or `&mut self`, as the trait's method takes it: a pointer either way.
        let m = self.items.fns[a.methods[k].0 as usize].self_kind
            == Some(moddil_sema::SelfKind::RefMut);
        let mut params = vec![Ty::reference(m, anon.clone())];
        params.extend(elems.iter().cloned());
        let sig = self.signature(&params, &ret, false)?;
        let id = self
            .module
            .declare_anonymous_function(&sig)
            .map_err(|e| e.to_string())?;
        let tl = self.layouts.of(&cparams[1])?;
        let toffs: Vec<u32> = match &tl.shape {
            Shape::Fields(fs) => fs.iter().map(|(o, _)| *o).collect(),
            _ => Vec::new(),
        };
        let tuple_pass = pass_of(&tl);
        let ret_pass = self.pass(&ret)?;
        let elem_passes: Vec<Pass> = elems
            .iter()
            .map(|t| self.pass(t))
            .collect::<Result<_, _>>()?;
        let elem_sizes: Vec<u32> = elems
            .iter()
            .map(|t| self.layouts.of(t).map(|l| l.size))
            .collect::<Result<_, _>>()?;
        self.define_fn(id, sig, Returns::Status, |this, b| {
            let ps = entry_block(b);
            // Its captures are the impl's value (`expr.anon-impl.2`).
            let captures = ps[0];
            // The arguments, as the tuple the closure takes.
            let ptr = this.module.target_config().pointer_type();
            let tuple = stack_slot(b, tl.size, 16, ptr);
            let mut i = 1;
            for (e, (pass, size)) in elem_passes.iter().zip(&elem_sizes).enumerate() {
                let at = toffs.get(e).copied().unwrap_or(0);
                let to = b.ins().iadd_imm_s(tuple, i64::from(at));
                let n = match pass {
                    Pass::Nothing => 0,
                    Pass::Scalar(_) => 1,
                    Pass::Words(ts) => ts.len(),
                    Pass::Indirect => {
                        copy_bytes(b, to, ps[i], *size);
                        1
                    }
                };
                store_pass(b, pass, &ps[i..i + n], to);
                i += n;
            }
            let mut vals = vec![captures];
            vals.extend(load_pass(b, &tuple_pass, tuple));
            // The result's place (if the caller gives one), then the error's: as the caller gave.
            if ret_pass == Pass::Indirect {
                vals.push(ps[ps.len() - 2]);
            }
            vals.push(ps[ps.len() - 1]);
            let f = this.module.declare_func_in_func(body, b.func);
            let call = b.ins().call(f, &vals);
            let results = b.inst_results(call).to_vec();
            b.ins().return_(&results);
            Ok(id)
        })
    }
}
