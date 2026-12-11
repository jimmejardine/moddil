//! Vtables: a type's for a trait (its methods and supertraits in order), an error set's, and
//! the thunks an anonymous impl's methods are called through.

use std::collections::HashSet;
use std::sync::Arc;

use cranelift_codegen::ir::{self, InstBuilder, types};
use cranelift_module::{DataDescription, DataId, FuncId, Module};
use moddil_sema::{Item, ItemTree, Solver, TraitRef, Ty};

use super::abi::{Pass, load_pass, pass_of};
use super::{Compiler, VTABLE_HEADER};
use crate::layout::Shape;

impl<M: Module> Compiler<'_, M> {
    /// The methods of `tr` and its supertraits, in vtable order, each with the trait (with
    /// `Self` as `self_ty`) it is declared in: each supertrait's first, depth first, then the
    /// trait's own. So the vtable of a trait starts with the methods of its first supertrait;
    /// its supertraits' own vtables follow the methods ([`Compiler::dyn_supertraits`]).
    pub(super) fn dyn_methods(&self, self_ty: &Ty, tr: &TraitRef) -> Vec<(u32, TraitRef)> {
        let mut out = Vec::new();
        self.methods_into(self_ty, tr, &mut out, &mut HashSet::new());
        out
    }

    /// The supertraits of `tr`, every level, in the order [`Compiler::dyn_methods`] meets them
    /// (with `Self` as `self_ty`): after a vtable's methods, a word for each is the address of
    /// the type's vtable for that supertrait, which a `dyn` borrow of `tr` becomes when it is
    /// used as one of that supertrait (`type.dyn.coerce.1`).
    pub(super) fn dyn_supertraits(&self, self_ty: &Ty, tr: &TraitRef) -> Vec<TraitRef> {
        fn walk(
            items: &ItemTree,
            self_ty: &Ty,
            tr: &TraitRef,
            out: &mut Vec<TraitRef>,
            seen: &mut HashSet<u32>,
        ) {
            if !seen.insert(tr.trait_) {
                return;
            }
            let mut args = vec![self_ty.clone()];
            args.extend(tr.args.iter().cloned());
            for sup in &items.traits[tr.trait_ as usize].supertraits {
                let sup = sup.subst(&args);
                walk(items, self_ty, &sup, out, seen);
                if !out.contains(&sup) {
                    out.push(sup);
                }
            }
        }
        let mut out = Vec::new();
        walk(self.items, self_ty, tr, &mut out, &mut HashSet::new());
        out
    }

    fn methods_into(
        &self,
        self_ty: &Ty,
        tr: &TraitRef,
        out: &mut Vec<(u32, TraitRef)>,
        seen: &mut HashSet<u32>,
    ) {
        if !seen.insert(tr.trait_) {
            return;
        }
        let def = &self.items.traits[tr.trait_ as usize];
        let mut args = vec![self_ty.clone()];
        args.extend(tr.args.iter().cloned());
        for sup in &def.supertraits {
            self.methods_into(self_ty, &sup.subst(&args), out, seen);
        }
        for &m in &def.methods {
            out.push((m, tr.clone()));
        }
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
        let error = self.items.lang("Error").ok_or("the prelude's `Error`")?;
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
        let closure_body = match ty {
            Ty::Closure(c) => Some(self.declare_closure(c)?.0),
            _ => None,
        };
        for (k, (m, t)) in methods.iter().enumerate() {
            let at = w * (VTABLE_HEADER + k) as u32;
            if let Some(fid) = closure_body {
                let fref = self.module.declare_func_in_data(fid, &mut desc);
                desc.write_function_addr(at, fref);
                continue;
            }
            // An anonymous impl's: each method it defines, through a thunk, or the trait's
            // default for it.
            if let Ty::Anon(a) = ty {
                let fid = match a.methods.iter().position(|(f, _)| f == m) {
                    Some(j) => Some(self.anon_thunk(ty, j)?),
                    None if self.items.fns[*m as usize].has_body => {
                        let mut args = vec![ty.clone()];
                        args.extend(t.args.iter().cloned());
                        Some(self.declare_fn(*m, &args)?.0)
                    }
                    None => None,
                };
                if let Some(fid) = fid {
                    let fref = self.module.declare_func_in_data(fid, &mut desc);
                    desc.write_function_addr(at, fref);
                }
                continue;
            }
            let sig = &self.items.fns[*m as usize];
            // Only a method that takes `self` by borrow, with no type parameters of its own, is
            // called through a `dyn` borrow.
            if sig.generics.params.len() > sig.generics.parent as usize {
                continue;
            }
            let Some((f, parent)) = Solver::new(self.items, &[]).impl_method(*m, ty, t) else {
                continue;
            };
            let fsig = &self.items.fns[f as usize];
            if fsig.intrinsic || !fsig.has_body {
                continue;
            }
            let body = self.mir(Item::Fn(f))?;
            if body.arg_count == 0 || !matches!(body.locals[1].ty, Ty::Ref(..)) {
                continue;
            }
            let (fid, ..) = self.declare_fn(f, &parent)?;
            let fref = self.module.declare_func_in_data(fid, &mut desc);
            desc.write_function_addr(at, fref);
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
        self.define_fn(id, sig, |this, b| {
            let block = b.create_block();
            b.append_block_params_for_function_params(block);
            b.switch_to_block(block);
            let ps = b.block_params(block).to_vec();
            let flags = ir::MemFlagsData::trusted();
            // Its captures are the impl's value (`expr.anon-impl.2`).
            let captures = ps[0];
            // The arguments, as the tuple the closure takes.
            let slot = b.create_sized_stack_slot(ir::StackSlotData::new(
                ir::StackSlotKind::ExplicitSlot,
                tl.size.max(1),
                4,
            ));
            let ptr = this.module.target_config().pointer_type();
            let tuple = b.ins().stack_addr(ptr, slot, 0);
            let mut i = 1;
            for (e, (pass, size)) in elem_passes.iter().zip(&elem_sizes).enumerate() {
                let at = toffs.get(e).copied().unwrap_or(0) as i32;
                match pass {
                    Pass::Nothing => {}
                    Pass::Scalar(_) => {
                        b.ins().store(flags, ps[i], tuple, at);
                        i += 1;
                    }
                    Pass::Words(ts) => {
                        let mut o = at;
                        for t in ts {
                            b.ins().store(flags, ps[i], tuple, o);
                            o += t.bytes() as i32;
                            i += 1;
                        }
                    }
                    Pass::Indirect => {
                        let src = ps[i];
                        let mut o = 0;
                        while o < *size as i32 {
                            let v = b.ins().load(types::I8, flags, src, o);
                            b.ins().store(flags, v, tuple, at + o);
                            o += 1;
                        }
                        i += 1;
                    }
                }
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
