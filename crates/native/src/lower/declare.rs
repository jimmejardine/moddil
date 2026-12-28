//! What the compiler declares the first time it is needed: a function's or a closure's
//! instance and a type's drop glue (queued to be compiled), a text's data; and what it asks of
//! an item: the errors it raises, a prelude type by name.

use moddil_sema::Lang;
use std::sync::Arc;

use cranelift_module::{DataId, FuncId, Linkage};
use moddil_layout::Data;
use moddil_mir::{Code, FnKind, Instance};
use moddil_sema::{ClosureTy, Item, Ty};

use super::Compiler;
use super::data;
use crate::backend::Target;

impl<'db, M: Target> Compiler<'db, M> {
    /// The types of the errors entry point `item` can fail with: its body's error set
    /// ([`Body::fails`]).
    pub(super) fn errors_of(&self, item: Item) -> Result<Vec<Ty>, String> {
        let code = Code::Item(Instance::new(item, Vec::new()));
        let body = self.mono.code(&code).ok_or("a program with errors")?;
        Ok(body.fails.members())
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
        self.declare_body(&Code::Item(inst.clone()))
    }

    /// `code`'s function, with the parameters' and the result's types its body has: declared
    /// (and queued to be compiled) the first time it is named.
    pub(super) fn declare_body(&mut self, code: &Code) -> Result<(FuncId, Vec<Ty>, Ty), String> {
        if let Some(i) = self.instances.index_of(code) {
            return Ok(self.fns[i].clone());
        }
        let closure = matches!(code, Code::Item(inst) if matches!(inst.item, Item::Closure(..)));
        // Its own body, which is kept for when it is compiled.
        let body = self.mono.code(code).ok_or("a program with errors")?;
        let params: Vec<Ty> = body.locals[1..=body.arg_count]
            .iter()
            .map(|l| l.ty.clone())
            .collect();
        let ret = body.locals[0].ty.clone();
        let status = self.status_of(code, &body);
        let id = self.declare_code(code, &params, &ret, closure, status)?;
        Ok((id, params, ret))
    }

    /// Whether `code`'s function, whose body is `body`, returns a status. One that can fail
    /// does. So does a method declared to fail, whatever its body does, as a call through a
    /// `dyn` value's vtable expects of it ([`Compiler::slot_fails`]), and an anonymous impl's
    /// method as a vtable calls it, of a trait's method declared to. A closure's body goes by
    /// what it does: a call that names it is the common one.
    fn status_of(&self, code: &Code, body: &moddil_mir::Body) -> bool {
        body.can_fail()
            || match code {
                Code::Item(Instance {
                    item: Item::Fn(f), ..
                }) => {
                    let sig = &self.items.fns[*f as usize];
                    sig.self_kind.is_some() && sig.fails != Ty::Never
                }
                Code::AnonThunk(Ty::Anon(a), k) => {
                    a.methods.get(*k).is_some_and(|(m, _)| self.slot_fails(*m))
                }
                _ => false,
            }
    }

    /// `code`'s function as a vtable's slot calls it, one whose calls expect a status if
    /// `fails` ([`Compiler::slot_fails`]): its own function, where the two agree. Where
    /// they do not (a closure that cannot fail, in a `dyn Fn`'s vtable; an impl's method
    /// that declares no errors, of a trait's method that does), the body is compiled a
    /// second time, returning a status that is always 0, under its name with `$status`: so
    /// a call through the vtable costs what any does, and a call that names the function
    /// passes no error pointer.
    pub(super) fn declare_for_slot(&mut self, code: &Code, fails: bool) -> Result<FuncId, String> {
        let body = self.mono.code(code).ok_or("a program with errors")?;
        if self.status_of(code, &body) == fails {
            return Ok(self.declare_body(code)?.0);
        }
        if !fails {
            return Err(format!(
                "`{}`, which can fail, in a vtable's slot for a method that cannot",
                body.name
            ));
        }
        if let Some(&f) = self.in_slots.get(code) {
            return Ok(f);
        }
        let closure = matches!(code, Code::Item(inst) if matches!(inst.item, Item::Closure(..)));
        let params: Vec<Ty> = body.locals[1..=body.arg_count]
            .iter()
            .map(|l| l.ty.clone())
            .collect();
        let ret = body.locals[0].ty.clone();
        let sig = self.signature(&params, &ret, closure, true)?;
        let name = format!("{}$status", moddil_mir::symbol(self.items, code));
        let id = self
            .module
            .declare_function(&name, Linkage::Local, &sig)
            .map_err(|e| format!("{name}: {e}"))?;
        self.fallible.insert(id);
        self.in_slots.insert(code.clone(), id);
        self.slot_queue.push((code.clone(), id, params, ret));
        Ok(id)
    }

