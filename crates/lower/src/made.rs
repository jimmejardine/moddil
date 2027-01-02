//! What a module has one of, however much of its code names it: made the first time it is asked
//! for, and kept.

use std::collections::HashMap;

use moddil_mir::Shim;
use moddil_sema::{FnId, Item, TraitRef, Ty};

/// The data and the shims a backend has made in a module: each datum a `D` of its own, each
/// shim an `F`, and each C function a `C`.
pub struct Made<D, F, C> {
    texts: HashMap<String, D>,
    vtables: HashMap<(Ty, TraitRef), D>,
    /// The type of each vtable, by its number.
    dyn_types: Vec<Ty>,
    /// Each `const` item's slot: a flag (whether it is computed yet), then its value.
    slots: HashMap<(FnId, Vec<Ty>), D>,
    /// Each value computed when compiling, written as data: a const item's, or a `const { }`
    /// block's.
    values: HashMap<(Item, Vec<Ty>), D>,
    /// The functions the runtime and C call: each task's code, each type's drop the runtime is
    /// handed, each function C is given as a pointer.
    shims: HashMap<Shim, F>,
    /// Each C function called (`ffi.extern.1`).
    foreigns: HashMap<FnId, C>,
}

impl<D, F, C> Default for Made<D, F, C> {
    fn default() -> Self {
        Made {
            texts: HashMap::new(),
            vtables: HashMap::new(),
            dyn_types: Vec::new(),
            slots: HashMap::new(),
            values: HashMap::new(),
            shims: HashMap::new(),
            foreigns: HashMap::new(),
        }
    }
}

impl<D: Copy, F: Copy, C: Clone> Made<D, F, C> {
    /// The data holding text `t`'s bytes.
    pub fn text(&self, t: &str) -> Option<D> {
        self.texts.get(t).copied()
    }

    /// Takes `d` as text `t`'s data.
    pub fn add_text(&mut self, t: &str, d: D) {
        self.texts.insert(t.to_string(), d);
    }

    /// The vtable of `ty` for `tr`.
    pub fn vtable(&self, ty: &Ty, tr: &TraitRef) -> Option<D> {
        self.vtables.get(&(ty.clone(), tr.clone())).copied()
    }

    /// Takes `d` as the vtable of `ty` for `tr`.
    pub fn add_vtable(&mut self, ty: &Ty, tr: &TraitRef, d: D) {
        self.vtables.insert((ty.clone(), tr.clone()), d);
    }

    /// The number of a new vtable, of type `ty`: its place in [`Made::dyn_types`].
    pub fn number(&mut self, ty: &Ty) -> u64 {
        self.dyn_types.push(ty.clone());
        self.dyn_types.len() as u64 - 1
    }

    /// The type of each vtable, by its number.
    pub fn dyn_types(&self) -> &[Ty] {
        &self.dyn_types
    }

    /// As [`Made::dyn_types`], which are then none.
    pub fn take_dyn_types(&mut self) -> Vec<Ty> {
        std::mem::take(&mut self.dyn_types)
    }

    /// The vtables' types are `tys`: those of the modules this one is linked with.
    pub fn set_dyn_types(&mut self, tys: Vec<Ty>) {
        self.dyn_types = tys;
    }

    /// The slot of `const` item `f` for type arguments `targs`.
    pub fn slot(&self, f: FnId, targs: &[Ty]) -> Option<D> {
        self.slots.get(&(f, targs.to_vec())).copied()
    }

    /// Takes `d` as the slot of `const` item `f` for `targs`.
    pub fn add_slot(&mut self, f: FnId, targs: &[Ty], d: D) {
        self.slots.insert((f, targs.to_vec()), d);
    }

    /// The data holding the value of `item`, a const item or a `const { }` block, for type
    /// arguments `targs`.
    pub fn value(&self, item: Item, targs: &[Ty]) -> Option<D> {
        self.values.get(&(item, targs.to_vec())).copied()
    }

    /// Takes `d` as the data holding the value of `item` for `targs`.
    pub fn add_value(&mut self, item: Item, targs: &[Ty], d: D) {
        self.values.insert((item, targs.to_vec()), d);
    }

    /// The function `shim` is.
    pub fn shim(&self, shim: &Shim) -> Option<F> {
        self.shims.get(shim).copied()
    }

    /// Takes `f` as the function `shim` is.
    pub fn add_shim(&mut self, shim: Shim, f: F) {
        self.shims.insert(shim, f);
    }

    /// The shims made, in no order.
    pub fn shims(&self) -> impl Iterator<Item = &Shim> {
        self.shims.keys()
    }

    /// C function `f`, as it is declared.
    pub fn foreign(&self, f: FnId) -> Option<C> {
        self.foreigns.get(&f).cloned()
    }

    /// Takes `c` as C function `f`'s declaration.
    pub fn add_foreign(&mut self, f: FnId, c: C) {
        self.foreigns.insert(f, c);
    }
}
