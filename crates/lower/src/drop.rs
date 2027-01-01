//! Drops: a `Drop` of a place, which the MIR says holds a value (`moddil_mir`'s drop
//! elaboration). What it runs is the type's drop glue, a body of `moddil-mir`'s compiled like
//! any other; a `dyn` value's is the one in its vtable. And a `Buf`'s storage made and freed,
//! which glue ends with.
//!
//! Also handing an `Rc`'s bias to the task it is moved to (`rc.task.2`): a task runs it on what
//! it is moved, which no other task can hold or borrow: a value it receives, its captures as it
//! starts, and the result of a task it joins. What it runs is `moddil-mir`'s to say
//! (`Mono::rebias`): the prelude's `__rc_claim` on an `Rc`, and for a type that can own one the
//! type's rebias glue, a body compiled like any other, which finds the `Rc`s in the value's
//! parts and stops at each.

use moddil_layout::vtable;
use moddil_mir::CompileError;
use moddil_mir::{Code, Helper, Place, Rebias};
use moddil_rt::RtFn;
use moddil_sema::Ty;

use crate::{Calls, Cmp, Emit, Places, Run, Val};

/// What is done with a `Buf`'s storage.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Heap {
    /// Made, of a size and an alignment.
    Alloc,
    /// Grown or shrunk: the storage, its size, the new size and its alignment.
    Realloc,
    /// Made (from a null address), grown or shrunk, as `Realloc`: null where there is no room
    /// (`alloc.try.1`).
    TryRealloc,
    /// Freed: the storage, its size and its alignment.
    Free,
}

