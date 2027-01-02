//! What a function of a struct's own impls may leave broken, and where it is asked
//! (`contract.invariant.1`).
//!
//! Such a function may break the struct's invariants while it runs, in the structs it holds
//! alone ([`moddil_sema::own_structs`]): a local that is one, or what a parameter borrows. Every
//! other place of the type is asked after each change, as anywhere else ([`Builder::holders`]).
//!
//! A struct held broken must not be seen by other code, and code sees it only if the function
//! uses it whole: moves or copies it, borrows it, copies the borrow a parameter is, or assigns
//! the parameter another. Those are few forms of MIR, and every way out of the function (an
//! argument, a part of another value, a capture, a result, a `dyn` borrow) is made of them. So
//! the built body is read for them ([`Builder::ask_own`]), and the struct is asked before each,
//! but for a borrow given to a call of a function of the struct's own impls and to nothing
//! else. Nothing has to list the ways out. Once it is borrowed the borrow checker lets nothing
//! change it through its own name while the borrow is used, and what is changed through the
//! borrow is asked after each change.

use moddil_cast::Fit;
use moddil_sema::hir::LocalId;
use moddil_sema::{Answer, Callee, Container, Item, LangTrait, Ty};
use std::collections::HashMap;

use super::{Builder, idx};
use crate::{BlockId, Body, Local, Operand, Place, Projection, Rvalue, Statement, Terminator};

/// A struct a function of its own impls holds.
#[derive(Clone)]
struct OwnHeld {
    /// The local it is, or the parameter that borrows it.
    local: Local,
    /// For a parameter's: whether the borrow is `&mut`.
    borrow: Option<bool>,
    ty: Ty,
}

impl OwnHeld {
    /// Where the struct is.
    fn place(&self) -> Place {
        match self.borrow {
            Some(_) => Place::local(self.local).deref(),
            None => Place::local(self.local),
        }
    }
}

/// How a temporary is used.
enum Use {
    /// It is argument `k` of the call that ends the block.
    Argument(BlockId, usize),
    /// Another local is given its value, or a borrow of all it borrows.
    Given(Local),
    /// A part of what it borrows is read, changed or borrowed.
    Part,
    /// Anything else.
    Other,
}

