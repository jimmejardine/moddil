//! Ownership and borrow checking on MIR (`specs/memory.md`: Rules): the `borrowck` query.
//!
//! The check is intraprocedural and flow-sensitive, in the style of Rust's non-lexical
//! lifetimes:
//!
//! - **Moves.** A forward analysis tracks the places that may have been moved out of. Using one
//!   again, or part of one, is an error (E0303) until it is assigned. Moving out of a place
//!   reached through a borrow is an error (E0304).
//! - **Loans.** Each `&` or `&mut` creates a loan of a place. A forward analysis tracks which
//!   loans each local may hold (copies, reborrows and calls returning borrows pass them on), and
//!   a backward liveness analysis says which locals are used later. A loan is *live* where a local
//!   holding it is live, so a borrow ends at its last use.
//! - **Conflicts.** Where a loan is live, its place may not be borrowed in a conflicting way
//!   (E0305), assigned or moved (E0306), or, for a `&mut` loan, used at all (E0307); and the
//!   local it borrows may not leave scope (E0308).
//! - **Returns.** A returned borrow must come from a borrowed parameter that the signature allows
//!   (E0308, E0310).
//! - **Allocators.** In a `with Alloc` block, what may hold memory the block's allocator gives
//!   (a call's result, a place borrowed `&mut`, or one with interior mutability borrowed) holds
//!   the loans of the allocator's borrow, so it lives no longer than the allocator and is not
//!   alive when the allocator is changed (`alloc.view.1`). A place the caller lent cannot be given
//!   such memory (E0317).
//! - **Unwinding.** A trap and a cancellation leave a body wherever it calls, checks or waits, and
//!   run its cleanup code, which the analyses follow from there as they do any other (`unwind.rs`,
//!   `stmt.defer.2`).
//! - **Drops.** Dropping a value is like moving it out, except that one that may have been moved
//!   already is not an error (a drop flag decides at run time). A value whose type has a
//!   destructor cannot be partly moved out of (E0314), except by its own destructor.

use moddil_cast::Fit;
use moddil_sema::{FnId, LangTrait, Seen};
use std::collections::{BTreeSet, HashSet};

use moddil_sema::{Code, Container, Db, Diagnostic, Item, ItemTree, Owner, Program, Ty};
use moddil_syntax::TextRange;

use moddil_mir::{Body, Local, Operand, Place, Projection, Rvalue, Statement, Terminator, mir};

mod calls;
mod escapes;
mod facts;
mod holders;
mod keeping;
mod leaving;
mod live;
mod loans;
mod memory;
mod moved;
mod permits;
mod unwind;

use calls::{Call, Callees};
use escapes::Escapes;
use facts::{Facts, Of, direct};
use holders::Holders;
use keeping::Keeping;
use leaving::Leaves;
use live::Live;
use loans::{Keeps, Point};
use memory::Memory;
use moved::{Moved, PlaceKey, held_on};
use permits::{Permits, Reach};

/// The trait's method that function `f`, of an impl of the trait, defines.
fn trait_method(items: &ItemTree, f: FnId) -> Option<FnId> {
    let sig = &items.fns[f];
    let Container::Impl(k) = sig.container else {
        return None;
    };
    let t = items.impls[k].trait_ref.as_ref()?;
    items.traits[t.trait_]
        .methods
        .iter()
        .copied()
        .find(|&m| items.fns[m].name == sig.name)
}

/// The ownership and borrow errors in `owner`.
pub fn borrowck<'db>(db: &'db dyn Db, owner: Owner<'db>) -> &'db Vec<Diagnostic> {
    &checked(db, owner).diagnostics
}

/// What the ownership and borrow check of a body finds.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
struct Checked {
    diagnostics: Vec<Diagnostic>,
    /// For a closure's body: the captures, by their place among them, that the value of an
    /// `escape` in it, or in a closure it makes, may hold a borrow of, or of what they hold
    /// (`view.borrow.8`). The function the `escape` returns from returns what they hold.
    escapes: Vec<u32>,
}

/// What the callers of the closure `c` see of its parameters (`view.borrow.6`): as the bound
/// it was written for declares them, or, for one written for no bound, lent, all of them.
fn closure_contract(db: &dyn Db, program: Program, c: &moddil_sema::ClosureTy) -> Vec<Seen> {
    let items = moddil_sema::item_tree(db, program);
    let item = Item::closure(c.owner, c.expr);
    let types = moddil_sema::infer(db, Owner::new(db, program, item.owner()));
    let expr = moddil_sema::hir::ExprId::from_raw(c.expr.into());
    match types.closure_seen(expr) {
        Some((seen, _)) if seen.len() == c.params.len() => seen.clone(),
        _ => Permits::strictest(items, &c.params),
    }
}

