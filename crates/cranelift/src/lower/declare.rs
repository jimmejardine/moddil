//! What the compiler declares the first time it is needed: a function's or a closure's
//! instance and a type's drop glue (queued to be compiled), a text's data; and what it asks of
//! an item: the errors it raises, a prelude type by name.

use moddil_mir::CompileError;
use std::sync::Arc;

use cranelift_module::{DataId, FuncId, Linkage};
use moddil_layout::Data;
use moddil_lower::{is_closure, types_of};
use moddil_mir::{Code, FnKind, Instance, Rebias};
use moddil_sema::{ClosureTy, FnId, Item, LangType, Ty};

use super::Compiler;
use super::data;
use super::units;
use crate::backend::Target;
use moddil_backend::parts::Whose;

impl<'db, M: Target> Compiler<'db, M> {
    /// The types of the errors entry point `item` can fail with: its body's error set
    /// ([`Body::fails`]).
    pub(super) fn errors_of(&self, item: Item) -> Result<Vec<Ty>, CompileError> {
        let code = Code::Item(Instance::new(item, Vec::new()));
        let body = self.mono.code(&code).ok_or("a program with errors")?;
        Ok(body.fails.members())
    }

    /// Function `f` with type arguments `targs`: declared (and queued to be compiled) the first
    /// time it is named.
    pub(super) fn declare_fn(
        &mut self,
        f: FnId,
        targs: &[Ty],
    ) -> Result<(FuncId, Vec<Ty>, Ty), CompileError> {
        if !matches!(self.mono.kind(f), FnKind::Body(_)) {
            return Err(CompileError::unsupported(format!(
                "the built-in function `{}`",
                self.items.fns[f].name
            )));
        }
        self.declare(&Instance::new(Item::Fn(f), targs.to_vec()))
    }

    /// What a call by value of a closure of type `c` runs ([`moddil_mir::Mono::once`]): a
    /// task's closure is called so.
    pub(super) fn declare_once(
        &mut self,
        c: &ClosureTy,
    ) -> Result<(FuncId, Vec<Ty>, Ty), CompileError> {
        let code = self.mono.once(c);
        self.declare_body(&code)
    }

    /// Instance `inst`'s function, with its parameters' and result's types: declared (and
    /// queued to be compiled) the first time it is named.
    pub(super) fn declare(
        &mut self,
        inst: &Instance,
    ) -> Result<(FuncId, Vec<Ty>, Ty), CompileError> {
        self.declare_body(&Code::Item(inst.clone()))
    }

    /// `code`'s function, with the parameters' and the result's types its body has: declared
    /// (and queued to be compiled) the first time it is named.
    pub(super) fn declare_body(
        &mut self,
        code: &Code,
    ) -> Result<(FuncId, Vec<Ty>, Ty), CompileError> {
        if let Some(f) = self.declared.own(code) {
            return Ok(f.clone());
        }
        // Its own body, which is kept for when it is compiled.
        let body = self.mono.code(code).ok_or("a program with errors")?;
        let (params, ret) = types_of(&body);
        let status = self.mono.returns_status(code);
        let id = self.declare_code(code, &params, &ret, status)?;
        if !self.mono.effects(code).unwinds {
            self.quiet.insert(id);
        }
        Ok((id, params, ret))
    }