impl Builder<'_> {
    /// The function built, if it is one of a struct's own impls that may leave the struct's
    /// invariants broken while it runs: not a closure's body, nor the invariants' own check.
    fn own_fn(&self) -> Option<moddil_sema::FnId> {
        match self.base {
            Item::Fn(f) if !self.in_closure && self.items.fns[f].name != "__holds" => Some(f),
            _ => None,
        }
    }

    /// The locals of the HIR that are structs the function built holds.
    pub(super) fn own_locals(&self) -> Vec<LocalId> {
        if self.own_fn().is_none() {
            return Vec::new();
        }
        moddil_sema::own_structs(self.items, self.hir, self.base, &|l| self.types.local(l))
    }

    /// Whether the value at `place` is a struct the function built holds, which it may leave
    /// broken until it uses it whole.
    fn holds_own(&self, place: &Place) -> bool {
        matches!(&place.projection[..], [] | [Projection::Deref])
            && self.own.iter().any(|&l| {
                self.locals[idx(l)] == Some(place.local)
                    && matches!(self.types.local(l), Ty::Ref(..)) != place.projection.is_empty()
            })
    }

    /// What a function of a struct's own impls was lent of that struct by `&mut`: each such
    /// parameter's place and type, `self` among them. They are checked however the function is
    /// left ([`super::ScopeItem::Invariants`]).
    pub(super) fn own_lent(&self) -> Vec<(Place, Ty)> {
        (self.own.iter())
            .filter_map(|&l| match self.types.local(l) {
                Ty::Ref(true, t) => {
                    Some((Place::local(self.locals[idx(l)]?).deref(), (*t).clone()))
                }
                _ => None,
            })
            .collect()
    }

    /// Checks the invariants of what the function was lent ([`Builder::own_lent`]), at its
    /// name.
    pub(super) fn own_invariants(&mut self) {
        let Some(f) = self.own_fn() else { return };
        let range = self.items.fns[f].name_range;
        for (place, ty) in self.own_lent() {
            self.invariant(place, &ty, range);
        }
    }

    /// The structs with invariants and the refined values that `place` is a part of, and the
    /// one it is itself if `whole`, innermost first, each with its type: what is asked once
    /// what is at `place` has changed. They are found through every projection, a field, an
    /// element, a variant's or what a borrow points to, as what a predicate or an invariant
    /// reads is. A struct the function built holds is not among them, as a refined one of it is
    /// (`type Q = P where …`), whose predicate its impls know nothing of.
    pub(super) fn holders(&mut self, place: &Place, whole: bool) -> Vec<(Ty, Place)> {
        let mut found = Vec::new();
        for n in (0..place.projection.len() + usize::from(whole)).rev() {
            // A value seen as one of its variants is asked as what it is.
            if n > 0 && matches!(place.projection[n - 1], Projection::Downcast(_)) {
                continue;
            }
            let part = Place {
                local: place.local,
                projection: place.projection[..n].to_vec(),
            };
            let ty = self.solver.deep(&self.cfg.place_ty(self.items, &part));
            let base = self.items.plain(&ty);
            if self.has_invariant(&base) && !(ty == base && self.holds_own(&part)) {
                found.push((base, part.clone()));
            }
            if matches!(ty, Ty::Refined(..)) {
                found.push((ty, part));
            }
        }
        found
    }

    /// Asks each struct the function built holds before each use of it whole, in the blocks
    /// built so far that are cleanup code, if `cleanup`, or are not.
    pub(super) fn ask_own(&mut self, cleanup: bool) {
        let held: Vec<OwnHeld> = (self.own.clone().into_iter())
            .filter_map(|l| {
                let local = self.locals[idx(l)]?;
                Some(match self.types.local(l) {
                    Ty::Ref(m, t) => OwnHeld {
                        local,
                        borrow: Some(m),
                        ty: (*t).clone(),
                    },
                    ty => OwnHeld {
                        local,
                        borrow: None,
                        ty,
                    },
                })
            })
            .collect();
        if held.is_empty() {
            return;
        }
        let uses = uses(self.cfg.body());
        // A local's own value came holding its invariants: only one changed here is asked.
        let held: Vec<OwnHeld> = (held.into_iter())
            .filter(|h| h.borrow.is_some() || changed(self.cfg.body(), h.local, &uses))
            .collect();
        let mut asked = Vec::new();
        for b in 0..self.cfg.body().blocks.len() {
            let block = &self.cfg.body().blocks[b];
            if block.cleanup != cleanup {
                continue;
            }
            for i in 0..=block.statements.len() {
                for h in &held {
                    let at = BlockId(b.fit::<u32>());
                    if self.hands_on(h, at, i, &uses) {
                        asked.push((at, i, h));
                    }
                }
            }
        }
        // The last first: what is before a use stays where it is as its block is split.
        for (b, i, h) in asked.into_iter().rev() {
            let (range, outer) = self.cfg.split(b, i);
            self.invariant(h.place(), &h.ty, range);
            self.cfg.join(&outer);
        }
    }

    /// Whether statement `i` of block `b`, or its terminator past the last, uses all of `h` as
    /// other code may see it.
    fn hands_on(&mut self, h: &OwnHeld, b: BlockId, i: usize, uses: &Uses) -> bool {
        let place = h.place();
        let body = self.cfg.body();
        let block = &body.blocks[b.index()];
        let named = |p: &Place| h.borrow.is_some() && *p == Place::local(h.local);
        // What the statement's value or an argument gives on, and to which temporaries.
        let mut given: Vec<Local> = Vec::new();
        let mut argument = None;
        match block.statements.get(i) {
            Some(Statement::Assign(to, value)) => {
                // The borrow a parameter is, replaced: nothing would ask the struct again.
                if h.borrow == Some(true) && named(to) {
                    return true;
                }
                match value {
                    Rvalue::Ref(_, p) if *p == place => given.push(to.local),
                    Rvalue::Ref(_, p) if named(p) => return true,
                    Rvalue::Use(Operand::Copy(p) | Operand::Move(p)) if named(p) => {
                        given.push(to.local);
                    }
                    other => {
                        let mut whole = false;
                        other.each_operand(&mut |o| whole |= is_whole(o, &place, &named));
                        return whole;
                    }
                }
                if !to.projection.is_empty() {
                    return true;
                }
            }
            Some(other) => {
                let mut whole = false;
                other.each_operand(&mut |o| whole |= is_whole(o, &place, &named));
                return whole;
            }
            None => {
                let terminator = block.terminator.clone();
                if let Terminator::Call { dest, .. } = &terminator
                    && h.borrow == Some(true)
                    && named(dest)
                {
                    return true;
                }
                let mut k = 0;
                let mut whole = false;
                terminator.each_operand(&mut |o| {
                    match o {
                        Operand::Copy(p) | Operand::Move(p) if named(p) => match argument {
                            None => argument = Some(k),
                            Some(_) => whole = true,
                        },
                        o => whole |= is_whole(o, &place, &named),
                    }
                    k += 1;
                });
                if whole {
                    return true;
                }
                return match (&terminator, argument) {
                    (Terminator::Call { callee, .. }, Some(k)) => !self.own_call(callee, k, &h.ty),
                    (_, Some(_)) => true,
                    (_, None) => false,
                };
            }
        }
        given.into_iter().any(|t| !self.only_own(t, &h.ty, uses, 0))
    }

    /// Whether the borrow of a struct of type `ty` that `t` holds goes to calls of the struct's
    /// own functions and nowhere else, `t` a temporary.
    fn only_own(&mut self, t: Local, ty: &Ty, uses: &Uses, depth: usize) -> bool {
        if t == Local::RETURN || self.cfg.body().locals[t.index()].name.is_some() || depth > 8 {
            return false;
        }
        uses.get(&t).into_iter().flatten().all(|u| match *u {
            Use::Part => true,
            Use::Other => false,
            Use::Given(to) => self.only_own(to, ty, uses, depth + 1),
            Use::Argument(b, k) => {
                let Terminator::Call { callee, .. } = &self.cfg.body().blocks[b.index()].terminator
                else {
                    return false;
                };
                let callee = callee.clone();
                self.own_call(&callee, k, ty)
            }
        })
    }

    /// Whether a call of `callee` runs a function that one of the impls of the struct `ty`
    /// defines, which takes a borrow of the struct as its argument `k`: code that knows it may
    /// be broken. A trait's default method is the trait's code, and what a closure or a `fn`
    /// value runs is not known.
    fn own_call(&mut self, callee: &Callee, k: usize, ty: &Ty) -> bool {
        let items = self.items;
        let Some(adt) = ty.adt() else { return false };
        let clone = items.lang(LangTrait::Clone);
        let takes = |f: moddil_sema::FnId| {
            let param = items.fns[f].params.get(k).map(|p| &p.ty);
            matches!(param, Some(Ty::Ref(_, t)) if t.adt() == Some(adt))
        };
        let (of, found) = match callee {
            Callee::Fn { func, .. } => {
                let Container::Impl(n) = items.fns[*func].container else {
                    return false;
                };
                let imp = &items.impls[n];
                let own = imp.self_ty.adt() == Some(adt) && takes(*func);
                (imp.trait_ref.as_ref().map(|t| t.trait_), own)
            }
            Callee::Trait { func, args } => {
                if args.first().map(|t| self.solver.deep(t)).as_ref() != Some(ty) {
                    return false;
                }
                let of = items.trait_of(*func);
                let name = &items.fns[*func].name;
                // Each impl of the trait for the struct defines it, whichever this is.
                let mut impls = (items.impls.iter())
                    .filter(|i| i.self_ty.adt() == Some(adt))
                    .filter(|i| i.trait_ref.as_ref().map(|t| t.trait_) == of)
                    .peekable();
                let own = impls.peek().is_some()
                    && impls.all(|i| {
                        (i.methods.iter()).any(|&m| items.fns[m].name == *name && takes(m))
                    });
                (of, own)
            }
        };
        // The clone of a struct that is `Copy` copies it as it is.
        found && !(of.is_some() && of == clone && self.is_copy(ty))
    }

    /// Whether `ty` is a struct with invariants (`contract.invariant.1`).
    pub(super) fn has_invariant(&mut self, ty: &Ty) -> bool {
        let Some(tr) = self.items.lang_ref(LangTrait::Invariant) else {
            return false;
        };
        matches!(ty, Ty::Adt(..)) && matches!(self.solver.implements(ty, &tr), Answer::Yes(_))
    }
}

