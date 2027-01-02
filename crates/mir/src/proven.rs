//! Checks a body's own conditions prove (`specs/performance.md`: Checks and their elision): a
//! pass over an instance's body ([`crate::Mono::code`]), so every back end lowers what it
//! leaves. An `Assert` whose condition must hold wherever control reaches it is removed, with
//! the statement that computed its condition if nothing else reads that.
//!
//! [`elide`] follows what is known of the body's `int` values and its slices' lengths through
//! the blocks that are not cleanup code, as **facts** that hold on every path to a point:
//!
//! - a **term** is the integer at a place (an `int`, or a sized one of 64 bits at most, each
//!   between its type's bounds on the target), or the length of the slice a borrow at a place
//!   points to. The place is a local or a part of one reached by fields, variants and borrows. A
//!   term is **in memory** if its place is reached through a borrow or is in a local whose
//!   address is taken, and **the body's own** otherwise: only an assignment of the body's to
//!   its local changes that one;
//! - a fact is `x - y <= c` for two terms (or zero) and a constant, `x = y + c` for a term
//!   that is the body's own (it is then spoken of as `y + c` everywhere), or `x != c`;
//! - they come from an assignment (`a = b`, `a = b + 1` where that cannot wrap, a slice's
//!   length read, a borrow or a part of a slice of known length), from the side of a branch
//!   taken (`i < n` where it is true, `i >= n` where it is false), and from an `Assert` passed
//!   (an index in bounds, a sum that did not overflow, a `requires`);
//! - a write ends the facts of the terms it may change: an assignment, those of the place
//!   assigned and, through a borrow or to a local whose address is taken, every term in
//!   memory but another field of the same value, and but what the value written cannot hold
//!   (a number, or a struct of numbers, written through a borrow changes no length, and no
//!   integer of a type it has none of);
//!   a call, a drop or a `select`, every term in
//!   memory (the length of a slice is in its borrow, so one in a local of the body's own
//!   outlives a call). `x = x + c` that cannot wrap moves `x`'s facts by `c` instead;
//! - where paths meet, a fact both give is kept, with the weaker constant, so a loop's
//!   counter that starts at 0 and only grows is known not to be negative at its head. A fact
//!   that weakens each time around is dropped.
//!
//! A check is proven where the facts at it give its condition: an index `0 <= i < len`, a
//! part `0 <= a <= b <= len`, a divisor other than zero, a sum, difference or product whose
//! operands' ranges keep it in its type, or any other comparison of integers asserted. A
//! quotient and a remainder are within what their operands' ranges give, and a number as a
//! wider type is the number it was, as is one a conversion (`to`, or another where the
//! number is one of the type) gave. Nothing is followed through a raw pointer, and the pass
//! that finds the checks that cannot pass follows `int` alone. The body every instance
//! shares, which the MIR interpreter runs, keeps every check.
//!
//! One function of the prelude is known by what it does: a slice's `len`. A `for` over
//! `a..b` is known too, by what `Range`'s `next` gives ([`Known`]).
//!
//! A call left a call gives what its function ensures ([`ensured`]): each `ensures` the callee
//! checks before it returns, read from its body, is a fact where the call returns.
//!
//! A mark gives a refinement's predicate ([`crate::marks`]): where the builder saw a value
//! found to be of its refinement (its `new`'s result, a check of it passed, a pattern of it
//! matched), the predicate's code is in the body, and the `Assume` after it says its result
//! is true. So `Index::new(n)?` is known to be within `Index`'s bounds where it indexes an
//! array. A value of a refined type is followed as the `int` its base is, and nothing is
//! taken to hold of it for its type: a place of a refined type may hold what its predicate
//! does not hold of. The predicate's `bool` is handed on by the code put in for it, so a
//! `bool` copied says what the one it is a copy of does, of the facts `x != c` too.
//!
//! The same facts, asked whether they refute a check's condition, find the checks that cannot
//! pass ([`certain`]): a pass of its own over the body every instance shares, which reports
//! them as errors and removes nothing. What it adds here is behind [`Pass::asks`] and its own
//! [`Goal`], so the pass that removes checks follows what it did.

mod certain;
mod ensured;
mod facts;
mod places;

use moddil_cast::Fit;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use moddil_sema::{FnId, ItemTree, Ty};

use crate::{
    AggregateKind, BinOp, Body, Const, Local, Mono, Operand, Place, Projection, Rvalue, Statement,
    Terminator, TrapClass, UnOp,
};
use facts::{Flag, Given, Kind, Le, Lin, MAX, MIN, State, Term, Terms, ZERO};
use places::{Converts, Known, Places};

pub use certain::certain_checks;
pub(crate) use places::{Named, named};

/// How many times the facts at a block's start may weaken before one that weakens again is
/// dropped, and how many before none is kept there.
const WIDEN: u8 = 2;
const GIVE_UP: u8 = 12;
/// How many times at most the starts are made again of what the edges give, once the facts
/// have settled ([`Pass::run`]).
const AGAIN: usize = 4;

/// What the pass did to a body.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Elided {
    /// The checks it removed.
    pub removed: usize,
    /// The checks it left.
    pub kept: usize,
}

impl std::ops::AddAssign for Elided {
    fn add_assign(&mut self, other: Elided) {
        self.removed += other.removed;
        self.kept += other.kept;
    }
}

/// Removes the checks of `body`, an instance's, that its own conditions prove. In a debug
/// build of the compiler with `MODDIL_VERIFY_ELIDED` set they are kept instead, each with the
/// class [`TrapClass::Proven`]: a run then traps with it where the pass was wrong.
pub(crate) fn elide(mono: &Mono<'_>, body: &mut Body) -> Elided {
    let asserts = (body.blocks.iter().flat_map(|b| &b.statements))
        .filter(|s| matches!(s, Statement::Assert { .. }))
        .count();
    if asserts == 0 {
        return Elided::default();
    }
    let proven = Pass::new(mono, body, Goal::Remove(Removing::default())).run();
    let removed = proven.len();
    if verifying() {
        for &(b, at, _) in &proven {
            if let Statement::Assert { trap, .. } = &mut body.blocks[b].statements[at] {
                *trap = TrapClass::Proven;
            }
        }
    } else {
        remove(body, &proven);
    }
    Elided {
        removed,
        kept: asserts - removed,
    }
}

/// Why the pass left a check ([`Mono::checks_left`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// An index: nothing shows it is not negative (it is shown to be below the length).
    MayBeNegative,
    /// An index: nothing shows it is below the length (it is shown not to be negative).
    MayReachLength,
    /// An index: nothing bounds it on either side.
    Unbounded,
    /// A part of a slice: nothing shows `0 <= from <= to <= length`.
    Part,
    /// An overflow check: the operands' ranges do not keep the result an `int`.
    MayOverflow,
    /// A comparison of `int`s the conditions before it do not give.
    NotGiven,
    /// A condition the pass does not follow: of values that are not `int`s or lengths, or
    /// the result of a call.
    NotFollowed,
    /// It is in cleanup code, which the pass does not follow.
    Cleanup,
}

impl Why {
    /// The reason, as a clause after the check's place.
    #[must_use]
    pub fn text(self) -> &'static str {
        match self {
            Why::MayBeNegative => "nothing before it shows the index is not negative",
            Why::MayReachLength => "nothing before it shows the index is below the length",
            Why::Unbounded => "nothing before it bounds the index",
            Why::Part => "nothing before it shows the part is within the length",
            Why::MayOverflow => "nothing before it bounds the operands enough",
            Why::NotGiven => "no condition before it gives the comparison",
            Why::NotFollowed => {
                "its condition is not one of `int`s and lengths (another type's, or a call's result)"
            }
            Why::Cleanup => "it is in cleanup code, which is not followed",
        }
    }
}

/// A check the pass left in a body ([`Mono::checks_left`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Left {
    /// What fails if it does.
    pub class: TrapClass,
    /// Its source in the body's file: of a check in a callee put in, the call.
    pub range: moddil_syntax::TextRange,
    /// The callee it is from, if its code was put into the body (`crate::inline`).
    pub within: Option<String>,
    /// Why the pass left it.
    pub why: Why,
}

