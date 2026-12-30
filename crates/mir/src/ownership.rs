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
//! - **Drops.** Dropping a value is like moving it out, except that one that may have been moved
//!   already is not an error (a drop flag decides at run time). A value whose type has a
//!   destructor cannot be partly moved out of (E0314), except by its own destructor.

use moddil_sema::Lang;
use std::collections::{BTreeSet, HashSet};

use moddil_sema::{
    Code, Container, Db, Diagnostic, Item, ItemTree, Owner, Program, Severity, Src, Ty,
};
use moddil_syntax::TextRange;

use crate::{Body, Local, Operand, Place, Projection, Rvalue, Statement, Terminator, mir};

mod carried;

use carried::Carried;

/// Every diagnostic for `program`: the front end's, then, if it found no errors, the ownership
/// and borrow errors of each function and test.
#[salsa::tracked(returns(ref))]
pub fn diagnostics(db: &dyn Db, program: Program) -> Vec<Diagnostic> {
    let mut out = moddil_sema::diagnostics(db, program).clone();
    if !moddil_sema::has_errors(db, program) {
        let items = moddil_sema::item_tree(db, program);
        for owner in moddil_sema::reported_owners(db, program) {
            out.extend(moddil_sema::in_file(
                items,
                owner.item(db),
                borrowck(db, owner),
            ));
            // The calls that give a type without a size where it is used by value
            // (`generic.dyn.1`).
            out.extend(moddil_sema::in_file(
                items,
                owner.item(db),
                crate::sized::dyn_args(db, owner),
            ));
            // The calls that give lengths for which a type has none (`generic.const.3`).
            out.extend(moddil_sema::in_file(
                items,
                owner.item(db),
                crate::lengths::bad_lengths(db, owner),
            ));
            // The linear values it may drop without consuming them (`lin.consume.1`), and those
            // it gives code that may drop them (`lin.generic.1`).
            out.extend(moddil_sema::in_file(
                items,
                owner.item(db),
                crate::linear::unconsumed(db, owner),
            ));
            out.extend(moddil_sema::in_file(
                items,
                owner.item(db),
                crate::linear::generic_drops(db, owner),
            ));
            // The checks that cannot pass (`contract.certain.1`).
            out.extend(moddil_sema::in_file(
                items,
                owner.item(db),
                crate::proven::certain_checks(db, owner),
            ));
            // Its closures' bodies too.
            let hir = &moddil_sema::body(db, owner).body;
            for (e, x) in hir.exprs.iter() {
                if let moddil_sema::hir::ExprKind::Closure { .. } = x.kind {
                    let item = Item::closure(owner.item(db), e.into_raw().into_u32());
                    let closure = Owner::new(db, program, item);
                    out.extend(moddil_sema::in_file(items, item, borrowck(db, closure)));
                    out.extend(moddil_sema::in_file(
                        items,
                        item,
                        crate::linear::unconsumed(db, closure),
                    ));
                    out.extend(moddil_sema::in_file(
                        items,
                        item,
                        crate::linear::generic_drops(db, closure),
                    ));
                }
            }
        }
        moddil_sema::settle(&mut out);
    }
    out
}

/// Whether `program` has any errors, including ownership and borrow errors.
pub fn has_errors(db: &dyn Db, program: Program) -> bool {
    diagnostics(db, program)
        .iter()
        .any(|d| d.severity == Severity::Error)
}

/// The trait's method that function `f`, of an impl of the trait, defines.
fn trait_method(items: &ItemTree, f: u32) -> Option<u32> {
    let sig = &items.fns[f as usize];
    let Container::Impl(k) = sig.container else {
        return None;
    };
    let t = items.impls[k as usize].trait_ref.as_ref()?;
    items.traits[t.trait_ as usize]
        .methods
        .iter()
        .copied()
        .find(|&m| items.fns[m as usize].name == sig.name)
}

/// The ownership and borrow errors in `owner`.
pub fn borrowck<'db>(db: &'db dyn Db, owner: Owner<'db>) -> &'db Vec<Diagnostic> {
    &checked(db, owner).diagnostics
}

/// What the ownership and borrow check of a body finds.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
struct Checked {
    diagnostics: Vec<Diagnostic>,
    /// For a closure's body: whether its result may hold what the closure captured.
    gives: bool,
    /// For a closure: whether it may keep what it is given, in what it captured.
    keeps: bool,
}

/// Whether a result of the closure `c`, of a type that holds no borrow as its body has it,
/// may hold what the closure captured (a captured value of a type not known there, moved
/// out or copied): the callers of its callers cannot tell by its type.
fn closure_gives(db: &dyn Db, program: Program, c: &moddil_sema::ClosureTy) -> (bool, bool) {
    let item = Item::closure(c.owner, c.expr);
    let found = checked(db, Owner::new(db, program, item));
    (found.gives, found.keeps)
}

#[salsa::tracked(returns(ref))]
fn checked<'db>(db: &'db dyn Db, owner: Owner<'db>) -> Checked {
    let Some(body) = mir(db, owner).as_ref() else {
        return Checked {
            diagnostics: Vec::new(),
            gives: true,
            keeps: true,
        };
    };
    let items = moddil_sema::item_tree(db, owner.program(db));
    // The parameters function `i`'s result may come from: for an impl's method, what the
    // trait's `from` names, which is what its callers take the result to borrow
    // (`item.fn.ret-borrow.2`).
    let written = |i: u32| match trait_method(items, i) {
        Some(t) if items.fns[t as usize].ret_lends => items.fns[t as usize].ret_from.clone(),
        _ => items.fns[i as usize].ret_from.clone(),
    };
    let ret_from = match owner.item(db) {
        // An `impl Trait` result, or a view, may keep the handlers the function was given, after
        // its parameters (`type.impl.ret.2`, `eff.capture.1`): a handler built with others.
        Item::Fn(i)
            if matches!(items.fns[i as usize].ret, Ty::Opaque(_))
                || items.is_view(&items.fns[i as usize].ret) =>
        {
            let sig = &items.fns[i as usize];
            let mut from = written(i);
            from.extend(sig.params.len() as u32..body.arg_count as u32);
            from
        }
        Item::Fn(i) => written(i),
        Item::Test(_) => Vec::new(),
        // A closure may return a borrow of what it captures or is given.
        Item::Closure(..) => vec![0, 1],
    };
    // A destructor may move the fields out of its `self`.
    let drop = items.lang(Lang::Drop);
    let destructor = match owner.item(db) {
        Item::Fn(i) => match items.fns[i as usize].container {
            Container::Impl(k) => {
                drop.is_some()
                    && items.impls[k as usize].trait_ref.as_ref().map(|t| t.trait_) == drop
            }
            _ => false,
        },
        _ => false,
    };
    // An impl's method whose trait's declared result holds no borrow (`view.borrow.1`), and
    // is not said to borrow a parameter (`item.fn.ret-borrow.2`).
    let returns_held = match owner.item(db) {
        Item::Fn(i) => trait_method(items, i).is_some_and(|f| {
            let of_trait = &items.fns[f as usize];
            !items.is_view(&of_trait.ret)
                && !of_trait.ret_lends
                && items.is_view(&items.fns[i as usize].ret)
        }),
        _ => false,
    };
    // What the callers of the body see of each parameter (`view.borrow.2`): for an impl's
    // method the trait's declaration, for a closure the bound it was written for.
    let own = |i: usize| items.seen_as(&body.locals[i + 1].ty);
    let mut returns_held = returns_held;
    let seen: Vec<ParamSeen> = match owner.item(db) {
        Item::Fn(f) => {
            let of_trait = trait_method(items, f).map(|t| &items.fns[t as usize]);
            (0..body.arg_count)
                .map(|i| {
                    ParamSeen::One(match of_trait.and_then(|t| t.params.get(i)) {
                        Some(p) if i < items.fns[f as usize].params.len() => items.seen_as(&p.ty),
                        _ => own(i),
                    })
                })
                .collect()
        }
        Item::Test(_) => Vec::new(),
        Item::Closure(_, _, expr) => {
            let parent = Owner::new(db, owner.program(db), owner.item(db).owner());
            let types = moddil_sema::infer(db, parent);
            let expr = moddil_sema::hir::ExprId::from_raw(expr.into());
            let declared = types.closure_seen(expr);
            // A closure written for no bound may be given to any: its result is taken to
            // hold what it captures, and no borrow it was lent.
            if !declared.is_some_and(|(_, gives)| *gives)
                && items.is_view(&body.locals[Local::RETURN.index()].ty)
            {
                returns_held = true;
            }
            (0..body.arg_count)
                .map(|i| match (i, &body.locals[i + 1].ty) {
                    // What it captures is its own: each borrow it captured, and what the
                    // place that borrows holds.
                    (0, Ty::Tuple(ts)) => {
                        ParamSeen::Each(vec![moddil_sema::Seen::default(); ts.len()])
                    }
                    (0, _) => ParamSeen::One(moddil_sema::Seen::default()),
                    (1, Ty::Tuple(ts)) => ParamSeen::Each(match declared {
                        Some((seen, _)) if seen.len() == ts.len() => seen.clone(),
                        _ => ts.iter().map(|t| items.seen_as(t)).collect(),
                    }),
                    _ => ParamSeen::One(own(i)),
                })
                .collect()
        }
    };
    let program = owner.program(db);
    let gives = move |c: &moddil_sema::ClosureTy| closure_gives(db, program, c);
    // The types the bounds in scope say hold no borrow.
    let owned = match owner.item(db).owner() {
        Item::Fn(i) => {
            let sig = &items.fns[i as usize];
            let outer: &[moddil_sema::Pred] = match sig.container {
                Container::Impl(k) => &items.impls[k as usize].generics.preds,
                Container::Trait(t) => &items.traits[t as usize].generics.preds,
                Container::Free => &[],
            };
            let preds: Vec<_> = sig.generics.preds.iter().chain(outer).cloned().collect();
            items.owned_by(&preds)
        }
        _ => Vec::new(),
    };
    let mut cx = Checker::new(body, items, ret_from, &seen, &gives, &owned);
    cx.destructor = destructor;
    cx.returns_held = returns_held;
    // A result whose declared type shows no borrow, and no `from`: its callers take it to
    // hold what the values they give hold, never the borrows they pass.
    cx.returns_no_passed = match owner.item(db) {
        Item::Fn(i) => {
            let seen = &items.fns[trait_method(items, i).unwrap_or(i) as usize];
            !items.is_view(&seen.ret) && !matches!(seen.ret, Ty::Opaque(_)) && !seen.ret_lends
        }
        _ => false,
    } && !matches!(body.locals[Local::RETURN.index()].ty, Ty::Ptr(..));
    cx.closure = matches!(owner.item(db), Item::Closure(..));
    cx.of_trait = match owner.item(db) {
        Item::Fn(i) => trait_method(items, i),
        _ => None,
    };
    // A const computed when compiling: what its value borrows is frozen with it, as static
    // data (`comptime.static.3`). A default argument is one only if it can be copied: any
    // other is computed at each call that leaves the argument out (`expr.call.default.1`).
    cx.static_result = matches!(owner.item(db), Item::Fn(i) if items.is_frozen_const(i)
        && (!items.fns[i as usize].default_arg
            || moddil_sema::Solver::new(items, &[]).is_copy(&items.fns[i as usize].ret)));
    if let Item::Fn(i) = owner.item(db) {
        cx.written_params = items.fns[i as usize].params.len() as u32;
    }
    cx.run();
    Checked {
        diagnostics: cx.diagnostics,
        gives: cx.gives_captured,
        keeps: cx.keeps_given,
    }
}