/// Whether operand `o` is all of the value at `place`, or the borrow of it that `named` tells.
fn is_whole(o: &Operand, place: &Place, named: &dyn Fn(&Place) -> bool) -> bool {
    matches!(o, Operand::Copy(p) | Operand::Move(p) if p == place || named(p))
}

/// The uses of each local, but those that say nothing of its value (its storage's end, a
/// drop).
type Uses = HashMap<Local, Vec<Use>>;

fn uses(body: &Body) -> Uses {
    let mut found = Uses::new();
    let of = |p: &Place| match p.projection.len() {
        0 | 1 => Use::Other,
        _ => Use::Part,
    };
    for (b, block) in body.blocks.iter().enumerate() {
        for s in &block.statements {
            if let Statement::Assign(to, value) = s
                && to.projection.is_empty()
            {
                let whole = match value {
                    Rvalue::Use(Operand::Copy(p) | Operand::Move(p)) => {
                        p.projection.is_empty().then_some(p)
                    }
                    Rvalue::Ref(_, p) => {
                        matches!(p.projection[..], [Projection::Deref]).then_some(p)
                    }
                    _ => None,
                };
                if let Some(p) = whole {
                    found.entry(p.local).or_default().push(Use::Given(to.local));
                    continue;
                }
            }
            if let Statement::Assign(_, Rvalue::Ref(_, p)) = s {
                found.entry(p.local).or_default().push(of(p));
            }
            s.each_operand(&mut |o| {
                if let Operand::Copy(p) | Operand::Move(p) = o {
                    found.entry(p.local).or_default().push(of(p));
                }
            });
        }
        let call = matches!(block.terminator, Terminator::Call { .. });
        let mut k = 0;
        block.terminator.each_operand(&mut |o| {
            if let Operand::Copy(p) | Operand::Move(p) = o {
                let u = match p.projection.is_empty() && call {
                    true => Use::Argument(BlockId(b.fit::<u32>()), k),
                    false => of(p),
                };
                found.entry(p.local).or_default().push(u);
            }
            k += 1;
        });
    }
    found
}