/// The checks of `body`, an instance's before any is removed, that the pass leaves, in the
/// order of its blocks, each with why.
pub(crate) fn left(mono: &Mono<'_>, body: &Body) -> Vec<Left> {
    let goal = Goal::Remove(Removing {
        kept: Some(Vec::new()),
        ..Removing::default()
    });
    let mut pass = Pass::new(mono, body, goal);
    let proven: BTreeSet<(usize, usize)> =
        pass.run().into_iter().map(|(b, at, _)| (b, at)).collect();
    let whys: HashMap<(usize, usize), Why> = (pass.goal.removing())
        .and_then(|r| r.kept.as_ref())
        .into_iter()
        .flatten()
        .map(|&(b, at, why)| ((b, at), why))
        .collect();
    let put_in = body.inlined_at();
    let mut left = Vec::new();
    for (b, block) in body.blocks.iter().enumerate() {
        for (at, s) in block.statements.iter().enumerate() {
            let Statement::Assert { trap, range, .. } = s else {
                continue;
            };
            if proven.contains(&(b, at)) {
                continue;
            }
            left.push(Left {
                class: *trap,
                range: *range,
                within: put_in[b].map(|k| body.inlined[k as usize].name.clone()),
                why: whys.get(&(b, at)).copied().unwrap_or(Why::Cleanup),
            });
        }
    }
    left
}

/// A check the pass removes from a body because of what a function it calls ensures, or of a
/// refinement's predicate where a value was found to be of it ([`Mono::checks_ensured`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ensured {
    /// What would fail if it did.
    pub class: TrapClass,
    /// Its source in the body's file: of a check in a callee put in, the call.
    pub range: moddil_syntax::TextRange,
    /// The callee it is from, if its code was put into the body (`crate::inline`).
    pub within: Option<String>,
    /// The clauses and the predicates without which it is not proven, each as `` `ensures
    /// result >= 0` of `abs` `` or `` `where self < 10` of `Index` ``: none if any one of
    /// several proves it.
    pub by: Vec<String>,
    /// Whether it needs a refinement's predicate: what the functions called ensure does not
    /// prove it alone.
    pub marked: bool,
}

/// How many clauses of a body's callees are each tried without, to say what it proves.
const CLAUSES: usize = 32;

/// What is tried without, to say what it proves: a clause of a callee, by its function and
/// its index among that one's, or a mark, by its block and index.
#[derive(Clone, Copy)]
enum Without {
    Clause(FnId, usize),
    Mark(usize, usize),
}

/// The checks of `body`, an instance's before any is removed, that are proven only with what
/// the functions it calls ensure ([`ensured`]) or with a refinement's predicate where a mark
/// says it holds ([`crate::marks`]), in the order of its blocks, each with the clauses and
/// the predicates it needs.
pub(crate) fn ensured(mono: &Mono<'_>, body: &Body) -> Vec<Ensured> {
    let run = |without: &[Without], no_clauses: bool, no_marks: bool| {
        let mut goal = Removing::default();
        for one in without {
            match *one {
                Without::Clause(func, k) => goal.noted.without.push((func, k)),
                Without::Mark(b, at) => goal.marks.without.push((b, at)),
            }
        }
        goal.noted.none = no_clauses;
        goal.marks.none = no_marks;
        let mut pass = Pass::new(mono, body, Goal::Remove(goal));
        let proven: BTreeSet<(usize, usize)> =
            pass.run().into_iter().map(|(b, at, _)| (b, at)).collect();
        (pass, proven)
    };
    let (pass, with) = run(&[], false, false);
    let Some(found) = pass.goal.removing() else {
        return Vec::new();
    };
    let clauses = (found.noted.used.iter()).map(|&(func, k)| Without::Clause(func, k));
    let marks = (found.marks.used.iter()).map(|&(b, at)| Without::Mark(b, at));
    let used: Vec<Without> = clauses.chain(marks).collect();
    if used.is_empty() {
        return Vec::new();
    }
    let (_, alone) = run(&[], true, true);
    // What the clauses prove with no mark read: the rest needs a mark.
    let unmarked = match (found.marks.used.is_empty(), found.noted.used.is_empty()) {
        (true, _) => with.clone(),
        (false, true) => alone.clone(),
        (false, false) => run(&[], false, true).1,
    };
    let mut by: BTreeMap<(usize, usize), Vec<String>> =
        with.difference(&alone).map(|&c| (c, Vec::new())).collect();
    let name = |one: Without| match one {
        Without::Clause(func, k) => pass.ensured_name(func, k),
        Without::Mark(b, at) => pass.mark_name(b, at),
    };
    for &one in used.iter().take(CLAUSES) {
        let (_, without) = run(&[one], false, false);
        let name = name(one);
        for check in with.difference(&without) {
            let by = by.entry(*check).or_default();
            if !by.contains(&name) {
                by.push(name.clone());
            }
        }
    }
    // A check that more than one proves alone (`Big`'s predicate and that of the `Pos` it is
    // of) is still proven without any one of them. For those: each is left out with the ones
    // before it while that keeps them all proven, and a check is named with what is then
    // left that it does not do without.
    let unnamed: Vec<(usize, usize)> = (by.iter())
        .filter(|(_, by)| by.is_empty())
        .map(|(c, _)| *c)
        .collect();
    if !unnamed.is_empty() {
        let (mut out, mut needed) = (Vec::new(), Vec::new());
        for &one in used.iter().take(CLAUSES) {
            out.push(one);
            let (_, proven) = run(&out, false, false);
            if !unnamed.iter().all(|c| proven.contains(c)) {
                out.pop();
                needed.push(one);
            }
        }
        for one in needed {
            out.push(one);
            let (_, proven) = run(&out, false, false);
            out.pop();
            let name = name(one);
            for check in unnamed.iter().filter(|c| !proven.contains(c)) {
                let by = by.entry(*check).or_default();
                if !by.contains(&name) {
                    by.push(name.clone());
                }
            }
        }
    }
    let put_in = body.inlined_at();
    (by.into_iter())
        .filter_map(|((b, at), by)| {
            let Statement::Assert { trap, range, .. } = &body.blocks[b].statements[at] else {
                return None;
            };
            Some(Ensured {
                class: *trap,
                range: *range,
                within: put_in[b].map(|k| body.inlined[k as usize].name.clone()),
                by,
                marked: !unmarked.contains(&(b, at)),
            })
        })
        .collect()
}

/// Whether the checks proven are kept, to be checked as the program runs: a debug build of
/// the compiler with `MODDIL_VERIFY_ELIDED` set. A mark is then checked too
/// ([`crate::Statement::Assume`]).
#[must_use]
pub fn verifying() -> bool {
    static SET: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    cfg!(debug_assertions) && *SET.get_or_init(|| moddil_env::VERIFY_ELIDED.is_set())
}

/// Takes the checks `proven` names out of `body`: each an `Assert` by its block and index,
/// with the index of the statement that computed its condition if that goes too.
fn remove(body: &mut Body, proven: &[(usize, usize, Option<usize>)]) {
    let mut gone: Vec<(usize, usize)> = (proven.iter())
        .flat_map(|&(b, assert, cond)| [Some((b, assert)), cond.map(|c| (b, c))])
        .flatten()
        .collect();
    gone.sort_unstable();
    gone.dedup();
    for (b, at) in gone.into_iter().rev() {
        let block = &mut body.blocks[b];
        block.statements.remove(at);
        block.spans.remove(at);
        block.nodes.remove(at);
    }
}

/// The products of the ends of two ranges, which every product of two values in them is
/// between: each the greatest or the least an `i128` holds where it would be past it (a
/// range past an `int`'s is facts that contradict each other, or a sum's that may overflow).
fn products((a0, a1): (i128, i128), (b0, b1): (i128, i128)) -> [i128; 4] {
    [
        a0.saturating_mul(b0),
        a0.saturating_mul(b1),
        a1.saturating_mul(b0),
        a1.saturating_mul(b1),
    ]
}

/// What a `bool` local was last assigned, in the block being followed: a condition the facts
/// can decide, or that deciding a branch or passing an `Assert` adds to them.
#[derive(Clone, Debug)]
enum Cond {
    /// `a op b`, of `int`s.
    Compare(BinOp, Lin, Lin),
    /// An index is in bounds of a slice or array of this length.
    InBounds(Lin, Lin),
    /// `from..to` is a part of one of this length.
    SpanOk(Lin, Lin, Lin),
    /// `a op b` overflows, of `int`s: each a term and a constant, if it is one the facts
    /// speak of.
    Overflows(BinOp, Option<Lin>, Option<Lin>, (i128, i128)),
    /// The enum in this local, the result of a `Range`'s `next`, holds this variant.
    Variant(Local, i64),
}