/// A loan: a borrow of a place made at some point, or the borrow a parameter arrives with.
#[derive(Clone, Debug)]
struct Loan {
    place: Place,
    mutable: bool,
    span: TextRange,
    /// For the borrow a parameter holds on entry: which parameter (0-based).
    param: Option<u32>,
    /// A borrow that only stops the matched value changing while guards run: it conflicts with
    /// assignments and `&mut` borrows, not with reads or moves.
    guard: bool,
    /// For a parameter's: what of it the loan stands for.
    part: Part,
    /// For a closure's arguments, which arrive as one tuple: which of them.
    elem: Option<u32>,
    /// For a parameter's: whether the body's callers lent it, by the signature they see
    /// ([`moddil_sema::Seen`]): they may have made it for the call alone.
    lent: bool,
    /// For a parameter's: whether a borrow can be put where it reaches.
    target: Target,
    /// For a parameter's: whether its callers take where it reaches to keep the borrows the
    /// call is lent.
    keeps: bool,
    /// For a parameter's: that it stands for what a value of a type not known here may hold,
    /// which the body's callers know of by the type they give.
    unknown: bool,
}

/// What a loan a parameter arrives with stands for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Part {
    /// The borrow a parameter declared `&T` or `&mut T` is: of what it points to.
    Passed,
    /// The borrows held by what a borrowed parameter points to, or by a parameter that is a
    /// view by value. A value read out of what the parameter points to holds only these.
    Held,
}

/// Whether a borrow can be put in the place a loan borrows, or in what it holds
/// (`view.borrow.1`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Target {
    No,
    /// Its type holds borrows.
    View,
    /// Its type is not known here (a type parameter, a `dyn` value): it may keep a value of a
    /// type its function does not know either, which the caller alone knows to hold a borrow.
    Unknown,
}

/// What the callers of a body see of one of its parameters.
enum ParamSeen {
    One(moddil_sema::Seen),
    /// A closure's arguments, which arrive as one tuple: of each.
    Each(Vec<moddil_sema::Seen>),
}

/// A point in the body: a block and a statement index (the terminator is at `statements.len()`).
type Point = (usize, usize);

/// How a place is used.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Read,
    Move,
    Write,
    Borrow(bool),
}

struct Checker<'a> {
    body: &'a Body,
    items: &'a ItemTree,
    ret_from: Vec<u32>,
    loans: Vec<Loan>,
    /// The loan created at each `Rvalue::Ref`.
    loan_at: std::collections::HashMap<Point, usize>,
    /// Locals live on exit from each point.
    live_out: Vec<Vec<HashSet<Local>>>,
    diagnostics: Vec<Diagnostic>,
    reported: HashSet<(Code, u32, u32)>,
    /// Whether the body is an impl's method whose trait declares a result that holds no borrow
    /// (`fn next(&mut self) -> Option<Self::Item>`): its callers take a borrow it returns as one
    /// of what its arguments hold (`view.borrow.1`), so it may return only those.
    returns_held: bool,
    /// The types a bound in scope says hold no borrow (`alloc.owned.1`).
    owned: &'a [Ty],
    /// The result may hold no borrow a parameter is, only what the parameters' values hold:
    /// the signature's result shows no borrow.
    returns_no_passed: bool,
    /// Whether the body is a closure's: its arguments arrive as one tuple, `_2`.
    closure: bool,
    /// Whether a closure's result may hold what it captured ([`closure_gives`]).
    gives: &'a dyn Fn(&moddil_sema::ClosureTy) -> (bool, bool),
    /// For a closure's body: whether its result may hold a loan of what it captured.
    gives_captured: bool,
    /// For a closure's body: something was put in what it captured.
    keeps_given: bool,
    /// The trait's method the body defines, if it is an impl's of one.
    of_trait: Option<u32>,
    /// How many of its parameters are written: the handlers it is given come after them.
    written_params: u32,
    /// Whether the body is a destructor, which may move fields out of its `self` (`_1`).
    destructor: bool,
    /// The locals holding an array while a pattern takes it apart (`own.move.array.1`).
    apart: HashSet<Local>,
    /// The locals holding the address of a const item's static data (`comptime.static.1`).
    statics: HashSet<Local>,
    /// Whether the body is a const's computed when compiling, whose result is frozen with what
    /// it borrows (`comptime.static.3`).
    static_result: bool,
    /// The loans of the allocators of `with Alloc` blocks, which what they allocate holds
    /// (`alloc.view.1`).
    alloc_loans: HashSet<usize>,
}

/// The loans each local may hold.
/// Who holds each loan: by local, and, last, the loans kept in a view the caller lent, which live
/// until the body ends.
type Holders = Vec<BTreeSet<usize>>;

/// The places that may have been moved out of, or have no value yet.
#[derive(Clone, Default)]
struct Moved {
    places: BTreeSet<PlaceKey>,
    /// The locals declared without a value (`let x;`) that may have been given one.
    given: BTreeSet<u32>,
}

impl Moved {
    /// On entry: the locals declared without a value have none yet (`stmt.let.uninit.1`).
    fn entry(body: &Body) -> Moved {
        Moved {
            places: body
                .late
                .iter()
                .map(|&(l, _)| PlaceKey::of(&Place::local(l)))
                .collect(),
            given: BTreeSet::new(),
        }
    }

    /// Adds what `other` may have moved or given; whether that changed anything.
    fn join(&mut self, other: &Moved) -> bool {
        let before = (self.places.len(), self.given.len());
        self.places.extend(other.places.iter().cloned());
        self.given.extend(other.given.iter().copied());
        before != (self.places.len(), self.given.len())
    }
}

/// A place without `Deref`, ordered so it can live in a set.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
struct PlaceKey {
    local: u32,
    path: Vec<(u8, u32)>,
}

impl PlaceKey {
    fn of(p: &Place) -> PlaceKey {
        PlaceKey {
            local: p.local.0,
            path: p
                .projection
                .iter()
                .map(|e| match e {
                    Projection::Field(i) => (0, *i),
                    // Different variants share the same storage, so they overlap.
                    Projection::Downcast(_) => (1, 0),
                    Projection::Deref => (2, 0),
                    // Which element is known only when it runs, so any two overlap.
                    Projection::Index(_) | Projection::Subslice(..) => (3, 0),
                })
                .collect(),
        }
    }

    /// Whether one of the places contains the other.
    fn overlaps(&self, other: &PlaceKey) -> bool {
        self.local == other.local && self.path.iter().zip(&other.path).all(|(a, b)| a == b)
    }

    /// Whether `self` contains `other` (or is it).
    fn contains(&self, other: &PlaceKey) -> bool {
        self.local == other.local && other.path.starts_with(&self.path)
    }

