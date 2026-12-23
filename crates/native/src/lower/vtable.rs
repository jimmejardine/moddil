//! Vtables: a type's for a trait (its methods and supertraits in order), an error set's, and
//! the thunks an anonymous impl's methods are called through.

use moddil_sema::Lang;
use std::sync::Arc;

use cranelift_codegen::ir::InstBuilder;
use cranelift_module::{DataDescription, DataId, FuncId};
use moddil_mir::Slot;
use moddil_sema::{TraitRef, Ty};

use super::abi::{copy_bytes, entry_block, load_pass, stack_slot, store_pass};
use super::{Compiler, VTABLE_HEADER};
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

    /// The vtable of `ty` for `tr`: a header of [`VTABLE_HEADER`] words (its number in
    /// [`Compiled::dyn_types`], its drop glue, its size and its alignment), then each method's
    /// address (null for one a `dyn` borrow cannot call), then the address of `ty`'s vtable for
    /// each supertrait ([`Compiler::dyn_supertraits`]). A closure's methods (`call`,
    /// `call_mut`, `call_once`) are all its body.
    /// The `Error` vtables of the members of error set (or error type) `errors`, as the runtime
    /// finds a suppressed error's by its id (`err.suppressed.1`): the count, then each member's
    /// id and its vtable's address, a word each.
    pub(super) fn error_vtables(&mut self, errors: &Ty) -> Result<DataId, String> {
        let members = errors.members();
        let error = self
            .items
            .lang(Lang::Error)
            .ok_or("the prelude's `Error`")?;
        let tr = TraitRef {
            trait_: error,
            name: "Error".into(),
            args: Arc::from([]),
        };
        let id = self
            .module
            .declare_anonymous_data(false, false)
            .map_err(|e| e.to_string())?;
        let w = self.layouts.word_bytes();
        let mut bytes = Vec::new();
        bytes.extend(&(members.len() as u64).to_le_bytes()[..w as usize]);
        for m in &members {
            bytes.extend(&u64::from(m.adt().unwrap_or(u32::MAX)).to_le_bytes()[..w as usize]);
            bytes.extend(&0u64.to_le_bytes()[..w as usize]);
        }
        let mut desc = DataDescription::new();
        // Words, read as such.
        desc.set_align(u64::from(w));
        desc.define(bytes.into_boxed_slice());
        for (k, m) in members.iter().enumerate() {
            let vt = self.vtable(m, &tr)?;
            let vref = self.module.declare_data_in_data(vt, &mut desc);
            desc.write_data_addr(w * (2 + 2 * k as u32), vref, 0);
        }
        self.module
            .define_data(id, &desc)
            .map_err(|e| e.to_string())?;
        Ok(id)
    }

    pub(super) fn vtable(&mut self, ty: &Ty, tr: &TraitRef) -> Result<DataId, String> {
        let key = (ty.clone(), tr.clone());
        if let Some(d) = self.vtables.get(&key) {
            return Ok(*d);
        }
        let methods = self.dyn_methods(ty, tr);
        let supers = self.dyn_supertraits(ty, tr);
        let id = self
            .module
            .declare_anonymous_data(false, false)
            .map_err(|e| e.to_string())?;
        self.vtables.insert(key, id);
        let mut desc = DataDescription::new();
        // Words, read as such.
        desc.set_align(u64::from(self.layouts.word_bytes()));
        let n = self.dyn_types.len() as u64;
        self.dyn_types.push(ty.clone());
        let l = self.layouts.of(ty)?;
        // Each entry a word.
        let w = self.layouts.word_bytes();
        let mut bytes = Vec::new();
        for v in [n, 0, u64::from(l.size), u64::from(l.align)] {
            bytes.extend(&v.to_le_bytes()[..w as usize]);
        }
        bytes.resize(
            w as usize * (VTABLE_HEADER + methods.len() + supers.len()),
            0,
        );
        desc.define(bytes.into_boxed_slice());
        // The supertraits' vtables, for a `dyn` borrow used as one of them. Each is declared
        // (and cached) before it is filled, so building them cannot loop.
        for (k, sup) in supers.iter().enumerate() {
            let vt = self.vtable(ty, sup)?;
            let vref = self.module.declare_data_in_data(vt, &mut desc);
            let at = w * (VTABLE_HEADER + methods.len() + k) as u32;
            desc.write_data_addr(at, vref, 0);
        }
        let glue = self.glue(ty)?;
        let gref = self.module.declare_func_in_data(glue, &mut desc);
        desc.write_function_addr(w, gref);
        for (k, slot) in self.mono.slots(ty, tr).into_iter().enumerate() {
            let fid = match slot {
                Slot::None => continue,
                Slot::Method(instance) | Slot::Closure(instance) => self.declare(&instance)?.0,
                // An anonymous impl's own method, through a thunk.
                Slot::AnonMethod(j, _) => self.anon_thunk(ty, j)?,
            };
            let fref = self.module.declare_func_in_data(fid, &mut desc);
            desc.write_function_addr(w * (VTABLE_HEADER + k) as u32, fref);
        }
        self.module
            .define_data(id, &desc)
            .map_err(|e| e.to_string())?;
        Ok(id)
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