impl Cond {
    /// Whether it names a term `dead` does.
    fn names(&self, dead: &dyn Fn(Term) -> bool) -> bool {
        let lin = |l: &Lin| dead(l.term);
        match self {
            Cond::Compare(_, a, b) | Cond::InBounds(a, b) => lin(a) || lin(b),
            Cond::SpanOk(a, b, c) => lin(a) || lin(b) || lin(c),
            Cond::Overflows(_, a, b, _) => a.iter().chain(b).any(lin),
            Cond::Variant(..) => false,
        }
    }
}

/// What is known within a block alone: each `bool` local's condition with the statement that
/// computed it, the `int` locals that hold an enum's discriminant, and the locals that hold
/// a `&mut` borrow of a local.
#[derive(Default)]
struct InBlock {
    conds: HashMap<Local, (Cond, usize)>,
    discriminants: HashMap<Local, Local>,
    borrows: HashMap<Local, Local>,
    /// The locals that hold a borrow of a place that stays where it is while its local is
    /// not written ([`Places::stays`]).
    points: HashMap<Local, Place>,
    /// The `bool` locals assigned a constant.
    bools: HashMap<Local, bool>,
}

impl InBlock {
    /// A write of `local`, and the end of the facts of the terms `dead` names.
    fn forget(&mut self, local: Option<Local>, dead: &dyn Fn(Term) -> bool) {
        self.conds
            .retain(|&l, (c, _)| Some(l) != local && !c.names(dead));
        if let Some(local) = local {
            self.conds
                .retain(|_, (c, _)| !matches!(c, Cond::Variant(of, _) if *of == local));
            self.discriminants
                .retain(|&l, of| l != local && *of != local);
            self.borrows.retain(|&l, of| l != local && *of != local);
            self.points.retain(|&l, of| l != local && of.local != local);
            self.bools.remove(&local);
        }
    }
}

/// What the pass is for, with what it keeps for that.
enum Goal<'db> {
    /// To find the checks to remove.
    Remove(Removing<'db>),
    /// To report the checks that cannot pass ([`certain`]).
    Report(certain::Report<'db>),
    /// To read a callee's conditions, for the one that reports.
    Read(certain::Reading),
    /// To read what a function ensures ([`ensured`]), for the one that removes.
    Ensure(ensured::Ensuring),
}

impl<'db> Goal<'db> {
    fn removing(&self) -> Option<&Removing<'db>> {
        match self {
            Goal::Remove(r) => Some(r),
            _ => None,
        }
    }

    fn report(&self) -> Option<&certain::Report<'db>> {
        match self {
            Goal::Report(r) => Some(r),
            _ => None,
        }
    }

    fn report_mut(&mut self) -> Option<&mut certain::Report<'db>> {
        match self {
            Goal::Report(r) => Some(r),
            _ => None,
        }
    }

    fn ensuring(&self) -> Option<&ensured::Ensuring> {
        match self {
            Goal::Ensure(e) => Some(e),
            _ => None,
        }
    }
}

/// What the pass that removes checks keeps.
#[derive(Default)]
struct Removing<'db> {
    /// Why each check not proven is not, if that is asked ([`left`]): each by its block and
    /// index, as the block was last followed.
    kept: Option<Vec<(usize, usize, Why)>>,
    /// The clauses noted at the body's calls.
    noted: ensured::Noted<'db>,
    /// The marks read, and those that are not, to find what each one proves.
    marks: Marks,
}

/// What the pass keeps of the marks of a body ([`crate::marks`]).
#[derive(Default)]
struct Marks {
    /// The marks read, each by its block and index.
    used: BTreeSet<(usize, usize)>,
    /// The marks that are not read, and whether none is ([`ensured`]).
    without: Vec<(usize, usize)>,
    none: bool,
}

/// The pass over one body.
struct Pass<'a, 'db> {
    mono: &'a Mono<'db>,
    items: &'db ItemTree,
    body: &'a Body,
    places: Places<'a, 'db>,
    terms: Terms,
    goal: Goal<'db>,
}

impl<'a, 'db> Pass<'a, 'db> {
    fn new(mono: &'a Mono<'db>, body: &'a Body, goal: Goal<'db>) -> Self {
        let removes = matches!(goal, Goal::Remove(_));
        Pass::over(Places::new(mono, body, removes), goal)
    }

    /// The pass over the body `places` are of.
    fn over(places: Places<'a, 'db>, goal: Goal<'db>) -> Self {
        Pass {
            mono: places.mono(),
            items: places.mono().items(),
            body: places.body(),
            places,
            terms: Terms::new(),
            goal,
        }
    }

    /// What was found so far was of facts that had not settled: it is found again.
    fn forget_found(&mut self) {
        match &mut self.goal {
            Goal::Remove(r) => r.kept.iter_mut().for_each(Vec::clear),
            Goal::Report(r) => r.forget(),
            Goal::Ensure(e) => e.forget(),
            Goal::Read(_) => {}
        }
    }

    /// The check at index `at` of block `b` is not proven, for the reason `why` gives.
    fn keep(&mut self, b: usize, at: usize, why: impl FnOnce(&Self) -> Why) {
        if !(self.goal.removing()).is_some_and(|r| r.kept.is_some()) {
            return;
        }
        let why = why(self);
        if let Goal::Remove(r) = &mut self.goal {
            (r.kept.iter_mut()).for_each(|kept| kept.push((b, at, why)));
        }
    }

    /// Whether a write to `w` may change `t`.
    fn changes(&self, w: &Place, t: Term) -> bool {
        self.places.changes(&self.terms, w, t)
    }

    /// The term of `place`, of kind `kind`, if the place holds such a value.
    fn term(&mut self, kind: Kind, place: &Place) -> Option<Term> {
        if let Some(known) = self.terms.known(kind, place) {
            return known;
        }
        let found = self.places.storage(place).and_then(|(ty, memory)| {
            let bounds = match (&ty, kind) {
                (_, Kind::Int) => self.places.bounds(&ty),
                (Ty::Buf(_), Kind::BufLen) => Some((MIN, MAX)),
                (Ty::Ref(_, t), Kind::Len) if matches!(**t, Ty::Slice(_)) => Some((0, MAX)),
                _ => None,
            };
            bounds.map(|(least, greatest)| (memory, least, greatest))
        });
        self.terms.add(kind, place, found)
    }

    /// The integer an operand gives, as the facts speak of it.
    fn lin(&mut self, st: &State, o: &Operand) -> Option<Lin> {
        match o {
            Operand::Const(Const::Int(c)) => Some(Lin::constant(i128::from(*c))),
            // A sized integer's bits, two's complement for a signed one.
            Operand::Const(Const::Num(n, bits)) => {
                self.places.bounds(&Ty::Num(*n))?;
                let width = n.bits();
                let value = (*bits & (u128::MAX >> (128 - width))).cast_signed();
                let negative = n.is_signed() && value >> (width - 1) != 0;
                Some(Lin::constant(if negative {
                    value - (1i128 << width)
                } else {
                    value
                }))
            }
            Operand::Const(_) => None,
            Operand::Copy(p) | Operand::Move(p) => self.term(Kind::Int, p).map(|t| st.canon(t)),
        }
    }

    /// The `int` in a local.
    fn local_lin(&mut self, st: &State, l: Local) -> Option<Lin> {
        self.lin(st, &Operand::Copy(Place::local(l)))
    }