#[salsa::tracked(returns(ref))]
fn checked<'db>(db: &'db dyn Db, owner: Owner<'db>) -> Checked {
    let Some(body) = mir(db, owner).as_ref() else {
        return Checked::default();
    };
    let items = moddil_sema::item_tree(db, owner.program(db));
    // A destructor may move the fields out of its `self`.
    let drop = items.lang(LangTrait::Drop);
    let destructor = match owner.item(db) {
        Item::Fn(i) => match items.fns[i].container {
            Container::Impl(k) => {
                drop.is_some() && items.impls[k].trait_ref.as_ref().map(|t| t.trait_) == drop
            }
            _ => false,
        },
        _ => false,
    };
    let program = owner.program(db);
    let contract = move |c: &moddil_sema::ClosureTy| closure_contract(db, program, c);
    // What the body's callers see (`view.borrow.3`): its signature; for an impl's method, the
    // trait's; for a closure, the bound it was written for.
    let mut once = false;
    let mut captured = Vec::new();
    let mut escape_capture = false;
    let mut fails = Ty::Never;
    let permits = match owner.item(db) {
        Item::Fn(i) => {
            fails = items.fns[i].fails.clone();
            Permits::of_fn(items, i)
        }
        Item::Test(_) => Permits::of_closure(&[], true, false),
        Item::Closure(_, expr) => {
            let parent = Owner::new(db, program, owner.item(db).owner());
            let types = moddil_sema::infer(db, parent);
            let expr = moddil_sema::hir::ExprId::from_raw(expr.into());
            let hir = &moddil_sema::body(db, parent).body;
            captured = (types.captures(expr).iter())
                .map(|c| match c {
                    moddil_sema::Capture::Local(l, _) => Some(hir.locals[*l].name.clone()),
                    _ => None,
                })
                .collect();
            escape_capture = (types.captures(expr).iter())
                .any(|c| matches!(c, moddil_sema::Capture::Local(l, _) if hir.escape == Some(*l)));
            match types.expr(expr) {
                Ty::Closure(c) => {
                    once = c.kind == moddil_sema::ClosureKind::FnOnce
                        || types.closure_seen(expr).is_some_and(|(_, once)| *once);
                    fails = c.fails.clone();
                    let shared = c.kind == moddil_sema::ClosureKind::Fn;
                    Permits::of_closure(&contract(&c), shared, !once)
                }
                // A method of an anonymous impl: as its trait declares it.
                _ => match (types.closure_seen(expr), body.locals.get(2).map(|l| &l.ty)) {
                    (Some((seen, _)), _) => Permits::of_closure(seen, false, true),
                    (None, Some(Ty::Tuple(ts))) => {
                        Permits::of_closure(&Permits::strictest(items, ts), false, true)
                    }
                    _ => Permits::of_closure(&[], false, true),
                },
            }
        }
    };
    // The types the bounds in scope say hold no borrow.
    let (owned, allocators) = match owner.item(db).owner() {
        Item::Fn(i) => {
            let sig = &items.fns[i];
            let outer: &[moddil_sema::Pred] = match sig.container {
                Container::Impl(k) => &items.impls[k].generics.preds,
                Container::Trait(t) => &items.traits[t].generics.preds,
                Container::Free => &[],
            };
            let preds: Vec<_> = sig.generics.preds.iter().chain(outer).cloned().collect();
            (items.owned_by(&preds), items.allocators(&preds))
        }
        _ => (Vec::new(), Vec::new()),
    };
    let closure = matches!(owner.item(db), Item::Closure(..));
    let escapes = move |c: &moddil_sema::ClosureTy| {
        let item = Item::closure(c.owner, c.expr);
        checked(db, Owner::new(db, program, item)).escapes.clone()
    };
    let of = Of {
        closure,
        destructor,
        once,
        captured,
        fails: items.is_view(&fails) || items.may_be_view_but(&fails, &owned),
        of_trait: matches!(owner.item(db), Item::Fn(i) if trait_method(items, i).is_some()),
        // Whether the signature its callers see declares a result that holds a borrow: one it
        // may not return is then one the `from` clause leaves out (E0310).
        declares_borrow: match owner.item(db) {
            Item::Fn(i) => {
                let seen = &items.fns[trait_method(items, i).unwrap_or(i)];
                items.is_view(&seen.ret) || matches!(seen.ret, Ty::Opaque(_)) || seen.ret_lends
            }
            _ => false,
        },
        // A const computed when compiling: what its value borrows is frozen with it, as static
        // data (`comptime.static.3`). A default argument is one only if it can be copied: any
        // other is computed at each call that leaves the argument out (`expr.call.default.1`).
        static_result: matches!(owner.item(db), Item::Fn(i) if {
            let sig = &items.fns[i];
            if sig.is_default() {
                moddil_sema::Solver::new(items, &sig.generics.preds).is_copy(&sig.ret)
            } else {
                items.is_frozen_const(i)
            }
        }),
        written_params: match owner.item(db) {
            Item::Fn(i) => items.fns[i].params.len().fit::<u32>(),
            _ => u32::MAX,
        },
    };
    let (mut graph, mut bounds) = (None, Vec::new());
    if let Item::Fn(i) = owner.item(db).owner() {
        graph = Some(Reach::of_body(items, i));
        bounds = items.closure_bounds(i);
    }
    let facts = Facts::new((body, items), (permits, graph), of, (&owned, &allocators));
    let lends = facts.loans().any_of_allocators()
        || (body.blocks.iter().flat_map(|b| &b.statements))
            .any(|st| matches!(st, Statement::AllocTaint { .. }));
    let mut cx = Checker::new(
        facts,
        Callees::new(&contract, bounds),
        Escapes::new(body.escape, escape_capture, &escapes),
        Live::of_body(body, items, &owned, lends),
    );
    cx.run();
    Checked {
        escapes: cx.escapes.captures(),
        diagnostics: cx.found.diagnostics,
    }
}

/// How a place is used.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Read,
    Move,
    Write,
    Borrow(bool),
}

/// The errors found, each told once however often its point is looked at.
#[derive(Default)]
struct Found {
    diagnostics: Vec<Diagnostic>,
    told: HashSet<(Code, u32, u32)>,
}

impl Found {
    fn report(&mut self, d: Diagnostic) {
        if self.told.insert((d.code, d.range.start, d.range.end)) {
            self.diagnostics.push(d);
        }
    }
}

/// What holds at the entry of each block the check gets to, and the blocks to go on from.
struct Entries {
    at: Vec<Option<(Holders, Moved)>>,
    work: Vec<usize>,
}

impl Entries {
    /// Adds what holds where control gets to block `i`, which is gone on from again if that is
    /// more.
    fn join(&mut self, i: usize, h: Holders, m: Moved) {
        let changed = match &mut self.at[i] {
            Some((hi, mi)) => {
                let changed = hi.join(&h);
                changed | mi.join(&m)
            }
            none => {
                *none = Some((h, m));
                true
            }
        };
        if changed {
            self.work.push(i);
        }
    }
}

struct Checker<'a> {
    body: &'a Body,
    items: &'a ItemTree,
    facts: Facts<'a>,
    callees: Callees<'a>,
    keeping: Keeping,
    memory: Memory,
    escapes: Escapes<'a>,
    live: Live,
    /// Whether the block being checked is cleanup code, which runs as the task unwinds.
    unwinding: bool,
    found: Found,
    /// The locals holding an array while a pattern takes it apart (`own.move.array.1`).
    apart: HashSet<Local>,
    /// The locals holding the address of a const item's static data (`comptime.static.1`).
    statics: HashSet<Local>,
}

/// The locals of `body`, whole, that `of` finds a statement to name.
fn locals_of(body: &Body, of: impl Fn(&Statement) -> Option<&Place>) -> HashSet<Local> {
    (body.blocks.iter().flat_map(|b| &b.statements))
        .filter_map(of)
        .filter(|p| p.projection.is_empty())
        .map(|p| p.local)
        .collect()
}

impl<'a> Checker<'a> {
    fn new(facts: Facts<'a>, callees: Callees<'a>, escapes: Escapes<'a>, live: Live) -> Self {
        let (body, items) = (facts.body, facts.items);
        Checker {
            body,
            items,
            facts,
            callees,
            keeping: Keeping::default(),
            memory: Memory::default(),
            escapes,
            live,
            unwinding: false,
            found: Found::default(),
            apart: locals_of(body, |st| match st {
                Statement::Destructure(p) => {
                    matches!(body.locals[p.local.index()].ty, Ty::Array(..)).then_some(p)
                }
                _ => None,
            }),
            statics: locals_of(body, |st| match st {
                Statement::Assign(p, Rvalue::StaticRef(_) | Rvalue::StaticBlock(_)) => Some(p),
                _ => None,
            }),
        }
    }

