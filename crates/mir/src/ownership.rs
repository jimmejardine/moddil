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

use moddil_sema::{Lang, Seen};
use std::collections::{BTreeMap, BTreeSet, HashSet};

use moddil_sema::{
    Code, Container, Db, Diagnostic, Item, ItemTree, Owner, Program, Severity, Src, Ty,
};
use moddil_syntax::TextRange;

use crate::{Body, Local, Operand, Place, Projection, Rvalue, Statement, Terminator, mir};

mod permits;

use permits::{Flow, Permits, Reach};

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
    let program = owner.program(db);
    let contract = move |c: &moddil_sema::ClosureTy| closure_contract(db, program, c);
    // What the body's callers see (`view.borrow.3`): its signature; for an impl's method, the
    // trait's; for a closure, the bound it was written for.
    let mut once = false;
    let mut captured = Vec::new();
    let mut escape_capture = None;
    let mut fails = Ty::Never;
    let permits = match owner.item(db) {
        Item::Fn(i) => {
            fails = items.fns[i as usize].fails.clone();
            Permits::of_fn(items, i)
        }
        Item::Test(_) => Permits::of_closure(&[], true, false),
        Item::Closure(_, _, expr) => {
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
                .position(
                    |c| matches!(c, moddil_sema::Capture::Local(l, _) if hir.escape == Some(*l)),
                )
                .map(|k| k as u32);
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
            let sig = &items.fns[i as usize];
            let outer: &[moddil_sema::Pred] = match sig.container {
                Container::Impl(k) => &items.impls[k as usize].generics.preds,
                Container::Trait(t) => &items.traits[t as usize].generics.preds,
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
    let mut cx = Checker::new(
        body,
        items,
        permits,
        closure,
        &contract,
        &escapes,
        (&owned, &allocators),
    );
    cx.destructor = destructor;
    cx.once = once;
    cx.captured = captured;
    if let Some(k) = escape_capture {
        cx.escape = Escaping::Capture(k);
    }
    if let Item::Fn(i) = owner.item(db).owner() {
        cx.graph = Some(Reach::of_body(items, i));
        cx.bounds = items.closure_bounds(i);
    }
    cx.fails = items.is_view(&fails) || items.may_be_view_but(&fails, &owned);
    cx.of_trait = matches!(owner.item(db), Item::Fn(i) if trait_method(items, i).is_some());
    // Whether the signature its callers see declares a result that holds a borrow: one it
    // may not return is then one the `from` clause leaves out (E0310).
    cx.declares_borrow = match owner.item(db) {
        Item::Fn(i) => {
            let seen = &items.fns[trait_method(items, i).unwrap_or(i) as usize];
            items.is_view(&seen.ret) || matches!(seen.ret, Ty::Opaque(_)) || seen.ret_lends
        }
        _ => false,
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
        escapes: cx.escaping.into_iter().collect(),
        diagnostics: cx.diagnostics,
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
    /// For a parameter's: whether a borrow can be put where it reaches.
    target: Target,
    /// For a parameter's: that it stands for what a value of a type not known here holds.
    unknown: bool,
    /// That what it borrows may be an allocator, or give a way to one, by its type
    /// ([`ItemTree::may_allocate`]): memory may hold it (`alloc.view.1`).
    gives: bool,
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

/// Where a body's `escape`s put their value.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Escaping {
    /// Nowhere: no closure of the function escapes.
    None,
    /// The function's slot, a local of this body.
    Slot(Local),
    /// The capture of this closure that is the borrow of the slot.
    Capture(u32),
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
    /// What the signature the body's callers see permits (`view.borrow.3`).
    permits: Permits,
    /// Which of the types the body's own signature names reach which (`view.borrow.4`);
    /// `None` where there is no signature.
    graph: Option<Reach<'a>>,
    /// What the closures given for the body's type parameters may keep of each argument
    /// ([`ItemTree::closure_bounds`]).
    bounds: Vec<(Ty, Vec<Seen>)>,
    /// What the signatures of the functions it calls permit.
    callees: std::collections::HashMap<u32, std::rc::Rc<Permits>>,
    loans: Vec<Loan>,
    /// The loan created at each `Rvalue::Ref`.
    loan_at: std::collections::HashMap<Point, usize>,
    /// The loans of each local: those of a place in it or reached through it.
    loans_on: std::collections::HashMap<Local, Vec<usize>>,
    /// What [`ItemTree::may_borrow_of`] said of two types, which is asked of each borrow a
    /// call is given and each place it could put it.
    borrows_of: std::cell::RefCell<std::collections::HashMap<(Ty, Ty), bool>>,
    /// While a call's places take what it may keep: the loans of the arguments whose types
    /// the callee does not know ([`Checker::unknown_to`]).
    unknown_to_callee: BTreeSet<usize>,
    /// Locals live on exit from each point.
    live_out: Vec<Vec<HashSet<Local>>>,
    /// The locals named on some path from each block's entry before being defined again: a
    /// drop names its local, whatever it reads.
    mentioned: Vec<Locals>,
    /// In a body with a `with Alloc` block: the same, where the drop of a local that owns
    /// memory uses it (`alloc.view.1`).
    frees_out: Option<Vec<Vec<HashSet<Local>>>>,
    diagnostics: Vec<Diagnostic>,
    reported: HashSet<(Code, u32, u32)>,
    /// Whether the signature the body's callers see declares a result that holds a borrow.
    declares_borrow: bool,
    /// The types a bound in scope says hold no borrow (`alloc.owned.1`).
    owned: &'a [Ty],
    /// The types a bound in scope says are allocators ([`ItemTree::allocators`]).
    allocators: &'a [Ty],
    /// Whether the body is a closure's: its arguments arrive as one tuple, `_2`.
    closure: bool,
    /// For a closure's body: the names of the locals it captured, in the order of its
    /// captures, for messages.
    captured: Vec<Option<String>>,
    /// Where an `escape` puts its value (`expr.escape.1`): the function's slot, or, in a
    /// closure, the capture that is the borrow of it.
    escape: Escaping,
    /// For each closure made in the body: which of its captures its `escape`s' values may
    /// hold a borrow of, or of what they hold ([`Checked::escapes`]).
    escapes: &'a dyn Fn(&moddil_sema::ClosureTy) -> Vec<u32>,
    /// For a closure's body: the captures its `escape`s' values may hold, so far.
    escaping: BTreeSet<u32>,
    /// The locals a closure that may `escape` with what they hold has a `&mut` borrow of:
    /// what they come to hold later, the escape slot may hold too.
    feeds: BTreeSet<Local>,
    /// For a closure's body: whether it is called once, by value, so that it may give away
    /// a `&mut` it captured (`view.borrow.7`).
    once: bool,
    /// Whether what the body fails with, as it is declared, may hold a borrow.
    fails: bool,
    /// Whether the body is an impl's method of a trait.
    of_trait: bool,
    /// What the callers of a closure see of its parameters ([`closure_contract`]).
    contract: &'a dyn Fn(&moddil_sema::ClosureTy) -> Vec<Seen>,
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
    /// Those of them that are borrows of an allocator itself, not of what one is reached
    /// through (`&self.arena` holds the borrow `self` is too).
    alloc_own: HashSet<usize>,
    /// The locals that may hold a value from outside the `with Alloc` block they are
    /// declared in, or are declared in none (`alloc.view.1`): `None` until a block asks.
    foreign: Option<HashSet<Local>>,
}

/// The loans each local may hold: who holds each loan, by local, and ([`Holders::KEPT`]) the
/// loans kept in a view the caller lent, which live until the body ends. Only the locals that
/// hold one are kept: a body of a thousand locals has a state at each of its blocks, and most
/// of its locals hold none.
#[derive(Clone, Default)]
struct Holders {
    /// Each set is shared with the states it was carried to until one of them changes it: a
    /// local that holds a thousand loans holds them at each block after.
    held: BTreeMap<usize, std::rc::Rc<BTreeSet<usize>>>,
}

impl Holders {
    /// Where the loans kept in a view the caller lent are held.
    const KEPT: usize = usize::MAX;

    /// What `other` holds too; whether that is more.
    fn join(&mut self, other: &Holders) -> bool {
        let mut changed = false;
        for (&at, more) in &other.held {
            if more.is_empty() {
                continue;
            }
            match self.held.get_mut(&at) {
                None => {
                    self.held.insert(at, more.clone());
                }
                Some(mine) if std::rc::Rc::ptr_eq(mine, more) || more.is_subset(mine) => continue,
                Some(mine) => std::rc::Rc::make_mut(mine).extend(more.iter().copied()),
            }
            changed = true;
        }
        changed
    }

    /// Each loan held is kept only where `keep` says so.
    fn retain(&mut self, mut keep: impl FnMut(usize) -> bool) {
        self.held.retain(|_, held| {
            if held.iter().any(|&l| !keep(l)) {
                std::rc::Rc::make_mut(held).retain(|&l| keep(l));
            }
            !held.is_empty()
        });
    }

    fn clear(&mut self, at: usize) {
        self.held.remove(&at);
    }

    /// What goes on to a block where the locals `mentioned` are still named: what they hold,
    /// what is kept, and what the locals those loans borrow hold, which is read through them.
    /// What a local named nowhere later holds is read by nothing.
    fn carried(&self, mentioned: &Locals, loans: &[Loan]) -> Holders {
        let mut out = Holders::default();
        let mut reached: Vec<usize> = Vec::new();
        for (&at, held) in &self.held {
            if at == Self::KEPT || mentioned.has(Local(at as u32)) {
                out.held.insert(at, held.clone());
                reached.extend(held.iter());
            }
        }
        let mut looked = Locals::default();
        while let Some(li) = reached.pop() {
            let local = loans[li].place.local;
            let at = local.index();
            if looked.has(local) {
                continue;
            }
            looked.insert(local);
            if !out.held.contains_key(&at)
                && let Some(held) = self.held.get(&at)
            {
                out.held.insert(at, held.clone());
                reached.extend(held.iter());
            }
        }
        out
    }

    /// The loans held where `live` says a local is, and those kept.
    fn of<'h>(
        &'h self,
        live: impl Fn(Local) -> bool + 'h,
    ) -> impl Iterator<Item = &'h BTreeSet<usize>> {
        (self.held.iter())
            .filter(move |&(&at, _)| at == Self::KEPT || live(Local(at as u32)))
            .map(|(_, held)| &**held)
    }
}

impl std::ops::Index<usize> for Holders {
    type Output = BTreeSet<usize>;

    fn index(&self, at: usize) -> &BTreeSet<usize> {
        static NONE: BTreeSet<usize> = BTreeSet::new();
        self.held.get(&at).map_or(&NONE, |held| held)
    }
}

impl std::ops::IndexMut<usize> for Holders {
    fn index_mut(&mut self, at: usize) -> &mut BTreeSet<usize> {
        std::rc::Rc::make_mut(self.held.entry(at).or_default())
    }
}

/// The places that may have been moved out of, or have no value yet.
#[derive(Clone, Default)]
struct Moved {
    /// The locals that may have been moved out of whole, a bit each: most of what is moved is
    /// a whole local, and a body of a thousand has this state at each of its blocks.
    whole: Vec<u64>,
    /// The parts of locals that may have been.
    parts: BTreeSet<PlaceKey>,
    /// The locals declared without a value (`let x;`) that may have been given one.
    given: BTreeSet<u32>,
}

impl Moved {
    /// On entry: the locals declared without a value have none yet (`stmt.let.uninit.1`).
    fn entry(body: &Body) -> Moved {
        let mut m = Moved {
            whole: vec![0; body.locals.len().div_ceil(64)],
            ..Moved::default()
        };
        for &(l, _) in &body.late {
            m.insert(PlaceKey::of(&Place::local(l)));
        }
        m
    }

    fn insert(&mut self, key: PlaceKey) {
        if key.path.is_empty() {
            let at = key.local as usize / 64;
            if self.whole.len() <= at {
                self.whole.resize(at + 1, 0);
            }
            self.whole[at] |= 1 << (key.local % 64);
        } else {
            self.parts.insert(key);
        }
    }

    /// The places of `local` that may have been moved, the whole of it first.
    fn on(&self, local: u32) -> impl Iterator<Item = PlaceKey> + '_ {
        let whole = PlaceKey {
            local,
            path: Vec::new(),
        };
        let all = (self.whole.get(local as usize / 64)).is_some_and(|w| w >> (local % 64) & 1 == 1);
        let parts = (self.parts.range(whole.clone()..))
            .take_while(move |k| k.local == local)
            .cloned();
        all.then_some(whole).into_iter().chain(parts)
    }

    /// `key` has a value again: it and its parts are not moved.
    fn assigned(&mut self, key: &PlaceKey) {
        if key.path.is_empty()
            && let Some(w) = self.whole.get_mut(key.local as usize / 64)
        {
            *w &= !(1 << (key.local % 64));
        }
        let gone: Vec<PlaceKey> = self.on(key.local).filter(|k| key.contains(k)).collect();
        for k in gone {
            self.parts.remove(&k);
        }
    }

    /// Adds what `other` may have moved or given; whether that changed anything.
    fn join(&mut self, other: &Moved) -> bool {
        let before = (self.parts.len(), self.given.len());
        self.parts.extend(other.parts.iter().cloned());
        self.given.extend(other.given.iter().copied());
        let mut changed = before != (self.parts.len(), self.given.len());
        if self.whole.len() < other.whole.len() {
            self.whole.resize(other.whole.len(), 0);
        }
        for (mine, more) in self.whole.iter_mut().zip(&other.whole) {
            changed |= *more & !*mine != 0;
            *mine |= *more;
        }
        changed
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
    out.assigned(&k);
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
        permits: Permits,
        closure: bool,
        contract: &'a dyn Fn(&moddil_sema::ClosureTy) -> Vec<Seen>,
        escapes: &'a dyn Fn(&moddil_sema::ClosureTy) -> Vec<u32>,
        (owned, allocators): (&'a [Ty], &'a [Ty]),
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
        let mut arrive = |i: usize, elem: Option<u32>, ty: &Ty| {
            let loan = |mutable, part, target| Loan {
                place: Place::local(Local(i as u32 + 1)).deref(),
                mutable,
                span: TextRange::default(),
                param: Some(i as u32),
                guard: false,
                part,
                elem,
                target,
                unknown: false,
                gives: match ty {
                    Ty::Ref(_, to) => items.may_allocate(to, allocators),
                    ty => items.may_allocate(ty, allocators),
                },
            };
            // What it holds can be changed through it, but not through a shared borrow of it.
            let held = |ty: &Ty, shared: bool| {
                let target = if shared {
                    Target::No
                } else if items.may_take_borrow(ty) {
                    Target::View
                } else if items.may_be_view_but(ty, owned) {
                    Target::Unknown
                } else {
                    Target::No
                };
                Loan {
                    unknown: !items.is_view(ty),
                    ..loan(false, Part::Held, target)
                }
            };
            match ty {
                Ty::Ref(m, to) => {
                    loans.push(loan(*m, Part::Passed, target(to, *m)));
                    if items.is_view(to) || items.may_be_view_but(to, owned) {
                        loans.push(held(to, !*m));
                    }
                }
                // A value of a type not known here may hold borrows: a closure given for
                // a type parameter, what it captured.
                ty if items.is_view(ty) => loans.push(held(ty, false)),
                ty if items.may_be_view_but(ty, owned) => loans.push(held(ty, false)),
                _ => {}
            }
        };
        for i in 0..body.arg_count {
            let ty = &body.locals[i + 1].ty;
            match ty {
                // A closure's captures, and its arguments, arrive as one tuple each.
                Ty::Tuple(ts) if closure && i < 2 => {
                    for (k, t) in ts.iter().enumerate() {
                        arrive(i, Some(k as u32), t);
                    }
                }
                _ => arrive(i, None, ty),
            }
        }
        let mut loan_at = std::collections::HashMap::new();
        // The locals a `Statement::Read` reads: few, and only one of them is a guard's borrow.
        let read: HashSet<Local> = (body.blocks.iter())
            .flat_map(|b| &b.statements)
            .filter_map(|s| match s {
                Statement::Read(p) => Some(p.local),
                _ => None,
            })
            .collect();
        for (b, block) in body.blocks.iter().enumerate() {
            for (s, stmt) in block.statements.iter().enumerate() {
                if let Statement::Assign(dest, Rvalue::Ref(m, place)) = stmt {
                    loan_at.insert((b, s), loans.len());
                    let guard = body.locals[dest.local.index()].name.is_none()
                        && !*m
                        && read.contains(&dest.local)
                        && is_guard_borrow(body, dest.local);
                    loans.push(Loan {
                        place: place.clone(),
                        mutable: *m,
                        span: block.spans[s],
                        param: None,
                        guard,
                        part: Part::Passed,
                        elem: None,
                        target: Target::No,
                        unknown: false,
                        gives: items.may_allocate(&body.place_ty(items, place), allocators),
                    });
                }
            }
        }
        // A local whose drop reads no borrow it holds does not use them where it is dropped.
        let quiet: HashSet<Local> = (body.locals.iter().enumerate())
            .filter(|(_, l)| !items.drop_reads(&l.ty, owned))
            .map(|(i, _)| Local(i as u32))
            .collect();
        let live_out = liveness(body, &quiet);
        let mut loans_on: std::collections::HashMap<Local, Vec<usize>> = Default::default();
        for (i, l) in loans.iter().enumerate() {
            loans_on.entry(l.place.local).or_default().push(i);
        }
        let mentioned = live_at_entry(body, &HashSet::new());
        // What an allocator gave is given back where the value that holds it is dropped
        // (`alloc.view.1`): a use of the allocator, whatever the drop reads.
        let alloc_loans: HashSet<usize> = (loans.iter().enumerate())
            .filter(|(_, l)| l.gives)
            .map(|(i, _)| i)
            .collect();
        let lends = !alloc_loans.is_empty()
            || (body.blocks.iter().flat_map(|b| &b.statements))
                .any(|st| matches!(st, Statement::AllocTaint { .. }));
        let frees_out = lends.then(|| {
            let quiet = (quiet.iter().copied())
                .filter(|l| !items.owns_heap(&body.locals[l.index()].ty))
                .collect();
            liveness(body, &quiet)
        });
        Checker {
            body,
            items,
            permits,
            graph: None,
            bounds: Vec::new(),
            escape: body.escape.map_or(Escaping::None, Escaping::Slot),
            escapes,
            escaping: BTreeSet::new(),
            feeds: BTreeSet::new(),
            callees: std::collections::HashMap::new(),
            loans,
            loan_at,
            loans_on,
            borrows_of: Default::default(),
            unknown_to_callee: BTreeSet::new(),
            live_out,
            mentioned,
            frees_out,
            diagnostics: Vec::new(),
            reported: HashSet::new(),
            declares_borrow: false,
            owned,
            allocators,
            closure,
            once: false,
            captured: Vec::new(),
            fails: false,
            of_trait: false,
            contract,
            written_params: u32::MAX,
            destructor: false,
            static_result: false,
            alloc_loans,
            alloc_own: HashSet::new(),
            foreign: None,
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
        let mut s = match self.body.locals[p.local.index()].name.as_deref() {
            // A captured local, by its name.
            Some("{captures}") => {
                let named = match p.projection.first() {
                    Some(Projection::Field(k)) => self.captured.get(*k as usize),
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

    fn run(&mut self) {
        let n = self.body.blocks.len();
        if n == 0 {
            return;
        }
        // Forward analyses to a fixed point: loan holders and moved places at each block entry.
        let mut holders_in: Vec<Option<Holders>> = vec![None; n];
        let mut moved_in: Vec<Option<Moved>> = vec![None; n];
        let mut entry = Holders::default();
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
                let h = h.carried(&self.mentioned[i], &self.loans);
                let changed = match (&mut holders_in[i], &mut moved_in[i]) {
                    (Some(hi), Some(mi)) => {
                        let changed = hi.join(&h);
                        changed | mi.join(&m)
                    }
                    (hi, mi) => {
                        *hi = Some(h);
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

    /// The loans of `local`'s places the body made that are live after point `at`: those held
    /// by a local used later.
    fn live_loans(&self, at: Point, h: &Holders, local: Local) -> Vec<usize> {
        // Most locals are borrowed nowhere: nothing is looked at for one.
        if !self.loans_on.contains_key(&local) {
            return Vec::new();
        }
        let live = &self.live_out[at.0][at.1];
        let on: BTreeSet<usize> = h
            .of(|l| live.contains(&l))
            .flatten()
            .copied()
            .filter(|&li| self.loans[li].param.is_none() && self.loans[li].place.local == local)
            .collect();
        on.into_iter().collect()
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
            let moved_part = m.on(key.local).find(|mv| {
                if kind == Access::Write {
                    // Assigning a part of a moved value is an error; assigning all of it is not.
                    mv.contains(&key) && *mv != key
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
        // Nothing is changed through a shared borrow, whatever it leads to (E0302): a `&mut`
        // reached through a `&` is one of as many paths as the `&` has copies.
        if matches!(kind, Access::Write | Access::Borrow(true)) && self.through_shared(place) {
            let what = self.name(place);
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
        if kind == Access::Move && self.loans_on.contains_key(&place.local) {
            let ty = self.body.place_ty(self.items, place);
            if self.items.is_view(&ty) || self.items.may_be_view_but(&ty, self.owned) {
                own.extend(h[place.local.0 as usize].iter().copied().filter(|&li| {
                    let loan = &self.loans[li];
                    loan.place.local == place.local && !loan.guard && !live.contains(&li)
                }));
                live.extend(own.iter().copied());
            }
        }
        for li in live {
            if Some(li) == except {
                continue;
            }
            let loan = &self.loans[li];
            let key = PlaceKey::of(&loan.place);
            if loan.param.is_some() || !key.overlaps(&full) {
                continue;
            }
            if own.contains(&li) {
                let what = self.name(place);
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
            let what = self.name(place);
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

    /// The loans flowing out of an operand: those its local holds, if it is a borrow or a view,
    /// or a part of one that is a borrow or a view (a view's field).
    fn flows(&self, o: &Operand, h: &Holders) -> BTreeSet<usize> {
        let (Operand::Copy(p) | Operand::Move(p)) = o else {
            return BTreeSet::new();
        };
        let ty = self.body.place_ty(self.items, p);
        // What an allocator gave goes where the value does, whatever its type shows
        // (`alloc.view.1`), unless the type can hold no memory.
        let heap = !self.alloc_loans.is_empty() && self.items.may_own_heap(&ty);
        let lent = |cx: &Self, l: usize| heap && cx.alloc_loans.contains(&l);
        let mut held = if p.projection.is_empty() {
            h[p.local.index()].clone()
        } else if !self.items.is_view(&ty) && !self.items.may_be_view_but(&ty, self.owned) {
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
    fn reach(&self, local: Local, h: &Holders) -> BTreeSet<usize> {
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

    /// Whether `local` may hold a value from outside the `with Alloc` block it is declared
    /// in, or is declared in none: a parameter, a local of the code around the block, or
    /// one such a local's value is moved or borrowed into. What a call in the block gives
    /// is not from outside.
    fn foreign(&mut self, local: Local) -> bool {
        if self.foreign.is_none() {
            let body = self.body;
            let mut foreign: HashSet<Local> = (0..body.locals.len())
                .map(|i| Local(i as u32))
                .filter(|l| body.locals[l.index()].alloc.is_none())
                .collect();
            let from = |r: &Rvalue| -> Vec<Local> {
                let of = |o: &Operand| match o {
                    Operand::Copy(p) | Operand::Move(p) => Some(p.local),
                    Operand::Const(_) => None,
                };
                match r {
                    Rvalue::Use(o) | Rvalue::Unsize(o, _) | Rvalue::Widen(o, _) => {
                        of(o).into_iter().collect()
                    }
                    Rvalue::Repeat(o, _) => of(o).into_iter().collect(),
                    Rvalue::Aggregate(_, ops) => ops.iter().filter_map(of).collect(),
                    Rvalue::Ref(_, p) => vec![p.local],
                    _ => Vec::new(),
                }
            };
            loop {
                let mut changed = false;
                for st in body.blocks.iter().flat_map(|b| &b.statements) {
                    if let Statement::Assign(dest, r) = st
                        && !foreign.contains(&dest.local)
                        && from(r).iter().any(|l| {
                            foreign.contains(l)
                                || body.locals[l.index()].alloc
                                    != body.locals[dest.local.index()].alloc
                        })
                    {
                        changed |= foreign.insert(dest.local);
                    }
                }
                if !changed {
                    break;
                }
            }
            self.foreign = Some(foreign);
        }
        self.foreign.as_ref().is_some_and(|f| f.contains(&local))
    }

    /// The loans of the allocator in `from`, a `with Alloc` block's (`alloc.view.1`): what
    /// the block allocates holds them.
    fn allocator(&mut self, from: Local, h: &Holders) -> BTreeSet<usize> {
        let lent = h[from.index()].clone();
        self.alloc_loans.extend(lent.iter().copied());
        // A borrow made here of the allocator, if there is one: the others are of what it
        // is reached through.
        let made = lent.iter().any(|&l| self.loans[l].param.is_none());
        self.alloc_own
            .extend((lent.iter().copied()).filter(|&l| !made || self.loans[l].param.is_none()));
        lent
    }

    /// The allocators' loans that the memory in the value at `place` holds, which code given
    /// the value can take out of it, and those of the allocators the value gives a way to,
    /// which the code can allocate from (`alloc.view.1`). `borrow` says the code takes it as
    /// a plain borrow (`&T`): what that borrows is not memory it holds, and what the code
    /// allocates from it leaves only as its signature shows (E0310, E0317 in its body), so
    /// the borrow's own loans are not among them; those of what it points to are.
    fn memory_in(&self, place: &Place, borrow: bool, h: &Holders) -> BTreeSet<usize> {
        let mut out = BTreeSet::new();
        let ty = self.body.place_ty(self.items, place);
        if !self.items.gives_heap(&ty) && !self.items.may_allocate(&ty, self.allocators) {
            return out;
        }
        let mut todo = vec![(place.local, borrow)];
        let mut seen = Vec::new();
        while let Some((l, borrow)) = todo.pop() {
            if seen.contains(&l) {
                continue;
            }
            seen.push(l);
            for &li in &h[l.index()] {
                if !borrow && self.alloc_loans.contains(&li) {
                    out.insert(li);
                }
                if self.loans[li].param.is_none() {
                    let t = self.loans[li].place.local;
                    let plain = matches!(self.body.locals[t.index()].ty, Ty::Ref(..));
                    todo.push((t, plain));
                }
            }
        }
        out
    }

    /// The loans of the allocators whose memory code that is given `given`, and goes on in
    /// block `target`, may come to hold or put where it can write (`alloc.view.1`): a call
    /// with its arguments, or a destructor with the value dropped. In a `with Alloc` block
    /// that is the block's allocator; anywhere, the allocators of the memory the values
    /// given hold ([`Checker::memory_in`]; `plain` says which the code takes as a plain
    /// borrow). Each place the code can write through what it is given takes those loans, as
    /// if it borrowed the allocators; a place the caller lent cannot (E0317); and neither
    /// can what shares state with a value no borrow ties to it, unless it was made in the
    /// block, with all that shares its state.
    fn alloc_run(
        &mut self,
        span: TextRange,
        target: crate::BlockId,
        (given, plain): (&[&Place], &[bool]),
        h: &mut Holders,
        check: bool,
    ) -> BTreeSet<usize> {
        let inside = match self.body.blocks[target.index()].statements.first() {
            Some(Statement::AllocTaint {
                from,
                how: crate::Taint::Ran,
                ..
            }) => Some(*from),
            _ => None,
        };
        let around: BTreeSet<usize> = inside.map(|f| self.allocator(f, h)).unwrap_or_default();
        if around.is_empty() && self.alloc_loans.is_empty() {
            return around;
        }
        let tys: Vec<Ty> = (given.iter())
            .map(|p| self.body.place_ty(self.items, p))
            .collect();
        let own: Vec<BTreeSet<usize>> = (given.iter().enumerate())
            .map(|(k, p)| self.memory_in(p, plain.get(k).copied().unwrap_or(false), h))
            .collect();
        let mut lent = around.clone();
        for o in &own {
            lent.extend(o.iter().copied());
        }
        if lent.is_empty() {
            return lent;
        }
        let keeps_nothing = |t: &Ty| match (t, self.items.lang(Lang::KeepsNothing)) {
            (Ty::Dyn(tr, _), Some(k)) => {
                self.items.supertraits_of(tr.trait_).contains(&k)
                    || self.items.lang(Lang::Alloc) == Some(tr.trait_)
            }
            _ => false,
        };
        for ((p, ty), mine) in given.iter().zip(&tys).zip(&own) {
            // What the value is given that it does not hold already: a value's own memory
            // is where it was.
            let others: BTreeSet<usize> = (around.iter().copied())
                .chain(
                    (own.iter())
                        .filter(|o| !std::ptr::eq(*o, mine))
                        .flat_map(|o| o.iter().copied()),
                )
                .filter(|l| around.contains(l) || !mine.contains(l))
                .collect();
            if others.is_empty() {
                continue;
            }
            // A borrow of the allocator itself, or of a part of it, is given no memory of
            // its own: each loan it holds is the allocator's, or of what the allocator is
            // reached through.
            let itself = |cx: &Self, li: usize| {
                cx.alloc_own.contains(&li)
                    || (cx.loans[li].param.is_none()
                        && cx.alloc_own.iter().any(|&o| {
                            cx.loans[o].param.is_none()
                                && PlaceKey::of(&cx.loans[o].place)
                                    .contains(&PlaceKey::of(&cx.loans[li].place))
                        }))
            };
            let held = &h[p.local.index()];
            let allocator = matches!(ty, Ty::Ref(..))
                && p.projection.is_empty()
                && held.iter().any(|&li| itself(self, li))
                && held.iter().all(|&li| {
                    itself(self, li)
                        || (self.loans[li].param.is_some() && self.alloc_loans.contains(&li))
                });
            if allocator {
                continue;
            }
            // What shares state no borrow shows.
            if check && let Some(shared) = self.items.shares_untracked(ty, &keeps_nothing) {
                let r = self.reach(p.local, h);
                let born = !self.foreign(p.local)
                    && r.iter().all(|&li| {
                        self.alloc_loans.contains(&li)
                            || (self.loans[li].param.is_none()
                                && !self
                                    .foreign
                                    .as_ref()
                                    .is_some_and(|f| f.contains(&self.loans[li].place.local)))
                    });
                if !born {
                    let what = self.name(&direct(p));
                    let shared = self.items.named(&shared);
                    self.report(Diagnostic::error(
                        Code::E0317,
                        span,
                        format!(
                            "this could give what {what} shares with another value (`{shared}`) \
                             memory from the allocator a `with Alloc` installs, which nothing \
                             would keep inside the allocator's life: make the value in the \
                             block, or use it outside the block"
                        ),
                    ));
                }
            }
            let writes = self.writable(p, h);
            self.alloc_into(span, p, &writes, &others, h, check);
        }
        lent
    }

    /// The loans of the places that code given the value at `place` can write: what a
    /// `&mut` borrow the value holds points to, or a shared one of state changed through a
    /// shared borrow, and what the values there give a way to write in turn. A value whose
    /// type holds no such borrow gives no way to what the loans it holds borrow: memory
    /// holds its allocator's loan (`alloc.view.1`), and is no way to the allocator.
    fn writable(&self, place: &Place, h: &Holders) -> BTreeSet<usize> {
        let mut out = BTreeSet::new();
        let mut todo = vec![(place.local, self.body.place_ty(self.items, place))];
        let mut seen = Vec::new();
        while let Some((l, ty)) = todo.pop() {
            if seen.contains(&l) || !self.items.writes_through(&ty) {
                continue;
            }
            seen.push(l);
            for li in self.points(l, h) {
                let loan = &self.loans[li];
                let writes = match (loan.param, loan.part) {
                    (Some(_), Part::Passed) => {
                        loan.mutable
                            || matches!(self.param_ty(li), Some(Ty::Ref(_, to))
                                if self.items.shared_writes(to))
                            || self.param_ty(li).is_none()
                    }
                    (Some(_), Part::Held) => true,
                    (None, _) => {
                        let of = self.body.place_ty(self.items, &loan.place);
                        loan.mutable || self.items.shared_writes(&of)
                    }
                };
                if !writes {
                    continue;
                }
                out.insert(li);
                if loan.param.is_none() {
                    let t = loan.place.local;
                    todo.push((t, self.body.locals[t.index()].ty.clone()));
                }
            }
        }
        out
    }

    /// The loans local `l` holds as borrows it may write through: not those it holds only as
    /// the allocators of its memory, or as borrows its type can only read through.
    fn points(&self, l: Local, h: &Holders) -> BTreeSet<usize> {
        let ty = &self.body.locals[l.index()].ty;
        (h[l.index()].iter().copied())
            .filter(|&li| {
                let loan = &self.loans[li];
                let of = match loan.param {
                    None => self.body.place_ty(self.items, &loan.place),
                    Some(_) if loan.part == Part::Passed => match self.param_ty(li) {
                        Some(Ty::Ref(_, to)) => (**to).clone(),
                        _ => return true,
                    },
                    Some(_) => return true,
                };
                self.items.may_write_of(ty, &of)
            })
            .collect()
    }

    /// Whether what loan `g` borrows, an allocator, holds the place loan `li` borrows: the
    /// allocator is given no memory of its own, which would only say that it lives as long
    /// as itself.
    fn within(&self, li: usize, g: usize) -> bool {
        let (place, alloc) = (&self.loans[li], &self.loans[g]);
        match (place.param, alloc.param) {
            (Some(a), Some(b)) => a == b && place.elem == alloc.elem,
            // A reborrow of what a parameter points to, and the parameter's own borrow.
            _ if place.elem.is_some() || alloc.elem.is_some() => false,
            _ => PlaceKey::of(&alloc.place).contains(&PlaceKey::of(&place.place)),
        }
    }

    /// The places the loans `writes` borrow, which what is at `through` gives a way to write
    /// to, take the allocators' loans `lent` (`alloc.view.1`): a place of the body's as if it
    /// borrowed the allocators, another part of the allocator's own local too. A place the
    /// caller lent cannot (E0317), but for what the signature says it may keep, which the
    /// caller sees.
    fn alloc_into(
        &mut self,
        span: TextRange,
        through: &Place,
        writes: &BTreeSet<usize>,
        lent: &BTreeSet<usize>,
        h: &mut Holders,
        check: bool,
    ) {
        for &li in writes {
            let given: Vec<usize> = (lent.iter().copied())
                .filter(|&g| g != li && !self.within(li, g))
                .collect();
            if given.is_empty() {
                continue;
            }
            let loan = &self.loans[li];
            if loan.param.is_some() {
                // What a parameter's value holds is its caller's to follow.
                let kept = |g: usize| {
                    let loan = &self.loans[g];
                    loan.param.is_some()
                        && (loan.part == Part::Held || (self.closure && loan.param == Some(0)))
                };
                if check && !given.iter().all(|&g| kept(g)) {
                    let what = self.name(&direct(through));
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
                continue;
            }
            let t = loan.place.local;
            if !self.items.may_own_heap(&self.body.locals[t.index()].ty) {
                continue;
            }
            h[t.index()].extend(given);
        }
    }

    /// The loans of the allocators whose memory a local holds and will give back when it is
    /// dropped (`alloc.view.1`): they are in use until then, whether or not the local is
    /// read again.
    fn alloc_held(&self, at: Point, h: &Holders, local: Local) -> BTreeSet<usize> {
        let mut out = BTreeSet::new();
        let Some(live) = &self.frees_out else {
            return out;
        };
        if self.alloc_loans.is_empty() || !self.loans_on.contains_key(&local) {
            return out;
        }
        for l in &live[at.0][at.1] {
            let held = &h[l.index()];
            if !held.is_empty() && self.items.owns_heap(&self.body.locals[l.index()].ty) {
                out.extend((held.iter().copied()).filter(|&li| {
                    self.alloc_loans.contains(&li)
                        && self.loans[li].param.is_none()
                        && self.loans[li].place.local == local
                }));
            }
        }
        out
    }

    /// Whether a value of type `ty` may hold loan `l` (`view.borrow.4`). One that holds a
    /// borrow as written, or a `dyn` value in a place of its own, may hold any. One that
    /// holds neither holds a borrow only in the values of the type parameters it names:
    /// what the body's own signature lets reach one of them, since the body cannot make a
    /// value of a type parameter, or put anything in one, but by what its bounds give it.
    fn may_carry(&self, ty: &Ty, l: usize) -> bool {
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
            (Ty::Tuple(ts), Some(k)) if self.closure => ts.get(k as usize)?,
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
            (Ty::Tuple(ts), Some(k)) if self.closure => ts.get(k as usize),
            (ty, _) => Some(ty),
        }
    }

    /// Whether loan `g` may be put in what loan `t` stands for. What a parameter of a type
    /// that shows no borrow holds is a value of the type parameters its type names: a call
    /// puts there only what the body's own signature lets reach one of them
    /// (`view.borrow.4`). A `dyn` value in a place of its own may be put anything.
    fn may_enter(&self, t: usize, g: usize) -> bool {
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
    fn held_in(&self, p: &Place, h: &Holders) -> BTreeSet<usize> {
        let mut held = if p.is_indirect() {
            let mut out = BTreeSet::new();
            self.content(p.local, h, &mut Vec::new(), &mut out);
            out
        } else {
            h[p.local.index()].clone()
        };
        if self.closure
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
    fn slot(&self, l: usize) -> usize {
        let loan = &self.loans[l];
        let p = loan.param.unwrap_or_default() as usize;
        match (self.closure, p) {
            (false, p) => p,
            (true, 0) => 0,
            (true, 1) => 1 + loan.elem.unwrap_or_default() as usize,
            (true, _) => usize::MAX,
        }
    }

    /// What of its argument loan `l`, a parameter's, is (`view.borrow.3`): the borrow passed,
    /// or what it holds. What a closure captured is all held, but a `&mut` borrow, which a
    /// closure that may be called again only lends (`view.borrow.7`).
    fn part(&self, l: usize) -> Flow {
        let loan = &self.loans[l];
        match loan.part {
            Part::Held => Flow::Held,
            Part::Passed if self.closure && loan.param == Some(0) => {
                if loan.mutable && !self.once {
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
    fn permitted(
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

    /// What the signature of `callee` permits (`view.borrow.3`). A closure's call: what the
    /// bound declares, read off the argument types the body has for the call, or, for a
    /// closure whose type is known, what the bound it was written for declares.
    fn permits_of(&mut self, callee: &moddil_sema::Callee) -> std::rc::Rc<Permits> {
        let func = callee.func();
        let closure = self.items.trait_of(func).and_then(|t| {
            [Lang::Fn, Lang::FnMut, Lang::FnOnce]
                .into_iter()
                .find(|&l| self.items.lang(l) == Some(t))
        });
        if let Some(kind) = closure {
            let sig = &self.items.fns[func as usize];
            let by_ref = matches!(sig.params.first(), Some(p) if matches!(p.ty, Ty::Ref(..)));
            let seen = match (callee.args().first(), callee.args().get(1)) {
                (Some(Ty::Closure(c)), _) => (self.contract)(c),
                (of, Some(Ty::Tuple(ts))) => {
                    let seen = ts.iter().map(|t| self.items.seen_as(t));
                    // A closure the function is given: what the bounds let it keep.
                    match self.bounds.iter().find(|(t, _)| Some(t) == of) {
                        Some((_, bound)) if bound.len() == ts.len() => (seen.zip(bound))
                            .map(|(s, b)| Seen {
                                keep: s.keep.max(b.keep),
                                ..s
                            })
                            .collect(),
                        _ => seen.collect(),
                    }
                }
                _ => Vec::new(),
            };
            return std::rc::Rc::new(Permits::of_closure(&seen, kind == Lang::Fn, by_ref));
        }
        if let Some(p) = self.callees.get(&func) {
            return p.clone();
        }
        let p = std::rc::Rc::new(Permits::of_fn(self.items, func));
        self.callees.insert(func, p.clone());
        p
    }

    /// Whether loan `l` is the borrow a parameter is, of what it points to.
    fn is_passed(&self, l: usize) -> bool {
        let loan = &self.loans[l];
        loan.param.is_some() && loan.part == Part::Passed
    }

    /// Whether loan `l` is a borrow its holder is, not one what that points to holds: one
    /// made here, or the one passed for a parameter.
    fn is_borrow(&self, l: usize) -> bool {
        self.loans[l].param.is_none() || self.is_passed(l)
    }

    /// Whether a borrow can be put in the place loan `l` borrows, or in what it holds.
    fn target(&self, l: usize) -> Target {
        let loan = &self.loans[l];
        if loan.param.is_some() {
            // What a parameter's value holds is changed through it only where the
            // function can: not through a value of a type parameter no bound is on.
            if loan.target == Target::Unknown && loan.part == Part::Held && !self.closure {
                let held = match &self.body.locals[loan.place.local.index()].ty {
                    Ty::Ref(_, to) => to,
                    ty => ty,
                };
                if self.graph.as_ref().is_some_and(|g| !g.changes(held)) {
                    return Target::No;
                }
            }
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

    /// The escape slot may come to hold the loans of `given` that a value of its type may
    /// hold (`view.borrow.4`): a borrow of a local only of a type it holds a borrow of. The
    /// function returns what the slot holds, on a path of its own, where a closure's
    /// `escape` unwinds to it: they are checked as what it returns is (`view.borrow.8`).
    fn slot_takes(&mut self, span: TextRange, given: &BTreeSet<usize>, check: bool) {
        let Escaping::Slot(e) = self.escape else {
            return;
        };
        if !check {
            return;
        }
        let slot = &self.body.locals[e.index()].ty;
        let fits = |l: usize| {
            let loan = &self.loans[l];
            self.may_carry(slot, l)
                && (loan.param.is_some() || {
                    let of = self.body.place_ty(self.items, &loan.place);
                    self.items.may_borrow_of(slot, &of)
                })
        };
        let given: BTreeSet<usize> = given.iter().copied().filter(|&l| fits(l)).collect();
        self.leaves(span, &given, Leaves::Result);
    }

    /// A closure's `escape` gives `leaving` to the function it returns from: the captures
    /// they are of are those the closure escapes with.
    fn escapes_with(&mut self, leaving: &BTreeSet<usize>) {
        if !self.closure {
            return;
        }
        let count = match &self.body.locals[1].ty {
            Ty::Tuple(ts) => ts.len() as u32,
            _ => 0,
        };
        for &l in leaving {
            let loan = &self.loans[l];
            match (loan.param, loan.elem) {
                (Some(0), Some(k)) => {
                    self.escaping.insert(k);
                }
                (Some(0), None) => self.escaping.extend(0..count),
                _ => {}
            }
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
        if self.escape == Escaping::None {
            return;
        }
        let mut given = BTreeSet::new();
        for k in (self.escapes)(c) {
            if let Some(o) = ops.get(k as usize) {
                given.extend(self.flows(o, h));
            }
        }
        if given.is_empty() {
            return;
        }
        if self.closure {
            self.escapes_with(&given);
            if check {
                self.leaves(span, &given, Leaves::Escape);
            }
            return;
        }
        for &l in &given {
            let loan = &self.loans[l];
            if loan.param.is_none() && loan.mutable && !loan.place.is_indirect() {
                self.feeds.insert(loan.place.local);
            }
        }
        self.slot_takes(span, &given, check);
    }

    /// Whether loan `l` is a reborrow through a `&mut` held by a value the closure owns,
    /// which has a destructor (`view.borrow.7`): that runs when the closure is dropped (by
    /// the call itself, where the closure is called by value), and could change what the
    /// borrow points to. A closure that drops what it captured in its body is refused
    /// where it does.
    fn through_guard(&self, l: usize) -> bool {
        let loan = &self.loans[l];
        self.closure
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
    fn capture_drops(&self, p: &Place) -> bool {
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
    fn through_shared(&self, p: &Place) -> bool {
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

    fn through_borrow(&self, p: &Place, shared: bool) -> bool {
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
    fn through_unique(&self, p: &Place) -> bool {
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
            if self.target(t) == Target::No {
                continue;
            }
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
                        (Some(Ty::Ref(_, to)), _) => Some((**to).clone()),
                        (Some(ty), Part::Held) => Some(ty.clone()),
                        _ => None,
                    }
                }
            };
            // A borrow of part of the place, made through a borrow of it, put in the place:
            // a value does not hold a borrow of itself (`view.borrow.1`).
            let mut itself = false;
            let own = !same
                && self.loans[t].param.is_some()
                && self.part(t) == Flow::Passed
                && given.iter().any(|&g| {
                    // A closure's captured `&mut` is reborrowed through the closure, so
                    // no other capture keeps it past the call (`view.borrow.7`).
                    self.loans[g].param == self.loans[t].param
                        && (self.loans[g].elem == self.loans[t].elem
                            || (self.closure && self.loans[t].param == Some(0)))
                        && self.part(g) == Flow::Passed
                });
            let given: BTreeSet<usize> = given
                .iter()
                .copied()
                .filter(|&g| {
                    let loan = &self.loans[g];
                    let holder = &h[loan.place.local.index()];
                    if g == t {
                        return false;
                    }
                    if !self.may_enter(t, g) {
                        return false;
                    }
                    // What a value of the place's type may hold (`view.borrow.4`).
                    if fits.as_ref().is_some_and(|ty| !self.may_carry(ty, g)) {
                        return false;
                    }
                    if loan.param.is_none()
                        && !self.unknown_to_callee.contains(&g)
                        && fits.as_ref().is_some_and(|holder| {
                            let of = self.body.place_ty(self.items, &loan.place);
                            let key = (holder.clone(), of);
                            let known = self.borrows_of.borrow().get(&key).copied();
                            !known.unwrap_or_else(|| {
                                let may = self.items.may_borrow_of(&key.0, &key.1);
                                self.borrows_of.borrow_mut().insert(key, may);
                                may
                            })
                        })
                    {
                        return false;
                    }
                    // A borrow of another part of the same local is not made through it.
                    let apart = loan.place.local == self.loans[t].place.local
                        && !PlaceKey::of(&loan.place).overlaps(&PlaceKey::of(&self.loans[t].place));
                    let through_it = loan.param.is_none()
                        && loan.place.is_indirect()
                        && holder.contains(&t)
                        && !apart;
                    if through_it && self.loans[t].param.is_none() {
                        itself |= !self.through_held(&loan.place);
                        return false;
                    }
                    if written {
                        !(through_it
                            && (self.loans[t].part == Part::Held) == self.through_held(&loan.place))
                    } else {
                        !holder.contains(&t)
                    }
                })
                .collect();
            if itself && check {
                let what = self.name(&self.loans[t].place.clone());
                self.report(Diagnostic::error(
                    Code::E0308,
                    span,
                    format!(
                        "this stores a borrow of part of {what} in {what} itself, through a \
                         borrow of it: a value does not hold a borrow of itself"
                    ),
                ));
            }
            if own && check && self.closure && self.loans[t].param == Some(0) {
                self.report(Diagnostic::error(
                    Code::E0308,
                    span,
                    "this keeps a `&mut` borrow the closure captured in a place that outlives \
                     the call: a closure that can be called again would give the same `&mut` \
                     borrow twice"
                        .to_string(),
                ));
            } else if own && check {
                let what = self.name(&Place::local(self.loans[t].place.local));
                self.report(Diagnostic::error(
                    Code::E0308,
                    span,
                    format!(
                        "this stores a borrow of what {what} points to in what that holds, \
                         which outlives the borrow: a caller does not take the value to \
                         borrow itself"
                    ),
                ));
            }
            if given.is_empty() {
                continue;
            }
            let loan = &self.loans[t];
            let Some(param) = loan.param else {
                let local = loan.place.local;
                if self.feeds.contains(&local) {
                    self.slot_takes(span, &given, check);
                }
                h[local.index()].extend(given);
                continue;
            };
            if check {
                let into = self.slot(t);
                let own = given
                    .iter()
                    .any(|&g| self.loans[g].param.is_none() && !self.loans[g].place.is_indirect());
                // A borrow of what the parameter points to, put in what that holds: its
                // callers do not take the value to borrow itself.
                let itself = given.iter().any(|&g| {
                    self.loans[g].param.is_some()
                        && self.slot(g) == into
                        && self.part(g) == Flow::Passed
                });
                // What the signature does not permit to be kept there.
                let lent = given.iter().copied().find(|&g| {
                    self.loans[g].param.is_some()
                        && self.slot(g) != into
                        && self.part(g) > self.permits.keeps(self.slot(g), into)
                });
                let guard = given.iter().copied().find(|&g| self.through_guard(g));
                if own {
                    self.report(Diagnostic::error(
                        Code::E0308,
                        span,
                        "this stores a borrow of a local where it outlives the function: in a \
                         view the caller lent",
                    ));
                } else if let Some(g) = guard {
                    let through = self.name(&direct(&self.loans[g].place));
                    self.report(Diagnostic::error(
                        Code::E0308,
                        span,
                        format!(
                            "this stores a borrow made through {through}, which has a \
                             destructor, where it outlives the call: the destructor runs when \
                             the closure is dropped, and could change what the borrow points \
                             to while it is still used"
                        ),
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
                } else if let Some(g) = lent {
                    let from = self.name(&Place::local(Local(
                        self.loans[g].param.unwrap_or_default() + 1,
                    )));
                    let what = self.name(&Place::local(Local(param + 1)));
                    // A closure's two parameters are described, not named.
                    let (from, what) = if self.closure {
                        let from = match self.loans[g].param {
                            Some(0) => "a borrow the closure captured (it has it for the call)",
                            _ => "a borrow the closure was lent",
                        };
                        let what = match param {
                            0 => "in what the closure captured",
                            _ => "in what the closure is given",
                        };
                        (from.to_string(), what.to_string())
                    } else {
                        (
                            format!("a borrow it was lent, {from},"),
                            format!("in what {what} reaches"),
                        )
                    };
                    self.report(Diagnostic::error(
                        Code::E0308,
                        span,
                        format!(
                            "this stores {from} where it outlives the call, {what}: the \
                             callers lend the borrow for the call alone, since nothing they \
                             see says it is kept{}",
                            self.keeps_hint()
                        ),
                    ));
                }
            }
            // What it keeps lives as long as the caller's view: until the end.
            // A borrow of a local put there is reported above, once.
            h[Holders::KEPT].extend(
                (given.into_iter()).filter(|&g| {
                    self.loans[g].param.is_some() || self.loans[g].place.is_indirect()
                }),
            );
        }
    }

    /// How a signature says a lent borrow is kept, for the message of one that does not.
    fn keeps_hint(&self) -> &'static str {
        if self.closure {
            " (a closure keeps what its bound gives it for a type parameter, `F: FnMut(T)`, \
             and a borrow the bound says is `from` a parameter, `F: FnMut(&T from xs)`)"
        } else {
            " (a place declared to hold such a borrow keeps it, `&mut Vec<&T>`, and one with a \
             `from` clause, `out: &mut Out from x`; an impl's method is held to its trait's \
             declaration)"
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
        if self.feeds.contains(&dest.local) {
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
                .filter(|l| self.alloc_loans.contains(l))
                .collect();
            if !lent.is_empty() {
                // The places the borrow written through may point to.
                let writes = self.points(dest.local, h);
                self.alloc_into(span, dest, &writes, &lent, h, check);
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
            let through = |li: usize| PlaceKey::of(&self.loans[li].place).through(&key);
            let on = self.loans_on.get(&dest.local);
            if on.is_some_and(|on| on.iter().any(|&li| through(li))) {
                h.retain(|li| !through(li));
            }
            m.assigned(&key);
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
                    Rvalue::Aggregate(kind, ops) => {
                        if let crate::AggregateKind::Closure(Ty::Closure(c)) = kind {
                            self.escaping_closure(span, c, ops, h, check);
                        }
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
                            // A `&mut` borrow made here before, still used: this one
                            // conflicts with it as any other would (`view.borrow.7`).
                            let whole = dest.projection.is_empty().then_some(dest.local);
                            let live = &self.live_out[at.0][at.1];
                            let again = *mutable
                                && h.of(|l| Some(l) != whole && live.contains(&l))
                                    .any(|held| held.contains(&loan));
                            let except = (!again).then_some(loan);
                            self.access((at, span), p, Access::Borrow(*mutable), h, m, except);
                        }
                        flowing.insert(loan);
                        if p.is_indirect() && self.through_held(p) {
                            flowing.extend(self.held_in(p, h));
                            // A `&mut` the value holds, reborrowed through the borrow of
                            // the value: a borrow of the value (`view.borrow.7`).
                            if self.through_unique(p) {
                                flowing.extend(
                                    (h[p.local.index()].iter().copied())
                                        .filter(|&l| self.is_borrow(l)),
                                );
                            }
                        } else if p.is_indirect() {
                            // A reborrow keeps the borrow it goes through alive.
                            let mut via = self.held_in(p, h);
                            via.extend(
                                (h[p.local.index()].iter().copied()).filter(|&l| self.is_borrow(l)),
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
                            } else if !self.alloc_loans.is_empty() {
                                // A borrow of what an allocator gave is one of the
                                // allocator (`alloc.view.1`).
                                flowing.extend(
                                    (self.held_in(p, h).into_iter())
                                        .filter(|l| self.alloc_loans.contains(l)),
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
            Statement::AllocTaint { how, .. } if *how == crate::Taint::Ran => {}
            Statement::AllocTaint { place, from, how } => {
                let borrow = match how {
                    crate::Taint::Borrow(m) => Some(*m),
                    _ => None,
                };
                self.alloc_taint(span, place, *from, borrow, h, check);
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
        let given = self.allocator(from, h);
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
        // The allocator itself, or a part of it, is given no memory of its own.
        let key = PlaceKey::of(place);
        let itself = self.alloc_own.iter().any(|&o| {
            self.loans[o].param.is_none() && PlaceKey::of(&self.loans[o].place).contains(&key)
        });
        if itself {
            return;
        }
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
            h[t.index()].extend(given.iter().copied());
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
            Terminator::Drop { place, target, .. } => {
                // Its destructor is code given the value (`alloc.view.1`).
                self.alloc_run(span, *target, (&[place], &[false]), h, check);
                // Like a move, but a value already moved out of is simply not dropped.
                if check {
                    let full = PlaceKey::of(place);
                    let mut live = self.live_loans(at, h, place.local);
                    for li in self.alloc_held(at, h, place.local) {
                        if !live.contains(&li) {
                            live.push(li);
                        }
                    }
                    for li in live {
                        let loan = &self.loans[li];
                        if loan.param.is_some() || !PlaceKey::of(&loan.place).overlaps(&full) {
                            continue;
                        }
                        // What a shared borrow the value holds points to is not dropped with
                        // it; nor what a `&mut` a closure called once captured does, which
                        // it may give away (`view.borrow.7`), unless what holds the `&mut`
                        // has a destructor, which runs when the closure ends and could
                        // change what the borrow points to. A reborrow through a `&mut`
                        // another value holds lasts no longer than the value.
                        let captures = self.closure
                            && self.once
                            && place.local == Local(1)
                            && !self.capture_drops(&loan.place);
                        if self.through_borrow(&loan.place, !captures) {
                            continue;
                        }
                        let what = self.name(place);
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
                    // What its destructor could read after the part it borrows is dropped:
                    // a borrow of part of the same local (`view.borrow.1`).
                    let ty = self.body.place_ty(self.items, place);
                    if self.items.is_view(&ty)
                        && moddil_sema::Solver::new(self.items, &[]).needs_drop(&ty)
                    {
                        let own = (h[place.local.index()].iter().copied()).find(|&li| {
                            let loan = &self.loans[li];
                            loan.param.is_none()
                                && !loan.place.is_indirect()
                                && loan.place.local == place.local
                        });
                        if let Some(li) = own {
                            let what = self.name(&Place::local(place.local));
                            let d = Diagnostic::error(
                                Code::E0308,
                                self.loans[li].span,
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
                if !place.is_indirect() {
                    m.insert(PlaceKey::of(place));
                }
            }
            Terminator::Call {
                callee,
                args,
                dest,
                on_error,
                ..
            } => {
                let permits = self.permits_of(callee);
                // A closure's arguments are passed as one tuple: each of them is an argument
                // of the signature (`view.borrow.6`).
                let spread = self.closure_args(b, callee, args);
                let args: &[Operand] = spread.as_deref().unwrap_or(args);
                let merged = spread.is_none() && self.calls_closure(callee);
                let arg = |i: usize| if merged { i.min(1) } else { i };
                let count = if merged { permits.len() } else { args.len() };
                let flows = |cx: &Self, h: &Holders| -> Vec<BTreeSet<usize>> {
                    (0..count)
                        .map(|i| args.get(arg(i)).map(|a| cx.flows(a, h)).unwrap_or_default())
                        .collect()
                };
                let before = flows(self, h);
                let unknown = self.unknown_to(callee, count, merged);
                self.unknown_to_callee = (before.iter().zip(&unknown))
                    .filter(|(_, u)| **u)
                    .flat_map(|(f, _)| f.iter().copied())
                    .collect();
                // A place that holds borrows, changed through a `&mut` borrow the call is
                // given, in an argument or in what one holds, keeps what the signature
                // permits of each argument (`view.borrow.3`): `v.push(&x)`.
                let route = Route {
                    permits: &permits,
                    merged,
                };
                for into in 0..count {
                    // What the other arguments hold, and what the argument itself does,
                    // which may be moved within what it reaches.
                    let mut given = [BTreeSet::new(), BTreeSet::new()];
                    for (from, f) in before.iter().enumerate() {
                        let flow = if merged && from > 0 && into > 0 {
                            // Which of the tuple's parts is which is not known here.
                            (1..count)
                                .flat_map(|a| (1..count).map(move |b| (a, b)))
                                .filter(|(a, b)| a != b)
                                .map(|(a, b)| permits.keeps(a, b))
                                .max()
                                .unwrap_or(Flow::No)
                                .max(Flow::Held)
                        } else {
                            permits.keeps(from, into)
                        };
                        let same = (from == into) as usize;
                        given[same].extend(self.carried(&route, from, flow, f, h));
                    }
                    // The places the call may change through the argument: where its
                    // signature shows it changes only what the borrow points to, not those
                    // that holds borrows of.
                    let mut through = before[into].clone();
                    if !merged && permits.outer(into) {
                        let inner = self.permitted(Flow::Held, true, &through, h);
                        through.retain(|l| !inner.contains(l));
                    }
                    // A task may borrow the scope it is in: a sibling it joins.
                    if self.is_spawn(callee.func()) {
                        given[0].retain(|g| !through.contains(g));
                    }
                    self.lend(span, &through, &given[0], (false, false), h, check);
                    self.lend(span, &through, &given[1], (false, true), h, check);
                    if merged && into > 0 {
                        break;
                    }
                }
                self.unknown_to_callee.clear();
                // The result and the error hold what the signature permits of each argument,
                // where their types, as the body has them, can hold a borrow. A task's
                // result is what its closure gave: it holds what the closure held, and not
                // the scope the task borrows (`task.scope.2`).
                let after = flows(self, h);
                let joins = self.is_join(callee.func());
                let mut out = [BTreeSet::new(), BTreeSet::new()];
                let places = [Some(dest), on_error.as_ref().map(|(e, _)| e)];
                for (k, place) in places.into_iter().enumerate() {
                    let Some(place) = place else { continue };
                    let ty = self.body.place_ty(self.items, place);
                    if !self.items.is_view(&ty) && !self.items.may_be_view_but(&ty, self.owned) {
                        continue;
                    }
                    // What a closure fails with where its bound names no error: nothing.
                    if k == 1
                        && matches!(&ty, Ty::Assoc(a)
                            if self.items.lang(Lang::FnOnce) == Some(a.trait_ref.trait_)
                                && &*a.name == "Fails")
                    {
                        continue;
                    }
                    for (i, f) in after.iter().enumerate() {
                        let flow = match k {
                            0 => permits.result(i),
                            _ => permits.error(i),
                        };
                        for li in self.carried(&route, i, flow, f, h) {
                            if (unknown[i] || self.may_hold(&ty, li))
                                && self.may_carry(&ty, li)
                                && !(joins && self.of_scope(li))
                            {
                                out[k].insert(li);
                            }
                        }
                    }
                }
                let [mut flowing, mut failing] = out;
                // A task borrows its scope, as the scope's handle holds it: it does not leave
                // the scope (`task.scope.2`).
                if self.is_spawn(callee.func())
                    && let Some(scope) = after.first()
                {
                    flowing
                        .extend((scope.iter().copied()).filter(|&l| self.loans[l].param.is_some()));
                }
                if check && self.is_text_between(callee.func()) {
                    self.positions_of(span, &after);
                }
                let Terminator::Call { args, target, .. } = &block.terminator else {
                    return;
                };
                // What an allocator gave the call, or what it was given, its result and its
                // error may hold (`alloc.view.1`).
                // Which of them the callee takes as a plain borrow, as it is declared.
                let sig = &self.items.fns[callee.func() as usize];
                let closure_call = self.calls_closure(callee);
                let (given, plain): (Vec<&Place>, Vec<bool>) = (args.iter().enumerate())
                    .filter_map(|(i, a)| match a {
                        Operand::Copy(p) | Operand::Move(p) => Some((
                            p,
                            match (closure_call, self.body.place_ty(self.items, p)) {
                                // A closure's arguments are of the types its body declares,
                                // passed as one tuple.
                                (true, _) if i == 0 => false,
                                (true, Ty::Tuple(ts)) => ts.iter().all(|t| {
                                    matches!(t, Ty::Ref(..))
                                        || !(self.items.gives_heap(t)
                                            || self.items.may_allocate(t, self.allocators))
                                }),
                                (true, _) => false,
                                (false, _) => {
                                    matches!(sig.params.get(i).map(|p| &p.ty), Some(Ty::Ref(..)))
                                }
                            },
                        )),
                        Operand::Const(_) => None,
                    })
                    .unzip();
                let lent = self.alloc_run(span, *target, (&given, &plain), h, check);
                // A value of a type that holds no borrow holds none of what it was made
                // from: only the memory it was given.
                let shows = |cx: &Self, p: &Place| {
                    let ty = cx.body.place_ty(cx.items, p);
                    cx.items.is_view(&ty) || cx.items.may_be_view_but(&ty, cx.owned)
                };
                if !shows(self, dest) {
                    flowing.clear();
                }
                if let Some((e, _)) = on_error
                    && !shows(self, e)
                {
                    failing.clear();
                }
                if !lent.is_empty() {
                    if (self.items).may_own_heap(&self.body.place_ty(self.items, dest)) {
                        flowing.extend(lent.iter().copied());
                    }
                    if let Some((e, _)) = on_error
                        && (self.items).may_own_heap(&self.body.place_ty(self.items, e))
                    {
                        failing.extend(lent.iter().copied());
                    }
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
                {}
                if let Some((e, _)) = on_error {
                    self.define((span, check), e, failing, h, m);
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
            // What it fails with holds only what the signature permits (`view.borrow.3`).
            Terminator::Fail(e) => {
                if check {
                    let mut leaving = self.flows(e, h);
                    // An error that holds no borrow holds only what an allocator gave
                    // (`alloc.view.1`).
                    if !self.fails {
                        leaving.retain(|l| self.alloc_loans.contains(l));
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
                let leaving = self.flows(value, h);
                self.escapes_with(&leaving);
                if check {
                    self.leaves(span, &leaving, Leaves::Escape);
                }
                self.operand(at, span, value, h, m, check);
            }
            Terminator::Return => {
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
                    let leaving = h[Local::RETURN.index()].clone();
                    self.leaves(set.unwrap_or(span), &leaving, Leaves::Result);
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
                    h.clear(p.local.index());
                }
            }
        }
    }

    /// The loans of argument `from` of a call that its signature permits to be somewhere, by
    /// `flow` ([`Checker::permitted`]), where the argument's type here can hold a borrow.
    fn carried(
        &self,
        route: &Route<'_>,
        from: usize,
        flow: Flow,
        f: &BTreeSet<usize>,
        h: &Holders,
    ) -> BTreeSet<usize> {
        let permits = route.permits;
        let by_ref = permits.by_ref(from) && (from == 0 || !route.merged);
        self.permitted(flow, by_ref, f, h)
    }

    /// Whether `callee` is a closure trait's method.
    fn calls_closure(&self, callee: &moddil_sema::Callee) -> bool {
        self.items.trait_of(callee.func()).is_some_and(|t| {
            [Lang::Fn, Lang::FnMut, Lang::FnOnce]
                .into_iter()
                .any(|l| self.items.lang(l) == Some(t))
        })
    }

    /// For a closure's call in block `b`: the closure, then each of its arguments, which the
    /// call passes as one tuple the block builds.
    fn closure_args(
        &self,
        b: usize,
        callee: &moddil_sema::Callee,
        args: &[Operand],
    ) -> Option<Vec<Operand>> {
        if !self.calls_closure(callee) {
            return None;
        }
        let [this, tuple] = args else {
            return None;
        };
        // No arguments: the empty tuple.
        let (Operand::Move(tuple) | Operand::Copy(tuple)) = tuple else {
            return Some(vec![this.clone()]);
        };
        if !tuple.projection.is_empty() {
            return None;
        }
        let parts = (self.body.blocks[b].statements.iter().rev()).find_map(|st| match st {
            Statement::Assign(p, Rvalue::Aggregate(_, ops)) if p == tuple => Some(ops),
            _ => None,
        })?;
        let mut out = vec![this.clone()];
        out.extend(parts.iter().cloned());
        Some(out)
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

    /// For each argument of a call of `callee`: whether the callee does not know its type,
    /// which is or holds a type parameter, an associated type or a `dyn` or `impl Trait`
    /// value as the callee declares it. What the types the call is made with say a borrow
    /// can be of ([`ItemTree::may_borrow_of`]) says nothing of such an argument: the callee
    /// is written for every type, and may give the bytes of any (`core::gpu::bytes`, a
    /// `&[u8]` of a `&T`).
    fn unknown_to(&self, callee: &moddil_sema::Callee, count: usize, merged: bool) -> Vec<bool> {
        let sig = &self.items.fns[callee.func() as usize];
        (0..count)
            .map(|i| {
                !merged
                    && sig.params.get(i).is_some_and(|p| {
                        self.items.holds_where(&p.ty, &|t| {
                            matches!(
                                t,
                                Ty::Param(..) | Ty::Assoc(_) | Ty::Opaque(_) | Ty::Dyn(..)
                            )
                        })
                    })
            })
            .collect()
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

    /// Whether `place` is part of the value a borrowed parameter points to, reached without
    /// going through a borrow that value holds: `(*self).buf`, and what a `Box` of it owns, not
    /// `*(*self).xs` for a field `xs: &[T]`. The parameter, if it is.
    fn of_borrowed_value(&self, place: &Place) -> Option<u32> {
        let l = place.local.index();
        if l == 0 || l > self.body.arg_count || self.closure {
            return None;
        }
        if !matches!(self.body.locals[l].ty, Ty::Ref(..))
            || place.projection.first() != Some(&Projection::Deref)
        {
            return None;
        }
        (1..place.projection.len())
            .all(|k| {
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
            .then_some(l as u32 - 1)
    }

    /// What leaves the body, `leaving` being the loans it holds: a result, an error or an
    /// `escape`'s value holds only what the signature the callers see permits
    /// (`view.borrow.3`), and no borrow of the body's own.
    fn leaves(&mut self, span: TextRange, leaving: &BTreeSet<usize>, how: Leaves) {
        if how == Leaves::Result && self.static_result {
            return;
        }
        let mut found = Vec::new();
        let ret = &self.body.locals[Local::RETURN.index()].ty;
        // What an allocator gave leaves only in a type its caller takes as a borrow: in another,
        // nothing would keep it from outliving the allocator (`alloc.view.1`).
        let ret_view = self.items.is_view(ret);
        // A raw pointer is no borrow: what it is made from is its user's to see to.
        let raw = how == Leaves::Result && matches!(ret, Ty::Ptr(..));
        // Nor is one in an `Option`, a `Result` or a tuple: an allocator's own functions
        // give their memory so.
        fn shows_raw(items: &ItemTree, ty: &Ty) -> bool {
            match ty {
                Ty::Ptr(..) => true,
                Ty::Tuple(ts) => ts
                    .iter()
                    .all(|t| !items.may_own_heap(t) || shows_raw(items, t)),
                Ty::Adt(a, _, args)
                    if [Lang::Option, Lang::Result]
                        .into_iter()
                        .any(|k| items.lang(k) == Some(*a)) =>
                {
                    args.iter()
                        .all(|t| !items.may_own_heap(t) || shows_raw(items, t))
                }
                _ => false,
            }
        }
        let raw_shown = match how {
            Leaves::Result => shows_raw(self.items, ret),
            Leaves::Error => shows_raw(self.items, &self.body.fails),
            Leaves::Escape => false,
        };
        let permitted = |cx: &Self, slot: usize| match how {
            Leaves::Result => cx.permits.result(slot),
            Leaves::Error => cx.permits.error(slot),
            // Only what the closure captured.
            Leaves::Escape if slot == 0 => Flow::Held,
            Leaves::Escape => Flow::No,
        };
        let what = match how {
            Leaves::Result => "returned",
            Leaves::Error => "failed with",
            Leaves::Escape => "escaped with",
        };
        // The parameters a borrow of what they point to leaves through, where only what
        // that holds may: reported where the borrow is made.
        let mut through = Vec::new();
        for &li in leaving {
            let loan = &self.loans[li];
            let shows = match how {
                Leaves::Result => ret_view,
                Leaves::Error => self.fails,
                Leaves::Escape => true,
            };
            // What a parameter's value holds is its caller's to follow: the caller takes what
            // the call gives to hold the memory its arguments held ([`Checker::memory_in`]).
            let passed = loan.part == Part::Passed && !(self.closure && loan.param == Some(0));
            if !shows && loan.param.is_some() && self.alloc_loans.contains(&li) {
                if !passed || raw_shown {
                    continue;
                }
                let does = match how {
                    Leaves::Error => "fails with",
                    _ => "returns",
                };
                found.push(Diagnostic::error(
                    Code::E0310,
                    span,
                    format!(
                        "this {does} memory an allocator it was given allocated, in a type \
                         that holds no borrow, so its caller could not keep it from outliving \
                         the allocator: allocate it where it is used"
                    ),
                ));
                continue;
            }
            if loan.param.is_some() {
                continue;
            }
            // A borrow through a borrow borrows what that one points to, whose own loans are
            // checked with it.
            if loan.place.is_indirect() {
                // A reborrow through what a value the closure owns with a destructor holds.
                if self.through_guard(li) {
                    found.push(Diagnostic::error(
                        Code::E0308,
                        loan.span,
                        format!(
                            "this borrows through {}, which has a destructor, and the borrow \
                             is {what}: the destructor runs when the closure is dropped, and \
                             could change what the borrow points to while it is still used",
                            self.name(&direct(&loan.place)),
                        ),
                    ));
                    continue;
                }
                // A borrow of the value a parameter borrows, not of what it holds:
                // `&self.spare` where the result holds no borrow of `self`
                // (`view.borrow.5`).
                if let Some(p) = self.of_borrowed_value(&loan.place)
                    && self.permits.by_ref(p as usize)
                    && !raw
                    && permitted(self, p as usize) < Flow::Passed
                {
                    through.push(p);
                    found.push(Diagnostic::error(
                        Code::E0308,
                        loan.span,
                        format!(
                            "this borrows the value {} points to, not what it holds, and the \
                             borrow is {what}: by the signature its callers see, they may drop \
                             or change the value while they use it{}",
                            self.name(&Place::local(loan.place.local)),
                            self.hint_from(how, loan.place.local),
                        ),
                    ));
                }
                continue;
            }
            if self.alloc_loans.contains(&li) {
                found.push(Diagnostic::error(
                    Code::E0308,
                    loan.span,
                    format!(
                        "this installs {} as the allocator, which belongs to the function, so \
                         what it allocated cannot be {what}",
                        self.name(&direct(&loan.place))
                    ),
                ));
                continue;
            }
            let owner = if self.closure { "closure" } else { "function" };
            found.push(Diagnostic::error(
                Code::E0308,
                loan.span,
                format!(
                    "this borrows {}, which belongs to the {owner}, so the borrow cannot be \
                     {what}",
                    self.name(&direct(&loan.place))
                ),
            ));
        }
        for &li in leaving {
            let loan = &self.loans[li];
            let Some(p) = loan.param else { continue };
            if raw || (how == Leaves::Result && !ret_view && self.alloc_loans.contains(&li)) {
                continue;
            }
            let slot = self.slot(li);
            if self.part(li) <= permitted(self, slot) || through.contains(&p) {
                continue;
            }
            let name = self.name(&Place::local(Local(p + 1)));
            let d = match how {
                // A handler the function was given, which a boxed closure it returns borrows
                // (`expr.closure.stored.1`).
                Leaves::Result if !self.closure && p >= self.written_params => Diagnostic::error(
                    Code::E0310,
                    span,
                    "the returned value holds a borrow of a handler the function was given, \
                     which lives only as long as the call: install the handler inside it, or \
                     move the `with` out to where the value is used",
                ),
                Leaves::Result if self.closure => Diagnostic::error(
                    Code::E0308,
                    span,
                    "this gives back a `&mut` borrow the closure captured, which it has for \
                     as long as it can be called: a closure called once (one that moves it \
                     out) may give it",
                ),
                Leaves::Result if self.declares_borrow => Diagnostic::error(
                    Code::E0310,
                    span,
                    format!(
                        "the returned borrow may come from {name}, which the signature does \
                         not allow{}",
                        self.hint_from(how, Local(p + 1)),
                    ),
                ),
                Leaves::Result => Diagnostic::error(
                    Code::E0308,
                    span,
                    format!(
                        "this gives back a borrow it was lent, {name}: its callers lend the \
                         borrow for the call alone, since the result they see holds no borrow \
                         of it{}",
                        self.hint_from(how, Local(p + 1)),
                    ),
                ),
                Leaves::Error => Diagnostic::error(
                    Code::E0308,
                    span,
                    format!(
                        "this fails with a borrow it was lent, {name}: its callers lend the \
                         borrow for the call alone, since the error they see holds no borrow \
                         of it"
                    ),
                ),
                Leaves::Escape => Diagnostic::error(
                    Code::E0308,
                    span,
                    "this escapes with what the closure was given or lent, which whoever \
                     called the closure may have made for the call alone: an `escape`'s value \
                     holds only what the closure captured",
                ),
            };
            found.push(d);
        }
        for d in found {
            self.report(d);
        }
    }

    /// How the signature would permit a borrow of the parameter `local` in the result, for
    /// the message of one that does not.
    fn hint_from(&self, how: Leaves, local: Local) -> String {
        if how != Leaves::Result || self.closure {
            return String::new();
        }
        let name = self.body.locals[local.index()].name.clone();
        let name = name.unwrap_or_else(|| "it".to_string());
        if self.of_trait {
            format!(": the trait's method says so with `from {name}` after its result type")
        } else {
            format!(": say `from {name}` after the result type")
        }
    }
}

/// A call, for [`Checker::carried`].
struct Route<'a> {
    /// What the signature called permits.
    permits: &'a Permits,
    /// That the arguments after the first are passed as one tuple: a closure's.
    merged: bool,
}

/// How a value leaves a body.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Leaves {
    /// As its result.
    Result,
    /// As what it fails with.
    Error,
    /// As the value of an `escape`.
    Escape,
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

/// The locals live on entry to each block: used on some path from there before being defined
/// again. The drop of a local in `quiet` is no use of it.
/// What a statement or a terminator uses and defines, the drop of a local in `quiet` being no
/// use of it.
fn uses_defs_but(
    quiet: &HashSet<Local>,
    stmt: Option<&Statement>,
    term: Option<&Terminator>,
) -> (Vec<Local>, Option<Local>) {
    let (mut uses, def) = uses_defs(stmt, term);
    if let Some(Terminator::Drop { place, .. }) = term
        && place.projection.is_empty()
        && quiet.contains(&place.local)
    {
        uses.clear();
    }
    (uses, def)
}

fn live_at_entry(body: &Body, quiet: &HashSet<Local>) -> Vec<Locals> {
    let n = body.blocks.len();
    let succs: Vec<Vec<crate::BlockId>> = (body.blocks.iter())
        .map(|b| b.terminator.successors())
        .collect();
    // The blocks, each after those it goes on at where no loop stands in the way: what is
    // live comes back from a body's end, and a body's blocks are a long line, so a pass in
    // this order is the only one a body with no loop needs.
    let mut order = Vec::with_capacity(n);
    let mut seen = vec![false; n];
    for root in 0..n {
        if std::mem::replace(&mut seen[root], true) {
            continue;
        }
        let mut stack = vec![(root, 0)];
        while let Some((b, k)) = stack.pop() {
            match succs[b].get(k) {
                Some(s) => {
                    stack.push((b, k + 1));
                    if !std::mem::replace(&mut seen[s.index()], true) {
                        stack.push((s.index(), 0));
                    }
                }
                None => order.push(b),
            }
        }
    }
    let mut live_in = vec![Locals::default(); n];
    let mut changed = true;
    while changed {
        changed = false;
        for &b in &order {
            let block = &body.blocks[b];
            let mut live = Locals::default();
            for s in &succs[b] {
                live.join(&live_in[s.index()]);
            }
            let term = uses_defs_but(quiet, None, Some(&block.terminator));
            let steps =
                (block.statements.iter().rev()).map(|s| uses_defs_but(quiet, Some(s), None));
            for (uses, def) in [term].into_iter().chain(steps) {
                if let Some(d) = def {
                    live.remove(d);
                }
                uses.into_iter().for_each(|l| live.insert(l));
            }
            changed |= live_in[b].join(&live);
        }
    }
    live_in
}

/// A set of locals, a bit each.
#[derive(Clone, Default)]
struct Locals(Vec<u64>);

impl Locals {
    fn has(&self, l: Local) -> bool {
        (self.0.get(l.index() / 64)).is_some_and(|w| w >> (l.index() % 64) & 1 == 1)
    }

    fn insert(&mut self, l: Local) {
        if self.0.len() <= l.index() / 64 {
            self.0.resize(l.index() / 64 + 1, 0);
        }
        self.0[l.index() / 64] |= 1 << (l.index() % 64);
    }

    fn remove(&mut self, l: Local) {
        if let Some(w) = self.0.get_mut(l.index() / 64) {
            *w &= !(1 << (l.index() % 64));
        }
    }

    /// Those of `other` too; whether that is more.
    fn join(&mut self, other: &Locals) -> bool {
        if self.0.len() < other.0.len() {
            self.0.resize(other.0.len(), 0);
        }
        let mut more = false;
        for (mine, theirs) in self.0.iter_mut().zip(&other.0) {
            more |= *theirs & !*mine != 0;
            *mine |= *theirs;
        }
        more
    }

    fn iter(&self) -> impl Iterator<Item = Local> + '_ {
        (self.0.iter().enumerate()).flat_map(|(i, &w)| {
            (0..64)
                .filter(move |k| w >> k & 1 == 1)
                .map(move |k| Local((i * 64 + k) as u32))
        })
    }
}

/// For each point, the locals live on exit from it (used later on some path before being
/// defined again).
///
/// The drop of a local in `quiet` is no use of it: it reads none of the borrows the local
/// holds, so they need not last until then (`view.borrow.9`).
fn liveness(body: &Body, quiet: &HashSet<Local>) -> Vec<Vec<HashSet<Local>>> {
    let live_in = live_at_entry(body, quiet);
    let uses_defs = |stmt, term| uses_defs_but(quiet, stmt, term);
    let n = body.blocks.len();
    let mut out = Vec::with_capacity(n);
    for block in body.blocks.iter().take(n) {
        let mut points = vec![HashSet::new(); block.statements.len() + 1];
        let mut live: HashSet<Local> = block
            .terminator
            .successors()
            .iter()
            .flat_map(|s| live_in[s.index()].iter())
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