    /// The length of the slice or array at `place`.
    fn len_of(&mut self, st: &State, place: &Place) -> Option<Lin> {
        if let Ty::Array(_, n) = self.body.place_ty(self.items, place) {
            return match *n {
                Ty::Len(n) => Some(Lin::constant(i128::from(n))),
                _ => None,
            };
        }
        let (last, before) = place.projection.split_last()?;
        match last {
            Projection::Deref => {
                let borrow = Place {
                    local: place.local,
                    projection: before.to_vec(),
                };
                self.term(Kind::Len, &borrow).map(|t| st.canon(t))
            }
            // A part was checked to be one where it was taken: `0 <= from <= to`.
            Projection::Subslice(from, to) => {
                let (from, to) = (self.local_lin(st, *from)?, self.local_lin(st, *to)?);
                if from.term == to.term {
                    Some(Lin::constant(to.add - from.add))
                } else if from.term == ZERO {
                    Some(to.plus(-from.add))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// `a + b` or `a - b` as a term and a constant, where the facts say it does not wrap.
    fn sum(&mut self, st: &State, op: BinOp, a: &Operand, b: &Operand) -> Option<Lin> {
        let (lo, hi) = self
            .places
            .bounds_of(a)
            .or_else(|| self.places.bounds_of(b))?;
        let (a, b) = (self.lin(st, a)?, self.lin(st, b)?);
        let sum = match op {
            BinOp::Add if b.term == ZERO => a.plus(b.add),
            BinOp::Add if a.term == ZERO => b.plus(a.add),
            BinOp::Sub if b.term == ZERO => a.plus(-b.add),
            BinOp::Sub if a.term == b.term => Lin::constant(a.add - b.add),
            _ => return None,
        };
        let (least, greatest) = st.range(&self.terms, sum);
        (lo <= least && greatest <= hi).then_some(sum)
    }

    /// The range of an integer operand: `all`, its type's, for one the facts do not speak of.
    fn range(&mut self, st: &State, o: &Option<Lin>, all: (i128, i128)) -> (i128, i128) {
        match o {
            Some(l) => st.range(&self.terms, *l),
            None => all,
        }
    }

    /// A write to `w`: the end of the facts of what it may change, but `keep`.
    fn write(&self, st: &mut State, here: &mut InBlock, w: &Place, keep: Option<Term>) {
        let dead = |t: Term| Some(t) != keep && self.changes(w, t);
        st.forget(&dead);
        st.forget_local(w.local);
        here.forget(Some(w.local), &dead);
    }

    /// A write of anything in memory: by a call, a drop or a `select`.
    fn clobber(&self, st: &mut State, here: &mut InBlock) {
        let dead = |t: Term| self.terms.of(t).memory;
        st.forget(&dead);
        here.forget(None, &dead);
    }

    /// The value at `to` is now the one at `from`: what is known of the parts of `from` is
    /// known of those of `to`, both the body's own.
    fn copy(&mut self, st: &mut State, from: &Place, to: &Place) {
        for t in st.terms() {
            let d = self.terms.of(t);
            if d.memory
                || d.place.local != from.local
                || !d.place.projection.starts_with(&from.projection)
            {
                continue;
            }
            let mut place = to.clone();
            place
                .projection
                .extend_from_slice(&d.place.projection[from.projection.len()..]);
            let (kind, value) = (d.kind, st.canon(t));
            if let Some(new) = self.term(kind, &place)
                && (!self.terms.of(new).memory || (self.asks() && !self.changes(to, value.term)))
            {
                st.define(&self.terms, new, value);
            }
        }
    }

    /// The enum at the local `to` is now the one at the local `from`: the variants that one
    /// may hold, with what holds where it holds each, of the fields of `to` for those of
    /// `from`.
    fn copy_cases(&mut self, st: &mut State, from: Local, to: Local) {
        let Some(cases) = st.cases(from).cloned() else {
            return;
        };
        // A term of `from` as the one of `to`, the way the facts speak of that one.
        let renamed = |pass: &mut Self, st: &State, t: Term| {
            let same = Lin { term: t, add: 0 };
            if t == ZERO {
                return Some(same);
            }
            let d = pass.terms.of(t);
            if d.place.local != from {
                return Some(same);
            }
            let (kind, mut place) = (d.kind, d.place.clone());
            place.local = to;
            pass.term(kind, &place)
                .filter(|new| !pass.terms.of(*new).memory)
                .map(|new| st.canon(new))
        };
        let cases = (cases.into_iter())
            .map(|(v, facts)| {
                let facts = (facts.into_iter())
                    .filter_map(|(x, y, c)| {
                        let (x, y) = (renamed(self, st, x)?, renamed(self, st, y)?);
                        (x.term != y.term).then_some((x.term, y.term, c - x.add + y.add))
                    })
                    .collect();
                (v, facts)
            })
            .collect();
        st.note_cases(to, cases);
    }

    /// `to = value`.
    fn assign(&mut self, st: &mut State, here: &mut InBlock, at: usize, to: &Place, r: &Rvalue) {
        // What the value is, by the facts before the write.
        enum Value {
            Int(Lin),
            Slice(Lin),
            Parts(Place),
            /// The fields' values, each at its place of `to`, and the variant of an enum.
            Fields(Vec<(Place, Option<Lin>, Kind)>, Option<u32>),
            Cond(Cond),
            Bool(bool),
            Discriminant(Local),
            Borrow(Local),
            /// A borrow of this place, which stays where it is.
            Points(Place),
            /// A `bool` local's value, with what holds where it is true and where it is
            /// false.
            Flagged(Flag, Vec<(Term, i128)>),
            /// An integer between two constants.
            Between(i128, i128),
            Unknown,
        }
        let value = match r {
            Rvalue::Use(Operand::Const(Const::Int(c))) => Value::Int(Lin::constant(i128::from(*c))),
            Rvalue::Use(Operand::Const(Const::Bool(v))) => Value::Bool(*v),
            Rvalue::Use(Operand::Copy(p) | Operand::Move(p))
                if self.asks() && p.projection.is_empty() && here.bools.contains_key(&p.local) =>
            {
                Value::Bool(here.bools[&p.local])
            }
            // A `bool` whose flag says what holds by it: the copy says the same. (The pass
            // that removes checks alone follows it, for the condition of a mark, which the
            // code of its predicate hands on: `crate::marks`.)
            Rvalue::Use(Operand::Copy(p) | Operand::Move(p))
                if self.removes() && p.projection.is_empty() && st.flag(p.local).is_some() =>
            {
                let flag = st.flag(p.local).cloned();
                flag.map_or(Value::Unknown, |flag| {
                    Value::Flagged(flag, st.unequal_by(p.local))
                })
            }
            Rvalue::Use(Operand::Copy(p) | Operand::Move(p)) => {
                let p = &self.lent(here, p);
                if let Some(t) = self.term(Kind::Int, p) {
                    Value::Int(st.canon(t))
                } else if let Some(t) = self.term(Kind::Len, p) {
                    Value::Slice(st.canon(t))
                } else if matches!(self.places.storage(p), Some((_, false))) {
                    Value::Parts(p.clone())
                } else {
                    Value::Unknown
                }
            }
            Rvalue::Binary(op @ (BinOp::Add | BinOp::Sub), a, b) => {
                self.sum(st, *op, a, b).map_or(Value::Unknown, Value::Int)
            }
            // A quotient is no further from zero than what is divided, and a remainder
            // nearer to it than the divisor: of what is not negative by what is positive,
            // neither is negative, however the two round.
            Rvalue::Binary(op @ (BinOp::Div | BinOp::Rem), a, b) if self.removes() => {
                match self.places.bounds_of(a).zip(self.places.bounds_of(b)) {
                    Some((all, same)) if all == same => {
                        let (a, b) = (self.lin(st, a), self.lin(st, b));
                        let ((a0, a1), (b0, b1)) =
                            (self.range(st, &a, all), self.range(st, &b, all));
                        let most = if *op == BinOp::Div {
                            a0.abs().max(a1.abs())
                        } else {
                            b0.abs().max(b1.abs()) - 1
                        };
                        if a0 >= 0 && b0 > 0 {
                            let most = if *op == BinOp::Div {
                                a1 / b0
                            } else {
                                most.min(a1)
                            };
                            Value::Between(0, most)
                        } else {
                            Value::Between(-most, most)
                        }
                    }
                    _ => Value::Unknown,
                }
            }
            // A number as a wider type is the number it was.
            Rvalue::Widen(a, to) if self.removes() && self.places.bounds(to).is_some() => {
                self.lin(st, a).map_or(Value::Unknown, Value::Int)
            }
            Rvalue::Binary(
                op @ (BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge),
                a,
                b,
            ) => {
                let of = |o: &Operand| match o {
                    Operand::Copy(p) if p.projection.is_empty() => {
                        here.discriminants.get(&p.local).copied()
                    }
                    _ => None,
                };
                match (of(a), b, self.lin(st, a), self.lin(st, b)) {
                    (Some(of), Operand::Const(Const::Int(v)), ..) if *op == BinOp::Eq => {
                        Value::Cond(Cond::Variant(of, *v))
                    }
                    (_, _, Some(a), Some(b)) => Value::Cond(Cond::Compare(*op, a, b)),
                    _ => Value::Unknown,
                }
            }
            Rvalue::Unary(UnOp::Not, Operand::Copy(p)) if p.projection.is_empty() => {
                match here.conds.get(&p.local) {
                    Some((Cond::Compare(op, a, b), _)) => {
                        Value::Cond(Cond::Compare(negated(*op), *a, *b))
                    }
                    _ => Value::Unknown,
                }
            }
            Rvalue::Overflows(op, a, b) => {
                match (self.places.bounds_of(a), self.places.bounds_of(b)) {
                    (Some(all), Some(same)) if all == same => {
                        Value::Cond(Cond::Overflows(*op, self.lin(st, a), self.lin(st, b), all))
                    }
                    _ => Value::Unknown,
                }
            }
            Rvalue::InBounds(i, p) => match (self.lin(st, i), self.len_of(st, p)) {
                (Some(i), Some(len)) => Value::Cond(Cond::InBounds(i, len)),
                _ => Value::Unknown,
            },
            Rvalue::SpanOk(a, b, p) => {
                match (self.lin(st, a), self.lin(st, b), self.len_of(st, p)) {
                    (Some(a), Some(b), Some(len)) => Value::Cond(Cond::SpanOk(a, b, len)),
                    _ => Value::Unknown,
                }
            }
            Rvalue::Len(p) => self.len_of(st, p).map_or(Value::Unknown, Value::Int),
            Rvalue::Ref(mutable, p) => match self.len_of(st, p) {
                Some(len) => Value::Slice(len),
                None if *mutable && p.projection.is_empty() => Value::Borrow(p.local),
                None if self.places.stays(p) => Value::Points(p.clone()),
                None => Value::Unknown,
            },
            Rvalue::ConstArg(Ty::Len(n)) => Value::Int(Lin::constant(i128::from(*n))),
            Rvalue::Discriminant(p) if p.projection.is_empty() => Value::Discriminant(p.local),
            // A tuple's or a struct's fields, or those of an enum's variant.
            Rvalue::Aggregate(
                kind @ (AggregateKind::Tuple | AggregateKind::Adt { .. }),
                fields,
            ) => {
                let variant = match kind {
                    AggregateKind::Adt { adt, variant, .. } if self.items.adts[*adt].is_enum => {
                        Some(*variant)
                    }
                    _ => None,
                };
                let of = variant.map_or_else(|| to.clone(), |v| to.downcast(v));
                Value::Fields(
                    (fields.iter().enumerate())
                        .filter_map(|(i, o)| {
                            let place = of.field(i.fit::<u32>());
                            match o {
                                Operand::Copy(p) | Operand::Move(p)
                                    if self.term(Kind::Int, p).is_none() =>
                                {
                                    let len = self.term(Kind::Len, p)?;
                                    Some((place, Some(st.canon(len)), Kind::Len))
                                }
                                o => Some((place, self.lin(st, o), Kind::Int)),
                            }
                        })
                        .collect(),
                    variant,
                )
            }
            _ => Value::Unknown,
        };
        // `x = x + c`: what is known of `x` moves with it.
        if let Value::Int(l) = &value
            && let Some(t) = self.term(Kind::Int, to)
            && l.term == t
        {
            self.write(st, here, to, Some(t));
            st.moved(t, l.add);
            here.forget(None, &|x| x == t);
            return;
        }
        self.write(st, here, to, None);
        let whole = to.projection.is_empty() && !self.places.taken(to.local);
        match value {
            Value::Int(l) if !self.changes(to, l.term) => {
                if let Some(t) = self.term(Kind::Int, to) {
                    st.define(&self.terms, t, l);
                }
            }
            Value::Slice(l) if !self.changes(to, l.term) => {
                if let Some(t) = self.term(Kind::Len, to) {
                    st.define(&self.terms, t, l);
                }
            }
            Value::Parts(from) if from.local != to.local => {
                // One that asks more follows a copy into memory too, as it does an `int`'s.
                let own = matches!(self.places.storage(to), Some((_, false)));
                if own || (self.asks() && self.places.storage(to).is_some()) {
                    self.copy(st, &from, to);
                    if whole && from.projection.is_empty() {
                        self.copy_cases(st, from.local, to.local);
                    }
                }
            }
            Value::Fields(fields, variant) => {
                for (place, value, kind) in fields {
                    if let Some(l) = value
                        && !self.changes(to, l.term)
                        && let Some(t) = self.term(kind, &place)
                    {
                        st.define(&self.terms, t, l);
                    }
                }
                // It holds this variant, and no other.
                if let Some(v) = variant
                    && whole
                {
                    st.note_cases(to.local, vec![(v, Vec::new())]);
                }
            }
            Value::Between(least, greatest) => {
                if let Some(t) = self.term(Kind::Int, to) {
                    let t = Lin { term: t, add: 0 };
                    st.note_lin_le(&self.terms, t, Lin::constant(greatest));
                    st.note_lin_le(&self.terms, Lin::constant(least), t);
                }
            }
            Value::Points(of) if whole && of.local != to.local => {
                here.points.insert(to.local, of);
            }
            Value::Cond(c) if whole && !c.names(&|t| self.changes(to, t)) => {
                if !matches!(c, Cond::Variant(..)) {
                    let flag = Flag {
                        yes: Some(self.adds(&c, true)),
                        no: Some(self.adds(&c, false)),
                    };
                    self.flag(st, to.local, flag);
                    self.differ(st, to.local, &c);
                }
                here.conds.insert(to.local, (c, at));
            }
            Value::Flagged(flag, differs) if whole => {
                self.flag(st, to.local, flag);
                st.note_unequal_by(to.local, differs);
            }
            Value::Bool(v) if whole && !self.places.is_drop_flag(to.local) => {
                here.bools.insert(to.local, v);
                let flag = Flag {
                    yes: v.then(Vec::new),
                    no: (!v).then(Vec::new),
                };
                self.flag(st, to.local, flag);
            }
            Value::Discriminant(of) if whole && of != to.local => {
                here.discriminants.insert(to.local, of);
            }
            Value::Borrow(of) if whole && of != to.local => {
                here.borrows.insert(to.local, of);
            }
            _ => {}
        }
    }

    /// What `cond` being `holds` adds, as facts.
    fn adds(&mut self, cond: &Cond, holds: bool) -> Vec<Le> {
        let mut st = State::default();
        self.assume(&mut st, cond, holds);
        st.first()
    }

    /// Notes the facts `x != c` that `cond` being true adds, for the `bool` local `local` it
    /// was assigned to, if that has a flag.
    fn differ(&mut self, st: &mut State, local: Local, cond: &Cond) {
        if !self.removes() || st.flag(local).is_none() {
            return;
        }
        let mut adds = State::default();
        self.assume(&mut adds, cond, true);
        st.note_unequal_by(local, adds.unequal());
    }

    /// Whether this is the pass that removes checks (or says which it would, and why), and
    /// not one that asks more of a body or reads what a function ensures ([`Pass::asks`]):
    /// it alone reads the marks ([`crate::marks`]), and what it follows for them.
    fn removes(&self) -> bool {
        matches!(self.goal, Goal::Remove(_))
    }

    /// A mark at index `at` of block `b`: `cond` is true here.
    fn marked(&mut self, b: usize, at: usize, st: &mut State, here: &InBlock, cond: &Operand) {
        match &mut self.goal {
            Goal::Report(_) => {
                self.marked_unread(st, cond);
                return;
            }
            Goal::Remove(r) if !(r.marks.none || r.marks.without.contains(&(b, at))) => {
                r.marks.used.insert((b, at));
            }
            _ => return,
        }
        match (Self::cond(here, cond), cond) {
            (Some((_, cond, _)), _) => self.assume(st, &cond, true),
            (None, Operand::Copy(p) | Operand::Move(p)) if p.projection.is_empty() => {
                st.decided(&self.terms, p.local, true);
            }
            _ => {}
        }
    }

    /// A mark whose `Assume` reads `cond`, in the pass that reports the checks that cannot
    /// pass, which does not read a predicate: the value marked is one the predicate holds
    /// of, so if the facts speak of it they may contradict that, and control then never
    /// comes here (`let y = 100; match y { q: Low => a[y], … }`, of `Low` below 5). Nothing
    /// is reported from such a point (`contract.certain.1`), as in a branch the facts
    /// decide; a value they say nothing of may be one of the refinement's.
    fn marked_unread(&self, st: &mut State, cond: &Operand) {
        let (Operand::Copy(read) | Operand::Move(read)) = cond else {
            st.end();
            return;
        };
        // The place the mark's call was given a borrow of.
        let marked = self.body.blocks.iter().find_map(|block| {
            let Terminator::Call { dest, args, .. } = &block.terminator else {
                return None;
            };
            let [Operand::Move(given)] = &args[..] else {
                return None;
            };
            if dest != read {
                return None;
            }
            block.statements.iter().rev().find_map(|s| match s {
                Statement::Assign(to, Rvalue::Ref(false, of)) if to == given => Some(of),
                _ => None,
            })
        });
        let known = match marked {
            Some(of) => (self.terms.all()).any(|t| self.changes(of, t) && st.speaks_of(t)),
            None => true,
        };
        if known {
            st.end();
        }
    }

    /// The mark at index `at` of block `b`, as a message names it: `` `where self < 10` of
    /// `Index` ``.
    fn mark_name(&self, b: usize, at: usize) -> String {
        let Statement::Assume { ty, .. } = &self.body.blocks[b].statements[at] else {
            return "a refinement's predicate".to_string();
        };
        let clause = match ty {
            Ty::Refined(k, ..) => (self.items.types[*k].refinement.as_ref())
                .map(|r| r.clause.split_whitespace().collect::<Vec<_>>().join(" ")),
            _ => None,
        };
        match clause {
            Some(clause) if clause.len() <= 80 => format!("`where {clause}` of `{ty}`"),
            _ => format!("the predicate of `{ty}`"),
        }
    }

    /// Notes what holds where the `bool` local `local` is true and where it is false, if a
    /// later block may branch on it.
    fn flag(&self, st: &mut State, local: Local, flag: Flag) {
        if self.places.named(local) == Named::Widely {
            st.note_flag(local, flag);
        }
    }

    /// Notes that `cond` is `holds`: the side of a branch taken, or an `Assert` passed.
    fn assume(&mut self, st: &mut State, cond: &Cond, holds: bool) {
        let terms = &self.terms;
        let zero = Lin::constant(0);
        match (cond, holds) {
            (Cond::Compare(op, a, b), true) => st.assume(terms, *op, *a, *b),
            (Cond::Compare(op, a, b), false) => st.assume(terms, negated(*op), *a, *b),
            (Cond::InBounds(i, len), true) => {
                st.note_lin_le(terms, zero, *i);
                st.note_lin_le(terms, i.plus(1), *len);
            }
            (Cond::SpanOk(a, b, len), true) => {
                st.note_lin_le(terms, zero, *a);
                st.note_lin_le(terms, *a, *b);
                st.note_lin_le(terms, *b, *len);
            }
            // A sum with a constant that did not overflow bounds the other operand.
            (Cond::Overflows(op @ (BinOp::Add | BinOp::Sub), a, b, (lo, hi)), false) => {
                let (x, c) = match (op, a, b) {
                    (_, Some(x), Some(c)) if c.term == ZERO => {
                        (*x, if *op == BinOp::Add { c.add } else { -c.add })
                    }
                    (BinOp::Add, Some(c), Some(x)) if c.term == ZERO => (*x, c.add),
                    _ => return,
                };
                st.note_lin_le(terms, x.plus(c), Lin::constant(*hi));
                st.note_lin_le(terms, Lin::constant(*lo), x.plus(c));
            }
            (Cond::Variant(of, v), holds) => {
                st.note_variant(&self.terms, *of, *v, holds);
                let Some(some) = self.places.some().filter(|&s| holds && i64::from(s) == *v) else {
                    return;
                };
                let Some(given) = st.take_given(*of) else {
                    return;
                };
                let place = Place::local(*of).downcast(some).field(0);
                let Some(x) = self.term(Kind::Int, &place) else {
                    return;
                };
                let x = Lin { term: x, add: 0 };
                for l in given.least {
                    st.note_lin_le(&self.terms, l, x);
                }
                if let Some(end) = given.below {
                    st.note_lin_le(&self.terms, x.plus(1), end);
                }
            }
            _ => {}
        }
    }

    /// Whether the facts give that `cond` is `holds`.
    fn proven(&mut self, st: &State, cond: &Cond, holds: bool) -> bool {
        let zero = Lin::constant(0);
        match (cond, holds) {
            (Cond::Compare(op, a, b), true) => st.holds(&self.terms, *op, *a, *b),
            (Cond::Compare(op, a, b), false) => st.holds(&self.terms, negated(*op), *a, *b),
            (Cond::InBounds(i, len), true) => {
                st.le(&self.terms, zero, *i) && st.le(&self.terms, i.plus(1), *len)
            }
            (Cond::SpanOk(a, b, len), true) => {
                st.le(&self.terms, zero, *a)
                    && st.le(&self.terms, *a, *b)
                    && st.le(&self.terms, *b, *len)
            }
            (Cond::Overflows(op, a, b, all), false) => {
                let (lo, hi) = *all;
                let ((a0, a1), (b0, b1)) = (self.range(st, a, *all), self.range(st, b, *all));
                // Facts that contradict each other give no range (the least above the
                // greatest): nothing is proven from them.
                if a0 > a1 || b0 > b1 {
                    return false;
                }
                let fits = |x: i128| (lo..=hi).contains(&x);
                match op {
                    BinOp::Add => fits(a0.saturating_add(b0)) && fits(a1.saturating_add(b1)),
                    BinOp::Sub => fits(a0.saturating_sub(b1)) && fits(a1.saturating_sub(b0)),
                    // A product of two `u64`s may be more than an `i128` holds.
                    BinOp::Mul => products((a0, a1), (b0, b1)).into_iter().all(fits),
                    // The least value by -1 alone, which an unsigned type has none of.
                    BinOp::Div => lo >= 0 || a0 > lo || b0 > -1 || b1 < -1,
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// Why `cond`, which the facts `st` do not prove, is not proven.
    fn why_not(&self, st: &State, cond: &Cond) -> Why {
        let zero = Lin::constant(0);
        match cond {
            Cond::InBounds(i, len) => {
                match (
                    st.le(&self.terms, zero, *i),
                    st.le(&self.terms, i.plus(1), *len),
                ) {
                    (false, true) => Why::MayBeNegative,
                    (true, false) => Why::MayReachLength,
                    _ => Why::Unbounded,
                }
            }
            Cond::SpanOk(..) => Why::Part,
            Cond::Overflows(..) => Why::MayOverflow,
            Cond::Compare(..) | Cond::Variant(..) => Why::NotGiven,
        }
    }

    /// The condition in an operand, if it is a `bool` local's whose condition is known.
    fn cond(here: &InBlock, o: &Operand) -> Option<(Local, Cond, usize)> {
        match o {
            Operand::Copy(p) | Operand::Move(p) if p.projection.is_empty() => here
                .conds
                .get(&p.local)
                .map(|(c, at)| (p.local, c.clone(), *at)),
            _ => None,
        }
    }

    /// Follows block `b` from the facts `st` at its start: gives `leave` the facts at the
    /// start of each block it goes to, and `proven` each `Assert` they prove.
    fn block(
        &mut self,
        b: usize,
        mut st: State,
        leave: &mut dyn FnMut(usize, State),
        proven: &mut Vec<(usize, usize, Option<usize>)>,
    ) {
        let block = &self.body.blocks[b];
        let mut here = InBlock::default();
        for (at, s) in block.statements.iter().enumerate() {
            match s {
                Statement::Assign(to, r) if self.names_result(to, r) => {
                    self.write(&mut st, &mut here, to, None);
                }
                Statement::Assign(to, r) => {
                    self.wrote(to);
                    self.assign(&mut st, &mut here, at, to, r);
                    self.kept_on_entry(&mut st, b, at, to);
                }
                Statement::Assert {
                    cond,
                    expected,
                    trap,
                    range,
                    ..
                } => {
                    self.asserted(*trap);
                    let check = (*trap, *expected, *range);
                    let Some((local, cond, computed)) = Self::cond(&here, cond) else {
                        self.ensured_by(&st, (b, at), Err(cond), check);
                        self.never(b, &mut st, &here, cond, *expected, (*trap, *range));
                        if let Operand::Copy(p) | Operand::Move(p) = cond
                            && p.projection.is_empty()
                        {
                            st.decided(&self.terms, p.local, *expected);
                        }
                        self.keep(b, at, |_| Why::NotFollowed);
                        continue;
                    };
                    self.read(&st, &cond, *trap, *range);
                    self.ensured_by(&st, (b, at), Ok(&cond), check);
                    if self.proven(&st, &cond, *expected) {
                        // The statement that computed the condition goes too, if only the
                        // `Assert` read it.
                        let alone = self.places.named(local) == Named::In(b, 2);
                        proven.push((b, at, alone.then_some(computed)));
                        self.both(b, &mut st, &cond, *expected, (*trap, *range));
                    } else {
                        let check = (*trap, *range, &block.statements[computed]);
                        self.cannot_pass(b, &mut st, &cond, *expected, check);
                        self.keep(b, at, |pass| pass.why_not(&st, &cond));
                        self.assume(&mut st, &cond, *expected);
                    }
                }
                Statement::Assume { cond, .. } => self.marked(b, at, &mut st, &here, cond),
                Statement::Read(_)
                | Statement::Suppressed(_)
                | Statement::Trace { .. }
                | Statement::StorageDead(_)
                | Statement::Destructure(_)
                | Statement::Observe { .. }
                | Statement::AllocTaint { .. } => {}
            }
        }
        // What only this block names is of no use past it.
        let mut out = |pass: &Self, to: usize, mut st: State| {
            let terms = &pass.terms;
            st.forget(&|t| {
                t != ZERO && matches!(pass.places.named(terms.of(t).place.local), Named::In(..))
            });
            leave(to, st);
        };
        match &block.terminator {
            Terminator::Goto(to) => out(self, to.index(), st),
            Terminator::SwitchBool { cond, then, else_ } => match Self::cond(&here, cond) {
                Some((_, cond, _)) => {
                    let mut yes = st.clone();
                    self.taken_by(&mut yes, &mut st, &cond);
                    self.assume(&mut yes, &cond, true);
                    out(self, then.index(), yes);
                    self.assume(&mut st, &cond, false);
                    out(self, else_.index(), st);
                }
                None => {
                    let mut yes = st.clone();
                    self.taken_of(&mut yes, &mut st, &here, cond);
                    if let Operand::Copy(p) | Operand::Move(p) = cond
                        && p.projection.is_empty()
                    {
                        yes.decided(&self.terms, p.local, true);
                        st.decided(&self.terms, p.local, false);
                    }
                    out(self, then.index(), yes);
                    out(self, else_.index(), st);
                }
            },
            Terminator::Call {
                callee,
                args,
                dest,
                target,
                on_error,
                range,
                ..
            } => {
                // A mark's call, where it is still one (the body every instance shares): a
                // refinement's predicate, which reads what it is given and writes nothing.
                if self.body.mark_reads(dest, *target) {
                    self.write(&mut st, &mut here, dest, None);
                    out(self, target.index(), st);
                    return;
                }
                let known = self.places.known(callee, args);
                let gives = self.called(
                    b,
                    &mut st,
                    &here,
                    certain::Called {
                        callee,
                        args,
                        dest,
                        range: *range,
                    },
                );
                let mut ensured = None;
                // What a conversion gives, known past the way out by an error.
                let mut converted = None;
                self.wrote_by_call(known, dest);
                match (known, &args[..]) {
                    (Some(Known::Convert(how)), [o]) => {
                        let from = self.lin(&st, o);
                        let range = from.map(|l| st.range(&self.terms, l));
                        self.write(&mut st, &mut here, dest, None);
                        let to = self.places.bounds(&self.body.place_ty(self.items, dest));
                        if let (Some(from), Some((lo, hi)), Some((least, greatest))) =
                            (from, range, to)
                            && !self.changes(dest, from.term)
                        {
                            let fits = least <= lo && hi <= greatest;
                            // The number itself, or the range it is in.
                            converted = match how {
                                Converts::To => Some(Ok(from)),
                                _ if fits => Some(Ok(from)),
                                Converts::Saturate => Some(Err((
                                    lo.clamp(least, greatest),
                                    hi.clamp(least, greatest),
                                ))),
                                Converts::Bits => None,
                            };
                        }
                    }
                    (Some(Known::SliceLen), [Operand::Copy(p) | Operand::Move(p)]) => {
                        let len = self.term(Kind::Len, p).map(|t| st.canon(t));
                        self.write(&mut st, &mut here, dest, None);
                        if let Some(len) = len
                            && !self.changes(dest, len.term)
                            && let Some(t) = self.term(Kind::Int, dest)
                        {
                            st.define(&self.terms, t, len);
                        }
                    }
                    (Some(Known::IntoIterSelf), [Operand::Move(p)])
                        if matches!(self.places.storage(p), Some((_, false)))
                            && matches!(self.places.storage(dest), Some((_, false)))
                            && p.local != dest.local =>
                    {
                        self.write(&mut st, &mut here, dest, None);
                        self.copy(&mut st, p, dest);
                    }
                    (Some(Known::BufLen | Known::BufSlice), [o]) => {
                        // The `Buf` whose borrow it is given, if that is known here.
                        let buf = match o {
                            Operand::Move(p) | Operand::Copy(p) if p.projection.is_empty() => {
                                here.points.get(&p.local).cloned()
                            }
                            _ => None,
                        };
                        let len = buf
                            .and_then(|buf| self.term(Kind::BufLen, &buf))
                            .map(|t| st.canon(t));
                        self.write(&mut st, &mut here, dest, None);
                        let kind = match known {
                            Some(Known::BufLen) => Kind::Int,
                            _ => Kind::Len,
                        };
                        if let Some(len) = len
                            && !self.changes(dest, len.term)
                            && let Some(t) = self.term(kind, dest)
                        {
                            st.define(&self.terms, t, len);
                        }
                    }
                    (Some(Known::RangeNext), [o]) => {
                        let range = match o {
                            Operand::Move(p) if p.projection.is_empty() => {
                                here.borrows.get(&p.local).copied()
                            }
                            _ => None,
                        };
                        self.range_next(&mut st, &mut here, range, dest);
                    }
                    _ => {
                        ensured = self.ensured(b, &st, &here, callee, args, dest);
                        self.clobber(&mut st, &mut here);
                        self.write(&mut st, &mut here, dest, None);
                    }
                }
                if let Some((error, to)) = on_error {
                    let mut failed = st.clone();
                    self.write(&mut failed, &mut here, error, None);
                    out(self, to.index(), failed);
                }
                if let Some(value) = gives {
                    self.given(&mut st, dest.local, value);
                }
                match converted {
                    Some(Ok(from)) => {
                        if let Some(t) = self.term(Kind::Int, dest) {
                            // The number given is one of the type: within its bounds.
                            let (least, greatest) = (self.terms.least(t), self.terms.greatest(t));
                            st.note_lin_le(&self.terms, from, Lin::constant(greatest));
                            st.note_lin_le(&self.terms, Lin::constant(least), from);
                            st.define(&self.terms, t, from);
                        }
                    }
                    Some(Err((least, greatest))) => {
                        if let Some(t) = self.term(Kind::Int, dest) {
                            let t = Lin { term: t, add: 0 };
                            st.note_lin_le(&self.terms, t, Lin::constant(greatest));
                            st.note_lin_le(&self.terms, Lin::constant(least), t);
                        }
                    }
                    None => {}
                }
                self.came_back(&mut st, callee, dest);
                // Past the way out by an error, which is given none of it.
                self.ensure(&mut st, &here, ensured, args, dest);
                out(self, target.index(), st);
            }
            Terminator::Drop { place, target, .. } => {
                self.wrote_all();
                self.clobber(&mut st, &mut here);
                self.write(&mut st, &mut here, place, None);
                out(self, target.index(), st);
            }
            Terminator::Select {
                arms,
                chosen,
                target,
                ..
            } => {
                self.wrote_all();
                self.clobber(&mut st, &mut here);
                for arm in arms {
                    for p in [&arm.result, &arm.error, &arm.failed]
                        .into_iter()
                        .chain(&arm.send)
                    {
                        self.write(&mut st, &mut here, p, None);
                    }
                }
                self.write(&mut st, &mut here, chosen, None);
                out(self, target.index(), st);
            }
            Terminator::Return => self.returned(&here),
            Terminator::Fail(_)
            | Terminator::Trap(..)
            | Terminator::Resume
            | Terminator::Escape { .. }
            | Terminator::Unreachable => {}
        }
    }

    /// `dest = next(&mut range)` ([`Known::RangeNext`]), of the `Range` in the local `range`,
    /// if the borrow given is known to be of one.
    fn range_next(
        &mut self,
        st: &mut State,
        here: &mut InBlock,
        range: Option<Local>,
        dest: &Place,
    ) {
        let fields = range.filter(|l| !self.places.taken(*l)).and_then(|l| {
            let range = Place::local(l);
            Some((
                self.term(Kind::Int, &range.field(0))?,
                self.term(Kind::Int, &range.field(1))?,
            ))
        });
        let Some((start, end)) = fields else {
            // A `Range` the pass does not follow: one whose borrow the call was given may
            // be counted as the body's own, so nothing is known past the call.
            *st = State::nothing(st.is_dead());
            *here = InBlock::default();
            return;
        };
        // What `start` is at least: it is no less afterwards, and the `int` given is no
        // less than it was.
        let mut least = st.at_least(start);
        let below = Some(st.canon(end)).filter(|l| l.term != start);
        st.forget(&|t| t == start);
        here.forget(None, &|t| t == start);
        for l in &least {
            st.note_lin_le(
                &self.terms,
                *l,
                Lin {
                    term: start,
                    add: 0,
                },
            );
        }
        self.write(st, here, dest, None);
        least.retain(|l| !self.changes(dest, l.term));
        let below = below.filter(|l| !self.changes(dest, l.term));
        if dest.projection.is_empty() && !self.places.taken(dest.local) {
            st.note_given(dest.local, Given { least, below });
        }
    }

    /// Follows block `b` from the facts at its start, and gives the facts on each edge out
    /// of it: two edges to one block are one, of what both give.
    fn leave(
        &mut self,
        b: usize,
        st: State,
        proven: &mut Vec<(usize, usize, Option<usize>)>,
    ) -> Vec<(usize, State)> {
        let mut left: Vec<(usize, State)> = Vec::new();
        let mut all = Vec::new();
        self.block(b, st, &mut |to, st| all.push((to, st)), proven);
        for (to, st) in all {
            match left.iter_mut().find(|(known, _)| *known == to) {
                Some((_, known)) => *known = known.meet(&self.terms, &st, false),
                None => left.push((to, st)),
            }
        }
        left
    }

    /// Follows the body until the facts at each block's start are what every path there
    /// gives, then gives the checks they prove.
    fn run(&mut self) -> Vec<(usize, usize, Option<usize>)> {
        let n = self.body.blocks.len();
        let mut starts: Vec<Option<State>> = vec![None; n];
        // The facts on each edge, as last followed, by the block it goes to.
        let mut edges: Vec<Vec<(usize, State)>> = vec![Vec::new(); n];
        let mut weakened = vec![0u8; n];
        starts[0] = Some(State::default());
        // The blocks in an order that has each before those it goes to, but for a loop's
        // way back: a block is followed once what comes to it is known, wherever a pass
        // put it in the body.
        let order = order(self.body);
        let mut place = vec![usize::MAX; n];
        for (k, &b) in order.iter().enumerate() {
            place[b] = k;
        }
        let mut todo = BTreeSet::from([0]);
        let mut unused = Vec::new();
        while let Some(next) = todo.pop_first() {
            let b = order[next];
            let st = starts[b].clone().expect("reached");
            let left = self.leave(b, st, &mut unused);
            unused.clear();
            self.forget_found();
            for (to, st) in left {
                let new = match &starts[to] {
                    None => Some(st.clone()),
                    // The one block that goes there, so far: what it gives now is the start.
                    // (The first block is gone to from outside too.)
                    Some(_) if to != 0 && edges[to].iter().all(|(from, _)| *from == b) => {
                        Some(st.clone())
                    }
                    Some(known) if st == *known || st.gives(&self.terms, known) => None,
                    Some(known) if weakened[to] >= GIVE_UP => {
                        Some(State::nothing(known.is_dead() && st.is_dead()))
                    }
                    Some(known) => {
                        // Only a way back counts, and only it drops what weakens: every
                        // loop has one, in this order, so the facts still settle; and what
                        // comes into a loop from the loop around it, a time for each of
                        // that one's, is not taken for the loop's own doing.
                        let back = place[b] >= place[to];
                        weakened[to] += u8::from(back);
                        Some(known.meet(&self.terms, &st, back && weakened[to] > WIDEN))
                    }
                };
                match edges[to].iter_mut().find(|(from, _)| *from == b) {
                    Some((_, known)) => *known = st,
                    None => edges[to].push((b, st)),
                }
                if let Some(new) = new
                    && starts[to].as_ref() != Some(&new)
                {
                    starts[to] = Some(new);
                    todo.insert(place[to]);
                }
            }
        }
        // The facts at each start hold on every path now, and a fact that was dropped for
        // weakening may hold all the same (a counter below a length is below the greatest
        // `int`, though no constant it was seen under bounds it). So each start is made
        // again of what the edges into it give, which the starts they came from still
        // give, over the blocks in order: twice, and again while that still changed what an
        // edge gives (a loop inside a loop gets back what its own start dropped a time after
        // the loop around it does), [`AGAIN`] times at most. Each time's starts hold on every
        // path, as the ones before did; the last time says what is proven.
        let mut proven = Vec::new();
        if weakened.iter().all(|&w| w <= WIDEN) {
            // No fact was dropped so: the starts are what the edges give already.
            for &b in &order {
                if let Some(start) = starts[b].take() {
                    self.leave(b, start, &mut proven);
                }
            }
            return proven;
        }
        for time in 1..=AGAIN {
            let mut changed = false;
            proven.clear();
            self.forget_found();
            for &b in &order {
                if starts[b].is_none() {
                    continue;
                }
                let mut into = edges[b].iter().map(|(_, st)| st);
                let st = match into.next() {
                    Some(first) if b != 0 => {
                        into.fold(first.clone(), |all, st| all.meet(&self.terms, st, false))
                    }
                    _ => State::default(),
                };
                for (to, st) in self.leave(b, st, &mut proven) {
                    match edges[to].iter_mut().find(|(from, _)| *from == b) {
                        Some((_, known)) => {
                            changed |= *known != st;
                            *known = st;
                        }
                        None => {
                            changed = true;
                            edges[to].push((b, st));
                        }
                    }
                }
            }
            if time >= 2 && !changed {
                break;
            }
        }
        proven
    }
}

/// The blocks of `body` control reaches from its entry, each after the blocks that go to it
/// but for those a loop's way back comes from (reverse postorder).
fn order(body: &Body) -> Vec<usize> {
    let mut seen = vec![false; body.blocks.len()];
    let mut done = Vec::new();
    let mut path: Vec<(usize, usize)> = vec![(0, 0)];
    seen[0] = true;
    while let Some((b, k)) = path.last_mut() {
        let next = body.blocks[*b].terminator.successors();
        // The last way out first, so that the first is followed first in the order.
        match next.len().checked_sub(*k + 1).map(|at| next[at].index()) {
            Some(to) => {
                *k += 1;
                if !std::mem::replace(&mut seen[to], true) {
                    path.push((to, 0));
                }
            }
            None => {
                done.push(*b);
                path.pop();
            }
        }
    }
    done.reverse();
    done
}

/// The comparison that holds where `op` does not.
fn negated(op: BinOp) -> BinOp {
    match op {
        BinOp::Lt => BinOp::Ge,
        BinOp::Le => BinOp::Gt,
        BinOp::Gt => BinOp::Le,
        BinOp::Ge => BinOp::Lt,
        BinOp::Eq => BinOp::Ne,
        BinOp::Ne => BinOp::Eq,
        other => other,
    }
}