    /// Whether `p` is an element of an array a pattern takes apart (`own.move.array.1`): of the
    /// local the array moved into, which nothing else names.
    fn taken_apart(&self, p: &Place) -> bool {
        matches!(p.projection.as_slice(), [Projection::Index(_)]) && self.apart.contains(&p.local)
    }

    /// Moving out a field of a value whose type has a destructor (E0314): the destructor would
    /// then see a value with a part missing.
    fn move_out_of_drop(&mut self, span: TextRange, p: &Place) {
        for (k, proj) in p.projection.iter().enumerate() {
            if !matches!(proj, Projection::Field(_)) {
                continue;
            }
            let base = self.body.prefix_ty(self.items, p, k);
            let base = self.items.plain(&base);
            if let Some(a) = base.adt()
                && self.items.has_drop_impl(a)
                && !(self.facts.of.destructor && p.local == Local(1) && k == 0)
            {
                let what = self.facts.name(p);
                let ty = self.items.adts[a].name.clone();
                self.report(Diagnostic::error(
                    Code::E0314,
                    span,
                    format!(
                        "{what} cannot be moved out: `{ty}` has a destructor, which needs all of \
                         the value (borrow it, or match it by reference)"
                    ),
                ));
                return;
            }
        }
    }

    fn report(&mut self, d: Diagnostic) {
        // Cleanup code of no source (what a refinement or an invariant asks as the task unwinds)
        // finds wrong what the code it is for does, which is told there.
        let made = self.unwinding && d.range == TextRange::default();
        if made && !self.found.diagnostics.is_empty() {
            return;
        }
        self.found.report(d);
    }

    fn run(&mut self) {
        let n = self.body.blocks.len();
        if n == 0 {
            return;
        }
        // Forward analyses to a fixed point: loan holders and moved places at each block entry.
        let mut entry = Holders::default();
        for (i, l) in self.facts.loans().iter() {
            if l.param.is_some() {
                entry[l.place.local.index()].insert(i);
            }
        }
        let mut entries = Entries {
            at: vec![None; n],
            work: vec![0],
        };
        entries.at[0] = Some((entry, Moved::entry(self.body)));
        while let Some(b) = entries.work.pop() {
            let (mut h, mut m) = entries.at[b].clone().expect("a state");
            self.step_block(b, &mut h, &mut m, Some(&mut entries));
            let block = &self.body.blocks[b];
            for succ in block.terminator.successors() {
                let m = held_on(block, succ, &m);
                let h = h.carried(self.live.named_from(succ.index()), self.facts.loans());
                entries.join(succ.index(), h, m);
            }
        }
        // Check each reachable point against the fixed point: what runs as the task unwinds
        // last, so that what is wrong wherever a block is left is told as such.
        for cleanup in [false, true] {
            self.unwinding = cleanup;
            for (b, at) in entries.at.iter().enumerate() {
                if self.body.blocks[b].cleanup == cleanup
                    && let Some((h, m)) = at
                {
                    self.step_block(b, &mut h.clone(), &mut m.clone(), None);
                }
            }
        }
    }

    /// Takes the state at block `b`'s entry to its end: joining what holds where unwinding
    /// begins to the cleanup code it runs, if `unwound` is given, and checking each point
    /// otherwise.
    fn step_block(
        &mut self,
        b: usize,
        h: &mut Holders,
        m: &mut Moved,
        mut unwound: Option<&mut Entries>,
    ) {
        let block = &self.body.blocks[b];
        let check = unwound.is_none();
        for at in 0..=block.statements.len() {
            let stmt = block.statements.get(at);
            let before = match &unwound {
                Some(_) => (self.live.unwinds().at(b, at)).map(|c| (c, h.clone(), m.clone())),
                None => None,
            };
            match stmt {
                Some(stmt) => self.step(b, at, stmt, h, m, check),
                None => self.step_terminator(b, h, m, check),
            }
            let (Some(entries), Some((cleanup, mut held, mut gone))) = (&mut unwound, before)
            else {
                continue;
            };
            // What it was to define has its old value still, and what it was given has gone: a
            // call may have put what it was given where it was lent, before it trapped.
            let mut moved = |o: &Operand| {
                if let Operand::Move(p) = o
                    && !p.is_indirect()
                {
                    gone.insert(PlaceKey::of(p));
                    if p.projection.is_empty() {
                        held.clear(p.local.index());
                    }
                }
            };
            match stmt {
                Some(stmt) => stmt.each_operand(&mut moved),
                None => block.terminator.each_operand(&mut moved),
            }
            held.join(h);
            if let (None, Terminator::Drop { .. }) = (stmt, &block.terminator) {
                gone = m.clone();
            }
            let held = held.carried(self.live.named_from(cleanup), self.facts.loans());
            entries.join(cleanup, held, gone);
        }
    }

    /// The loans of `local`'s places the body made that are live after point `at`: those held
    /// by a local used later.
    fn live_loans(&self, at: Point, h: &Holders, local: Local) -> Vec<usize> {
        // Most locals are borrowed nowhere: nothing is looked at for one.
        if self.facts.loans().on(local).is_empty() {
            return Vec::new();
        }
        let live = self.live.after(at);
        let on: BTreeSet<usize> = h
            .of(|l| live.contains(&l))
            .flatten()
            .copied()
            .filter(|&li| {
                self.facts.loans()[li].param.is_none()
                    && self.facts.loans()[li].place.local == local
            })
            .collect();
        on.into_iter().collect()
    }

    /// Checks one access of `place` against the moved places: anything touching one that may
    /// have been moved out of (E0303).
    fn access_moved(&mut self, span: TextRange, place: &Place, kind: Access, m: &Moved) {
        // The escape slot is the cleanup code's own: what reads it after its value was taken to be
        // asked about finds it put back (`expr.escape.1`), a trap in between ending the program.
        if self.unwinding && self.body.escape == Some(place.local) {
            return;
        }
        let key = PlaceKey::of(&direct(place));
        if kind != Access::Write || !place.projection.is_empty() {
            let moved_part = m.on(key.local).find(|mv| {
                if kind == Access::Write {
                    // Assigning a part of a moved value is an error; assigning all of it is not.
                    mv.contains(&key) && *mv != key
                } else {
                    mv.overlaps(&key)
                }
            });
            if let Some(mv) = moved_part {
                let what = self.facts.name(&direct(place));
                // A local declared without a value that no path to here gives one.
                let unset = mv.path.is_empty()
                    && self.body.late.iter().any(|&(l, _)| l.0 == mv.local)
                    && !m.is_given(mv.local);
                let why = if unset {
                    format!("{what} is used before it has a value: assign it first")
                } else if self.unwinding {
                    format!(
                        "{what} may hold no value where the task unwinds from (a trap, or its \
                         being cancelled), and this runs then too, as it does where the block \
                         ends: so it cannot be used here"
                    )
                } else {
                    format!("{what} was moved out of earlier, so it cannot be used here")
                };
                self.report(Diagnostic::error(Code::E0303, span, why));
            }
        }
    }