/// Dropping values.
pub trait Drops<'a, 'db: 'a>: Emit<'a, 'db> {
    /// Whether values of type `ty` need dropping.
    fn needs_drop(&self, ty: &Ty) -> bool {
        self.mono().needs_drop(ty)
    }

    /// A `Drop` of `place`, which holds a value: a call of its type's drop glue, or of the glue
    /// in its vtable for a `dyn` value.
    fn drop_place(&mut self, place: &Place) -> Result<(), CompileError> {
        let r = self.place(place)?;
        if !self.needs_drop(&r.ty) {
            return Ok(());
        }
        let at = self.addr_of(&r)?;
        if let Ty::Dyn(..) = r.ty {
            let vt = r.meta.ok_or("a `dyn` place without its vtable")?;
            return self.drop_dyn(at, vt);
        }
        self.drop_value(at, &r.ty)
    }

    /// Drops the value of type `ty` at `addr`: calls its drop glue.
    fn drop_value(&mut self, addr: Self::V, ty: &Ty) -> Result<(), CompileError> {
        if !self.needs_drop(ty) {
            return Ok(());
        }
        // Its argument is a pointer to the value, not a wide one: no program drops one of
        // these as a whole, as none names a pointer to it (E0901).
        if matches!(ty, Ty::Dyn(..) | Ty::Slice(_) | Ty::Str) || self.layouts().unsized_adt(ty) {
            return Err(CompileError::unsupported(format!(
                "dropping a `{ty}` as a whole"
            )));
        }
        self.run_glue(&Code::Drop(ty.clone()), addr)
    }

    /// Drops the `dyn` value at `addr` whose vtable is `vt`: calls the drop glue of the type it
    /// holds, the vtable's second word.
    fn drop_dyn(&mut self, addr: Self::V, vt: Self::V) -> Result<(), CompileError> {
        let at = self.vtable_at(vtable::DROP);
        let glue = self.load_word(vt, at);
        self.run_glue_at(glue, addr)
    }

    /// Calls glue `code` on the value at `addr`.
    fn run_glue(&mut self, code: &Code, addr: Self::V) -> Result<(), CompileError> {
        let f = self.glue_fn(code)?;
        let span = self.cx().span;
        self.emit_call(Run::Direct(f), vec![addr], None, span)
    }

    /// Calls the glue at address `glue` on the value at `addr`.
    fn run_glue_at(&mut self, glue: Self::V, addr: Self::V) -> Result<(), CompileError> {
        let params = vec![Ty::reference(true, Ty::Unit)];
        let span = self.cx().span;
        let run = Run::Indirect(glue, params, Ty::Unit, false);
        self.emit_call(run, vec![addr], None, span)
    }

    /// A C-ABI drop of `ty` for the runtime, or null if it needs no dropping.
    fn drop_fn(&mut self, ty: &Ty) -> Result<Self::V, CompileError> {
        if self.needs_drop(ty) {
            self.c_drop(ty)
        } else {
            Ok(self.null())
        }
    }

    // ----- a `Buf`'s storage -----------------------------------------------------------------

    /// A `Buf`'s storage made, grown or freed: new storage's address. New storage is the
    /// allocator in scope's (`alloc.make.1`), and storage is grown and freed by the allocator
    /// it came from (`alloc.keep.1`): through the prelude's `__heap_*` if the program installs
    /// an allocator, by the runtime if not.
    fn heap(&mut self, op: Heap, args: &[Self::V]) -> Result<Option<Self::V>, CompileError> {
        let (prelude, rt) = match op {
            Heap::Alloc => (Helper::HeapAlloc, RtFn::Alloc),
            Heap::Realloc => (Helper::HeapRealloc, RtFn::Realloc),
            Heap::TryRealloc => (Helper::HeapTryRealloc, RtFn::TryRealloc),
            Heap::Free => (Helper::HeapFree, RtFn::Free),
        };
        if self.uses_alloc() {
            self.prelude_call(prelude, args)
        } else {
            Ok(self.rt_call(rt, args))
        }
    }

    /// Frees the memory of a `Buf<dyn Trait>` (of `cap` values, or one) at `p`, by its vtable's
    /// size and alignment.
    fn free_dyn(
        &mut self,
        p: Self::V,
        vt: Self::V,
        cap: Option<Self::V>,
    ) -> Result<(), CompileError> {
        let at = self.vtable_at(vtable::SIZE);
        let size = self.load_len(vt, at);
        let at = self.vtable_at(vtable::ALIGN);
        let align = self.load_len(vt, at);
        let bytes = match cap {
            Some(c) => self.mul(size, c),
            None => size,
        };
        self.heap(Heap::Free, &[p, bytes, align])?;
        Ok(())
    }

    // ----- an `Rc`'s bias --------------------------------------------------------------------

    /// Tells the scheduler of the channel ends in the value of type `ty` at `addr`, which an
    /// `Rc` the running task was moved shares ([`moddil_mir::Mono::shared`]): nothing, for a
    /// type that can own none there.
    fn shared(&mut self, addr: Self::V, ty: &Ty) -> Result<(), CompileError> {
        let does = self.mono().shared(ty);
        self.hand_over(does, addr)
    }

    /// Hands the running task the bias of each `Rc` the value of type `ty` at `addr` owns
    /// (`rc.task.2`): nothing, for a type that cannot own one.
    fn rebias(&mut self, addr: Self::V, ty: &Ty) -> Result<(), CompileError> {
        match self.mono().rebias(ty) {
            Some(Rebias::Dyn) => Err(CompileError::unsupported(
                "a `dyn` value moved to a task by itself",
            )),
            does => self.hand_over(does, addr),
        }
    }

    /// Runs `does` on the value at `addr`.
    fn hand_over(&mut self, does: Option<Rebias>, addr: Self::V) -> Result<(), CompileError> {
        match does {
            Some(Rebias::Claim(claim)) => {
                let f = self.declare(&claim)?;
                let vals = self.pass_value(Val::Scalar(addr), &Self::params(&f)[0])?;
                let span = self.cx().span;
                self.emit_call(Run::Direct(f), vals, None, span)
            }
            Some(Rebias::Glue(code)) => self.run_glue(&code, addr),
            Some(Rebias::Dyn) | None => Ok(()),
        }
    }

    /// The same of the `dyn` value at `addr` whose vtable is `vt`: the rebias glue of the type
    /// it holds, its vtable's [`vtable::MOVED`] word, if the type has any.
    fn rebias_dyn(&mut self, addr: Self::V, vt: Self::V) -> Result<(), CompileError> {
        let at = self.vtable_at(vtable::MOVED);
        let glue = self.load_word(vt, at);
        let (some, after) = (self.new_block(), self.new_block());
        let null = self.null();
        let none = self.cmp(Cmp::Eq, glue, null);
        self.branch(none, after, some);
        self.begin(some);
        self.run_glue_at(glue, addr)?;
        self.jump(after);
        self.begin(after);
        Ok(())
    }
}

impl<'a, 'db: 'a, E: Emit<'a, 'db>> Drops<'a, 'db> for E {}