/// Whether the body changes a part of the value of `local` where it is, itself or through a
/// borrow of the part, or of the value to reach the part by (`let Span { lo, .. } = &mut s;`).
fn changed(body: &Body, local: Local, uses: &Uses) -> bool {
    let part = |p: &Place| p.local == local && !p.projection.is_empty();
    let taken_apart = |t: Local| {
        let mut todo = vec![t];
        let mut seen = Vec::new();
        while let Some(t) = todo.pop() {
            if seen.contains(&t) {
                continue;
            }
            seen.push(t);
            for u in uses.get(&t).into_iter().flatten() {
                match u {
                    Use::Part => return true,
                    Use::Given(to) => todo.push(*to),
                    Use::Argument(..) | Use::Other => {}
                }
            }
        }
        false
    };
    body.blocks.iter().any(|b| {
        b.statements.iter().any(|s| match s {
            Statement::Assign(to, value) => {
                let lent = match value {
                    Rvalue::Ref(true, p) => {
                        part(p) || (*p == Place::local(local) && taken_apart(to.local))
                    }
                    _ => false,
                };
                part(to) || lent
            }
            _ => false,
        }) || match &b.terminator {
            Terminator::Call { dest, on_error, .. } => {
                part(dest) || on_error.as_ref().is_some_and(|(p, _)| part(p))
            }
            Terminator::Select { arms, .. } => (arms.iter())
                .any(|a| part(&a.result) || part(&a.error) || a.send.as_ref().is_some_and(part)),
            _ => false,
        }
    })
}