    /// Whether function `id`, one with a MIR body, returns a status (0, or 2 with its error
    /// written where its last parameter says): one that can fail, and a method declared
    /// to fail. Any other, and a type's glue, returns its result alone, and
    /// leaves only by returning or by an exception.
    pub(super) fn returns_status(&self, id: FuncId) -> bool {
        self.fallible.contains(&id)
    }

    /// Whether a call of trait method `method` through a `dyn` value's vtable is of a function
    /// that returns a status: whether the trait declares that the method can fail (with
    /// whatever errors, as a closure's `call` is declared to). The vtable does not say what
    /// each slot's code can do, so the caller and the code agree by the declaration.
    pub(super) fn slot_fails(&self, method: u32) -> bool {
        self.items.fns[method as usize].fails != Ty::Never
    }

    /// `ty`'s drop glue (`moddil-mir`'s, a body like any other), `fn(*mut T)`: declared
    /// (and queued to be compiled) the first time it is needed.
    pub(in crate::lower) fn glue(&mut self, ty: &Ty) -> Result<FuncId, String> {
        // Its argument is a pointer to the value: not a wide one.
        if matches!(ty, Ty::Dyn(..) | Ty::Slice(_) | Ty::Str) || self.layouts.unsized_adt(ty) {
            return Err(format!("dropping a `{ty}` as a whole"));
        }
        self.glue_fn(&Code::Drop(ty.clone()))
    }

    /// The function of `code`, a type's glue, `fn(*mut T)`: declared (and queued to be
    /// compiled) the first time it is needed.
    pub(in crate::lower) fn glue_fn(&mut self, code: &Code) -> Result<FuncId, String> {
        if let Some(i) = self.instances.index_of(code) {
            return Ok(self.fns[i].0);
        }
        self.declare_code(
            code,
            &[Ty::reference(true, Ty::Unit)],
            &Ty::Unit,
            false,
            false,
        )
    }

    /// Declares `code`, a function of `params` giving a `ret`, and queues it to be compiled.
    fn declare_code(
        &mut self,
        code: &Code,
        params: &[Ty],
        ret: &Ty,
        closure: bool,
        status: bool,
    ) -> Result<FuncId, String> {
        let sig = self.signature(params, ret, closure, status)?;
        // Under its own name, which a profile, a debugger and a linker's map show: it is this
        // module's alone.
        let (i, _) = self.instances.reach(self.items, code);
        let id = self
            .module
            .declare_function(self.instances.symbol(i), Linkage::Local, &sig)
            .map_err(|e| format!("{}: {e}", self.instances.symbol(i)))?;
        if status {
            self.fallible.insert(id);
        }
        self.fns.push((id, params.to_vec(), ret.clone()));
        self.queue.push(i);
        Ok(id)
    }

    /// The data holding text `t`'s bytes.
    pub(super) fn text_data(&mut self, t: &str) -> Result<DataId, String> {
        if let Some(d) = self.strs.get(t) {
            return Ok(*d);
        }
        // At least a byte, so that the text has an address of its own.
        let mut bytes = t.as_bytes().to_vec();
        bytes.push(0);
        let id = data::emit(&mut self.module, &Data::new(bytes, 1))?;
        self.strs.insert(t.to_string(), id);
        Ok(id)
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