    /// Checks one access of `place` against the moved places and the live loans.
    fn access(
        &mut self,
        (at, span): (Point, TextRange),
        place: &Place,
        kind: Access,
        h: &Holders,
        m: &Moved,
        except: Option<usize>,
    ) {
        self.access_moved(span, place, kind, m);
        // A local declared without a value and not `mut` is given one once.
        if kind == Access::Write
            && place.projection.is_empty()
            && m.is_given(place.local.0)
            && self.body.late.contains(&(place.local, false))
        {
            let what = self.facts.name(place);
            self.report(Diagnostic::error(
                Code::E0301,
                span,
                format!(
                    "{what} may already have a value, and it is not declared `mut`, so it cannot \
                     be assigned again"
                ),
            ));
        }
        if kind == Access::Move
            && place
                .projection
                .iter()
                .any(|p| matches!(p, Projection::Index(_)))
        {
            let what = self.facts.name(place);
            self.report(Diagnostic::error(
                Code::E0315,
                span,
                format!(
                    "{what} is an element of an array or slice, which cannot be moved out of \
                     (it is not `Copy`): swap or clone it instead"
                ),
            ));
        } else if kind == Access::Move && place.is_indirect() && self.statics.contains(&place.local)
        {
            self.report(Diagnostic::error(
                Code::E1009,
                span,
                "a const that is not `Copy` is static data, which is borrowed, not moved: \
                 borrow it (`&NAME`), or clone it",
            ));
        } else if kind == Access::Move && place.is_indirect() {
            let what = self.facts.name(place);
            self.report(Diagnostic::error(
                Code::E0304,
                span,
                format!(
                    "{what} is behind a borrow, which does not own it, so it cannot be moved out \
                     (it is not `Copy`)"
                ),
            ));
        }
        // Nothing is changed through a shared borrow, whatever it leads to (E0302): a `&mut`
        // reached through a `&` is one of as many paths as the `&` has copies.
        if matches!(kind, Access::Write | Access::Borrow(true)) && self.facts.through_shared(place)
        {
            let what = self.facts.name(place);
            let how = if kind == Access::Write {
                "assigned to"
            } else {
                "borrowed as `&mut`"
            };
            self.report(Diagnostic::error(
                Code::E0302,
                span,
                format!(
                    "{what} is reached through a shared borrow (`&`), so it cannot be {how}: \
                     a `&mut` behind a `&` gives no way to change what it points to"
                ),
            ));
        }
        // Conflicts with live loans.
        let full = PlaceKey::of(place);
        let mut live = self.live_loans(at, h, place.local);
        for li in self.alloc_held(at, h, place.local) {
            if !live.contains(&li) {
                live.push(li);
            }
        }
        // A value that is moved takes the borrows it holds with it: one of the value itself
        // (`p.r = Some(&p.n)`) would point to where the value was (`view.borrow.10`).
        let mut own = Vec::new();
        if kind == Access::Move && !self.facts.loans().on(place.local).is_empty() {
            let ty = self.body.place_ty(self.items, place);
            if self.facts.may_borrow(&ty) {
                own.extend(h[place.local.0 as usize].iter().copied().filter(|&li| {
                    let loan = &self.facts.loans()[li];
                    loan.place.local == place.local && !loan.guard && !live.contains(&li)
                }));
                live.extend(own.iter().copied());
            }
        }
        for li in live {
            if Some(li) == except {
                continue;
            }
            let loan = &self.facts.loans()[li];
            let key = PlaceKey::of(&loan.place);
            if loan.param.is_some() || !key.overlaps(&full) {
                continue;
            }
            if own.contains(&li) {
                let what = self.facts.name(place);
                let d = Diagnostic::error(
                    Code::E0306,
                    span,
                    format!(
                        "{what}: it holds a borrow of itself, so it cannot be moved: the borrow \
                         would point to where it was"
                    ),
                )
                .with_label(loan.span, "borrowed here, and kept in the value itself");
                self.report(d);
                continue;
            }
            // Assigning a borrow ends the borrows made through it, which point past it:
            // `at = &(*at).next` walks a list.
            if kind == Access::Write && key.through(&full) {
                continue;
            }
            let (code, message) = match kind {
                Access::Read | Access::Move if loan.guard => continue,
                Access::Read if !loan.mutable => continue,
                Access::Read => (
                    Code::E0307,
                    "it is borrowed with `&mut`, so it cannot be used until that borrow ends",
                ),
                Access::Borrow(false) if !loan.mutable || loan.guard => continue,
                Access::Borrow(_) => (
                    Code::E0305,
                    "it is already borrowed, and this borrow conflicts with that one",
                ),
                Access::Write | Access::Move => (
                    Code::E0306,
                    "it is borrowed, so it cannot be assigned to or moved until that borrow ends",
                ),
            };
            let what = self.facts.name(place);
            let loan_span = loan.span;
            // The borrow made here before, the last time round a loop.
            let message = match code {
                Code::E0305 if loan_span == span => {
                    "it is borrowed here again while the borrow made here before is still \
                     used: each time round the loop makes one, and what was given the one \
                     before keeps it (a task of a scope does until the scope ends)"
                }
                _ => message,
            };
            let d = Diagnostic::error(code, span, format!("{what}: {message}"))
                .with_label(loan_span, "borrowed here, and the borrow is used later");
            self.report(d);
        }
    }

    fn operand(
        &mut self,
        at: Point,
        span: TextRange,
        o: &Operand,
        h: &Holders,
        m: &mut Moved,
        check: bool,
    ) {
        match o {
            Operand::Copy(p) => {
                if check {
                    self.access((at, span), p, Access::Read, h, m, None);
                }
            }
            // An element of an array a pattern takes apart: the pattern moves each out once.
            Operand::Move(p) if self.taken_apart(p) => {}
            Operand::Move(p) => {
                if check {
                    self.access((at, span), p, Access::Move, h, m, None);
                    self.move_out_of_drop(span, p);
                }
                if !p.is_indirect() {
                    m.insert(PlaceKey::of(p));
                }
            }
            Operand::Const(_) => {}
        }
    }

