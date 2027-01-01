//! Const items' values, computed when compiling and written as static data
//! (`comptime.static.1`): the value the interpreter froze, as the data it says it is
//! ([`moddil_interp::FrozenValue::data`]), each address in it declared here. Nothing frees it.

use cranelift_codegen::ir;
use cranelift_module::DataId;
use moddil_mir::CompileError;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use moddil_interp::{Frozen, FrozenRef, FrozenValue};
use moddil_mir::Builtin;
use moddil_sema::{Db, Item, Program, Ty};

use super::data::{self, Addr};
use super::{Compiler, Threads};
use crate::backend::Target;

/// What the lowering does itself, for [`moddil_mir::collect_for`]: the atomics it lowers as
/// one instruction, and the consts whose values it writes as data.
pub(super) struct Does<'db> {
    pub(super) db: &'db dyn Db,
    pub(super) program: Program,
    pub(super) threads: Threads,
    pub(super) word: ir::Type,
    pub(super) values: &'db Values,
}

/// The values computed when compiling, each evaluated once: the list of what to compile asks
/// for one (the functions it points to are compiled), and the code that reads it has it
/// written as data.
#[derive(Default)]
pub(super) struct Values(RefCell<HashMap<(Item, Vec<Ty>), Evaluated>>);

/// A value computed when compiling, or what in it static data cannot hold; `Err` if
/// evaluating it fails.
type Evaluated = Result<Result<Rc<FrozenValue>, String>, ()>;

impl Values {
    /// `item`'s value for the instance of type arguments `targs`.
    pub(super) fn of(&self, db: &dyn Db, program: Program, item: Item, targs: &[Ty]) -> Evaluated {
        let key = (item, targs.to_vec());
        if let Some(v) = self.0.borrow().get(&key) {
            return v.clone();
        }
        let v = match moddil_interp::frozen_instance(db, program, item, targs.to_vec()) {
            Ok(Ok(v)) => Ok(Ok(Rc::new(v))),
            Ok(Err(what)) => Ok(Err(what)),
            Err(_) => Err(()),
        };
        self.0.borrow_mut().insert(key, v.clone());
        v
    }
}

impl Does<'_> {
    /// The functions the value of `item`, for `targs`, points to, if compiling computes it.
    fn pointed_to(&self, item: Item, targs: &[Ty]) -> Option<Vec<u32>> {
        let Ok(Ok(v)) = self.values.of(self.db, self.program, item, targs) else {
            return None;
        };
        let mut fns = Vec::new();
        fns_of(&v.root, &mut fns);
        for p in &v.pointees {
            fns_of(p, &mut fns);
        }
        Some(fns)
    }
}

/// The functions `v` points to (`comptime.static.2`), added to `fns`.
fn fns_of(v: &Frozen, fns: &mut Vec<u32>) {
    match v {
        Frozen::Fn(f) => fns.push(*f),
        Frozen::Tuple(xs)
        | Frozen::Array(xs)
        | Frozen::Buf(xs)
        | Frozen::Adt { fields: xs, .. } => {
            for x in xs {
                fns_of(x, fns);
            }
        }
        _ => {}
    }
}

impl moddil_mir::Lowering for Does<'_> {
    fn inlines(&self, does: Builtin, targs: &[Ty]) -> bool {
        matches!(does, Builtin::Atomic(_))
            && self.threads == Threads::Many
            && moddil_lower::atomic_scalar(targs, super::abi::word_of(self.word)).is_some()
    }

    fn frozen_const(&self, f: u32, targs: &[Ty]) -> Option<Vec<u32>> {
        let items = moddil_sema::item_tree(self.db, self.program);
        // A const that is not generic is frozen or it is not; a generic one is where its
        // value is one static data can hold.
        if targs.is_empty() && !items.is_frozen_const(f) {
            return None;
        }
        self.pointed_to(Item::Fn(f), targs)
    }

    fn frozen_block(&self, item: Item, targs: &[Ty]) -> Vec<u32> {
        self.pointed_to(item, targs).unwrap_or_default()
    }
}

