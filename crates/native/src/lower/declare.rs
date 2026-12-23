//! What the compiler declares the first time it is needed: a function's or a closure's
//! instance (queued to be compiled), a text's data; and what it asks of an item: its MIR, the
//! errors it raises, a type made concrete, a prelude type by name.

use moddil_sema::Lang;
use std::sync::Arc;

use cranelift_module::{DataDescription, DataId, FuncId};
use moddil_mir::{Body, Operand, Terminator};
use moddil_sema::{ClosureTy, Item, Owner, Solver, Ty};

use super::Compiler;
use crate::backend::Target;

impl<M: Target> Compiler<'_, M> {
    /// The types of the errors `item`'s body raises with `fail`.
    pub(super) fn errors_of(&self, item: Item) -> Result<Vec<Ty>, String> {
        let body = self.mir(item)?;
        let mut out = Vec::new();
        for bb in &body.blocks {
            if let Terminator::Fail(Operand::Move(p) | Operand::Copy(p)) = &bb.terminator
                && p.projection.is_empty()
            {
                match self.concrete(&body.locals[p.local.index()].ty, &[]) {
                    Ty::Errors(ms) => out.extend(ms.iter().cloned()),
                    t => out.push(t),
                }
            }
        }
        Ok(out)
    }

    /// Which built-in function `f` is.
    pub(super) fn intrinsic_of(&self, f: u32) -> Result<moddil_mir::Intrinsic, String> {
        moddil_mir::intrinsic(self.items, f).ok_or_else(|| {
            format!(
                "the built-in function `{}`",
                self.items.fns[f as usize].name
            )
        })
    }

    pub(super) fn declare_item(
        &mut self,
        name: &str,
        params: &[Ty],
        ret: &Ty,
        closure: bool,
    ) -> Result<FuncId, String> {
        let sig = self.signature(params, ret, closure)?;
        self.module
            .declare_anonymous_function(&sig)
            .map_err(|e| format!("{name}: {e}"))
    }

    /// `ty` with the type arguments `targs` for its parameters, its associated types resolved,
    /// and each refined type as its base (a refinement is checked, not represented).
    pub(super) fn concrete(&self, ty: &Ty, targs: &[Ty]) -> Ty {
        let t = Solver::new(self.items, &[]).deep(&ty.subst(targs));
        // A trait's method's `impl Trait` result, as the impl for its `Self` gives it
        // (`type.impl.ret.3`).
        if t.any(&|x| matches!(x, Ty::Opaque(_))) {
            return moddil_sema::reveal(self.db, self.program, &t);
        }
        t
    }

    /// Function `f` with type arguments `targs`: declared (and queued to be compiled) the first
    /// time it is named.
    pub(super) fn declare_fn(
        &mut self,
        f: u32,
        targs: &[Ty],
    ) -> Result<(FuncId, Vec<Ty>, Ty), String> {
        let sig = &self.items.fns[f as usize];
        if sig.intrinsic || !sig.has_body {
            return Err(format!("the built-in function `{}`", sig.name));
        }
        self.declare_inst(Item::Fn(f), targs)
    }

    /// The body of closure type `c`, declared (and queued) the first time it is called.
    pub(super) fn declare_closure(
        &mut self,
        c: &ClosureTy,
    ) -> Result<(FuncId, Vec<Ty>, Ty), String> {
        self.declare_inst(Item::closure(c.owner, c.expr), &c.args)
    }

    fn declare_inst(&mut self, item: Item, targs: &[Ty]) -> Result<(FuncId, Vec<Ty>, Ty), String> {
        let key = (item, targs.to_vec());
        if let Some(d) = self.fns.get(&key) {
            return Ok(d.clone());
        }
        let closure = matches!(item, Item::Closure(..));
        let body = self.mir(item)?;
        let name = body.name.clone();
        let params: Vec<Ty> = body.locals[1..=body.arg_count]
            .iter()
            .map(|l| self.concrete(&l.ty, targs))
            .collect();
        let ret = self.concrete(&body.locals[0].ty, targs);
        let id = self.declare_item(&name, &params, &ret, closure)?;
        self.fns
            .insert(key.clone(), (id, params.clone(), ret.clone()));
        self.queue.push(key);
        Ok((id, params, ret))
    }

    /// The data holding text `t`'s bytes.
    pub(super) fn text_data(&mut self, t: &str) -> Result<DataId, String> {
        if let Some(d) = self.strs.get(t) {
            return Ok(*d);
        }
        let id = self
            .module
            .declare_anonymous_data(false, false)
            .map_err(|e| e.to_string())?;
        let mut desc = DataDescription::new();
        // At least a byte, so that the text has an address of its own.
        let mut bytes = t.as_bytes().to_vec();
        bytes.push(0);
        desc.define(bytes.into_boxed_slice());
        self.module
            .define_data(id, &desc)
            .map_err(|e| e.to_string())?;
        self.strs.insert(t.to_string(), id);
        Ok(id)
    }

    pub(super) fn mir(&self, item: Item) -> Result<&Body, String> {
        let owner = Owner::new(self.db, self.program, item);
        moddil_mir::mir_for(self.db, owner, self.spec.target)
            .as_ref()
            .ok_or_else(|| "a program with errors".to_string())
    }

    /// The prelude's struct or enum `name`, as a type without arguments.
    pub(super) fn prelude_ty(&self, key: Lang) -> Result<Ty, String> {
        let name = key.name();
        let a = self
            .items
            .lang(key)
            .ok_or_else(|| format!("the prelude's `{name}`"))?;
        Ok(Ty::Adt(a, name.into(), Arc::from([])))
    }
}