    /// The loans of the allocators whose memory a local holds and will give back when it is
    /// dropped (`alloc.view.1`): they are in use until then, whether or not the local is
    /// read again.
    fn alloc_held(&self, at: Point, h: &Holders, local: Local) -> BTreeSet<usize> {
        let mut out = BTreeSet::new();
        let Some(live) = self.live.freed_after(at) else {
            return out;
        };
        if !self.facts.loans().any_of_allocators() || self.facts.loans().on(local).is_empty() {
            return out;
        }
        for l in live {
            let held = &h[l.index()];
            if !held.is_empty() && self.items.owns_heap(&self.body.locals[l.index()].ty) {
                out.extend((held.iter().copied()).filter(|&li| {
                    self.facts.loans().of_allocator(li)
                        && self.facts.loans()[li].param.is_none()
                        && self.facts.loans()[li].place.local == local
                }));
            }
        }
        out
    }

    /// What a call or a write may keep (`view.borrow.2`): each place a loan of `through`
    /// reaches, that a borrow can be put in, comes to hold the loans `given`. A place of the
    /// body holds them from here on; one the caller lent holds them until the body ends, so
    /// only what the signature the callers see permits can be put there
    /// (`view.borrow.3`): never a borrow of the body's own, nor a borrow of what the
    /// parameter points to (E0308). `written` says a value is written there, whose loans are
    /// known; a call may put any of them anywhere.
    fn lend(
        &mut self,
        span: TextRange,
        through: &BTreeSet<usize>,
        given: &BTreeSet<usize>,
        (written, same): (bool, bool),
        h: &mut Holders,
        check: bool,
    ) {
        for &t in through {
            if self.facts.target(t) == Keeps::No {
                continue;
            }
            let own = !same && keeping::keeps_of_itself(&self.facts, t, given);
            let (given, itself) = self.keeping.entering(&self.facts, t, given, written, h);
            if itself && check {
                let what = self.facts.name(&self.facts.loans()[t].place.clone());
                self.report(Diagnostic::error(
                    Code::E0308,
                    span,
                    format!(
                        "this stores a borrow of part of {what} in {what} itself, through a \
                         borrow of it: a value does not hold a borrow of itself"
                    ),
                ));
            }
            if own && check {
                self.report(keeping::stores_of_itself(&self.facts, span, t));
            }
            if given.is_empty() {
                continue;
            }
            let loan = &self.facts.loans()[t];
            let Some(param) = loan.param else {
                let local = loan.place.local;
                if self.escapes.feeds(local) {
                    self.slot_takes(span, &given, check);
                }
                h[local.index()].extend(given);
                continue;
            };
            if check && let Some(d) = keeping::outlives_call(&self.facts, span, t, param, &given) {
                self.report(d);
            }
            // What it keeps lives as long as the caller's view: until the end.
            // A borrow of a local put there is reported above, once.
            h[Holders::KEPT].extend((given.into_iter()).filter(|&g| {
                self.facts.loans()[g].param.is_some() || self.facts.loans()[g].place.is_indirect()
            }));
        }
    }

    /// Assigning `flowing` loans to `dest` and marking it initialised.
    fn define(
        &mut self,
        (span, check): (TextRange, bool),
        dest: &Place,
        flowing: BTreeSet<usize>,
        h: &mut Holders,
        m: &mut Moved,
    ) {
        // What a local an escaping closure changes comes to hold, the escape slot may.
        if self.escapes.feeds(dest.local) {
            self.slot_takes(span, &flowing, check);
        }
        // A value written through a borrow goes where the borrow points: each place it may
        // point to comes to hold what the value holds (`view.borrow.1`).
        if dest.is_indirect() && !flowing.is_empty() {
            let through = h[dest.local.index()].clone();
            self.lend(span, &through, &flowing, (true, false), h, check);
            // What an allocator gave, written there, whatever the place's type shows
            // (`alloc.view.1`).
            let lent: BTreeSet<usize> = (flowing.iter().copied())
                .filter(|l| self.facts.loans().of_allocator(*l))
                .collect();
            if !lent.is_empty() {
                for d in memory::written(&self.facts, span, dest, &lent, h, check) {
                    self.report(d);
                }
            }
        }
        if dest.projection.is_empty() {
            h[dest.local.index()] = flowing;
        } else {
            h[dest.local.index()].extend(flowing);
        }
        if !dest.is_indirect() {
            let key = PlaceKey::of(dest);
            // The borrows made through what `dest` held end: they no longer depend on it.
            let through = |li: usize| PlaceKey::of(&self.facts.loans()[li].place).through(&key);
            if self
                .facts
                .loans()
                .on(dest.local)
                .iter()
                .any(|&li| through(li))
            {
                h.retain(|li| !through(li));
            }
            m.assigned(&key);
            if dest.projection.is_empty() && self.body.late.iter().any(|&(l, _)| l == dest.local) {
                m.give(dest.local);
            }
        }
    }

    /// Whether statement `s` of block `b`, a borrow into `dest`, is the one a check that a
    /// value is still of its refinement reads it through (`refine.base.2`), after a call that
    /// may have changed it, or the one a mark's predicate does, where the value was found to
    /// be of it. The check is the compiler's own, made before the program goes on:
    /// it does not conflict with a borrow the call gave back (`v.get()`'s `&mut` of part of
    /// `*v`, an item a lender lent).
    fn is_kept_check(&self, b: usize, s: usize, dest: &Place) -> bool {
        let block = &self.body.blocks[b];
        let Terminator::Call { callee, args, .. } = &block.terminator else {
            return false;
        };
        let kept = s + 1 == block.statements.len()
            && self.items.prelude_fn("__inherited") == Some(callee.func())
            && matches!(args.as_slice(), [Operand::Move(p)] if p == dest);
        // A mark's predicate reads it the same way (`moddil_mir::marks`).
        kept || self.body.mark_borrow(b) == Some(s)
    }