    /// Whether `self` is reached through a dereference of `other`, as `(*r).x` is of `r`: it does
    /// not live in `other`, so assigning `other` does not touch it.
    fn through(&self, other: &PlaceKey) -> bool {
        self.local == other.local
            && self.path.len() > other.path.len()
            && self.path.starts_with(&other.path)
            && self.path[other.path.len()] == (2, 0)
    }
}

/// What may have been moved, on the edge from `block` to `succ`: past a test that a place still
/// holds its value (`Rvalue::Holds`, which guards an `errdefer` that consumes a linear value),
/// on the edge it holds it, so the place and its parts have their values (`lin.errdefer.1`).
fn held_on(block: &crate::BasicBlock, succ: crate::BlockId, m: &Moved) -> Moved {
    let Terminator::SwitchBool {
        cond: Operand::Copy(t),
        then,
        ..
    } = &block.terminator
    else {
        return m.clone();
    };
    if *then != succ || !t.projection.is_empty() {
        return m.clone();
    }
    let tested = block.statements.iter().rev().find_map(|st| match st {
        Statement::Assign(d, Rvalue::Holds(p)) if d == t => Some(p),
        _ => None,
    });
    let Some(p) = tested else {
        return m.clone();
    };
    let k = PlaceKey::of(p);
    let mut out = m.clone();
    out.places.retain(|x| !k.contains(x));
    out
}

