//! What is known of a body's loans: what each is of, by the body's signature, and what a value
//! of a type may hold. None of it changes as the body is followed, but for which loans are of an
//! allocator, known where one is installed.

use std::collections::BTreeSet;

use moddil_mir::{Body, Local, Operand, Place, Projection, Terminator};
use moddil_sema::{ItemTree, LangType, Ty};

use super::holders::Holders;
use super::loans::{Keeps, Loans, Part};
use moddil_sema::permits::{Flow, Permits, Reach};

/// What the item a body is of says of it.
#[derive(Default)]
pub(super) struct Of {
    /// Whether the signature the body's callers see declares a result that holds a borrow.
    pub(super) declares_borrow: bool,
    /// Whether the body is a closure's: its arguments arrive as one tuple, `_2`.
    pub(super) closure: bool,
    /// For a closure's body: the names of the locals it captured, in the order of its
    /// captures, for messages.
    pub(super) captured: Vec<Option<String>>,
    /// For a closure's body: whether it is called once, by value, so that it may give away
    /// a `&mut` it captured (`view.borrow.7`).
    pub(super) once: bool,
    /// Whether what the body fails with, as it is declared, may hold a borrow.
    pub(super) fails: bool,
    /// Whether the body is an impl's method of a trait.
    pub(super) of_trait: bool,
    /// How many of its parameters are written: the handlers it is given come after them.
    pub(super) written_params: u32,
    /// Whether the body is a destructor, which may move fields out of its `self` (`_1`).
    pub(super) destructor: bool,
    /// Whether the body is a const's computed when compiling, whose result is frozen with what
    /// it borrows (`comptime.static.3`).
    pub(super) static_result: bool,
}

/// A body, with its loans and what its signature says of them.
pub(super) struct Facts<'a> {
    pub(super) body: &'a Body,
    pub(super) items: &'a ItemTree,
    pub(super) of: Of,
    /// What the signature the body's callers see permits (`view.borrow.3`).
    pub(super) permits: Permits,
    /// Which of the types the body's own signature names reach which (`view.borrow.4`);
    /// `None` where there is no signature.
    graph: Option<Reach<'a>>,
    loans: Loans,
    /// The types a bound in scope says hold no borrow (`alloc.owned.1`).
    owned: &'a [Ty],
    /// The types a bound in scope says are allocators ([`ItemTree::allocators`]).
    allocators: &'a [Ty],
}

