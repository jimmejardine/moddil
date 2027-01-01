//! The values computed when compiling, written as data: `const` items' and `const { }`
//! blocks'.

use moddil_interp::FrozenRef;
use moddil_mir::CompileError;
use moddil_sema::{Item, Ty};

use super::Compiler;
use crate::ffi::Value;

impl Compiler<'_> {
    /// `item`'s value for the instance of type arguments `targs` (named `name` in errors),
    /// of type `ty`, evaluated when compiling and written as data: its address.
    fn freeze(
        &mut self,
        item: Item,
        name: &str,
        targs: &[Ty],
        ty: &Ty,
    ) -> Result<Value, CompileError> {
        let value =
            match moddil_interp::frozen_instance(self.db, self.program, item, targs.to_vec()) {
                Ok(Ok(v)) => v,
                Ok(Err(what)) => {
                    return Err(CompileError::unsupported(format!("`{name}` holds {what}")));
                }
                Err(_) => {
                    return Err(CompileError::unsupported(format!(
                        "evaluating `{name}` when compiling fails"
                    )));
                }
            };
        let data = value.data(&mut self.layouts, ty)?;
        // Each declared before any is filled, as they point to each other. Writable where
        // an `Rc` in it counts its owners.
        let made: Vec<Value> = (data.iter())
            .map(|d| (self.ir).declare_global(self.datum_type(d), d.align(), d.is_writable()))
            .collect();
        for (datum, &g) in data.into_iter().zip(&made) {
            let datum = datum.map(|of| match of {
                FrozenRef::Datum(i) => Ok(made[i]),
                FrozenRef::Text(s) => Ok(self.text_data(&s)),
                FrozenRef::Fn(f) => self.fn_pointer(f),
            })?;
            self.ir.set_initializer(g, self.datum(&datum));
        }
        Ok(made[0])
    }

    /// The data holding const item `f`'s value, of type `ty`, frozen when compiling; `None`
    /// if it is not frozen (a generic const whose value static data cannot hold), and the
    /// error if its value is not one static data can hold.
    pub(super) fn frozen_static(
        &mut self,
        f: u32,
        targs: &[Ty],
        ty: &Ty,
    ) -> Result<Option<Value>, CompileError> {
        let key = (Item::Fn(f), targs.to_vec());
        if let Some(d) = self.frozen.get(&key) {
            return Ok(Some(*d));
        }
        let name = self.items.fns[f as usize].name.clone();
        let made = if targs.is_empty() {
            if !self.items.is_frozen_const(f) {
                return Ok(None);
            }
            self.freeze(Item::Fn(f), &name, &[], ty)?
        } else {
            // A generic or trait's const, for this instance (`comptime.static.1`): one
            // whose value static data cannot hold is computed when it is first used.
            match self.freeze(Item::Fn(f), &name, targs, ty) {
                Ok(made) => made,
                Err(_) => return Ok(None),
            }
        };
        self.frozen.insert(key, made);
        Ok(Some(made))
    }

    /// The data holding the value of the `const { }` block whose item is `item`, of type
    /// `ty`, computed when compiling for the instance of type arguments `targs`
    /// (`comptime.block.2`).
    pub(super) fn frozen_block(
        &mut self,
        item: Item,
        targs: &[Ty],
        ty: &Ty,
    ) -> Result<Value, CompileError> {
        let key = (item, targs.to_vec());
        if let Some(d) = self.frozen.get(&key) {
            return Ok(*d);
        }
        let made = self.freeze(item, "a `const { }` block", targs, ty)?;
        self.frozen.insert(key, made);
        Ok(made)
    }
}