impl<M: Target> Compiler<'_, M> {
    /// The data holding const item `f`'s value, of type `ty`, frozen when compiling; `None` if
    /// it is not frozen (a generic const), and the error if its value is not one static data
    /// can hold.
    pub(super) fn frozen_static(
        &mut self,
        f: u32,
        targs: &[Ty],
        ty: &Ty,
    ) -> Result<Option<DataId>, CompileError> {
        let name = self.items.fns[f as usize].name.clone();
        if !targs.is_empty() {
            // A generic or trait's const, for this instance (`comptime.static.1`): one whose
            // value static data cannot hold is computed when it is first used.
            let key = (Item::Fn(f), targs.to_vec());
            if let Some(d) = self.blocks.get(&key) {
                return Ok(Some(*d));
            }
            return Ok(match self.freeze(Item::Fn(f), &name, targs, ty) {
                Ok(id) => {
                    self.blocks.insert(key, id);
                    Some(id)
                }
                Err(_) => None,
            });
        }
        if !self.items.is_frozen_const(f) {
            return Ok(None);
        }
        if let Some(d) = self.statics.get(&(f, Vec::new())) {
            return Ok(Some(*d));
        }
        let id = self.freeze(Item::Fn(f), &name, &[], ty)?;
        self.statics.insert((f, Vec::new()), id);
        Ok(Some(id))
    }

    /// The data holding the value of the `const { }` block whose item is `item`, of type `ty`,
    /// computed when compiling for the instance of type arguments `targs` (`comptime.block.2`).
    pub(super) fn frozen_block(
        &mut self,
        item: Item,
        targs: &[Ty],
        ty: &Ty,
    ) -> Result<DataId, CompileError> {
        let key = (item, targs.to_vec());
        if let Some(d) = self.blocks.get(&key) {
            return Ok(*d);
        }
        let id = self.freeze(item, "a `const { }` block", targs, ty)?;
        self.blocks.insert(key, id);
        Ok(id)
    }

    /// `item`'s value (named `name` in errors) for the instance of type arguments `targs`,
    /// evaluated when compiling and written as data.
    fn freeze(
        &mut self,
        item: Item,
        name: &str,
        targs: &[Ty],
        ty: &Ty,
    ) -> Result<DataId, CompileError> {
        let value = match self.values.of(self.db, self.program, item, targs) {
            Ok(Ok(v)) => v,
            Ok(Err(what)) => {
                return Err(CompileError::unsupported(format!("`{name}` holds {what}")));
            }
            Err(()) => {
                return Err(CompileError::unsupported(format!(
                    "evaluating `{name}` when compiling fails"
                )));
            }
        };
        let data = value.data(&mut self.layouts, ty)?;
        // Writable: an `Rc` in it counts its owners there.
        let ids = (data.iter())
            .map(|d| data::declare(&mut self.module, None, d.is_writable()))
            .collect::<Result<Vec<DataId>, CompileError>>()?;
        for (datum, &id) in data.into_iter().zip(&ids) {
            let datum = datum.map(|of| {
                Ok::<Addr, CompileError>(match of {
                    FrozenRef::Datum(i) => Addr::Data(ids[i]),
                    FrozenRef::Text(s) => Addr::Data(self.text_data(&s)?),
                    // A function pointer: the address of the function's C-ABI wrapper, or of
                    // the C function itself (`type.fnptr.1`), as `Rvalue::FnPtr` gives it.
                    FrozenRef::Fn(f) if self.mono.kind(f) == moddil_mir::FnKind::Foreign => {
                        Addr::Func(self.foreign_fn(f)?)
                    }
                    FrozenRef::Fn(f) => Addr::Func(self.callback_fn(f)?),
                })
            })?;
            data::define(&mut self.module, id, &datum)?;
        }
        Ok(ids[0])
    }
}
