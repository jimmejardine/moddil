//! Drops: a `Drop` of a place, which the MIR says holds a value (`moddil_mir`'s drop
//! elaboration). What it runs is the type's drop glue, a body of `moddil-mir`'s compiled like
//! any other ([`Compiler::glue`]); a `dyn` value's is the one in its vtable. And a `Buf`'s
//! storage freed, which glue ends with.

use cranelift_codegen::ir::{self, InstBuilder};
use moddil_mir::Place;
use moddil_sema::Ty;

use super::buf::Heap;
use super::call::Run;
use super::{Loc, Lower};
use crate::backend::Target;
use moddil_layout::vtable;

impl<M: Target> Lower<'_, '_, '_, M> {
    // ----- drops -----------------------------------------------------------------------------

    pub(super) fn needs_drop(&self, ty: &Ty) -> bool {
        self.c.mono.needs_drop(ty)
    }

    /// After `place` is assigned. A `Simd` in vector variables written through its slot is
    /// read back (`addr_of`).
    pub(super) fn written(&mut self, place: &Place) {
        let i = place.local.index();
        if place.projection.is_empty() && self.through_slot.borrow_mut().remove(&i) {
            let Loc::Vecs { slot, .. } = &self.locs[i] else {
                unreachable!("a local in vector variables")
            };
            let slot = *slot;
            self.vecs_from(i, slot);
        }
    }

    /// A `Drop` of `place`, which holds a value (the body's drops are elaborated, for this
    /// instance's types): a call of its type's drop glue, or of the glue in its vtable for a
    /// `dyn` value.
    pub(super) fn drop_place(&mut self, place: &Place) -> Result<(), String> {
        let r = self.place(place)?;
        if !self.needs_drop(&r.ty) {
            return Ok(());
        }
        if let Ty::Dyn(..) = r.ty {
            let vt = r.meta.ok_or("a `dyn` place without its vtable")?;
            let at = self.addr_of(&r)?;
            return self.drop_dyn(at, vt);
        }
        let a = self.addr_or_dangling(&r)?;
        self.drop_value(a, &r.ty)
    }

    /// Drops the value of type `ty` at `addr`: calls its drop glue.
    pub(super) fn drop_value(&mut self, addr: ir::Value, ty: &Ty) -> Result<(), String> {
        if !self.needs_drop(ty) {
            return Ok(());
        }
        let f = self.c.glue(ty)?;
        let span = self.span;
        self.emit_call(Run::Direct(f, Ty::Unit), vec![addr], None, span)
    }

    /// Drops the `dyn` value at `addr` whose vtable is `vt`: calls the drop glue of the type
    /// it holds, the vtable's second word.
    pub(super) fn drop_dyn(&mut self, addr: ir::Value, vt: ir::Value) -> Result<(), String> {
        let glue = self.load_word(vt, self.vtable_at(vtable::DROP));
        let params = vec![Ty::reference(true, Ty::Unit)];
        let span = self.span;
        self.emit_call(
            Run::Indirect(glue, params, Ty::Unit, false),
            vec![addr],
            None,
            span,
        )
    }

    /// Frees the memory of a `Buf<dyn Trait>` (of `cap` values, or one) at `p`, by its vtable's
    /// size and alignment.
    pub(super) fn free_dyn(
        &mut self,
        p: ir::Value,
        vt: ir::Value,
        cap: Option<ir::Value>,
    ) -> Result<(), String> {
        let size = self.load_len(vt, self.vtable_at(vtable::SIZE));
        let align = self.load_len(vt, self.vtable_at(vtable::ALIGN));
        let bytes = match cap {
            Some(c) => self.b.ins().imul(size, c),
            None => size,
        };
        self.heap(Heap::Free, &[p, bytes, align])?;
        Ok(())
    }

    /// A C-ABI drop of `ty` for the runtime, or null if it needs no dropping.
    pub(super) fn drop_fn(&mut self, ty: &Ty) -> Result<ir::Value, String> {
        let ptr = self.ptr();
        if !self.needs_drop(ty) {
            return Ok(self.b.ins().iconst(ptr, 0));
        }
        let d = self.c.c_drop(ty)?;
        let fref = self.c.module.declare_func_in_func(d, self.b.func);
        Ok(self.b.ins().func_addr(ptr, fref))
    }
}