    /// `code`'s function as a vtable's slot calls it, one whose calls expect a status if
    /// `fails` ([`Compiler::slot_fails`]): its own function, where the two agree. Where
    /// they do not (a closure that cannot fail, in a `dyn Fn`'s vtable; an impl's method
    /// that declares no errors, of a trait's method that does), the body is compiled a
    /// second time, returning a status that is always 0, under its name with `$status`: so
    /// a call through the vtable costs what any does, and a call that names the function
    /// passes no error pointer.
    pub(super) fn declare_for_slot(
        &mut self,
        code: &Code,
        fails: bool,
    ) -> Result<FuncId, CompileError> {
        let body = self.mono.code(code).ok_or("a program with errors")?;
        if self.mono.returns_status(code) == fails {
            return Ok(self.declare_body(code)?.0);
        }
        if !fails {
            return Err(CompileError::unsupported(format!(
                "`{}`, which can fail, in a vtable's slot for a method that cannot",
                body.name
            )));
        }
        if let Some((id, ..)) = self.declared.in_slot(code) {
            return Ok(*id);
        }
        let (params, ret) = types_of(&body);
        let sig = self.signature(&params, &ret, is_closure(code), true)?;
        // In a part of the program's code, it is of the part its function is in, under
        // the name every part calls it by.
        let (name, linkage, mine) = match &self.part {
            Some(part) => {
                let mine = part.has(code);
                (
                    part.in_slot(self.items, code),
                    units::linkage(part, code),
                    mine,
                )
            }
            None => (
                self.declared.name_in_slot(self.items, code),
                Linkage::Local,
                true,
            ),
        };
        let id = self
            .module
            .declare_function(&name, linkage, &sig)
            .map_err(|e| CompileError::internal(format!("{name}: {e}")))?;
        self.fallible.insert(id);
        (self.declared).declare_in_slot(code, (id, params, ret), mine);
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
    pub(super) fn slot_fails(&self, method: FnId) -> bool {
        self.mono.slot_fails(method)
    }

    /// `ty`'s drop glue (`moddil-mir`'s, a body like any other), `fn(*mut T)`: declared
    /// (and queued to be compiled) the first time it is needed.
    pub(in crate::lower) fn glue(&mut self, ty: &Ty) -> Result<FuncId, CompileError> {
        // Its argument is a pointer to the value, not a wide one: no program drops one of
        // these as a whole, as none names a pointer to it (E0901).
        if matches!(ty, Ty::Dyn(..) | Ty::Slice(_) | Ty::Str) || self.layouts.unsized_adt(ty) {
            return Err(CompileError::unsupported(format!(
                "dropping a `{ty}` as a whole"
            )));
        }
        self.glue_fn(&Code::Drop(ty.clone()))
    }

    /// The function of `code`, a type's glue, `fn(*mut T)`: declared (and queued to be
    /// compiled) the first time it is needed.
    pub(in crate::lower) fn glue_fn(&mut self, code: &Code) -> Result<FuncId, CompileError> {
        if let Some((id, ..)) = self.declared.own(code) {
            return Ok(*id);
        }
        self.declare_code(code, &[Ty::reference(true, Ty::Unit)], &Ty::Unit, false)
    }

    /// The rebias glue of `ty`, whose values can own an `Rc`, `fn(*mut T) -> i8`: declared (and
    /// queued to be compiled) the first time it is needed. `None` for a type that owns none, or
    /// is an `Rc`.
    pub(super) fn rebias_glue(&mut self, ty: &Ty) -> Result<Option<FuncId>, CompileError> {
        match self.mono.rebias(ty) {
            Some(Rebias::Glue(code)) => self.glue_fn(&code).map(Some),
            _ => Ok(None),
        }
    }

    /// Declares `code`, a function of `params` giving a `ret`, and queues it to be compiled.
    fn declare_code(
        &mut self,
        code: &Code,
        params: &[Ty],
        ret: &Ty,
        status: bool,
    ) -> Result<FuncId, CompileError> {
        let sig = self.signature(params, ret, is_closure(code), status)?;
        // Under its own name, which a profile, a debugger and a linker's map show: it is this
        // module's alone. In a part of the program's code it is the part's if the part has
        // it, and another's to define if not, under the name every part calls it by.
        let names = self.part.as_ref().map(|part| part.names());
        let name = self.declared.name(self.items, code, names);
        let (linkage, mine) = match &self.part {
            Some(part) => (units::linkage(part, code), part.has(code)),
            None => (Linkage::Local, true),
        };
        let id = self
            .module
            .declare_function(&name, linkage, &sig)
            .map_err(|e| CompileError::internal(format!("{name}: {e}")))?;
        if status {
            self.fallible.insert(id);
        }
        let i = self.declared.declare((id, params.to_vec(), ret.clone()));
        if mine {
            self.declared.compile(i);
        }
        Ok(id)
    }

    /// The slot of `const` item `f`'s value for type arguments `targs`, a value laid out
    /// as `layout`: a flag (whether it is computed yet), then the value. One for the whole
    /// program: in a part of its code, the slot is of the part that has the const's
    /// function, under its name with `$slot`, and the other parts name it.
    pub(super) fn static_slot(
        &mut self,
        f: FnId,
        targs: &[Ty],
        layout: &moddil_layout::Layout,
    ) -> Result<DataId, CompileError> {
        if let Some(d) = self.made.slot(f, targs) {
            return Ok(d);
        }
        let slot = moddil_layout::statics::slot(layout);
        let d = match &self.part {
            None => data::emit(&mut self.module, &slot)?,
            Some(part) => {
                let code = Code::Item(Instance::new(Item::Fn(f), targs.to_vec()));
                let name = part.const_slot(self.items, &code);
                match part.whose(&code) {
                    Whose::Local => data::emit(&mut self.module, &slot)?,
                    Whose::Mine => data::emit(&mut self.module, &slot.named(&name))?,
                    Whose::Theirs => self
                        .module
                        .declare_data(&name, Linkage::Import, true, false)
                        .map_err(|e| CompileError::internal(format!("{name}: {e}")))?,
                }
            }
        };
        self.made.add_slot(f, targs, d);
        Ok(d)
    }

    /// The data holding text `t`'s bytes.
    pub(super) fn text_data(&mut self, t: &str) -> Result<DataId, CompileError> {
        if let Some(d) = self.made.text(t) {
            return Ok(d);
        }
        // At least a byte, so that the text has an address of its own.
        let mut bytes = t.as_bytes().to_vec();
        bytes.push(0);
        let id = data::emit(&mut self.module, &Data::new(bytes, 1))?;
        self.made.add_text(t, id);
        Ok(id)
    }

    /// The prelude's struct or enum `name`, as a type without arguments.
    pub(super) fn prelude_ty(&self, key: LangType) -> Result<Ty, CompileError> {
        let name = key.name();
        let a = self
            .items
            .lang(key)
            .ok_or_else(|| CompileError::unsupported(format!("the prelude's `{name}`")))?;
        Ok(Ty::Adt(a, name.into(), Arc::from([])))
    }
}
