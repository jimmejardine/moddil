//! `&mut` borrows other than the tile's (`gpu.kernel.2`): copied in and out.
//!
//! A borrow is the value it borrows, so a `&mut` one is a copy, and what is written through
//! it is written to the copy. The copy is then written back to where it was borrowed from,
//! there and then, so the place borrowed is always as the CPU would have it:
//!
//! - **Where a copy goes back** is known from the body: the place a `&mut` was taken of
//!   (`r = &mut x`), or the place a value holding one was moved from (`s = move r`, a closure
//!   made of what it captured), which holds the same borrow. After a write to a place, each
//!   copy it is part of (or that is part of it) is written back, and so on from there.
//! - **A call** is given the copies, and the callee leaves each parameter that holds a `&mut`
//!   in a variable of the thread's own as it returns, which the caller reads back into the
//!   argument, and writes back from there.
//!
//! What cannot be followed so is still not a kernel's: a `&mut` borrow of a slice (a slice is
//! a copy of its array), one a function gives back, one of several places, and one whose
//! place would no longer be the same when it is written back (an element whose index has
//! changed, a variable assigned again).

use moddil_cast::Fit;
use moddil_mir::CompileError;
use moddil_mir::{AggregateKind, Operand, Place, Projection, Rvalue, Statement, Terminator};
use moddil_sema::Ty;
use naga::{GlobalVariable, Handle};

use super::FnLowering;

/// The `&mut` borrows of one body.
#[derive(Default)]
pub(super) struct Borrows {
    /// Each place that holds a copy (a `&mut`, or a value with one in it), without the borrows
    /// it is read through, with where the copy is written back.
    back: Vec<(Place, Place)>,
    /// How many of the body's statements and calls assign each local.
    assigned: Vec<u32>,
    /// The parameters that hold a `&mut`, each with the variable it is left in as the
    /// function returns.
    pub(super) outs: Vec<(usize, Handle<GlobalVariable>)>,
}

/// `place` without the borrows it is read through, which go nowhere.
fn direct(place: &Place) -> Place {
    Place {
        local: place.local,
        projection: (place.projection.iter())
            .filter(|p| !matches!(p, Projection::Deref))
            .copied()
            .collect(),
    }
}