    fn step(
        &mut self,
        b: usize,
        s: usize,
        stmt: &Statement,
        h: &mut Holders,
        m: &mut Moved,
        check: bool,
    ) {
        let at = (b, s);
        let span = self.body.blocks[b].spans[s];
        match stmt {
            Statement::Assign(dest, r) => {
                let mut flowing = BTreeSet::new();
                match r {
                    Rvalue::Use(o) | Rvalue::Unsize(o, _) | Rvalue::Widen(o, _) => {
                        flowing = self.facts.flows(o, h);
                        self.operand(at, span, o, h, m, check);
                    }
                    // `Holds` asks whether the place was moved out of: no use of its value.
                    Rvalue::ConstArg(_)
                    | Rvalue::StaticRef(_)
                    | Rvalue::StaticBlock(_)
                    | Rvalue::FnPtr(_)
                    | Rvalue::Holds(_) => {}
                    Rvalue::SpanOk(a, b, p) => {
                        self.operand(at, span, a, h, m, check);
                        self.operand(at, span, b, h, m, check);
                        if check {
                            self.access((at, span), p, Access::Read, h, m, None);
                        }
                    }
                    Rvalue::InBounds(a, p) => {
                        self.operand(at, span, a, h, m, check);
                        if check {
                            self.access((at, span), p, Access::Read, h, m, None);
                        }
                    }
                    Rvalue::Unary(_, a) | Rvalue::NegOverflows(a) => {
                        self.operand(at, span, a, h, m, check);
                    }
                    // `[r; n]` holds the loans of `r`, each copy of it (`view.borrow.1`).
                    Rvalue::Repeat(a, _) => {
                        flowing.extend(self.facts.flows(a, h));
                        self.operand(at, span, a, h, m, check);
                    }
                    Rvalue::Binary(_, a, b2) | Rvalue::Overflows(_, a, b2) => {
                        self.operand(at, span, a, h, m, check);
                        self.operand(at, span, b2, h, m, check);
                    }
                    // A tuple, struct or view holds the loans of what it is built from.
                    Rvalue::Aggregate(kind, ops) => {
                        if let moddil_mir::AggregateKind::Closure(Ty::Closure(c)) = kind {
                            self.escaping_closure(span, c, ops, h, check);
                        }
                        for o in ops {
                            flowing.extend(self.facts.flows(o, h));
                            self.operand(at, span, o, h, m, check);
                        }
                    }
                    Rvalue::Discriminant(p) | Rvalue::ErrorIs(p, _) | Rvalue::Len(p) => {
                        if check {
                            self.access((at, span), p, Access::Read, h, m, None);
                        }
                    }
                    Rvalue::Ref(mutable, p) => {
                        let loan = self.facts.loans().made_at(at);
                        let kept = check && self.is_kept_check(b, s, dest);
                        if kept {
                            // It reads all of the value: `g.name = n;` with another field of
                            // the refined `g` moved out is no value to ask.
                            self.access_moved(span, p, Access::Borrow(false), m);
                        }
                        if check && !kept {
                            // A `&mut` borrow made here before, still used: this one
                            // conflicts with it as any other would (`view.borrow.7`).
                            let whole = dest.projection.is_empty().then_some(dest.local);
                            let live = self.live.after(at);
                            let again = *mutable
                                && h.of(|l| Some(l) != whole && live.contains(&l))
                                    .any(|held| held.contains(&loan));
                            let except = (!again).then_some(loan);
                            self.access((at, span), p, Access::Borrow(*mutable), h, m, except);
                        }
                        flowing.insert(loan);
                        if p.is_indirect() && self.facts.through_held(p) {
                            flowing.extend(self.facts.held_in(p, h));
                            // A `&mut` the value holds, reborrowed through the borrow of
                            // the value: a borrow of the value (`view.borrow.7`).
                            if self.facts.through_unique(p) {
                                flowing.extend(
                                    (h[p.local.index()].iter().copied())
                                        .filter(|&l| self.facts.is_borrow(l)),
                                );
                            }
                        } else if p.is_indirect() {
                            // A reborrow keeps the borrow it goes through alive.
                            let mut via = self.facts.held_in(p, h);
                            via.extend(
                                (h[p.local.index()].iter().copied())
                                    .filter(|&l| self.facts.is_borrow(l)),
                            );
                            if self.facts.of.closure
                                && (p.local == Local(1) || p.local == Local(2))
                                && let Some(Projection::Field(k)) = p.projection.first()
                            {
                                let own = Some(p.local.0 - 1);
                                via.retain(|&l| {
                                    self.facts.loans()[l].param != own
                                        || self.facts.loans()[l].elem.is_none_or(|e| e == *k)
                                });
                            }
                            flowing.extend(via);
                        } else {
                            let ty = self.body.place_ty(self.items, p);
                            if self.facts.may_borrow(&ty) {
                                flowing.extend(self.facts.held_in(p, h));
                            } else if self.facts.loans().any_of_allocators() {
                                // A borrow of what an allocator gave is one of the
                                // allocator (`alloc.view.1`).
                                flowing.extend(
                                    (self.facts.held_in(p, h).into_iter())
                                        .filter(|l| self.facts.loans().of_allocator(*l)),
                                );
                            }
                        }
                    }
                }
                if check {
                    self.access((at, span), dest, Access::Write, h, m, None);
                }
                self.define((span, check), dest, flowing, h, m);
            }
            Statement::Assert { cond, .. }
            | Statement::Assume { cond, .. }
            | Statement::Suppressed(cond) => {
                self.operand(at, span, cond, h, m, check);
            }
            Statement::Observe { value, .. } => self.operand(at, span, value, h, m, check),
            Statement::AllocTaint { how, .. } if *how == moddil_mir::Taint::Ran => {}
            Statement::AllocTaint { place, from, how } => {
                let borrow = match how {
                    moddil_mir::Taint::Borrow(m) => Some(*m),
                    _ => None,
                };
                let found =
                    memory::installed(&mut self.facts, span, place, *from, borrow, h, check);
                for d in found {
                    self.report(d);
                }
            }
            Statement::Read(p) => {
                if check {
                    self.access((at, span), p, Access::Read, h, m, None);
                }
            }
            // What moves the parts is checked where they move, but an array's elements
            // (`Checker::taken_apart`).
            Statement::Destructure(_) => {}
            Statement::Trace { note, .. } => {
                if let Some(n) = note {
                    self.operand(at, span, n, h, m, check);
                }
            }
            Statement::StorageDead(l) => {
                if check {
                    self.storage_dead(at, *l, h);
                }
                h.clear(l.index());
                m.assigned(&PlaceKey::of(&Place::local(*l)));
                m.forget_given(*l);
            }
        }
    }

    /// A local leaving scope while a live loan still borrows it (E0308).
    fn storage_dead(&mut self, at: Point, l: Local, h: &Holders) {
        let mut live = self.live_loans(at, h, l);
        for li in self.alloc_held(at, h, l) {
            if !live.contains(&li) {
                live.push(li);
            }
        }
        for li in live {
            let loan = &self.facts.loans()[li];
            if loan.param.is_none() && loan.place.local == l && !loan.place.is_indirect() {
                let what = self.facts.name(&Place::local(l));
                let text = if self.facts.loans().of_allocator(li) {
                    format!(
                        "this installs {what} as the allocator, and what it allocated is still \
                         used after {what} goes out of scope"
                    )
                } else {
                    format!(
                        "this borrows {what}, which goes out of scope while the borrow is still used"
                    )
                };
                let d = Diagnostic::error(Code::E0308, loan.span, text);
                self.report(d);
            }
        }
    }