/// The part of `p` before its first `Deref`: the local storage a use of `p` touches directly.
fn direct(p: &Place) -> Place {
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

impl<'a> Checker<'a> {
    fn new(
        body: &'a Body,
        items: &'a ItemTree,
        ret_from: Vec<u32>,
        seen: &[ParamSeen],
        gives: &'a dyn Fn(&moddil_sema::ClosureTy) -> (bool, bool),
        owned: &'a [Ty],
    ) -> Self {
        let mut loans = Vec::new();
        // Each borrowed parameter, and each view, arrives holding a borrow of something outside
        // the function: the borrow it is, and the borrows what it points to holds.
        let target = |ty: &Ty, writes: bool| {
            if !writes {
                Target::No
            } else if items.is_view(ty) {
                Target::View
            } else if items.may_be_view_but(ty, owned) {
                Target::Unknown
            } else {
                Target::No
            }
        };
        let mut arrive = |i: usize, elem: Option<u32>, ty: &Ty, seen: moddil_sema::Seen| {
            let loan = |mutable, part, lent, target, keeps| Loan {
                place: Place::local(Local(i as u32 + 1)).deref(),
                mutable,
                span: TextRange::default(),
                param: Some(i as u32),
                guard: false,
                part,
                elem,
                lent,
                target,
                keeps,
                unknown: false,
            };
            let held = |ty: &Ty| {
                let target = if items.may_take_borrow(ty) {
                    Target::View
                } else if items.may_be_view_but(ty, owned) {
                    Target::Unknown
                } else {
                    Target::No
                };
                loan(false, Part::Held, seen.held, target, seen.keeps_held)
            };
            match ty {
                Ty::Ref(m, to) => {
                    let passed = target(to, *m);
                    loans.push(loan(
                        *m,
                        Part::Passed,
                        seen.passed,
                        passed,
                        seen.keeps_passed,
                    ));
                    if items.is_view(to) {
                        loans.push(held(to));
                    }
                }
                // A value of a type not known here may hold borrows: a closure given for
                // a type parameter, what it captured.
                ty if items.is_view(ty) => loans.push(held(ty)),
                ty if items.may_be_view_but(ty, owned) => loans.push(Loan {
                    unknown: true,
                    ..held(ty)
                }),
                _ => {}
            }
        };
        for i in 0..body.arg_count {
            let ty = &body.locals[i + 1].ty;
            match (seen.get(i), ty) {
                (Some(ParamSeen::Each(seen)), Ty::Tuple(ts)) => {
                    for (k, t) in ts.iter().enumerate() {
                        let seen = seen.get(k).copied().unwrap_or_else(|| items.seen_as(t));
                        arrive(i, Some(k as u32), t, seen);
                    }
                }
                (Some(ParamSeen::One(seen)), _) => arrive(i, None, ty, *seen),
                _ => arrive(i, None, ty, items.seen_as(ty)),
            }
        }
        let mut loan_at = std::collections::HashMap::new();
        for (b, block) in body.blocks.iter().enumerate() {
            for (s, stmt) in block.statements.iter().enumerate() {
                if let Statement::Assign(dest, Rvalue::Ref(m, place)) = stmt {
                    loan_at.insert((b, s), loans.len());
                    let guard = body.locals[dest.local.index()].name.is_none()
                        && !*m
                        && is_guard_borrow(body, dest.local);
                    loans.push(Loan {
                        place: place.clone(),
                        mutable: *m,
                        span: block.spans[s],
                        param: None,
                        guard,
                        part: Part::Passed,
                        elem: None,
                        lent: false,
                        target: Target::No,
                        keeps: false,
                        unknown: false,
                    });
                }
            }
        }
        let live_out = liveness(body);
        Checker {
            body,
            items,
            ret_from,
            loans,
            loan_at,
            live_out,
            diagnostics: Vec::new(),
            reported: HashSet::new(),
            returns_held: false,
            owned,
            returns_no_passed: false,
            closure: false,
            gives,
            gives_captured: false,
            keeps_given: false,
            of_trait: None,
            written_params: u32::MAX,
            destructor: false,
            static_result: false,
            alloc_loans: HashSet::new(),
            apart: body
                .blocks
                .iter()
                .flat_map(|b| &b.statements)
                .filter_map(|st| match st {
                    Statement::Destructure(p)
                        if p.projection.is_empty()
                            && matches!(body.locals[p.local.index()].ty, Ty::Array(..)) =>
                    {
                        Some(p.local)
                    }
                    _ => None,
                })
                .collect(),
            statics: body
                .blocks
                .iter()
                .flat_map(|b| &b.statements)
                .filter_map(|st| match st {
                    Statement::Assign(p, Rvalue::StaticRef(_) | Rvalue::StaticBlock(_))
                        if p.projection.is_empty() =>
                    {
                        Some(p.local)
                    }
                    _ => None,
                })
                .collect(),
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
            if let Some(a) = base.adt()
                && self.items.has_drop_impl(a)
                && !(self.destructor && p.local == Local(1) && k == 0)
            {
                let what = self.name(p);
                let ty = self.items.adts[a as usize].name.clone();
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
        if self.reported.insert((d.code, d.range.start, d.range.end)) {
            self.diagnostics.push(d);
        }
    }

    fn name(&self, p: &Place) -> String {
        let mut s = self.body.locals[p.local.index()]
            .name
            .clone()
            .unwrap_or_else(|| "a temporary".to_string());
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

    fn run(&mut self) {
        let n = self.body.blocks.len();
        if n == 0 {
            return;
        }
        let locals = self.body.locals.len();
        // Forward analyses to a fixed point: loan holders and moved places at each block entry.
        let mut holders_in: Vec<Option<Holders>> = vec![None; n];
        let mut moved_in: Vec<Option<Moved>> = vec![None; n];
        let mut entry = vec![BTreeSet::new(); locals + 1];
        for (i, l) in self.loans.iter().enumerate() {
            if l.param.is_some() {
                entry[l.place.local.index()].insert(i);
            }
        }
        holders_in[0] = Some(entry);
        moved_in[0] = Some(Moved::entry(self.body));
        let mut work: Vec<usize> = vec![0];
        while let Some(b) = work.pop() {
            let (mut h, mut m) = (
                holders_in[b].clone().expect("a state"),
                moved_in[b].clone().expect("a state"),
            );
            let block = &self.body.blocks[b];
            for (s, stmt) in block.statements.iter().enumerate() {
                self.step(b, s, stmt, &mut h, &mut m, false);
            }
            self.step_terminator(b, &mut h, &mut m, false);
            for succ in block.terminator.successors() {
                let i = succ.index();
                let m = held_on(block, succ, &m);
                let changed = match (&mut holders_in[i], &mut moved_in[i]) {
                    (Some(hi), Some(mi)) => {
                        let mut changed = false;
                        for (a, b) in hi.iter_mut().zip(&h) {
                            let before = a.len();
                            a.extend(b.iter().copied());
                            changed |= a.len() != before;
                        }
                        changed | mi.join(&m)
                    }
                    (hi, mi) => {
                        *hi = Some(h.clone());
                        *mi = Some(m);
                        true
                    }
                };
                if changed {
                    work.push(i);
                }
            }
        }
        // Check each reachable point against the fixed point.
        for b in 0..n {
            let (Some(mut h), Some(mut m)) = (holders_in[b].clone(), moved_in[b].clone()) else {
                continue;
            };
            let block = &self.body.blocks[b];
            for (s, stmt) in block.statements.iter().enumerate() {
                self.step(b, s, stmt, &mut h, &mut m, true);
            }
            self.step_terminator(b, &mut h, &mut m, true);
        }
    }

    /// The loans live after point `at`: those held by a local used later.
    fn live_loans(&self, at: Point, h: &Holders) -> BTreeSet<usize> {
        let live = &self.live_out[at.0][at.1];
        live.iter()
            .flat_map(|l| h[l.index()].iter().copied())
            .chain(h.last().into_iter().flatten().copied())
            .collect()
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
        // Use after move: anything touching a place that may have been moved out of.
        let key = PlaceKey::of(&direct(place));
        if kind != Access::Write || !place.projection.is_empty() {
            let moved_part = m.places.iter().find(|mv| {
                if kind == Access::Write {
                    // Assigning a part of a moved value is an error; assigning all of it is not.
                    mv.contains(&key) && *mv != &key
                } else {
                    mv.overlaps(&key)
                }
            });
            if let Some(mv) = moved_part {
                let what = self.name(&direct(place));
                // A local declared without a value that no path to here gives one.
                let unset = mv.path.is_empty()
                    && self.body.late.iter().any(|&(l, _)| l.0 == mv.local)
                    && !m.given.contains(&mv.local);
                let why = if unset {
                    format!("{what} is used before it has a value: assign it first")
                } else {
                    format!("{what} was moved out of earlier, so it cannot be used here")
                };
                self.report(Diagnostic::error(Code::E0303, span, why));
            }
        }
        // A local declared without a value and not `mut` is given one once.
        if kind == Access::Write
            && place.projection.is_empty()
            && m.given.contains(&place.local.0)
            && self.body.late.contains(&(place.local, false))
        {
            let what = self.name(place);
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
            let what = self.name(place);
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
            let what = self.name(place);
            self.report(Diagnostic::error(
                Code::E0304,
                span,
                format!(
                    "{what} is behind a borrow, which does not own it, so it cannot be moved out \
                     (it is not `Copy`)"
                ),
            ));
        }
        // Conflicts with live loans.
        let full = PlaceKey::of(place);
        for li in self.live_loans(at, h) {
            if Some(li) == except {
                continue;
            }
            let loan = &self.loans[li];
            let key = PlaceKey::of(&loan.place);
            if loan.param.is_some() || !key.overlaps(&full) {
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
            let what = self.name(place);
            let loan_span = loan.span;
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
                    m.places.insert(PlaceKey::of(p));
                }
            }
            Operand::Const(_) => {}
        }
    }

    /// The loans flowing out of an operand: those its local holds, if it is a borrow or a view,
    /// or a part of one that is a borrow or a view (a view's field).
    fn flows(&self, o: &Operand, h: &Holders) -> BTreeSet<usize> {
        let (Operand::Copy(p) | Operand::Move(p)) = o else {
            return BTreeSet::new();
        };
        if p.projection.is_empty() {
            return h[p.local.index()].clone();
        }
        let ty = self.body.place_ty(self.items, p);
        if !self.items.is_view(&ty) && !self.items.may_be_view_but(&ty, self.owned) {
            return BTreeSet::new();
        }
        self.held_in(p, h)
    }

    /// The loans a value read out of the place `p`, a part of its local, may hold: those the
    /// local holds, but, for a part reached through a borrow, the borrows that are of what a
    /// parameter points to, since a value there holds no borrow of itself; and, for one of a
    /// closure's arguments, the other arguments'.
    fn held_in(&self, p: &Place, h: &Holders) -> BTreeSet<usize> {
        let mut held = h[p.local.index()].clone();
        if self.closure
            && (p.local == Local(1) || p.local == Local(2))
            && let Some(Projection::Field(k)) = p.projection.first()
        {
            let own = Some(p.local.0 - 1);
            held.retain(|&l| {
                self.loans[l].param != own || self.loans[l].elem.is_none_or(|e| e == *k)
            });
        }
        if p.is_indirect() {
            held.retain(|&l| !self.is_passed(l));
        }
        held
    }

    /// Whether loan `l` is the borrow a parameter is, of what it points to.
    fn is_passed(&self, l: usize) -> bool {
        let loan = &self.loans[l];
        loan.param.is_some() && loan.part == Part::Passed
    }

    /// Whether a borrow can be put in the place loan `l` borrows, or in what it holds.
    fn target(&self, l: usize) -> Target {
        let loan = &self.loans[l];
        if loan.param.is_some() {
            return loan.target;
        }
        if !loan.mutable {
            return Target::No;
        }
        let ty = self.body.place_ty(self.items, &loan.place);
        if self.items.is_view(&ty) {
            Target::View
        } else if self.items.may_be_view_but(&ty, self.owned) {
            Target::Unknown
        } else {
            Target::No
        }
    }

    /// Whether the place `p`, reached through a borrow its local holds, goes on through a
    /// borrow that what the first points to holds (`*(*self).xs`, not `(*self).buf`): it is
    /// then no part of what the local's borrow is of.
    fn through_held(&self, p: &Place) -> bool {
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

    /// What a call or a write may keep (`view.borrow.1`): each place a loan of `through`
    /// reaches, that a borrow can be put in, comes to hold the loans given: `all` if its type
    /// holds borrows, `moved` if its type is not known here, which are those of the values
    /// given for a type the function called does not know either. A place of the body holds
    /// them from here on; one the caller lent holds them until the body ends, so a borrow of
    /// the body's own cannot be put there (E0308), nor one the body was lent, unless its
    /// callers take the place to keep what they lend (`view.borrow.2`). `written` says a value
    /// is written there, whose loans are known; a call may put any of them anywhere.
    #[allow(clippy::too_many_arguments)]
    fn lend(
        &mut self,
        span: TextRange,
        through: &BTreeSet<usize>,
        all: &BTreeSet<usize>,
        moved: &BTreeSet<usize>,
        (written, asks): (bool, bool),
        h: &mut Holders,
        check: bool,
    ) {
        for &t in through {
            let given = match self.target(t) {
                Target::No => continue,
                Target::View => all,
                // What a value of a type not known here holds is changed only by a function
                // that asks something of the type.
                Target::Unknown
                    if !asks
                        && self.loans[t].param.is_some()
                        && self.loans[t].part == Part::Held =>
                {
                    continue;
                }
                Target::Unknown => moved,
            };
            // What the place can hold a borrow of, by its type: a call is not taken to put
            // there a borrow of a place of a type it holds no borrow of.
            let fits = match &self.loans[t] {
                _ if written => None,
                l if l.param.is_none() => Some(self.body.place_ty(self.items, &l.place)),
                // A parameter's: what it points to, or what it holds borrows of.
                l => {
                    let ty = match (&self.body.locals[l.place.local.index()].ty, l.elem) {
                        (Ty::Tuple(ts), Some(k)) => ts.get(k as usize),
                        (ty, _) => Some(ty),
                    };
                    match (ty, l.part) {
                        (Some(Ty::Ref(_, to)), Part::Passed) => Some((**to).clone()),
                        (Some(ty), Part::Held) => Some(ty.clone()),
                        _ => None,
                    }
                }
            };
            let given: BTreeSet<usize> = given
                .iter()
                .copied()
                .filter(|&g| {
                    let loan = &self.loans[g];
                    let holder = &h[loan.place.local.index()];
                    // Not the place's own borrow, nor one made through it; and a call is not
                    // given, to put there, a borrow of what holds the place's borrow: the
                    // function called may not put one there (below).
                    g != t
                        && !(loan.param.is_none()
                            && fits.as_ref().is_some_and(|holder| {
                                let of = self.body.place_ty(self.items, &loan.place);
                                !self.items.may_borrow_of(holder, &of)
                            }))
                        && if written {
                            !(loan.param.is_none()
                                && loan.place.is_indirect()
                                && holder.contains(&t)
                                && (self.loans[t].param.is_none()
                                    || (self.loans[t].part == Part::Held)
                                        == self.through_held(&loan.place)))
                        } else {
                            !holder.contains(&t)
                        }
                })
                .collect();
            if given.is_empty() {
                continue;
            }
            let loan = &self.loans[t];
            let Some(param) = loan.param else {
                h[loan.place.local.index()].extend(given);
                continue;
            };
            let keeps = loan.keeps;
            if self.closure && param == 0 {
                self.keeps_given = true;
            }
            if check {
                let own = given
                    .iter()
                    .any(|&g| self.loans[g].param.is_none() && !self.loans[g].place.is_indirect());
                // A borrow of what the parameter points to, put in what that holds: its
                // callers do not take the value to borrow itself.
                let elem = self.loans[t].elem;
                let itself = given.iter().any(|&g| {
                    let g = &self.loans[g];
                    g.param == Some(param) && g.part == Part::Passed && g.elem == elem
                });
                let lent = given.iter().copied().find(|&g| {
                    let g = &self.loans[g];
                    g.param.is_some() && g.param != Some(param) && g.lent
                });
                if own {
                    self.report(Diagnostic::error(
                        Code::E0308,
                        span,
                        "this stores a borrow of a local where it outlives the function: in a \
                         view the caller lent",
                    ));
                } else if itself {
                    let what = self.name(&Place::local(Local(param + 1)));
                    self.report(Diagnostic::error(
                        Code::E0308,
                        span,
                        format!(
                            "this stores a borrow of what {what} points to in what that holds, \
                             which outlives the borrow: a caller does not take the value to \
                             borrow itself"
                        ),
                    ));
                } else if let Some(g) = lent
                    && !keeps
                {
                    let from = self.name(&Place::local(Local(
                        self.loans[g].param.unwrap_or_default() + 1,
                    )));
                    let what = self.name(&Place::local(Local(param + 1)));
                    self.report(Diagnostic::error(
                        Code::E0308,
                        span,
                        format!(
                            "this stores a borrow it was lent, {from}, where it outlives the \
                             call, in what {what} reaches: the callers lend the borrow for the \
                             call alone, since nothing they see says it is kept"
                        ),
                    ));
                }
            }
            // What it keeps lives as long as the caller's view: until the end.
            if let Some(kept) = h.last_mut() {
                kept.extend(given);
            }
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
        // A value written through a borrow goes where the borrow points: each place it may
        // point to comes to hold what the value holds (`view.borrow.1`).
        if dest.is_indirect() && !flowing.is_empty() {
            let through = h[dest.local.index()].clone();
            self.lend(span, &through, &flowing, &flowing, (true, true), h, check);
        }
        if dest.projection.is_empty() {
            h[dest.local.index()] = flowing;
        } else {
            h[dest.local.index()].extend(flowing);
        }
        if !dest.is_indirect() {
            let key = PlaceKey::of(dest);
            // The borrows made through what `dest` held end: they no longer depend on it.
            for held in h.iter_mut() {
                held.retain(|&li| !PlaceKey::of(&self.loans[li].place).through(&key));
            }
            m.places.retain(|mv| !key.contains(mv));
            if dest.projection.is_empty() && self.body.late.iter().any(|&(l, _)| l == dest.local) {
                m.given.insert(dest.local.0);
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
        // A mark's predicate reads it the same way (`crate::marks`).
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
                        flowing = self.flows(o, h);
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
                        flowing.extend(self.flows(a, h));
                        self.operand(at, span, a, h, m, check);
                    }
                    Rvalue::Binary(_, a, b2) | Rvalue::Overflows(_, a, b2) => {
                        self.operand(at, span, a, h, m, check);
                        self.operand(at, span, b2, h, m, check);
                    }
                    // A tuple, struct or view holds the loans of what it is built from.
                    Rvalue::Aggregate(_, ops) => {
                        for o in ops {
                            flowing.extend(self.flows(o, h));
                            self.operand(at, span, o, h, m, check);
                        }
                    }
                    Rvalue::Discriminant(p) | Rvalue::ErrorIs(p, _) | Rvalue::Len(p) => {
                        if check {
                            self.access((at, span), p, Access::Read, h, m, None);
                        }
                    }
                    Rvalue::Ref(mutable, p) => {
                        let loan = self.loan_at[&at];
                        if check && !self.is_kept_check(b, s, dest) {
                            self.access((at, span), p, Access::Borrow(*mutable), h, m, Some(loan));
                        }
                        flowing.insert(loan);
                        // A reborrow keeps the borrow it goes through alive, and so does a
                        // borrow of a place that holds borrows (`&r`, `borrow.type.1`): what
                        // it points to is reached through them. One of what a borrow held by
                        // what the local points to borrows (`&*(*self).xs`) is no borrow of
                        // what the local points to.
                        if p.is_indirect() && self.through_held(p) {
                            flowing.extend(self.held_in(p, h));
                        } else if p.is_indirect() {
                            let mut via = self.held_in(p, h);
                            via.extend(
                                (h[p.local.index()].iter().copied()).filter(|&l| self.is_passed(l)),
                            );
                            if self.closure
                                && (p.local == Local(1) || p.local == Local(2))
                                && let Some(Projection::Field(k)) = p.projection.first()
                            {
                                let own = Some(p.local.0 - 1);
                                via.retain(|&l| {
                                    self.loans[l].param != own
                                        || self.loans[l].elem.is_none_or(|e| e == *k)
                                });
                            }
                            flowing.extend(via);
                        } else {
                            let ty = self.body.place_ty(self.items, p);
                            if self.items.is_view(&ty)
                                || self.items.may_be_view_but(&ty, self.owned)
                            {
                                flowing.extend(self.held_in(p, h));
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
            Statement::AllocTaint {
                place,
                from,
                borrow,
            } => self.alloc_taint(span, place, *from, *borrow, h, check),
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
                h[l.index()].clear();
                m.places.retain(|mv| mv.local != l.0);
                m.given.remove(&l.0);
            }
        }
    }

    /// In a `with Alloc` block, `place` may come to hold what the allocator `from` gives
    /// (`alloc.view.1`): a call's result or error (`borrow` is `None`), or a place borrowed
    /// (`&mut`, or shared with interior mutability). The locals holding it take the allocator's
    /// loans; one the caller lent cannot (E0317).
    fn alloc_taint(
        &mut self,
        span: TextRange,
        place: &Place,
        from: Local,
        borrow: Option<bool>,
        h: &mut Holders,
        check: bool,
    ) {
        let given = h[from.index()].clone();
        if given.is_empty() {
            return;
        }
        let ty = self.body.place_ty(self.items, place);
        let taints = match borrow {
            None | Some(true) => self.items.may_own_heap(&ty),
            Some(false) => self.items.has_interior(&ty),
        };
        if !taints {
            return;
        }
        self.alloc_loans.extend(given.iter().copied());
        // What it is reached through: the locals a borrow it goes through borrows.
        let mut targets = Vec::new();
        if place.is_indirect() {
            for &li in &h[place.local.index()] {
                let loan = &self.loans[li];
                if loan.param.is_some() {
                    if check {
                        let what = self.name(&direct(place));
                        self.report(Diagnostic::error(
                            Code::E0317,
                            span,
                            format!(
                                "this could give {what}, which the caller lent, memory from the \
                                 allocator a `with Alloc` around it installs, which may not \
                                 outlive the block: change it outside the block, or make the \
                                 value in the block and return it"
                            ),
                        ));
                    }
                } else {
                    targets.push(loan.place.local);
                }
            }
        } else {
            targets.push(place.local);
        }
        for t in targets {
            let own: Vec<usize> = given
                .iter()
                .copied()
                .filter(|&li| self.loans[li].place.local != t)
                .collect();
            h[t.index()].extend(own);
        }
    }

    /// A local leaving scope while a live loan still borrows it (E0308).
    fn storage_dead(&mut self, at: Point, l: Local, h: &Holders) {
        for li in self.live_loans(at, h) {
            let loan = &self.loans[li];
            if loan.param.is_none() && loan.place.local == l && !loan.place.is_indirect() {
                let what = self.name(&Place::local(l));
                let text = if self.alloc_loans.contains(&li) {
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
            Terminator::Drop { place, .. } => {
                // Like a move, but a value already moved out of is simply not dropped.
                if check {
                    let full = PlaceKey::of(place);
                    for li in self.live_loans(at, h) {
                        let loan = &self.loans[li];
                        if loan.param.is_some() || !PlaceKey::of(&loan.place).overlaps(&full) {
                            continue;
                        }
                        let what = self.name(place);
                        let d = Diagnostic::error(
                            Code::E0308,
                            loan.span,
                            format!(
                                "this borrows {what}, which is dropped while the borrow is still used"
                            ),
                        )
                        .with_label(span, "dropped here");
                        self.report(d);
                    }
                }
                if !place.is_indirect() {
                    m.places.insert(PlaceKey::of(place));
                }
            }
            Terminator::Call {
                callee,
                args,
                dest,
                on_error,
                ..
            } => {
                let sig = &self.items.fns[callee.func() as usize];
                let mut flowing = BTreeSet::new();
                let flows: Vec<BTreeSet<usize>> = args.iter().map(|a| self.flows(a, h)).collect();
                // A result whose type, as the body has it, holds no borrow keeps none: a
                // closure's `int` result, whose signature's type is the closure's `Output`.
                let dest_ty = self.body.place_ty(self.items, dest);
                let dest_view = self.items.is_view(&dest_ty);
                // A `from` on a result declared with no borrow says it borrows what those
                // parameters point to (`item.fn.ret-borrow.2`): a lender's `next` gives a
                // borrow of the lender, which stays borrowed while the item is used. So it is
                // for a result of a type not known here, which may hold one.
                if sig.ret_lends && (dest_view || dest_ty.has_param()) {
                    for &i in &sig.ret_from {
                        if let Some(f) = flows.get(i as usize) {
                            flowing.extend(f.iter().copied());
                        }
                    }
                }
                if !dest_view {
                    // Nothing flows into it.
                } else if matches!(sig.ret, Ty::Opaque(_)) || self.items.is_view(&sig.ret) {
                    // An `impl Trait` result, or a view, that holds a borrow holds what the
                    // arguments it may come from borrow, and the handlers passed, after the
                    // arguments (`type.impl.ret.2`, `eff.capture.1`).
                    for &i in &sig.ret_from {
                        if let Some(f) = flows.get(i as usize) {
                            flowing.extend(f.iter().copied());
                        }
                    }
                    for f in flows.iter().skip(sig.params.len()) {
                        flowing.extend(f.iter().copied());
                    }
                } else if self.items.is_view(&sig.ret) {
                    for &i in &sig.ret_from {
                        if let Some(f) = flows.get(i as usize) {
                            flowing.extend(f.iter().copied());
                        }
                    }
                } else if self.items.is_view(&sig.ret.subst(callee.args())) {
                    // The signature's result holds no borrow, so any borrow in it comes from a
                    // type argument: from what the arguments are or point to, not from the
                    // borrows passed (`it.next()` gives what the iterator holds, not `&mut it`).
                    // A parameter declared a borrow lends what it points to; one of a type
                    // parameter is given the borrow itself, which the result may be (`id(&x)`).
                    // A task's result is what its closure gave: it holds what the closure held,
                    // and not the scope the task borrows (`task.scope.2`).
                    let joins = self.is_join(callee.func());
                    for (i, f) in flows.iter().enumerate() {
                        let by_ref = sig
                            .params
                            .get(i)
                            .is_some_and(|p| matches!(p.ty, Ty::Ref(..)));
                        for &li in f {
                            let loan = &self.loans[li];
                            // A view borrowed in place, or one a borrowed parameter points to
                            // (`self.inner.next()`): what it holds, as the parameter holds it.
                            if by_ref
                                && loan.param.is_none()
                                && (!loan.place.is_indirect() || self.of_borrowed_view(&loan.place))
                            {
                                flowing.extend(
                                    (h[loan.place.local.index()].iter().copied())
                                        .filter(|&l| !self.is_passed(l)),
                                );
                            } else if !(by_ref && self.is_passed(li))
                                && self.may_hold(&dest_ty, li)
                                && !(joins && self.of_scope(li))
                            {
                                flowing.insert(li);
                            }
                        }
                    }
                }
                // The values given for a type the function does not know (a type parameter,
                // `Self`, an associated type): the body alone knows what they borrow, so what
                // the function may keep them in, or give back, of a type not known to hold a
                // borrow here, holds it (`view.borrow.2`). A closure's call gives its
                // arguments so, but the closure was checked against the bound it was written
                // for; its result holds what it captured, if its body says so.
                let of_closure = self.items.trait_of(callee.func()).is_some_and(|t| {
                    [Lang::Fn, Lang::FnMut, Lang::FnOnce]
                        .into_iter()
                        .any(|l| self.items.lang(l) == Some(t))
                });
                let mut all = BTreeSet::new();
                for f in &flows {
                    all.extend(f.iter().copied());
                }
                // A value of a type that holds no borrow here, found holding one: what the
                // call gives for a type not known here is then taken to hold borrows too.
                let tainted = args.iter().zip(&flows).any(|(a, f)| {
                    !f.is_empty()
                        && matches!(a, Operand::Copy(p) | Operand::Move(p)
                            if !self.items.is_view(&self.body.place_ty(self.items, p)))
                });
                let carried = (!all.is_empty() && !of_closure)
                    .then(|| Carried::of(self.items, callee, self.gives, tainted));
                if !dest_view && self.items.may_be_view_but(&dest_ty, self.owned) {
                    if let Some(c) = &carried {
                        for (i, f) in flows.iter().enumerate() {
                            if let Some(d) = c.declared(i)
                                && !f.is_empty()
                                && c.reaches(d, c.result(), tainted, true)
                            {
                                flowing.extend(self.given_by(d, f, h));
                            }
                        }
                    } else if of_closure {
                        // What the closure holds, unless its body is known to give none of
                        // it; and what its arguments hold, which it is given: not a borrow
                        // passed as one, which it is lent.
                        let known = match callee.args().first() {
                            Some(Ty::Closure(c)) => !(self.gives)(c).0,
                            _ => false,
                        };
                        let lent = matches!(callee.args().get(1), Some(Ty::Tuple(ts))
                            if ts.iter().all(|t| matches!(t, Ty::Ref(..))));
                        let by_ref = Ty::Ref(false, std::sync::Arc::new(Ty::Unit));
                        for (i, f) in flows.iter().enumerate() {
                            if i == 0 && known {
                                continue;
                            }
                            // A closure not known here is borrowed for the call: its
                            // result holds what it holds, not that borrow.
                            let own = i == 0
                                && !matches!(callee.args().first(), Some(Ty::Closure(_)))
                                && matches!(sig.params.first(), Some(p) if matches!(p.ty, Ty::Ref(..)));
                            if own || (i > 0 && lent) {
                                flowing.extend(self.given_by(&by_ref, f, h));
                            } else {
                                flowing.extend(f.iter().copied().filter(|&l| !self.is_passed(l)));
                            }
                        }
                    }
                    // What is given for a parameter declared a borrow or a view may be in a
                    // result of a type the function does not know.
                    if !of_closure {
                        for (f, p) in flows.iter().zip(&sig.params) {
                            let holds = match &p.ty {
                                Ty::Ref(_, to) => self.items.is_view(to),
                                other => self.items.is_view(other),
                            };
                            if holds {
                                flowing.extend(self.given_by(&p.ty, f, h));
                            }
                        }
                    }
                }
                // A task borrows its scope, as the scope's handle holds it: it does not leave
                // the scope (`task.scope.2`).
                if self.is_spawn(callee.func())
                    && let Some(scope) = flows.first()
                {
                    flowing
                        .extend((scope.iter().copied()).filter(|&l| self.loans[l].param.is_some()));
                }
                // A place that holds borrows, changed through a `&mut` borrow the call is
                // given, in an argument or in what one holds, may keep what the arguments
                // borrow (`v.push(&x)`), where the function declares the argument as what
                // can keep a borrow. Where it does not (a type parameter, which a closure
                // that captured the place is given for), or the place is of a type not known
                // to hold a borrow here, the place may keep what its own argument holds, and
                // what is given for a type that reaches the argument's (`view.borrow.2`).
                // A closure may keep what it is given, in what it captured: not what it is
                // lent, a borrow passed as one or a lender's item (`view.borrow.2`).
                if of_closure
                    && let Some(Ty::Tuple(ts)) = callee.args().get(1)
                    && let Some(own) = flows.first()
                {
                    let mut given = BTreeSet::new();
                    if ts.iter().all(|t| matches!(t, Ty::Ref(..))) {
                        let by_ref = Ty::Ref(false, std::sync::Arc::new(Ty::Unit));
                        for f in flows.iter().skip(1) {
                            given.extend(self.given_by(&by_ref, f, h));
                        }
                    } else if !ts.iter().any(|t| self.items.lent_item(t)) {
                        for f in flows.iter().skip(1) {
                            given.extend(f.iter().copied());
                        }
                    }
                    self.lend(span, own, &given, &given, (false, true), h, check);
                }
                for (i, f) in flows.iter().enumerate() {
                    let mut moved = BTreeSet::new();
                    let mut asks = false;
                    let declared = match &carried {
                        Some(c) => c.declared(i),
                        None => sig.params.get(i).map(|p| &p.ty),
                    };
                    let keeps = declared.is_none_or(|d| {
                        let seen = self.items.seen_as(d);
                        seen.keeps_passed || seen.keeps_held
                    });
                    if let Some(c) = &carried
                        && let Some(to) = c.declared(i)
                    {
                        asks = c.asks(to);
                        for (j, g) in flows.iter().enumerate() {
                            if j != i
                                && !g.is_empty()
                                && let Some(from) = c.declared(j)
                                && c.reaches(from, to, tainted, false)
                            {
                                moved.extend(self.given_by(from, g, h));
                            }
                        }
                    }
                    if keeps {
                        self.lend(span, f, &all, &moved, (false, asks), h, check);
                    } else {
                        let mut own = moved.clone();
                        own.extend(f.iter().copied());
                        self.lend(span, f, &own, &moved, (false, asks), h, check);
                    }
                }
                if check && self.is_text_between(callee.func()) {
                    self.positions_of(span, &flows);
                }
                for a in args {
                    self.operand(at, span, a, h, m, check);
                }
                if check {
                    self.access((at, span), dest, Access::Write, h, m, None);
                }
                self.define((span, check), dest, flowing, h, m);
                // The error is defined on the error edge; defining it on both is harmless, as
                // nothing reads it on the other.
                if let Some((e, _)) = on_error {
                    self.define((span, check), e, BTreeSet::new(), h, m);
                }
            }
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
            Terminator::Fail(e) => self.operand(at, span, e, h, m, check),
            // The value goes into the function's slot, through the closure's shared borrow of
            // it: a write the escape makes, not the closure (`expr.escape.1`).
            Terminator::Escape { value, .. } => self.operand(at, span, value, h, m, check),
            Terminator::Return => {
                if self.closure
                    && (h[Local::RETURN.index()].iter()).any(|&l| self.loans[l].param == Some(0))
                {
                    self.gives_captured = true;
                }
                if check {
                    // Point at where the returned value was last set, if it was in this block.
                    let set = block
                        .statements
                        .iter()
                        .zip(&block.spans)
                        .rev()
                        .find(|(st, sp)| {
                            **sp != TextRange::default()
                                && matches!(st, Statement::Assign(p, _) if p.local == Local::RETURN)
                        })
                        .map(|(_, sp)| *sp);
                    // Or else at the call that gives it (`Box::new(…)` as the body's value).
                    let set = set.or_else(|| {
                        self.body
                            .blocks
                            .iter()
                            .rev()
                            .find_map(|bl| match &bl.terminator {
                                Terminator::Call { .. }
                                    if bl.terminator_span != TextRange::default() =>
                                {
                                    Some(bl.terminator_span)
                                }
                                _ => None,
                            })
                    });
                    self.returned(set.unwrap_or(span), h);
                }
            }
            Terminator::Goto(_)
            | Terminator::Resume
            | Terminator::Unreachable
            | Terminator::Trap(..) => {}
        }
        // A value moved into a call is its local's no longer, so the local holds no borrow
        // after it: `drop(v)` ends what a view with a destructor borrows, though its scope's
        // end would drop it had it not been moved.
        if let Terminator::Call { args, dest, .. } = &block.terminator {
            for a in args {
                if let Operand::Move(p) = a
                    && p.projection.is_empty()
                    && p.local != dest.local
                {
                    h[p.local.index()].clear();
                }
            }
        }
    }

    /// What a function may keep of what it is given for a parameter it declares as
    /// `declared`, `f` being the loans the argument holds: all of them, or, for a parameter
    /// declared a borrow, what the value it points to holds, not the borrow itself.
    fn given_by(&self, declared: &Ty, f: &BTreeSet<usize>, h: &Holders) -> BTreeSet<usize> {
        if !matches!(declared, Ty::Ref(..)) {
            return f.clone();
        }
        let mut out = BTreeSet::new();
        for &li in f {
            let loan = &self.loans[li];
            // A borrow made here: what its place holds is among what the place's local
            // does, the borrows the local is aside.
            if loan.param.is_none() {
                out.extend(
                    (h[loan.place.local.index()].iter().copied()).filter(|&l| !self.is_passed(l)),
                );
            } else if !self.is_passed(li) {
                out.insert(li);
            }
        }
        out
    }

    /// Whether `func` is the prelude's `Scope::spawn` (`task.spawn.1`).
    /// Whether `func` is the prelude's `Task::join`.
    fn is_join(&self, func: u32) -> bool {
        let sig = &self.items.fns[func as usize];
        sig.name == "join"
            && matches!(sig.container, Container::Impl(k) if {
                let i = &self.items.impls[k as usize];
                i.src == Src::Prelude
                    && i.trait_ref.is_none()
                    && i.self_ty.adt().is_some_and(|a| self.items.adts[a as usize].name == "Task")
            })
    }

    /// The type of the parameter loan `l` is of, if it is of one: of the argument, for a
    /// closure's, whose arguments are one parameter, a tuple of them.
    fn param_ty(&self, l: usize) -> Option<&Ty> {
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
    fn of_scope(&self, l: usize) -> bool {
        matches!(self.param_ty(l), Some(Ty::Ref(_, to))
            if to.adt().is_some_and(|a| self.items.lang(Lang::Scope) == Some(a)))
    }

    /// Whether a value of type `ty` can hold loan `l`: a borrow of the loan's place, or of
    /// what its parameter points to. A borrow a task's result holds is not one of the scope
    /// the task borrows.
    fn may_hold(&self, ty: &Ty, l: usize) -> bool {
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

    fn is_spawn(&self, func: u32) -> bool {
        let sig = &self.items.fns[func as usize];
        sig.name == "spawn"
            && matches!(sig.container, Container::Impl(k) if {
                let i = &self.items.impls[k as usize];
                i.src == Src::Prelude
                    && i.trait_ref.is_none()
                    && i.self_ty.adt().is_some_and(|a| self.items.lang(Lang::Scope) == Some(a))
            })
    }

    /// Whether `func` is the prelude's `str::between`, which `&s[a..b]` calls (`text.pos.1`).
    fn is_text_between(&self, func: u32) -> bool {
        let sig = &self.items.fns[func as usize];
        sig.name == "between"
            && matches!(sig.container, Container::Impl(k) if {
                let i = &self.items.impls[k as usize];
                i.src == Src::Prelude && i.trait_ref.is_none() && i.self_ty == Ty::Str
            })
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
            if end.is_empty() || end.iter().any(|&l| self.loans[l].param.is_some()) {
                continue;
            }
            let same = end.iter().any(|&e| {
                text.iter().any(|&t| {
                    PlaceKey::of(&self.loans[e].place).overlaps(&PlaceKey::of(&self.loans[t].place))
                })
            });
            if !same {
                let found = end
                    .iter()
                    .next()
                    .map(|&e| self.name(&self.loans[e].place.clone()));
                let found = found.unwrap_or_else(|| "other text".to_string());
                self.report(Diagnostic::error(
                    Code::E0316,
                    span,
                    format!("this slices text with a position in {found}, other text"),
                ));
            }
        }
    }

    /// Whether `place` is part of a view a borrowed parameter points to, reached without going
    /// through a borrow that view holds (`(*self).spare`, not `*(*self).xs`).
    fn of_borrowed_view(&self, place: &Place) -> bool {
        let l = place.local.index();
        if l == 0 || l > self.body.arg_count {
            return false;
        }
        let Ty::Ref(_, inner) = &self.body.locals[l].ty else {
            return false;
        };
        self.items.is_view(inner)
            && place.projection.first() == Some(&Projection::Deref)
            && !place.projection[1..].contains(&Projection::Deref)
    }

    /// Whether `place` is part of the value a borrowed parameter points to, reached without
    /// going through a borrow that value holds: `(*self).buf`, and what a `Box` of it owns, not
    /// `*(*self).xs` for a field `xs: &[T]`.
    fn of_borrowed_value(&self, place: &Place) -> bool {
        let l = place.local.index();
        if l == 0 || l > self.body.arg_count {
            return false;
        }
        // A parameter the trait takes as a borrow: one it takes by value (`self`, of an impl
        // for `&Vec<T>`) is itself what its callers hold.
        let lent = self.of_trait.is_some_and(|t| {
            matches!(
                self.items.fns[t as usize].params.get(l - 1),
                Some(p) if matches!(p.ty, Ty::Ref(..))
            )
        });
        if !lent
            || !matches!(self.body.locals[l].ty, Ty::Ref(..))
            || place.projection.first() != Some(&Projection::Deref)
        {
            return false;
        }
        (1..place.projection.len()).all(|k| {
            place.projection[k] != Projection::Deref || {
                let through = Place {
                    local: place.local,
                    projection: place.projection[..k].to_vec(),
                };
                !matches!(
                    self.body.place_ty(self.items, &through),
                    Ty::Ref(..) | Ty::Ptr(..)
                )
            }
        })
    }

    /// A returned borrow must come from a parameter the signature allows.
    fn returned(&mut self, span: TextRange, h: &Holders) {
        if self.static_result {
            return;
        }
        let mut found = Vec::new();
        // What an allocator gave leaves only in a type its caller takes as a borrow: in another,
        // nothing would keep it from outliving the allocator (`alloc.view.1`).
        let ret_view = self
            .items
            .is_view(&self.body.locals[Local::RETURN.index()].ty);
        // The parameters a borrow of what they point to is returned through, where the
        // result may hold only what that holds: reported where the borrow is made.
        let through: Vec<u32> = (h[Local::RETURN.index()].iter())
            .filter_map(|&li| {
                let loan = &self.loans[li];
                (self.returns_held && loan.param.is_none() && self.of_borrowed_value(&loan.place))
                    .then(|| loan.place.local.0 - 1)
            })
            .collect();
        for &li in &h[Local::RETURN.index()] {
            let loan = &self.loans[li];
            if !ret_view && loan.param.is_some() && self.alloc_loans.contains(&li) {
                found.push(Diagnostic::error(
                    Code::E0310,
                    span,
                    "this returns memory an allocator it was given allocated, in a type that \
                     holds no borrow, so its caller could not keep it from outliving the \
                     allocator: allocate it where it is used",
                ));
                continue;
            }
            // A borrow through a borrow borrows what that one points to, whose own loans are
            // checked with it.
            let from_param = loan.place.is_indirect();
            // A borrow of the view a parameter borrows, not of what it holds: `&self.spare`
            // where the trait's result holds no borrow (`view.borrow.1`).
            if self.returns_held && loan.param.is_none() && self.of_borrowed_value(&loan.place) {
                found.push(Diagnostic::error(
                    Code::E0308,
                    loan.span,
                    format!(
                        "this returns a borrow of the value {} points to, not of what it holds: \
                         the trait's result holds no borrow, so callers take it as one the value \
                         holds, and may drop the value while using it",
                        self.name(&Place::local(loan.place.local))
                    ),
                ));
                continue;
            }
            // A borrow the callers lent, where what they see of the result holds none
            // (`view.borrow.2`).
            // (A handler it was given is reported as one, below.)
            let passed = self.returns_no_passed
                && loan.part == Part::Passed
                && loan.param.is_some_and(|p| p < self.written_params);
            if (self.returns_held || passed)
                && loan.lent
                && loan.param.is_some_and(|p| !through.contains(&p))
            {
                found.push(Diagnostic::error(
                    Code::E0308,
                    span,
                    format!(
                        "this gives back a borrow it was lent, {}: its callers lend the borrow \
                         for the call alone, since the result they see holds no borrow, but \
                         what the values they give hold",
                        self.name(&Place::local(Local(loan.param.unwrap_or_default() + 1)))
                    ),
                ));
                continue;
            }
            if loan.unknown {
                continue;
            }
            match loan.param {
                // A handler the function was given, which a boxed closure it returns borrows
                // (`expr.closure.stored.1`).
                Some(p) if p >= self.written_params && !self.ret_from.contains(&p) => {
                    found.push(Diagnostic::error(
                        Code::E0310,
                        span,
                        "the returned value holds a borrow of a handler the function was given, \
                     which lives only as long as the call: install the handler inside it, or \
                     move the `with` out to where the value is used",
                    ));
                }
                Some(p) if !self.ret_from.contains(&p) => found.push(Diagnostic::error(
                    Code::E0310,
                    span,
                    format!(
                        "the returned borrow may come from {}, which the signature does not \
                         allow (see its `from` clause)",
                        self.name(&Place::local(Local(p + 1)))
                    ),
                )),
                None if !from_param && self.alloc_loans.contains(&li) => {
                    found.push(Diagnostic::error(
                        Code::E0308,
                        loan.span,
                        format!(
                            "this installs {} as the allocator, which belongs to the function, so \
                             what it allocated cannot be returned",
                            self.name(&direct(&loan.place))
                        ),
                    ));
                }
                None if !from_param => found.push(Diagnostic::error(
                    Code::E0308,
                    loan.span,
                    format!(
                        "this borrows {}, which belongs to the function, so the borrow cannot be \
                         returned",
                        self.name(&direct(&loan.place))
                    ),
                )),
                _ => {}
            }
        }
        for d in found {
            self.report(d);
        }
    }
}

/// Whether `local` is the borrow `match` makes so guards cannot change the matched value: one
/// that is used only by `Statement::Read`, at least once.
fn is_guard_borrow(body: &Body, local: Local) -> bool {
    let mut read = false;
    for b in &body.blocks {
        for s in &b.statements {
            match s {
                Statement::Read(p) if p.local == local => read = true,
                Statement::Assign(_, r) if rvalue_uses(r, local) => return false,
                Statement::Assert { cond: o, .. } | Statement::Observe { value: o, .. }
                    if operand_local(o) == Some(local) =>
                {
                    return false;
                }
                _ => {}
            }
        }
        match &b.terminator {
            Terminator::SwitchBool { cond, .. } if operand_local(cond) == Some(local) => {
                return false;
            }
            Terminator::Call { args, .. }
                if args.iter().any(|a| operand_local(a) == Some(local)) =>
            {
                return false;
            }
            Terminator::Select { arms, .. }
                if arms.iter().any(|a| operand_local(&a.handle) == Some(local)) =>
            {
                return false;
            }
            _ => {}
        }
    }
    read
}

fn operand_local(o: &Operand) -> Option<Local> {
    match o {
        Operand::Copy(p) | Operand::Move(p) => Some(p.local),
        Operand::Const(_) => None,
    }
}

fn rvalue_uses(r: &Rvalue, local: Local) -> bool {
    let uses = |o: &Operand| operand_local(o) == Some(local);
    match r {
        Rvalue::Use(a)
        | Rvalue::Unsize(a, _)
        | Rvalue::Widen(a, _)
        | Rvalue::Unary(_, a)
        | Rvalue::NegOverflows(a)
        | Rvalue::Repeat(a, _) => uses(a),
        Rvalue::ConstArg(_) | Rvalue::StaticRef(_) | Rvalue::StaticBlock(_) | Rvalue::FnPtr(_) => {
            false
        }
        Rvalue::InBounds(a, p) => uses(a) || p.local == local,
        Rvalue::SpanOk(a, b, p) => uses(a) || uses(b) || p.local == local,
        Rvalue::Binary(_, a, b) | Rvalue::Overflows(_, a, b) => uses(a) || uses(b),
        Rvalue::Aggregate(_, ops) => ops.iter().any(uses),
        Rvalue::Discriminant(p)
        | Rvalue::ErrorIs(p, _)
        | Rvalue::Ref(_, p)
        | Rvalue::Len(p)
        | Rvalue::Holds(p) => p.local == local,
    }
}

/// The locals each statement and terminator uses, and the local it defines wholly.
fn uses_defs(stmt: Option<&Statement>, term: Option<&Terminator>) -> (Vec<Local>, Option<Local>) {
    let mut uses = Vec::new();
    let op = |o: &Operand, uses: &mut Vec<Local>| {
        if let Some(l) = operand_local(o) {
            uses.push(l);
        }
    };
    let mut def = None;
    if let Some(s) = stmt {
        match s {
            Statement::Assign(dest, r) => {
                match r {
                    Rvalue::Use(a)
                    | Rvalue::Unsize(a, _)
                    | Rvalue::Widen(a, _)
                    | Rvalue::Unary(_, a)
                    | Rvalue::NegOverflows(a)
                    | Rvalue::Repeat(a, _) => {
                        op(a, &mut uses);
                    }
                    Rvalue::ConstArg(_)
                    | Rvalue::StaticRef(_)
                    | Rvalue::StaticBlock(_)
                    | Rvalue::FnPtr(_) => {}
                    Rvalue::InBounds(a, p) => {
                        op(a, &mut uses);
                        uses.push(p.local);
                    }
                    Rvalue::Len(p) | Rvalue::Holds(p) => uses.push(p.local),
                    Rvalue::SpanOk(a, b, p) => {
                        op(a, &mut uses);
                        op(b, &mut uses);
                        uses.push(p.local);
                    }
                    Rvalue::Binary(_, a, b) | Rvalue::Overflows(_, a, b) => {
                        op(a, &mut uses);
                        op(b, &mut uses);
                    }
                    Rvalue::Aggregate(_, ops) => ops.iter().for_each(|o| op(o, &mut uses)),
                    Rvalue::Discriminant(p) | Rvalue::ErrorIs(p, _) | Rvalue::Ref(_, p) => {
                        uses.push(p.local);
                    }
                }
                if dest.projection.is_empty() {
                    def = Some(dest.local);
                } else {
                    // Writing through a borrow, or into part of a local, uses the local.
                    uses.push(dest.local);
                }
            }
            Statement::Assert { cond, .. }
            | Statement::Assume { cond, .. }
            | Statement::Suppressed(cond) => op(cond, &mut uses),
            Statement::Observe { value, .. } => op(value, &mut uses),
            Statement::AllocTaint { from, .. } => uses.push(*from),
            Statement::Read(p) => uses.push(p.local),
            Statement::StorageDead(l) => def = Some(*l),
            Statement::Destructure(_) | Statement::Trace { note: None, .. } => {}
            Statement::Trace { note: Some(n), .. } => op(n, &mut uses),
        }
    }
    if let Some(t) = term {
        match t {
            Terminator::SwitchBool { cond, .. } => op(cond, &mut uses),
            Terminator::Call { args, dest, .. } => {
                args.iter().for_each(|a| op(a, &mut uses));
                if dest.projection.is_empty() {
                    def = Some(dest.local);
                } else {
                    uses.push(dest.local);
                }
            }
            // What it may write stays live across it: only the chosen arm's places are
            // written.
            Terminator::Select { arms, chosen, .. } => {
                for arm in arms {
                    op(&arm.handle, &mut uses);
                    let written = [&arm.result, &arm.error, &arm.failed];
                    uses.extend(written.into_iter().chain(&arm.send).map(|p| p.local));
                }
                if chosen.projection.is_empty() {
                    def = Some(chosen.local);
                } else {
                    uses.push(chosen.local);
                }
            }
            Terminator::Return => uses.push(Local::RETURN),
            Terminator::Drop { place, .. } => uses.push(place.local),
            Terminator::Fail(e) => op(e, &mut uses),
            Terminator::Escape { slot, value } => {
                op(value, &mut uses);
                uses.push(slot.local);
            }
            Terminator::Goto(_)
            | Terminator::Resume
            | Terminator::Unreachable
            | Terminator::Trap(..) => {}
        }
    }
    (uses, def)
}

/// For each point, the locals live on exit from it (used later on some path before being
/// defined again).
fn liveness(body: &Body) -> Vec<Vec<HashSet<Local>>> {
    let n = body.blocks.len();
    let mut live_in: Vec<HashSet<Local>> = vec![HashSet::new(); n];
    let mut changed = true;
    while changed {
        changed = false;
        for b in (0..n).rev() {
            let block = &body.blocks[b];
            let mut live: HashSet<Local> = block
                .terminator
                .successors()
                .iter()
                .flat_map(|s| live_in[s.index()].iter().copied())
                .collect();
            let (uses, def) = uses_defs(None, Some(&block.terminator));
            if let Some(d) = def {
                live.remove(&d);
            }
            live.extend(uses);
            for s in block.statements.iter().rev() {
                let (uses, def) = uses_defs(Some(s), None);
                if let Some(d) = def {
                    live.remove(&d);
                }
                live.extend(uses);
            }
            if live != live_in[b] {
                live_in[b] = live;
                changed = true;
            }
        }
    }
    let mut out = Vec::with_capacity(n);
    for block in body.blocks.iter().take(n) {
        let mut points = vec![HashSet::new(); block.statements.len() + 1];
        let mut live: HashSet<Local> = block
            .terminator
            .successors()
            .iter()
            .flat_map(|s| live_in[s.index()].iter().copied())
            .collect();
        points[block.statements.len()] = live.clone();
        let (uses, def) = uses_defs(None, Some(&block.terminator));
        if let Some(d) = def {
            live.remove(&d);
        }
        live.extend(uses);
        for (i, s) in block.statements.iter().enumerate().rev() {
            points[i] = live.clone();
            let (uses, def) = uses_defs(Some(s), None);
            if let Some(d) = def {
                live.remove(&d);
            }
            live.extend(uses);
        }
        out.push(points);
    }
    out
}