impl FnLowering<'_, '_, '_> {
    /// Whether a value of type `t` holds a `&mut` borrow other than the tile's: what is
    /// written through it must be written back.
    pub(super) fn carries(&self, t: &Ty) -> bool {
        match t {
            Ty::Ref(true, inner) => !self.l.types.is_tile(inner),
            // Nothing is written through a shared borrow, whatever it borrows.
            Ty::Ref(false, _) | Ty::Ptr(..) => false,
            Ty::Refined(..) => self.carries(&self.l.items.base(t)),
            Ty::Closure(c) => c.captures.iter().any(|t| self.carries(&self.concrete(t))),
            Ty::Array(e, _) => self.carries(e),
            _ => {
                let fields = self.l.types.fields(t).into_iter().flatten();
                let variants = (self.l.types.variants(t).into_iter().flatten()).flatten();
                fields
                    .chain(variants)
                    .any(|t| self.carries(&self.concrete(&t)))
            }
        }
    }

    /// Finds the body's `&mut` borrows, before any of it is lowered: where each copy goes back.
    /// The error is a borrow that cannot be followed.
    pub(super) fn find_borrows(&mut self) -> Result<(), CompileError> {
        let body = self.body;
        let mut assigned = vec![0; body.locals.len()];
        let through = |p: &Place| p.projection.contains(&Projection::Deref);
        for block in &body.blocks {
            for s in &block.statements {
                if let Statement::Assign(p, _) = s
                    && !through(p)
                {
                    assigned[p.local.index()] += 1;
                }
            }
            if let Terminator::Call { dest, .. } = &block.terminator
                && !through(dest)
            {
                assigned[dest.local.index()] += 1;
            }
        }
        self.borrows.assigned = assigned;
        let reached = self.reached();
        for (block, _) in body.blocks.iter().zip(reached).filter(|(_, r)| *r) {
            for (s, span) in block.statements.iter().zip(&block.spans) {
                self.l.at = Some((body.src, *span));
                if let Statement::Assign(place, rv) = s {
                    self.find_borrow(place, rv)?;
                }
            }
            self.l.at = Some((body.src, block.call_site()));
            if let Terminator::Call { dest, .. } = &block.terminator
                && self.carries(&self.place_ty(dest))
            {
                return Err(CompileError::unsupported(
                    "a function that gives a `&mut` borrow, in a kernel",
                ));
            }
        }
        self.l.at = None;
        Ok(())
    }

    /// What `place = rv` says of where copies go back.
    fn find_borrow(&mut self, place: &Place, rv: &Rvalue) -> Result<(), CompileError> {
        let ty = self.place_ty(place);
        match rv {
            Rvalue::Ref(true, of) if !self.l.types.is_tile(&self.place_ty(of)) => {
                let slice = self.l.types.slice_elem(&self.place_ty(of)).is_some()
                    || matches!(of.projection.last(), Some(Projection::Subslice(..)));
                if slice {
                    return Err(CompileError::unsupported(
                        "a `&mut` borrow of a slice in a kernel: a slice there is a \
                                copy of its array",
                    ));
                }
                self.goes_back(place, of, false)
            }
            Rvalue::Ref(..) => Ok(()),
            Rvalue::Use(Operand::Move(from) | Operand::Copy(from)) if self.carries(&ty) => {
                self.goes_back(place, from, true)
            }
            Rvalue::Aggregate(kind, parts) if self.carries(&ty) => {
                for (k, part) in parts.iter().enumerate() {
                    let (Operand::Move(from) | Operand::Copy(from)) = part else {
                        continue;
                    };
                    if !self.carries(&self.operand_ty(part)) {
                        continue;
                    }
                    let k = k.fit::<u32>();
                    let held = match kind {
                        AggregateKind::Array => {
                            return Err(CompileError::unsupported(
                                "an array of `&mut` borrows in a kernel",
                            ));
                        }
                        AggregateKind::Adt { variant, .. }
                            if self.l.types.variants(&ty).is_some() =>
                        {
                            place.downcast(*variant).field(k)
                        }
                        _ => place.field(k),
                    };
                    self.goes_back(&held, from, true)?;
                }
                Ok(())
            }
            _ if self.carries(&ty) => Err(CompileError::unsupported(format!(
                "a `&mut` borrow made by `{rv:?}` in a kernel: where it is written back is \
                 not known"
            ))),
            _ => Ok(()),
        }
    }

    /// The copy at `held` goes back to `to`: the place it borrows, or (`same`) the place it
    /// was moved from, which holds the same borrow.
    fn goes_back(&mut self, held: &Place, to: &Place, same: bool) -> Result<(), CompileError> {
        let again = |l: moddil_mir::Local| self.borrows.assigned[l.index()] > 1;
        if (to.projection.iter()).any(|p| matches!(p, Projection::Index(l) if again(*l))) {
            return Err(CompileError::unsupported(
                "a `&mut` borrow of an element whose index is assigned again, in a \
                        kernel",
            ));
        }
        if same && !to.projection.contains(&Projection::Deref) && again(to.local) {
            return Err(CompileError::unsupported(
                "a value holding a `&mut` borrow, moved from a variable that is \
                        assigned again, in a kernel",
            ));
        }
        let held = direct(held);
        match self.borrows.back.iter().find(|(h, _)| *h == held) {
            Some((_, was)) if was == to => Ok(()),
            Some(_) => Err(CompileError::unsupported(
                "a `&mut` borrow of one of several places in a kernel",
            )),
            None => {
                self.borrows.back.push((held, to.clone()));
                Ok(())
            }
        }
    }

    /// After a write to `place`: each copy it is part of, or that is part of it, is written
    /// back, and what that writes in turn.
    pub(super) fn written(&mut self, place: &Place) -> Result<(), CompileError> {
        self.written_from(place, 0)
    }

    fn written_from(&mut self, place: &Place, depth: u32) -> Result<(), CompileError> {
        if self.borrows.back.is_empty() {
            return Ok(());
        }
        if depth > 32 {
            return Err(CompileError::unsupported(
                "`&mut` borrows that go back to each other, in a kernel",
            ));
        }
        let at = direct(place);
        let part = |a: &Place, b: &Place| {
            a.local == b.local
                && (a.projection.starts_with(&b.projection)
                    || b.projection.starts_with(&a.projection))
        };
        let hits: Vec<(Place, Place)> = (self.borrows.back.iter())
            .filter(|(held, _)| part(held, &at))
            .cloned()
            .collect();
        for (held, to) in hits {
            let Some((from, _)) = self.place(&held)? else {
                continue;
            };
            let value = self.w.load(from);
            let Some((into, _)) = self.place(&to)? else {
                continue;
            };
            self.w.store(into, value);
            self.written_from(&to, depth + 1)?;
        }
        Ok(())
    }

    /// A variable of the thread's own for each parameter that holds a `&mut`, which the
    /// function leaves it in as it returns.
    pub(super) fn declare_outs(&mut self) -> Result<(), CompileError> {
        for i in 1..=self.body.arg_count {
            if !self.carries(&self.local_ty(i)) {
                continue;
            }
            let Some(ty) = self.local_naga_ty(i)? else {
                continue;
            };
            let n = self.l.module.global_variables.len();
            let g = crate::bindings::private(&mut self.l.module, &format!("out{n}_a{i}"), ty);
            self.borrows.outs.push((i, g));
        }
        Ok(())
    }

    /// As the function returns: each parameter that holds a `&mut`, left where the caller
    /// reads it.
    pub(super) fn leave_outs(&mut self) {
        for (i, g) in self.borrows.outs.clone() {
            if let Some(value) = self.var_value(i) {
                let to = self.w.global(g);
                self.w.store(to, value);
            }
        }
    }

    /// After a call of `function` with `args`: each argument that holds a `&mut` is as the
    /// callee left it, and is written back.
    pub(super) fn take_outs(
        &mut self,
        function: Handle<naga::Function>,
        args: &[Operand],
    ) -> Result<(), CompileError> {
        let Some(outs) = self.l.outs.get(&function).cloned() else {
            return Ok(());
        };
        for (i, g) in outs {
            let Some(Operand::Move(arg) | Operand::Copy(arg)) = args.get(i - 1) else {
                return Err(CompileError::unsupported(
                    "a `&mut` borrow given to a function, not from a place, in a \
                            kernel",
                ));
            };
            let value = self.w.global_value(g);
            if let Some((to, _)) = self.place(arg)? {
                self.w.store(to, value);
                self.written(arg)?;
            }
        }
        Ok(())
    }
}
