//! The data `dyn` values need, as a back end writes it out ([`moddil_layout::Data`]): a type's
//! vtable for a trait ([`Mono::vtable`]) and the table of an error set's `Error` vtables
//! ([`Mono::error_vtables`]), each word that is an address naming what it is the address of
//! ([`DataRef`]).

use moddil_cast::Fit;
use std::sync::Arc;

use moddil_layout::{Data, Layout, vtable};
use moddil_sema::{LangTrait, TraitRef, Ty};

use crate::instance::{Code, Mono, Slot};

/// What a word of a datum is the address of.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum DataRef {
    /// A function with a body: an instance, a type's glue, or the thunk a vtable calls an
    /// anonymous impl's method through ([`Slot::AnonMethod`], [`Code::AnonThunk`]).
    Code(Code),
    /// The vtable of a type for a trait.
    Vtable(Ty, TraitRef),
}

impl Mono<'_> {
    /// The vtable of concrete type `ty`, whose values are laid out as `layout`, for `tr`, on a
    /// target whose word is `word` bytes ([`moddil_layout::vtable`]): the type's `number`
    /// among those `dyn` borrows point to, its drop glue, its size and its alignment; then
    /// each method's address ([`Mono::slots`]; null for one a `dyn` value cannot call); then
    /// the address of the type's vtable for each supertrait. The addresses are said in the
    /// order: the supertraits' vtables, the glue, the methods.
    pub fn vtable(
        &self,
        ty: &Ty,
        tr: &TraitRef,
        number: u64,
        layout: &Layout,
        word: u32,
    ) -> Data<DataRef> {
        let slots = self.slots(ty, tr);
        let supers = vtable::supertraits(self.items(), ty, tr);
        let mut words = vec![0; vtable::words(slots.len(), supers.len())];
        words[vtable::TYPE] = number;
        words[vtable::SIZE] = u64::from(layout.size);
        words[vtable::ALIGN] = u64::from(layout.align);
        let mut data = Data::words(&words, word);
        let at = |slot: usize| word * slot.fit::<u32>();
        for (k, sup) in supers.into_iter().enumerate() {
            let slot = vtable::supertrait(slots.len(), k);
            data.point(at(slot), DataRef::Vtable(ty.clone(), sup));
        }
        data.point(at(vtable::DROP), DataRef::Code(Code::Drop(ty.clone())));
        // What a task runs on a value of the type it is moved in a `dyn` value: null if
        // there is nothing to.
        if self.holds_rc(ty) {
            data.point(at(vtable::MOVED), DataRef::Code(Code::Rebias(ty.clone())));
        }
        for (k, slot) in slots.into_iter().enumerate() {
            let of = match slot {
                Slot::None => continue,
                Slot::Method(instance) => DataRef::Code(Code::Item(instance)),
                Slot::Closure(code) => DataRef::Code(code),
                Slot::AnonMethod(j, _) => DataRef::Code(Code::AnonThunk(ty.clone(), j)),
                Slot::Kept(thunk) => DataRef::Code(thunk),
            };
            data.point(at(vtable::method(k)), of);
        }
        data
    }

    /// The `Error` vtables of the members of error set (or error type) `errors`, as the
    /// runtime finds a suppressed error's by its id (`err.suppressed.1`): the count, then each
    /// member's id and its vtable's address, a word of `word` bytes each. `None` without the
    /// prelude's `Error`.
    pub fn error_vtables(&self, errors: &Ty, word: u32) -> Option<Data<DataRef>> {
        let tr = TraitRef {
            trait_: self.items().lang(LangTrait::Error)?,
            name: "Error".into(),
            args: Arc::from([]),
        };
        let members = errors.members();
        let mut words = vec![members.len() as u64];
        for m in &members {
            words.extend([m.adt().map_or(u64::from(u32::MAX), |a| a.index() as u64), 0]);
        }
        let mut data = Data::words(&words, word);
        for (k, m) in members.into_iter().enumerate() {
            data.point(
                word * (2 + 2 * k.fit::<u32>()),
                DataRef::Vtable(m, tr.clone()),
            );
        }
        Some(data)
    }
}