impl<'a> Facts<'a> {
    pub(super) fn new(
        (body, items): (&'a Body, &'a ItemTree),
        (permits, graph): (Permits, Option<Reach<'a>>),
        of: Of,
        (owned, allocators): (&'a [Ty], &'a [Ty]),
    ) -> Self {
        let loans = Loans::of_body(body, items, of.closure, (owned, allocators));
        Facts {
            body,
            items,
            of,
            permits,
            graph,
            loans,
            owned,
            allocators,
        }
    }

    pub(super) fn loans(&self) -> &Loans {
        &self.loans
    }

    /// Whether a value of type `ty` holds borrows, or may: one of a type not known here.
    pub(super) fn may_borrow(&self, ty: &Ty) -> bool {
        self.items.is_view(ty) || self.items.may_be_view_but(ty, self.owned)
    }

    /// Whether a value of type `ty` may be an allocator, or give a way to one.
    pub(super) fn may_allocate(&self, ty: &Ty) -> bool {
        self.items.may_allocate(ty, self.allocators)
    }

    /// The loans of the allocator in `from`, a `with Alloc` block's (`alloc.view.1`): what
    /// the block allocates holds them.
    pub(super) fn install(&mut self, from: Local, h: &Holders) -> BTreeSet<usize> {
        let lent = h[from.index()].clone();
        self.loans.install(&lent);
        lent
    }

    pub(super) fn name(&self, p: &Place) -> String {
        let mut s = match self.body.locals[p.local.index()].name.as_deref() {
            // A captured local, by its name.
            Some("{captures}") => {
                let named = match p.projection.first() {
                    Some(Projection::Field(k)) => self.of.captured.get(*k as usize),
                    _ => None,
                };
                return match named {
                    Some(Some(name)) => format!("the closure's captured `{name}`"),
                    _ => "what the closure captured".to_string(),
                };
            }
            Some("{arguments}") => return "what the closure is given".to_string(),
            Some(name) => name.to_string(),
            None => "a temporary".to_string(),
        };
        let mut indirect = false;
        for e in &p.projection {
            match e {
                Projection::Field(i) => s = format!("{s}.{i}"),
                Projection::Downcast(_) => {}
                Projection::Deref => {
                    indirect = true;
                    s = format!("*{s}");
                }
                Projection::Index(_) => s = format!("{s}[…]"),
                Projection::Subslice(..) => s = format!("{s}[…..…]"),
            }
        }
        let _ = indirect;
        // A name that is a description already (a handler's) is not quoted.
        if s.starts_with("the ") {
            return s;
        }
        format!("`{s}`")
    }

    /// The loans flowing out of an operand: those its local holds, if it is a borrow or a view,
    /// or a part of one that is a borrow or a view (a view's field).
    pub(super) fn flows(&self, o: &Operand, h: &Holders) -> BTreeSet<usize> {
        let (Operand::Copy(p) | Operand::Move(p)) = o else {
            return BTreeSet::new();
        };
        let ty = self.body.place_ty(self.items, p);
        // What an allocator gave goes where the value does, whatever its type shows
        // (`alloc.view.1`), unless the type can hold no memory.
        let heap = self.loans.any_of_allocators() && self.items.may_own_heap(&ty);
        let lent = |cx: &Self, l: usize| heap && cx.loans.of_allocator(l);
        let mut held = if p.projection.is_empty() {
            h[p.local.index()].clone()
        } else if !self.may_borrow(&ty) {
            if !heap {
                return BTreeSet::new();
            }
            let mut held = self.held_in(p, h);
            held.retain(|&l| lent(self, l));
            return held;
        } else {
            self.held_in(p, h)
        };
        held.retain(|&l| lent(self, l) || self.may_carry(&ty, l));
        held
    }

    /// The loans a value in `local` holds or reaches: its own, and those of each place one
    /// of them borrows, and so on.
    pub(super) fn reach(&self, local: Local, h: &Holders) -> BTreeSet<usize> {
        let mut out = BTreeSet::new();
        let mut todo = vec![local];
        let mut seen = Vec::new();
        while let Some(l) = todo.pop() {
            if seen.contains(&l) {
                continue;
            }
            seen.push(l);
            for &li in &h[l.index()] {
                if out.insert(li) && self.loans[li].param.is_none() {
                    todo.push(self.loans[li].place.local);
                }
            }
        }
        out
    }

    /// Whether a value of type `ty` may hold loan `l` (`view.borrow.4`). One that holds a
    /// borrow as written, or a `dyn` value in a place of its own, may hold any. One that
    /// holds neither holds a borrow only in the values of the type parameters it names:
    /// what the body's own signature lets reach one of them, since the body cannot make a
    /// value of a type parameter, or put anything in one, but by what its bounds give it.
    pub(super) fn may_carry(&self, ty: &Ty, l: usize) -> bool {
        let hidden = self.items.holds_where(ty, &|t| matches!(t, Ty::Opaque(_)));
        if self.items.is_view(ty) || self.items.owns_dyn(ty) || hidden {
            return true;
        }
        if !self.items.may_be_view_but(ty, self.owned) {
            // A type that holds no borrow: only what the allocator that gave its memory
            // lends it (`alloc.view.1`), a borrow as written.
            return self.unknown_ty(l).is_none()
                && !self.items.holds_where(ty, &|t| matches!(t, Ty::Param(..)));
        }
        let Some(g) = &self.graph else {
            return true;
        };
        let into = g.named(ty);
        // No type parameter in it: an associated type of a type that is known, which may
        // hold any borrow.
        into.is_empty() || self.reaches(l, &into)
    }

    /// Whether what loan `l` stands for may come to be held by a value of one of the nodes
    /// `into` of the body's signature: what a parameter of a type that shows no borrow
    /// holds is a value of the type parameters its type names; any other loan is a borrow as
    /// written.
    fn reaches(&self, l: usize, into: &[usize]) -> bool {
        let Some(g) = &self.graph else {
            return true;
        };
        let from = match self.unknown_ty(l) {
            Some(ty) if self.items.owns_dyn(ty) => return true,
            Some(ty) => g.named(ty),
            // A borrow as written: one the bounds may make a type parameter's value of.
            None if self.lent_ty(l).is_some_and(|place| !g.lends_of(&place)) => return false,
            None => vec![g.written_node()],
        };
        from.is_empty() || from.iter().any(|&a| into.iter().any(|&b| g.reaches(a, b)))
    }

    /// The type of the place loan `l` is a borrow of, where it is one borrow as written: one
    /// made here, or the one passed for a parameter.
    fn lent_ty(&self, l: usize) -> Option<Ty> {
        let loan = &self.loans[l];
        if loan.param.is_none() {
            return Some(self.body.place_ty(self.items, &loan.place));
        }
        let ty = match (&self.body.locals[loan.place.local.index()].ty, loan.elem) {
            (Ty::Tuple(ts), Some(k)) if self.of.closure => ts.get(k as usize)?,
            (ty, _) => ty,
        };
        match (ty, loan.part) {
            (Ty::Ref(_, to), Part::Passed) => Some((**to).clone()),
            _ => None,
        }
    }

    /// For loan `l`, what a parameter of the body of a type that shows no borrow holds: the
    /// parameter's declared type.
    fn unknown_ty(&self, l: usize) -> Option<&Ty> {
        let loan = &self.loans[l];
        if !loan.unknown {
            return None;
        }
        match (&self.body.locals[loan.place.local.index()].ty, loan.elem) {
            (Ty::Tuple(ts), Some(k)) if self.of.closure => ts.get(k as usize),
            (ty, _) => Some(ty),
        }
    }

    /// Whether loan `g` may be put in what loan `t` stands for. What a parameter of a type
    /// that shows no borrow holds is a value of the type parameters its type names: a call
    /// puts there only what the body's own signature lets reach one of them
    /// (`view.borrow.4`). A `dyn` value in a place of its own may be put anything.
    pub(super) fn may_enter(&self, t: usize, g: usize) -> bool {
        let (Some(graph), Some(ty)) = (&self.graph, self.unknown_ty(t)) else {
            return true;
        };
        if self.items.owns_dyn(ty) {
            return true;
        }
        if self.unknown_ty(g).is_none() && graph.keeps_nothing(ty) {
            return false;
        }
        let into = graph.named(ty);
        into.is_empty() || self.reaches(g, &into)
    }

    /// The loans a value read out of the place `p`, a part of its local, may hold: those the
    /// local holds; for a part reached through a borrow, not the borrow passed for a
    /// parameter, since a value there holds no borrow of itself, unless what a borrow the
    /// local holds is of holds it (a local view built from the parameter); and, for one of a
    /// closure's arguments, not the other arguments'.
    pub(super) fn held_in(&self, p: &Place, h: &Holders) -> BTreeSet<usize> {
        let mut held = if p.is_indirect() {
            let mut out = BTreeSet::new();
            self.content(p.local, h, &mut Vec::new(), &mut out);
            out
        } else {
            h[p.local.index()].clone()
        };
        if self.of.closure
            && (p.local == Local(1) || p.local == Local(2))
            && let Some(Projection::Field(k)) = p.projection.first()
        {
            let own = Some(p.local.0 - 1);
            held.retain(|&l| {
                self.loans[l].param != own || self.loans[l].elem.is_none_or(|e| e == *k)
            });
        }
        held
    }

    /// What the value a borrow in `local` points to may hold: the loans the local holds but
    /// the borrows passed for parameters, which the local is; and what the places it borrows
    /// hold.
    fn content(&self, local: Local, h: &Holders, seen: &mut Vec<Local>, out: &mut BTreeSet<usize>) {
        if seen.contains(&local) {
            return;
        }
        seen.push(local);
        for &l in &h[local.index()] {
            let loan = &self.loans[l];
            match loan.param {
                Some(_) if loan.part == Part::Passed => {}
                Some(_) => {
                    out.insert(l);
                }
                // A borrow made here is one the local is: what its place holds.
                None => {
                    if loan.place.is_indirect() {
                        self.content(loan.place.local, h, seen, out);
                    } else {
                        out.extend(h[loan.place.local.index()].iter().copied());
                    }
                }
            }
        }
    }

    /// Which argument of the signature its callers see loan `l`, a parameter's, is of: a
    /// closure's captures are argument 0, and its arguments, which arrive as one tuple, the
    /// others.
    pub(super) fn slot(&self, l: usize) -> usize {
        let loan = &self.loans[l];
        let p = loan.param.unwrap_or_default() as usize;
        match (self.of.closure, p) {
            (false, p) => p,
            (true, 0) => 0,
            (true, 1) => 1 + loan.elem.unwrap_or_default() as usize,
            (true, _) => usize::MAX,
        }
    }

    /// What of its argument loan `l`, a parameter's, is (`view.borrow.3`): the borrow passed,
    /// or what it holds. What a closure captured is all held, but a `&mut` borrow, which a
    /// closure that may be called again only lends (`view.borrow.7`).
    pub(super) fn part(&self, l: usize) -> Flow {
        let loan = &self.loans[l];
        match loan.part {
            Part::Held => Flow::Held,
            Part::Passed if self.of.closure && loan.param == Some(0) => {
                if loan.mutable && !self.of.once {
                    Flow::Passed
                } else {
                    Flow::Held
                }
            }
            // The borrow a parameter declared by value is: held, like all of the value.
            Part::Passed if !self.permits.by_ref(self.slot(l)) => Flow::Held,
            Part::Passed => Flow::Passed,
        }
    }

    /// The loans of an argument a signature permits to be somewhere, by `flow`: `f` is what
    /// the argument holds, and `by_ref` says the parameter is declared a borrow, so that what
    /// it holds is what the value it points to does.
    pub(super) fn permitted(
        &self,
        flow: Flow,
        by_ref: bool,
        f: &BTreeSet<usize>,
        h: &Holders,
    ) -> BTreeSet<usize> {
        match flow {
            Flow::No => BTreeSet::new(),
            Flow::Held if by_ref => {
                let mut out = BTreeSet::new();
                for &li in f {
                    let loan = &self.loans[li];
                    match loan.param {
                        // A borrow made here: what its place holds.
                        None if loan.place.is_indirect() => {
                            out.extend(self.held_in(&loan.place, h));
                        }
                        None => out.extend(h[loan.place.local.index()].iter().copied()),
                        Some(_) if self.is_passed(li) => {}
                        Some(_) => {
                            out.insert(li);
                        }
                    }
                }
                out
            }
            _ => f.clone(),
        }
    }

    /// Whether loan `l` is the borrow a parameter is, of what it points to.
    fn is_passed(&self, l: usize) -> bool {
        let loan = &self.loans[l];
        loan.param.is_some() && loan.part == Part::Passed
    }

    /// Whether loan `l` is a borrow its holder is, not one what that points to holds: one
    /// made here, or the one passed for a parameter.
    pub(super) fn is_borrow(&self, l: usize) -> bool {
        self.loans[l].param.is_none() || self.is_passed(l)
    }

    /// Whether a borrow can be put in the place loan `l` borrows, or in what it holds.
    pub(super) fn target(&self, l: usize) -> Keeps {
        let loan = &self.loans[l];
        if loan.param.is_some() {
            // What a parameter's value holds is changed through it only where the
            // function can: not through a value of a type parameter no bound is on.
            if loan.target == Keeps::Unknown && loan.part == Part::Held && !self.of.closure {
                let held = match &self.body.locals[loan.place.local.index()].ty {
                    Ty::Ref(_, to) => to,
                    ty => ty,
                };
                if self.graph.as_ref().is_some_and(|g| !g.changes(held)) {
                    return Keeps::No;
                }
            }
            return loan.target;
        }
        if !loan.mutable {
            return Keeps::No;
        }
        let ty = self.body.place_ty(self.items, &loan.place);
        if self.items.is_view(&ty) {
            Keeps::View
        } else if self.items.may_be_view_but(&ty, self.owned) {
            Keeps::Unknown
        } else {
            Keeps::No
        }
    }

    /// Whether the place `p`, reached through a borrow its local holds, goes on through a
    /// borrow that what the first points to holds (`*(*self).xs`, not `(*self).buf`): it is
    /// then no part of what the local's borrow is of.
    pub(super) fn through_held(&self, p: &Place) -> bool {
        let mut derefs = 0;
        for (k, proj) in p.projection.iter().enumerate() {
            if *proj != Projection::Deref {
                continue;
            }
            let through = self.body.prefix_ty(self.items, p, k);
            if matches!(through, Ty::Ref(..) | Ty::Ptr(..)) {
                derefs += 1;
            }
        }
        derefs > 1
    }

    /// Whether loan `l` is a reborrow through a `&mut` held by a value the closure owns,
    /// which has a destructor (`view.borrow.7`): that runs when the closure is dropped (by
    /// the call itself, where the closure is called by value), and could change what the
    /// borrow points to. A closure that drops what it captured in its body is refused
    /// where it does.
    pub(super) fn through_guard(&self, l: usize) -> bool {
        let loan = &self.loans[l];
        self.of.closure
            && loan.param.is_none()
            && loan.place.is_indirect()
            && loan.place.local == Local(1)
            && !self.drops_captures()
            && self.capture_drops(&loan.place)
            && !self.through_borrow(&loan.place, true)
    }

    /// Whether the closure's body drops what it captured: it owns its captures, having
    /// moved one out.
    fn drops_captures(&self) -> bool {
        self.body.blocks.iter().any(
            |b| matches!(&b.terminator, Terminator::Drop { place, .. } if place.local == Local(1)),
        )
    }

    /// Whether the capture the place `p` is in, a part of what a closure captured, runs
    /// code when it is dropped.
    pub(super) fn capture_drops(&self, p: &Place) -> bool {
        let captures = &self.body.locals[p.local.index()].ty;
        let ty = match (captures, p.projection.first()) {
            (Ty::Tuple(ts), Some(Projection::Field(k))) => ts.get(*k as usize),
            _ => None,
        };
        match ty {
            Some(ty) => moddil_sema::Solver::new(self.items, &[]).needs_drop(ty),
            None => true,
        }
    }

    /// Whether the place `p` is reached through a borrow or a raw pointer: through a
    /// shared borrow or a raw pointer only, if `shared`.
    /// Whether the place `p` goes through a shared borrow, with no raw pointer after it (what
    /// a raw pointer points to is the `unsafe` block's to answer for, wherever the pointer
    /// was read from).
    pub(super) fn through_shared(&self, p: &Place) -> bool {
        let mut shared = false;
        for (k, proj) in p.projection.iter().enumerate() {
            if *proj == Projection::Deref {
                match self.body.prefix_ty(self.items, p, k) {
                    Ty::Ref(false, _) => shared = true,
                    Ty::Ptr(..) => shared = false,
                    _ => {}
                }
            }
        }
        shared
    }

    pub(super) fn through_borrow(&self, p: &Place, shared: bool) -> bool {
        p.projection.iter().enumerate().any(|(k, proj)| {
            *proj == Projection::Deref
                && match self.body.prefix_ty(self.items, p, k) {
                    Ty::Ref(unique, _) => !(unique && shared),
                    Ty::Ptr(..) => true,
                    _ => false,
                }
        })
    }

    /// Whether the place `p` goes through a `&mut` borrow held by what another borrow points
    /// to (`*(*self).r` for a field `r: &mut T`).
    pub(super) fn through_unique(&self, p: &Place) -> bool {
        let mut derefs = 0;
        for (k, proj) in p.projection.iter().enumerate() {
            if *proj != Projection::Deref {
                continue;
            }
            match self.body.prefix_ty(self.items, p, k) {
                Ty::Ref(true, _) if derefs > 0 => return true,
                Ty::Ref(..) | Ty::Ptr(..) => derefs += 1,
                _ => {}
            }
        }
        false
    }

    /// What the place of loan `t` can hold a borrow of, by its type: what a parameter points
    /// to, or what it holds borrows of.
    pub(super) fn holder_ty(&self, t: usize) -> Option<Ty> {
        let l = &self.loans[t];
        if l.param.is_none() {
            return Some(self.body.place_ty(self.items, &l.place));
        }
        let ty = match (&self.body.locals[l.place.local.index()].ty, l.elem) {
            (Ty::Tuple(ts), Some(k)) => ts.get(k as usize),
            (ty, _) => Some(ty),
        };
        match (ty, l.part) {
            (Some(Ty::Ref(_, to)), _) => Some((**to).clone()),
            (Some(ty), Part::Held) => Some(ty.clone()),
            _ => None,
        }
    }

    /// The type of the parameter loan `l` is of, if it is of one: of the argument, for a
    /// closure's, whose arguments are one parameter, a tuple of them.
    pub(super) fn param_ty(&self, l: usize) -> Option<&Ty> {
        let loan = &self.loans[l];
        let ty = &self.body.locals.get(loan.param? as usize + 1)?.ty;
        match (ty, loan.elem) {
            (Ty::Tuple(ts), Some(k)) => ts.get(k as usize),
            (ty, None) => Some(ty),
            _ => None,
        }
    }

    /// Whether loan `l` is of a parameter that is a borrow of a scope's handle: the borrow,
    /// or what the handle holds.
    pub(super) fn of_scope(&self, l: usize) -> bool {
        matches!(self.param_ty(l), Some(Ty::Ref(_, to))
            if to.adt().is_some_and(|a| self.items.lang(LangType::Scope) == Some(a)))
    }

    /// Whether a value of type `ty` can hold loan `l`: a borrow of the loan's place, or of
    /// what its parameter points to. A borrow a task's result holds is not one of the scope
    /// the task borrows.
    pub(super) fn may_hold(&self, ty: &Ty, l: usize) -> bool {
        let loan = &self.loans[l];
        let of = match loan.param {
            None => self.body.place_ty(self.items, &loan.place),
            Some(_) if loan.part == Part::Passed => match self.param_ty(l) {
                Some(Ty::Ref(_, to)) => (**to).clone(),
                _ => return true,
            },
            Some(_) => return true,
        };
        self.items.may_borrow_of(ty, &of)
    }
}

/// The part of `p` before its first `Deref`: the local storage a use of `p` touches directly.
pub(super) fn direct(p: &Place) -> Place {
    let end = p
        .projection
        .iter()
        .position(|e| *e == Projection::Deref)
        .unwrap_or(p.projection.len());
    Place {
        local: p.local,
        projection: p.projection[..end].to_vec(),
    }
}