    fn step_terminator(&mut self, b: usize, h: &mut Holders, m: &mut Moved, check: bool) {
        let block = &self.body.blocks[b];
        let at = (b, block.statements.len());
        let span = block.terminator_span;
        match &block.terminator {
            Terminator::SwitchBool { cond, .. } => self.operand(at, span, cond, h, m, check),
            Terminator::Drop { place, target, .. } => {
                // Its destructor is code given the value (`alloc.view.1`).
                self.alloc_run(span, *target, (&[place], &[false]), h, check);
                // Like a move, but a value already moved out of is simply not dropped.
                if check {
                    self.dropped_while_borrowed(at, span, place, h);
                    self.borrows_itself_dropped(span, place, h);
                }
                if !place.is_indirect() {
                    m.insert(PlaceKey::of(place));
                }
                // Dropped, or moved out of before, it holds no borrow.
                if place.projection.is_empty() {
                    h.clear(place.local.index());
                }
            }
            Terminator::Call { .. } => self.step_call(b, h, m, check),
            // Each arm's handle is read; the `select` writes the chosen arm's places, and
            // leaves `None` where a value to send was held.
            Terminator::Select { arms, chosen, .. } => {
                for arm in arms {
                    self.operand(at, span, &arm.handle, h, m, check);
                }
                for arm in arms {
                    let written = [&arm.result, &arm.error, &arm.failed];
                    for place in written.into_iter().chain(&arm.send) {
                        if check {
                            self.access((at, span), place, Access::Write, h, m, None);
                        }
                        self.define((span, check), place, BTreeSet::new(), h, m);
                    }
                }
                if check {
                    self.access((at, span), chosen, Access::Write, h, m, None);
                }
                self.define((span, check), chosen, BTreeSet::new(), h, m);
            }
            // What it fails with holds only what the signature permits (`view.borrow.3`).
            Terminator::Fail(e) => {
                if check {
                    let mut leaving = self.facts.flows(e, h);
                    // An error that holds no borrow holds only what an allocator gave
                    // (`alloc.view.1`).
                    if !self.facts.of.fails {
                        leaving.retain(|l| self.facts.loans().of_allocator(*l));
                    }
                    if !leaving.is_empty() {
                        self.leaves(span, &leaving, Leaves::Error);
                    }
                }
                self.operand(at, span, e, h, m, check);
            }
            // The value goes into the function's slot, through the closure's shared borrow of
            // it: a write the escape makes, not the closure (`expr.escape.1`). It holds only
            // what the closure captured (`view.borrow.8`).
            Terminator::Escape { value, .. } => {
                let leaving = self.facts.flows(value, h);
                self.escapes.give(&self.facts, &leaving);
                if check {
                    self.leaves(span, &leaving, Leaves::Escape);
                }
                self.operand(at, span, value, h, m, check);
            }
            Terminator::Return => {
                if check {
                    let leaving = h[Local::RETURN.index()].clone();
                    self.leaves(self.result_span(b), &leaving, Leaves::Result);
                }
            }
            Terminator::Goto(_)
            | Terminator::Resume
            | Terminator::Unreachable
            | Terminator::Trap(..) => {}
        }
    }

    /// Where the value block `b` returns was last set, if it was in this block; or else the call
    /// that gives it (`Box::new(…)` as the body's value).
    fn result_span(&self, b: usize) -> TextRange {
        let block = &self.body.blocks[b];
        let written = |sp: TextRange| sp != TextRange::default();
        let set = (block.statements.iter().zip(&block.spans).rev())
            .find(|(st, sp)| {
                written(**sp) && matches!(st, Statement::Assign(p, _) if p.local == Local::RETURN)
            })
            .map(|(_, sp)| *sp);
        let call = || {
            (self.body.blocks.iter().rev())
                .filter(|bl| matches!(bl.terminator, Terminator::Call { .. }))
                .map(|bl| bl.terminator_span)
                .find(|sp| written(*sp))
        };
        set.or_else(call).unwrap_or(block.terminator_span)
    }

    /// Reports each live borrow of `place`, which is dropped at `at` (E0308).
    fn dropped_while_borrowed(&mut self, at: Point, span: TextRange, place: &Place, h: &Holders) {
        let full = PlaceKey::of(place);
        let mut live = self.live_loans(at, h, place.local);
        for li in self.alloc_held(at, h, place.local) {
            if !live.contains(&li) {
                live.push(li);
            }
        }
        for li in live {
            let loan = &self.facts.loans()[li];
            if loan.param.is_some() || !PlaceKey::of(&loan.place).overlaps(&full) {
                continue;
            }
            // What a shared borrow the value holds points to is not dropped with
            // it; nor what a `&mut` a closure called once captured does, which
            // it may give away (`view.borrow.7`), unless what holds the `&mut`
            // has a destructor, which runs when the closure ends and could
            // change what the borrow points to. A reborrow through a `&mut`
            // another value holds lasts no longer than the value.
            let captures = self.facts.of.closure
                && self.facts.of.once
                && place.local == Local(1)
                && !self.facts.capture_drops(&loan.place);
            if self.facts.through_borrow(&loan.place, !captures) {
                continue;
            }
            let what = self.facts.name(place);
            // Where what is returned holds it only by a type parameter's leave.
            let returned = h[Local::RETURN.index()].contains(&li)
                && (self.body.locals[Local::RETURN.index()].ty)
                    .any(&|t| matches!(t, Ty::Param(..)));
            let hint = match returned {
                true => {
                    ": what is returned may hold the borrow, by its type \
                         parameter, which `Owned` as a bound says holds none (`R: Owned`)"
                }
                false => "",
            };
            let d = Diagnostic::error(
                Code::E0308,
                loan.span,
                format!(
                    "this borrows {what}, which is dropped while the borrow is \
                         still used{hint}"
                ),
            )
            .with_label(span, "dropped here");
            self.report(d);
        }
    }

    /// Reports a borrow of part of the local of `place`, dropped at `span`, that the value holds
    /// itself: what its destructor could read after the part it borrows is dropped
    /// (`view.borrow.1`).
    fn borrows_itself_dropped(&mut self, span: TextRange, place: &Place, h: &Holders) {
        let ty = self.body.place_ty(self.items, place);
        if self.items.is_view(&ty) && moddil_sema::Solver::new(self.items, &[]).needs_drop(&ty) {
            let own = (h[place.local.index()].iter().copied()).find(|&li| {
                let loan = &self.facts.loans()[li];
                loan.param.is_none() && !loan.place.is_indirect() && loan.place.local == place.local
            });
            if let Some(li) = own {
                let what = self.facts.name(&Place::local(place.local));
                let d = Diagnostic::error(
                    Code::E0308,
                    self.facts.loans()[li].span,
                    format!(
                        "this borrows part of {what}, and is kept in {what} itself, whose \
                             destructor could read it after that part is dropped"
                    ),
                )
                .with_label(span, "dropped here");
                self.report(d);
            }
        }
    }

