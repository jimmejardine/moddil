//! What the compiler declares the first time it is needed: a function's or a closure's
//! instance (queued to be compiled), a text's data; and what it asks of an item: its MIR, the
//! errors it raises, a type made concrete, a prelude type by name.

use moddil_sema::Lang;
use std::sync::Arc;

use cranelift_module::{DataDescription, DataId, FuncId, Linkage};
use moddil_mir::{Body, FnKind, Instance, Operand, Terminator};
use moddil_sema::{ClosureTy, Item, Ty};

use super::Compiler;
use crate::backend::Target;

impl<'db, M: Target> Compiler<'db, M> {
    /// The types of the errors `item`'s body raises with `fail`.
    pub(super) fn errors_of(&self, item: Item) -> Result<Vec<Ty>, String> {
        let body = self.mir(item)?;
        let mut out = Vec::new();
        for bb in &body.blocks {
            if let Terminator::Fail(Operand::Move(p) | Operand::Copy(p)) = &bb.terminator
                && p.projection.is_empty()
            {
                match self.mono.concrete(&body.locals[p.local.index()].ty, &[]) {
                    Ty::Errors(ms) => out.extend(ms.iter().cloned()),
                    t => out.push(t),
                }
            }
        }
        Ok(out)
    }

    /// A function of the lowering's own (drop glue), without a name.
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

    /// Function `f` with type arguments `targs`: declared (and queued to be compiled) the first
    /// time it is named.
    pub(super) fn declare_fn(
        &mut self,
        f: u32,
        targs: &[Ty],
    ) -> Result<(FuncId, Vec<Ty>, Ty), String> {
        if !matches!(self.mono.kind(f), FnKind::Body(_)) {
            return Err(format!(
                "the built-in function `{}`",
                self.items.fns[f as usize].name
            ));
        }
        self.declare(&Instance::new(Item::Fn(f), targs.to_vec()))
    }

    /// The body of closure type `c`, declared (and queued) the first time it is called.
    pub(super) fn declare_closure(
        &mut self,
        c: &ClosureTy,
    ) -> Result<(FuncId, Vec<Ty>, Ty), String> {
        self.declare(&Instance::closure(c))
    }

    /// Instance `inst`'s function, with its parameters' and result's types: declared (and
    /// queued to be compiled) the first time it is named.
    pub(super) fn declare(&mut self, inst: &Instance) -> Result<(FuncId, Vec<Ty>, Ty), String> {
        if let Some(i) = self.instances.index_of(inst) {
            return Ok(self.fns[i].clone());
        }
        let closure = matches!(inst.item, Item::Closure(..));
        let body = self.mir(inst.item)?;
        let params: Vec<Ty> = body.locals[1..=body.arg_count]
            .iter()
            .map(|l| self.mono.concrete(&l.ty, &inst.targs))
            .collect();
        let ret = self.mono.concrete(&body.locals[0].ty, &inst.targs);
        let sig = self.signature(&params, &ret, closure)?;
        // Under its instance's name, which a profile, a debugger and a linker's map show: it
        // is this module's alone.
        let (i, _) = self.instances.reach(self.items, inst);
        let id = self
            .module
            .declare_function(self.instances.symbol(i), Linkage::Local, &sig)
            .map_err(|e| format!("{}: {e}", body.name))?;
        self.fns.push((id, params.clone(), ret.clone()));
        self.queue.push(i);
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

    pub(super) fn mir(&self, item: Item) -> Result<&'db Body, String> {
        self.mono
            .body(item)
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