    /// The escape slot may come to hold the loans of `given` that a value of its type may hold.
    /// The function returns what the slot holds, on a path of its own, where a closure's
    /// `escape` unwinds to it: they are checked as what it returns is (`view.borrow.8`).
    fn slot_takes(&mut self, span: TextRange, given: &BTreeSet<usize>, check: bool) {
        if check && let Some(given) = self.escapes.slot_takes(&self.facts, given) {
            self.leaves(span, &given, Leaves::Result);
        }
    }

    /// A closure `c` is made of `ops`, what it captures. Its `escape`s give the function
    /// they return from a value that may hold what some of its captures do
    /// ([`Checked::escapes`]): the function's escape slot, which it returns, comes to hold
    /// that, and what a local the closure can change comes to hold later (`view.borrow.8`).
    /// In a closure, they are what an `escape` of its own gives.
    fn escaping_closure(
        &mut self,
        span: TextRange,
        c: &moddil_sema::ClosureTy,
        ops: &[Operand],
        h: &mut Holders,
        check: bool,
    ) {
        let mut given = BTreeSet::new();
        for k in self.escapes.of_closure(c) {
            if let Some(o) = ops.get(k as usize) {
                given.extend(self.facts.flows(o, h));
            }
        }
        if given.is_empty() {
            return;
        }
        if self.facts.of.closure {
            self.escapes.give(&self.facts, &given);
            if check {
                self.leaves(span, &given, Leaves::Escape);
            }
            return;
        }
        self.escapes.feed(&self.facts, &given);
        self.slot_takes(span, &given, check);
    }

    /// Reports what of the loans `leaving` may not leave the body, as `how`.
    fn leaves(&mut self, span: TextRange, leaving: &BTreeSet<usize>, how: Leaves) {
        for d in leaving::refused(&self.facts, span, leaving, how) {
            self.report(d);
        }
    }

    /// What a call puts in the places it is lent: a place that holds borrows, changed through a
    /// `&mut` borrow the call is given, in an argument or in what one holds, keeps what the
    /// signature permits of each argument (`view.borrow.3`), as `v.push(&x)` does.
    fn lend_args(&mut self, span: TextRange, call: &Call<'_>, h: &mut Holders, check: bool) {
        let before = call.flows(&self.facts, h);
        self.keeping.begin_call(call.unknown(&before));
        for into in 0..call.count() {
            let (through, given) = call.kept(&self.facts, &before, into, h);
            self.lend(span, &through, &given[0], (false, false), h, check);
            self.lend(span, &through, &given[1], (false, true), h, check);
            if call.is_merged() && into > 0 {
                break;
            }
        }
        self.keeping.end_call();
    }

    /// [`Memory::run`], what it finds wrong reported.
    fn alloc_run(
        &mut self,
        span: TextRange,
        target: moddil_mir::BlockId,
        given: (&[&Place], &[bool]),
        h: &mut Holders,
        check: bool,
    ) -> BTreeSet<usize> {
        let (lent, found) = (self.memory).run(&mut self.facts, span, target, given, h, check);
        for d in found {
            self.report(d);
        }
        lent
    }

    /// Block `b`'s terminator, a call: what its arguments may come to hold, then what its result
    /// and its error do.
    fn step_call(&mut self, b: usize, h: &mut Holders, m: &mut Moved, check: bool) {
        let block = &self.body.blocks[b];
        let (at, span) = ((b, block.statements.len()), block.terminator_span);
        let Terminator::Call {
            callee,
            args,
            dest,
            target,
            on_error,
            ..
        } = &block.terminator
        else {
            return;
        };
        let places = [Some(dest), on_error.as_ref().map(|(e, _)| e)];
        let call = Call::new(&self.facts, &mut self.callees, b, callee, args);
        self.lend_args(span, &call, h, check);
        let after = call.flows(&self.facts, h);
        let mut out = call.given_back(&self.facts, places, &after, h);
        // A task borrows its scope, as the scope's handle holds it: it does not leave the scope
        // (`task.scope.2`).
        if call.spawns(self.items)
            && let Some(scope) = after.first()
        {
            out[0]
                .extend((scope.iter().copied()).filter(|&l| self.facts.loans()[l].param.is_some()));
        }
        if check && call.slices_text(self.items) {
            self.positions_of(span, &after);
        }
        // What an allocator gave the call, or what it was given, its result and its error may
        // hold (`alloc.view.1`).
        let (given, plain) = call.places_given(&self.facts, args);
        let lent = self.alloc_run(span, *target, (&given, &plain), h, check);
        for (place, holds) in places.into_iter().zip(&mut out) {
            let Some(place) = place else { continue };
            let ty = self.body.place_ty(self.items, place);
            // A value of a type that holds no borrow holds none of what it was made from: only
            // the memory it was given.
            if !self.facts.may_borrow(&ty) {
                holds.clear();
            }
            if !lent.is_empty() && self.items.may_own_heap(&ty) {
                holds.extend(lent.iter().copied());
            }
        }
        for a in args {
            self.operand(at, span, a, h, m, check);
        }
        if check {
            self.access((at, span), dest, Access::Write, h, m, None);
        }
        // The error is defined on the error edge; defining it on both is harmless, as nothing
        // reads it on the other.
        for (place, holds) in places.into_iter().zip(out) {
            if let Some(place) = place {
                self.define((span, check), place, holds, h, m);
            }
        }
        // A value moved into a call is its local's no longer, so the local holds no borrow
        // after it: `drop(v)` ends what a view with a destructor borrows, though its scope's
        // end would drop it had it not been moved.
        for a in args {
            if let Operand::Move(p) = a
                && p.projection.is_empty()
                && p.local != dest.local
            {
                h.clear(p.local.index());
            }
        }
    }

    /// `&s[a..b]`, whose arguments' loans are `flows` (the text, then the positions): a position
    /// found in other text than `s` is an error (E0316, `text.pos.1`), where both are known to be
    /// a local's. A position or text given as a parameter, or text that borrows nothing (a
    /// literal), is checked when it runs.
    fn positions_of(&mut self, span: TextRange, flows: &[BTreeSet<usize>]) {
        let [text, ends @ ..] = flows else {
            return;
        };
        if text.is_empty() {
            return;
        }
        for end in ends {
            if end.is_empty() || end.iter().any(|&l| self.facts.loans()[l].param.is_some()) {
                continue;
            }
            let same = end.iter().any(|&e| {
                text.iter().any(|&t| {
                    PlaceKey::of(&self.facts.loans()[e].place)
                        .overlaps(&PlaceKey::of(&self.facts.loans()[t].place))
                })
            });
            if !same {
                let found = end
                    .iter()
                    .next()
                    .map(|&e| self.facts.name(&self.facts.loans()[e].place.clone()));
                let found = found.unwrap_or_else(|| "other text".to_string());
                self.report(Diagnostic::error(
                    Code::E0316,
                    span,
                    format!("this slices text with a position in {found}, other text"),
                ));
            }
        }
    }
}
