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
//! fields, so the pass that removes checks follows what it did.

mod certain;
mod ensured;

use moddil_cast::Fit;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

use moddil_sema::{FnId, ItemTree, LangTrait, LangType, Ty};

use crate::{
    AggregateKind, BinOp, Body, BufOp, Const, ConvertOp, FnKind, Intrinsic, Local, Mono, Operand,
    Place, Projection, Rvalue, SliceOp, Statement, Terminator, TrapClass, UnOp,
};

pub(crate) use certain::certain_checks;

/// The least and the greatest `int`.
const MIN: i128 = i64::MIN as i128;
const MAX: i128 = i64::MAX as i128;

/// How many facts of each kind a point keeps: past it, a new one is not noted. A body's cost
/// here is then its size times this at most.
const ROOM: usize = 48;

/// How many terms a point knows to be another and a constant.
const SAME_ROOM: usize = 256;

/// How many `bool` locals a point knows more by, and how many facts by each.
const FLAGS: usize = 8;
const FLAG_ROOM: usize = 12;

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
    let proven = Pass::new(mono, body).run();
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
    let mut pass = Pass::new(mono, body);
    pass.why = true;
    let proven: BTreeSet<(usize, usize)> =
        pass.run().into_iter().map(|(b, at, _)| (b, at)).collect();
    let whys: HashMap<(usize, usize), Why> = pass
        .kept
        .iter()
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
        let mut pass = Pass::new(mono, body);
        for one in without {
            match *one {
                Without::Clause(func, k) => pass.noted.without.push((func, k)),
                Without::Mark(b, at) => pass.marks.without.push((b, at)),
            }
        }
        pass.noted.none = no_clauses;
        pass.marks.none = no_marks;
        let proven: BTreeSet<(usize, usize)> =
            pass.run().into_iter().map(|(b, at, _)| (b, at)).collect();
        (pass, proven)
    };
    let (mut pass, with) = run(&[], false, false);
    let clauses = (pass.noted.used.iter()).map(|&(func, k)| Without::Clause(func, k));
    let marks = (pass.marks.used.iter()).map(|&(b, at)| Without::Mark(b, at));
    let used: Vec<Without> = clauses.chain(marks).collect();
    if used.is_empty() {
        return Vec::new();
    }
    let (_, alone) = run(&[], true, true);
    // What the clauses prove with no mark read: the rest needs a mark.
    let unmarked = match (pass.marks.used.is_empty(), pass.noted.used.is_empty()) {
        (true, _) => with.clone(),
        (false, true) => alone.clone(),
        (false, false) => run(&[], false, true).1,
    };
    let mut by: BTreeMap<(usize, usize), Vec<String>> =
        with.difference(&alone).map(|&c| (c, Vec::new())).collect();
    let mut name = |one: Without| match one {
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

/// A term: zero, the `int` at a place, or the length of the slice a borrow at a place points
/// to.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
struct Term(u32);

/// The term that is zero: `x - ZERO <= c` is a bound of `x`.
const ZERO: Term = Term(0);

/// A term and a constant added to it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Lin {
    term: Term,
    add: i128,
}

impl Lin {
    fn constant(c: i128) -> Lin {
        Lin { term: ZERO, add: c }
    }

    fn plus(self, c: i128) -> Lin {
        Lin {
            term: self.term,
            add: self.add + c,
        }
    }
}

/// What a term is the value of, at its place.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Kind {
    /// The `int` there.
    Int,
    /// The length of the slice the borrow there points to.
    Len,
    /// The length of the `Buf` there: how many elements it holds.
    BufLen,
}

/// What a term is of.
struct TermData {
    /// Which value of its place it is.
    kind: Kind,
    /// Where the `int`, the borrow or the `Buf` is.
    place: Place,
    /// Whether that is in memory: reached through a borrow, or in a local whose address is
    /// taken.
    memory: bool,
    /// The least and the greatest value it can have: its type's, and for a length, zero and
    /// the greatest `int`.
    least: i128,
    greatest: i128,
}

/// The terms of a body, each made the first time a place is asked about.
struct Terms {
    data: Vec<TermData>,
    ids: HashMap<(Kind, Place), Option<Term>>,
}

impl Terms {
    /// The least value a term can have: its type's, and a slice's length is not negative.
    fn least(&self, t: Term) -> i128 {
        self.data[t.0 as usize].least
    }

    /// The greatest.
    fn greatest(&self, t: Term) -> i128 {
        self.data[t.0 as usize].greatest
    }
}

/// What holds at a point of the body, on every path there.
#[derive(Clone, PartialEq, Default, Debug)]
struct State {
    /// `x = y + c`, for an `x` that is the body's own: no other fact names `x`.
    same: BTreeMap<Term, Lin>,
    /// `x - y <= c`.
    le: Facts,
    /// `x != c`.
    not: BTreeSet<(Term, i128)>,
    /// What a `Range`'s `next` gave into a local, if it gave a `Some` ([`Known::RangeNext`]).
    given: BTreeMap<Local, Given>,
    /// What more holds where a `bool` local is true and where it is false: the local of an
    /// `&&` or an `||`, which a later block branches on.
    flags: BTreeMap<Local, Flag>,
    /// What more holds where a `bool` local that has a flag is true, of the facts `x != c`.
    differs: BTreeMap<Local, Vec<(Term, i128)>>,
    /// For a local of the body's own that holds an enum: the variants it may hold, each
    /// with what more holds where it holds that one (of its fields, too). It holds no
    /// other.
    cases: BTreeMap<Local, Vec<(u32, Vec<Le>)>>,
    /// No path comes here: what the facts decided leads elsewhere. Only the pass that reports
    /// the checks that cannot pass says so ([`certain`]): it reports nothing of such a point.
    dead: bool,
}

/// A fact `x - y <= c`.
type Le = (Term, Term, i128);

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

/// The facts `x - y <= c` of a state, with what was worked out of them ([`Reach`]) kept for
/// the next question, until they change: they are read as the map they are, and changed
/// through [`Facts::change`] alone, which ends what was worked out.
#[derive(Clone, Default)]
struct Facts {
    map: BTreeMap<(Term, Term), i128>,
    reach: RefCell<Option<Rc<Reach>>>,
}

impl Facts {
    /// The facts, to change.
    fn change(&mut self) -> &mut BTreeMap<(Term, Term), i128> {
        *self.reach.get_mut() = None;
        &mut self.map
    }

    /// What is worked out of the facts as they are.
    fn reach(&self, terms: &Terms) -> Rc<Reach> {
        (self.reach.borrow_mut())
            .get_or_insert_with(|| {
                Rc::new(Reach {
                    steps: Steps::new(&self.map, terms),
                    from: RefCell::new(Vec::new()),
                })
            })
            .clone()
    }
}

impl std::ops::Deref for Facts {
    type Target = BTreeMap<(Term, Term), i128>;

    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

impl PartialEq for Facts {
    fn eq(&self, other: &Facts) -> bool {
        self.map == other.map
    }
}

impl std::fmt::Debug for Facts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.map.fmt(f)
    }
}

/// Some facts as a graph, and what was asked of it so far: for each term asked from, how far
/// every term is.
struct Reach {
    steps: Steps,
    from: RefCell<Vec<Rc<From>>>,
}

impl Reach {
    /// The least `c` for `x - t <= c`, for each term `t`.
    fn from(&self, terms: &Terms, x: Term) -> Rc<From> {
        if let Some(known) = self.from.borrow().iter().find(|f| f.of == x) {
            return known.clone();
        }
        let from = Rc::new(self.steps.from(terms, x));
        self.from.borrow_mut().push(from.clone());
        from
    }
}

/// What more holds where a `bool` local is true, and where it is false: `None` where it
/// never is.
#[derive(Clone, PartialEq, Debug)]
struct Flag {
    yes: Option<Vec<Le>>,
    no: Option<Vec<Le>>,
}

/// What is known of the `int` in the `Some` a `Range`'s `next` gave.
#[derive(Clone, PartialEq, Debug)]
struct Given {
    /// It is at least each of these.
    least: Vec<Lin>,
    /// It is less than this, if that is known.
    below: Option<Lin>,
}

/// Some facts `x - y <= c` as steps between the terms they name, each from `x` to `y` and of
/// length `c`: the least `c` they give for two terms is the shortest way from one to the
/// other, over the steps and over what every term is between.
struct Steps {
    /// The terms the facts name, in order, and zero (at `zero`).
    nodes: Vec<Term>,
    zero: usize,
    /// Each fact, by its terms' places in `nodes`.
    steps: Vec<(u32, u32, i128)>,
    /// For each node, the steps to zero and from it: the greatest it can be, and less its
    /// least.
    bounds: Vec<(i128, i128)>,
}

impl Steps {
    fn new(le: &BTreeMap<(Term, Term), i128>, terms: &Terms) -> Steps {
        let mut nodes = vec![ZERO];
        for &(a, b) in le.keys() {
            nodes.push(a);
            nodes.push(b);
        }
        nodes.sort_unstable();
        nodes.dedup();
        let at = |t: Term| nodes.binary_search(&t).expect("a node").fit::<u32>();
        Steps {
            steps: (le.iter()).map(|(&(a, b), &c)| (at(a), at(b), c)).collect(),
            bounds: (nodes.iter())
                .map(|&t| (terms.greatest(t), -terms.least(t)))
                .collect(),
            zero: at(ZERO) as usize,
            nodes,
        }
    }

    /// The least `c` for `x - t <= c`, for each term `t`.
    fn from(&self, terms: &Terms, x: Term) -> From {
        let mut far: Vec<Option<i128>> = vec![None; self.nodes.len()];
        match self.nodes.binary_search(&x) {
            Ok(at) => far[at] = Some(0),
            // A term no fact names is between what every such term is.
            Err(_) => far[self.zero] = Some(terms.greatest(x)),
        }
        for _ in 0..self.nodes.len() {
            let mut changed = false;
            let mut step = |far: &mut Vec<Option<i128>>, from: usize, to: usize, c: i128| {
                if let Some(d) = far[from]
                    && far[to].is_none_or(|known| d + c < known)
                {
                    far[to] = Some(d + c);
                    changed = true;
                }
            };
            for &(a, b, c) in &self.steps {
                step(&mut far, a as usize, b as usize, c);
            }
            for (i, &(greatest, least)) in self.bounds.iter().enumerate() {
                if i != self.zero {
                    step(&mut far, i, self.zero, greatest);
                    step(&mut far, self.zero, i, least);
                }
            }
            if !changed {
                break;
            }
        }
        let far = (far.into_iter())
            .map(|d| d.expect("every term is within an `int` of zero"))
            .collect();
        From { of: x, far }
    }
}

/// The least `c` some facts give for `x - t <= c`, for one `x` and each term `t` of their
/// [`Steps`].
struct From {
    of: Term,
    far: Vec<i128>,
}

impl From {
    /// The least `c` for `x - y <= c`.
    fn to(&self, steps: &Steps, terms: &Terms, y: Term) -> i128 {
        if y == self.of {
            return 0;
        }
        match steps.nodes.binary_search(&y) {
            Ok(at) => self.far[at],
            // A term no fact names is between what every such term is.
            Err(_) => self.far[steps.zero] - terms.least(y),
        }
    }
}

/// The facts of a state, asked of one term after another: what is worked out from a term is
/// kept for the next question from the same one.
struct Gaps<'a> {
    st: &'a State,
    terms: &'a Terms,
    reach: Rc<Reach>,
    last: Option<Rc<From>>,
}

impl<'a> Gaps<'a> {
    fn new(st: &'a State, terms: &'a Terms) -> Gaps<'a> {
        Gaps {
            st,
            terms,
            reach: st.le.reach(terms),
            last: None,
        }
    }

    /// The least `c` the facts give for `x - y <= c`, of any two terms.
    fn gap_of(&mut self, x: Term, y: Term) -> i128 {
        let (a, b) = (self.st.canon(x), self.st.canon(y));
        if self.last.as_ref().is_none_or(|l| l.of != a.term) {
            self.last = Some(self.reach.from(self.terms, a.term));
        }
        let from = self.last.as_ref().expect("made");
        from.to(&self.reach.steps, self.terms, b.term) + a.add - b.add
    }
}

impl State {
    /// `t` as the term the facts speak of it by.
    fn canon(&self, t: Term) -> Lin {
        self.same
            .get(&t)
            .copied()
            .unwrap_or(Lin { term: t, add: 0 })
    }

    /// Notes `x - y <= c`, unless it says nothing new.
    fn note_le(&mut self, terms: &Terms, x: Term, y: Term, c: i128) {
        if x == y || c >= terms.greatest(x) - terms.least(y) {
            return;
        }
        // No two values the terms can have are so: nothing comes here (`a > MAX` of an
        // `int`). The fact is not kept: with what each term is between it would give ways
        // round the steps that are shorter each time they are gone round, and no range.
        if c < terms.least(x) - terms.greatest(y) {
            self.dead = true;
            return;
        }
        match self.le.get(&(x, y)) {
            Some(&known) if known <= c => {}
            None if self.le.len() >= ROOM => {}
            _ => {
                self.le.change().insert((x, y), c);
            }
        }
    }

    /// Notes `a <= b`.
    fn note_lin_le(&mut self, terms: &Terms, a: Lin, b: Lin) {
        self.note_le(terms, a.term, b.term, b.add - a.add);
    }

    /// Notes that the comparison `a op b` holds.
    fn assume(&mut self, terms: &Terms, op: BinOp, a: Lin, b: Lin) {
        match op {
            BinOp::Lt => self.note_lin_le(terms, a.plus(1), b),
            BinOp::Le => self.note_lin_le(terms, a, b),
            BinOp::Gt => self.note_lin_le(terms, b.plus(1), a),
            BinOp::Ge => self.note_lin_le(terms, b, a),
            BinOp::Eq => {
                self.note_lin_le(terms, a, b);
                self.note_lin_le(terms, b, a);
            }
            BinOp::Ne => {
                let (x, c) = match (a.term, b.term) {
                    (x, ZERO) => (x, b.add - a.add),
                    (ZERO, x) => (x, a.add - b.add),
                    _ => return,
                };
                if x != ZERO && self.not.len() < ROOM {
                    self.not.insert((x, c));
                }
            }
            _ => {}
        }
    }

    /// The least `c` the facts give for `x - y <= c`, for two terms no `same` fact is of.
    fn least_gap(&self, terms: &Terms, x: Term, y: Term) -> i128 {
        if x == y {
            return 0;
        }
        if self.le.is_empty() {
            return terms.greatest(x) - terms.least(y);
        }
        let reach = self.le.reach(terms);
        reach.from(terms, x).to(&reach.steps, terms, y)
    }

    /// The least `c` the facts give for `a - b <= c`.
    fn gap(&self, terms: &Terms, a: Lin, b: Lin) -> i128 {
        self.least_gap(terms, a.term, b.term) + a.add - b.add
    }

    /// Whether `a <= b` on every path.
    fn le(&self, terms: &Terms, a: Lin, b: Lin) -> bool {
        self.gap(terms, a, b) <= 0
    }

    /// The least and the greatest value `a` can have.
    fn range(&self, terms: &Terms, a: Lin) -> (i128, i128) {
        if a.term == ZERO {
            return (a.add, a.add);
        }
        if self.le.is_empty() {
            return (terms.least(a.term) + a.add, terms.greatest(a.term) + a.add);
        }
        let reach = self.le.reach(terms);
        let least = -reach.from(terms, ZERO).to(&reach.steps, terms, a.term);
        let greatest = reach.from(terms, a.term).to(&reach.steps, terms, ZERO);
        (least + a.add, greatest + a.add)
    }

    /// Whether `a != b` on every path.
    fn differ(&self, terms: &Terms, a: Lin, b: Lin) -> bool {
        let noted = match (a.term, b.term) {
            (x, ZERO) => self.not.contains(&(x, b.add - a.add)),
            (ZERO, x) => self.not.contains(&(x, a.add - b.add)),
            _ => false,
        };
        noted || self.le(terms, a.plus(1), b) || self.le(terms, b.plus(1), a)
    }

    /// Whether the comparison `a op b` holds on every path.
    fn holds(&self, terms: &Terms, op: BinOp, a: Lin, b: Lin) -> bool {
        match op {
            BinOp::Lt => self.le(terms, a.plus(1), b),
            BinOp::Le => self.le(terms, a, b),
            BinOp::Gt => self.le(terms, b.plus(1), a),
            BinOp::Ge => self.le(terms, b, a),
            BinOp::Eq => self.le(terms, a, b) && self.le(terms, b, a),
            BinOp::Ne => self.differ(terms, a, b),
            _ => false,
        }
    }

    /// Whether a fact here is of the term `t`.
    fn speaks_of(&self, t: Term) -> bool {
        self.same.iter().any(|(&k, v)| k == t || v.term == t)
            || self.le.keys().any(|&(x, y)| x == t || y == t)
            || self.not.iter().any(|&(x, _)| x == t)
    }

    /// Ends every fact of a term `dead` names.
    fn forget(&mut self, dead: &dyn Fn(Term) -> bool) {
        self.same.retain(|&k, v| !dead(k) && !dead(v.term));
        if self.le.keys().any(|&(x, y)| dead(x) || dead(y)) {
            self.le.change().retain(|&(x, y), _| !dead(x) && !dead(y));
        }
        self.not.retain(|&(x, _)| !dead(x));
        self.given.retain(|_, g| {
            g.least.retain(|l| !dead(l.term));
            if g.below.is_some_and(|l| dead(l.term)) {
                g.below = None;
            }
            true
        });
        for flag in self.flags.values_mut() {
            for facts in [&mut flag.yes, &mut flag.no].into_iter().flatten() {
                facts.retain(|&(x, y, _)| !dead(x) && !dead(y));
            }
        }
        for facts in self.differs.values_mut() {
            facts.retain(|&(x, _)| !dead(x));
        }
        for (_, facts) in self.cases.values_mut().flatten() {
            facts.retain(|&(x, y, _)| !dead(x) && !dead(y));
        }
    }

    /// The facts of the terms, without what is known by a local: what a `bool` local being
    /// true or false adds to.
    fn of_terms(&self) -> State {
        State {
            same: self.same.clone(),
            le: self.le.clone(),
            not: self.not.clone(),
            ..State::default()
        }
    }

    /// The facts `x - y <= c` here that `base` does not give, for terms `base` speaks of by
    /// themselves.
    fn beyond(&self, terms: &Terms, base: &State) -> Vec<Le> {
        let same = (self.same.iter())
            .filter(|(k, _)| !base.same.contains_key(k))
            .flat_map(|(&k, v)| [(k, v.term, v.add), (v.term, k, -v.add)]);
        let mut base_gaps = Gaps::new(base, terms);
        (self.le.iter().map(|(&(x, y), &c)| (x, y, c)))
            .chain(same)
            .filter(|&(x, y, c)| {
                !base.same.contains_key(&x)
                    && !base.same.contains_key(&y)
                    && base_gaps.gap_of(x, y) > c
            })
            .take(FLAG_ROOM)
            .collect()
    }

    /// Notes what `local` being `value` adds, if a flag says.
    fn decided(&mut self, terms: &Terms, local: Local, value: bool) {
        let Some(flag) = self.flags.get(&local) else {
            return;
        };
        let facts = if value { &flag.yes } else { &flag.no };
        for (x, y, c) in facts.clone().unwrap_or_default() {
            self.note_le(terms, x, y, c);
        }
        if value {
            for fact in self.differs.get(&local).cloned().unwrap_or_default() {
                if self.not.len() < ROOM {
                    self.not.insert(fact);
                }
            }
        }
    }

    /// `t` is now what it was plus `by`: its facts move with it.
    fn moved(&mut self, t: Term, by: i128) {
        for v in self.same.values_mut() {
            if v.term == t {
                v.add -= by;
            }
        }
        for (&(x, y), c) in self.le.change() {
            if x == t {
                *c += by;
            }
            if y == t {
                *c -= by;
            }
        }
        self.not = std::mem::take(&mut self.not)
            .into_iter()
            .map(|(x, c)| if x == t { (x, c + by) } else { (x, c) })
            .collect();
        for g in self.given.values_mut() {
            for l in g.least.iter_mut().chain(&mut g.below) {
                if l.term == t {
                    l.add -= by;
                }
            }
        }
        for flag in self.flags.values_mut() {
            for facts in [&mut flag.yes, &mut flag.no].into_iter().flatten() {
                facts.retain(|&(x, y, _)| x != t && y != t);
            }
        }
        for facts in self.differs.values_mut() {
            facts.retain(|&(x, _)| x != t);
        }
        for (_, facts) in self.cases.values_mut().flatten() {
            facts.retain(|&(x, y, _)| x != t && y != t);
        }
    }

    /// Whether every fact of `other` holds here too.
    fn gives(&self, terms: &Terms, other: &State) -> bool {
        let mut gaps = Gaps::new(self, terms);
        other.same.iter().all(|(k, v)| self.same.get(k) == Some(v))
            && (other.le.iter()).all(|(&(x, y), &c)| gaps.gap_of(x, y) <= c)
            && other.not.iter().all(|&(x, c)| {
                let x = self.canon(x);
                self.differ(terms, x, Lin::constant(c))
            })
            && other
                .given
                .iter()
                .all(|(l, g)| self.given.get(l) == Some(g))
            && other
                .flags
                .iter()
                .all(|(l, f)| self.flags.get(l) == Some(f))
            && other
                .differs
                .iter()
                .all(|(l, d)| self.differs.get(l) == Some(d))
            && other
                .cases
                .iter()
                .all(|(l, c)| self.cases.get(l) == Some(c))
            && (self.dead || !other.dead)
    }

    /// What both `self` and `other` give, where two paths meet. A fact weaker than `self`'s
    /// is dropped if `widen`.
    fn meet(&self, terms: &Terms, other: &State, widen: bool) -> State {
        let mut out = State {
            dead: self.dead && other.dead,
            ..State::default()
        };
        for (k, v) in &self.same {
            if other.same.get(k) == Some(v) {
                out.same.insert(*k, *v);
            }
        }
        // Each pair of terms either speaks of: a term the two do not agree is the same as
        // another is spoken of by itself from here.
        let mut pairs: BTreeSet<(Term, Term)> =
            self.le.keys().chain(other.le.keys()).copied().collect();
        for s in [self, other] {
            for (&k, v) in &s.same {
                if !out.same.contains_key(&k) {
                    pairs.insert((k, v.term));
                    pairs.insert((v.term, k));
                }
            }
        }
        let (mut mine, mut theirs) = (Gaps::new(self, terms), Gaps::new(other, terms));
        for (x, y) in pairs {
            if out.same.contains_key(&x) || out.same.contains_key(&y) {
                continue;
            }
            let (mine, theirs) = (mine.gap_of(x, y), theirs.gap_of(x, y));
            if !(widen && theirs > mine) {
                out.note_le(terms, x, y, mine.max(theirs));
            }
        }
        out.not = self.not.intersection(&other.not).copied().collect();
        for (l, g) in &self.given {
            if other.given.get(l) == Some(g) {
                out.given.insert(*l, g.clone());
            }
        }
        // Where a `bool` local is true, the paths on which it is are those that hold: what
        // they give together, beyond what every path does.
        let side = |out: &State, a: Option<&Vec<Le>>, b: Option<&Vec<Le>>| {
            let with = |s: &State, facts: Option<&Vec<Le>>| {
                facts.map(|facts| {
                    let mut s = s.of_terms();
                    for &(x, y, c) in facts {
                        s.note_le(terms, x, y, c);
                    }
                    s
                })
            };
            match (with(self, a), with(other, b)) {
                (None, None) => None,
                (Some(one), None) | (None, Some(one)) => Some(one.beyond(terms, out)),
                (Some(a), Some(b)) => Some(a.meet(terms, &b, false).beyond(terms, out)),
            }
        };
        for (l, mine) in &self.flags {
            let Some(theirs) = other.flags.get(l) else {
                continue;
            };
            if mine == theirs {
                out.flags.insert(*l, mine.clone());
            } else if !widen {
                let flag = Flag {
                    yes: side(&out, mine.yes.as_ref(), theirs.yes.as_ref()),
                    no: side(&out, mine.no.as_ref(), theirs.no.as_ref()),
                };
                out.flags.insert(*l, flag);
            }
        }
        // And of the facts `x != c`: those every path on which the local is true gives, of
        // its own or by the local, beyond what every path does.
        for l in out.flags.keys() {
            let (mine, theirs) = (self.differs.get(l), other.differs.get(l));
            if widen {
                if let Some(mine) = mine.filter(|_| mine == theirs) {
                    out.differs.insert(*l, mine.clone());
                }
                continue;
            }
            let with = |s: &State, facts: Option<&Vec<(Term, i128)>>| {
                let mut all = s.not.clone();
                all.extend(facts.into_iter().flatten().copied());
                s.flags[l].yes.as_ref().map(|_| all)
            };
            let both = match (with(self, mine), with(other, theirs)) {
                (None, None) => continue,
                (Some(one), None) | (None, Some(one)) => one,
                (Some(a), Some(b)) => a.intersection(&b).copied().collect(),
            };
            let beyond: Vec<(Term, i128)> = (both.difference(&out.not).copied())
                .filter(|(x, _)| !out.same.contains_key(x))
                .take(FLAG_ROOM)
                .collect();
            if !beyond.is_empty() {
                out.differs.insert(*l, beyond);
            }
        }
        // Where an enum's local holds a variant, likewise: the paths on which it does.
        for (l, mine) in &self.cases {
            let Some(theirs) = other.cases.get(l) else {
                continue;
            };
            if mine == theirs {
                out.cases.insert(*l, mine.clone());
            } else if !widen {
                fn of(cases: &[(u32, Vec<Le>)], v: u32) -> Option<&Vec<Le>> {
                    cases.iter().find(|(w, _)| *w == v).map(|(_, facts)| facts)
                }
                let mut variants: Vec<u32> = mine.iter().chain(theirs).map(|(v, _)| *v).collect();
                variants.sort_unstable();
                variants.dedup();
                let cases = (variants.into_iter())
                    .filter_map(|v| Some((v, side(&out, of(mine, v), of(theirs, v))?)))
                    .collect();
                out.cases.insert(*l, cases);
            }
        }
        out
    }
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
    /// not written ([`Pass::stays`]).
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

/// Which conversion of a number a call is ([`Known::Convert`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Converts {
    /// `to`: the number, or an error.
    To,
    /// `truncate` and `wrap`: the number's low bits.
    Bits,
    /// `saturate`: the number, or the end of the type's range it is past.
    Saturate,
}

/// A function of the prelude the pass knows by what it does.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Known {
    /// A slice's `len` ([`SliceOp::Len`]): the length of what its argument borrows, and
    /// nothing written.
    SliceLen,
    /// `Range`'s `next`, given a `&mut` borrow of a local of the body's that only such calls
    /// borrow. It gives `Some(start)` and adds one to `start` if `start < end`, and `None`
    /// otherwise: the `int` in a `Some` is at least what `start` was and less than `end`,
    /// `start` is not less than it was, and nothing else is written.
    RangeNext,
    /// `into_iter` of an iterator: its argument.
    IntoIterSelf,
    /// A `Buf`'s `len` ([`BufOp::Len`]): how many elements the `Buf` its argument borrows
    /// holds, and nothing written.
    BufLen,
    /// A `Buf`'s `as_slice` or `as_mut_slice`: a borrow of its elements, as many as its
    /// `len` gives, and nothing written.
    BufSlice,
    /// A conversion of a number to another type (`num.convert.1`), which writes nothing: `to`,
    /// which gives the number itself where it returns, or one that gives it where it is one
    /// of the type, and otherwise its low bits (`truncate`, `wrap`) or the end of the type's
    /// range it is past (`saturate`).
    Convert(Converts),
}

/// Where each local is named: in one block alone, or in more.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Named {
    Nowhere,
    In(usize, u32),
    Widely,
}

/// The pass over one body.
struct Pass<'a, 'db> {
    mono: &'a Mono<'db>,
    items: &'db ItemTree,
    body: &'a Body,
    terms: Terms,
    /// For each local, whether its address is taken, by other than a `Range`'s `next`.
    taken: Vec<bool>,
    /// Where each local is named.
    named: Vec<Named>,
    /// `Range`'s `next` and an iterator's `into_iter`, if the prelude has them as the pass
    /// knows them.
    range_next: Option<FnId>,
    into_iter: Option<FnId>,
    /// `Option`'s `Some`, by its index.
    some: Option<u32>,
    /// For each local, whether it is a drop flag ([`Body::flags`]).
    drop_flag: Vec<bool>,
    /// Whether to say why each check not proven is not ([`left`]), in `kept`: each by its
    /// block and index, as the block was last followed.
    why: bool,
    kept: Vec<(usize, usize, Why)>,
    /// What the pass that reports the checks that cannot pass keeps ([`certain`]), if this
    /// is it; and what the one that reads a callee's conditions does, if this is that.
    report: Option<certain::Report<'db>>,
    reading: Option<certain::Reading>,
    /// What the pass that reads what a function ensures keeps, if this is it ([`ensured`]);
    /// and what the one that removes checks does of the clauses it notes at its calls.
    ensuring: Option<ensured::Ensuring>,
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

impl<'a, 'db> Pass<'a, 'db> {
    fn new(mono: &'a Mono<'db>, body: &'a Body) -> Self {
        let items = mono.items();
        let (range_next, into_iter, some) = prelude(items);
        let mut pass = Pass {
            mono,
            items,
            body,
            terms: Terms {
                data: vec![TermData {
                    kind: Kind::Int,
                    place: Place::local(Local(u32::MAX)),
                    memory: false,
                    least: 0,
                    greatest: 0,
                }],
                ids: HashMap::new(),
            },
            taken: Vec::new(),
            named: named(body),
            range_next,
            into_iter,
            some,
            drop_flag: vec![false; body.locals.len()],
            why: false,
            kept: Vec::new(),
            report: None,
            reading: None,
            ensuring: None,
            noted: ensured::Noted::default(),
            marks: Marks::default(),
        };
        for (flag, _) in &body.flags {
            pass.drop_flag[flag.index()] = true;
        }
        pass.taken = pass.address_taken();
        pass
    }

    /// For each local, whether its address is taken, as [`Body::address_taken`] has it, but
    /// by a `&mut` borrow that is only the argument of a `Range`'s `next` in its block: the
    /// call writes what the pass knows it to ([`Pass::range_next`]), and keeps no borrow.
    /// (Nor is it by the borrow a mark's call is given, there as here.)
    fn address_taken(&self) -> Vec<bool> {
        let mut taken = vec![false; self.body.locals.len()];
        for (b, block) in self.body.blocks.iter().enumerate() {
            // The borrow a call the pass knows is given: of a `Range`, or of a `Buf`.
            let (next_of, buf_of) = match &block.terminator {
                Terminator::Call { callee, args, .. } => {
                    let given = match args.first() {
                        Some(Operand::Move(p) | Operand::Copy(p)) if p.projection.is_empty() => {
                            Some(p.local)
                        }
                        _ => None,
                    };
                    match self.known(callee, args) {
                        Some(Known::RangeNext) => (given, None),
                        Some(Known::BufLen | Known::BufSlice) => (None, given),
                        _ => (None, None),
                    }
                }
                _ => (None, None),
            };
            // A mark's predicate reads through the borrow it is given, and keeps none.
            let mark = self.body.mark_borrow(b);
            for (k, s) in block.statements.iter().enumerate() {
                let Statement::Assign(to, Rvalue::Ref(mutable, p)) = s else {
                    continue;
                };
                if mark == Some(k) {
                    continue;
                }
                let alone =
                    to.projection.is_empty() && self.named[to.local.index()] == Named::In(b, 2);
                // A `Buf`'s `len` reads its length and keeps no borrow, and the slice its
                // `as_slice` gives is of its elements, which are no part the pass follows.
                let for_next = alone
                    && ((*mutable && p.projection.is_empty() && Some(to.local) == next_of)
                        || Some(to.local) == buf_of);
                if !p.is_indirect() && !for_next {
                    taken[p.local.index()] = true;
                }
            }
            if let Terminator::Select { arms, .. } = &block.terminator {
                for arm in arms {
                    for p in [&arm.result, &arm.error, &arm.failed]
                        .into_iter()
                        .chain(&arm.send)
                    {
                        taken[p.local.index()] = true;
                    }
                }
            }
        }
        taken
    }

    /// Which function of the prelude a call is, if one the pass knows.
    fn known(&self, callee: &moddil_sema::Callee, args: &[Operand]) -> Option<Known> {
        if args.len() != 1 {
            return None;
        }
        match callee {
            moddil_sema::Callee::Fn { func, .. } => match self.mono.kind(*func) {
                FnKind::Intrinsic(Intrinsic::Slice(SliceOp::Len)) => Some(Known::SliceLen),
                FnKind::Intrinsic(Intrinsic::Buf(BufOp::Len)) => Some(Known::BufLen),
                FnKind::Intrinsic(Intrinsic::Buf(BufOp::AsSlice | BufOp::AsMutSlice)) => {
                    Some(Known::BufSlice)
                }
                FnKind::Intrinsic(Intrinsic::Convert(op)) => match op {
                    ConvertOp::Truncate | ConvertOp::Wrap => Some(Known::Convert(Converts::Bits)),
                    ConvertOp::Saturate => Some(Known::Convert(Converts::Saturate)),
                    ConvertOp::CheckedTo => None,
                },
                // A number type's `to`: `checked_to`'s value, or an error.
                FnKind::Body(Some(crate::Builtin::NumberTo)) => Some(Known::Convert(Converts::To)),
                _ => None,
            },
            moddil_sema::Callee::Trait { .. } => {
                let range = self.items.lang(LangType::Range)?;
                if !matches!(callee.args().first(), Some(Ty::Adt(a, ..)) if *a == range) {
                    return None;
                }
                let crate::Call::Direct(instance, _) = &*self.mono.call(callee, &[]) else {
                    return None;
                };
                let moddil_sema::Item::Fn(f) = instance.item else {
                    return None;
                };
                if Some(f) == self.range_next {
                    Some(Known::RangeNext)
                } else if Some(f) == self.into_iter {
                    Some(Known::IntoIterSelf)
                } else {
                    None
                }
            }
        }
    }

    /// The type of the value stored at `place` and whether it is in memory, if the place is
    /// one the pass follows: a local, or a part of one reached by fields, variants and
    /// borrows (not raw pointers, and not an element or a part of a slice).
    fn storage(&self, place: &Place) -> Option<(Ty, bool)> {
        let mut ty = self.body.locals.get(place.local.index())?.ty.clone();
        let mut memory = self.taken[place.local.index()];
        let mut variant = 0;
        for proj in &place.projection {
            match proj {
                Projection::Field(_) | Projection::Downcast(_) => {}
                Projection::Deref if matches!(ty, Ty::Ref(..)) => memory = true,
                _ => return None,
            }
            ty = Body::project(self.items, &ty, &mut variant, proj)?;
        }
        Some((self.plain(ty), memory))
    }

    /// `ty` as the type of the values it holds: of a refinement, its base's, a refined value
    /// being its base's as it is (`refine.base.1`). Nothing is taken to hold of the value for
    /// its type: only a mark says a predicate holds ([`crate::marks`]). The pass that removes
    /// checks alone follows a refined value so.
    fn plain(&self, mut ty: Ty) -> Ty {
        while self.removes() && matches!(ty, Ty::Refined(..)) {
            ty = self.items.base(&ty);
        }
        ty
    }

    /// The term of `place`, of kind `kind`, if the place holds such a value.
    fn term(&mut self, kind: Kind, place: &Place) -> Option<Term> {
        if let Some(known) = self.terms.ids.get(&(kind, place.clone())) {
            return *known;
        }
        let found = self.storage(place).and_then(|(ty, memory)| {
            let bounds = match (&ty, kind) {
                (_, Kind::Int) => self.bounds(&ty),
                (Ty::Buf(_), Kind::BufLen) => Some((MIN, MAX)),
                (Ty::Ref(_, t), Kind::Len) if matches!(**t, Ty::Slice(_)) => Some((0, MAX)),
                _ => None,
            };
            bounds.map(|(least, greatest)| {
                self.terms.data.push(TermData {
                    kind,
                    place: place.clone(),
                    memory,
                    least,
                    greatest,
                });
                Term((self.terms.data.len() - 1).fit::<u32>())
            })
        });
        self.terms.ids.insert((kind, place.clone()), found);
        found
    }

    /// The least and the greatest value of an integer type the pass follows: `int`, and for
    /// the pass that removes checks a sized integer of 64 bits at most, whose arithmetic is
    /// checked against its own bounds: one as wide as a pointer against those of the target
    /// the instance is for (`num.types.2`). Not a wider one, whose sums an `i128` does not
    /// hold.
    fn bounds(&self, ty: &Ty) -> Option<(i128, i128)> {
        match self.plain(ty.clone()) {
            Ty::Int => Some((MIN, MAX)),
            // What cannot pass is said of every target: not of a width that is one's own.
            Ty::Num(n)
                if !n.is_float() && n.bits() <= 64 && (self.removes() || !n.is_pointer_sized()) =>
            {
                Some(self.num_range(n))
            }
            _ => None,
        }
    }

    /// The range of an integer type on the target.
    fn num_range(&self, n: moddil_sema::Num) -> (i128, i128) {
        let narrow = self.mono.target().arch == moddil_syntax::target::Arch::Wasm32;
        match n {
            moddil_sema::Num::Usize if narrow => moddil_sema::Num::U32.int_range(),
            moddil_sema::Num::Isize if narrow => moddil_sema::Num::I32.int_range(),
            n => n.int_range(),
        }
    }

    /// The bounds of the type of an integer operand, if the pass follows it.
    fn bounds_of(&self, o: &Operand) -> Option<(i128, i128)> {
        match o {
            Operand::Const(Const::Int(_)) => Some((MIN, MAX)),
            Operand::Const(Const::Num(n, _)) => self.bounds(&Ty::Num(*n)),
            Operand::Const(_) => None,
            Operand::Copy(p) | Operand::Move(p) => self.bounds(&self.body.place_ty(self.items, p)),
        }
    }

    /// The integer an operand gives, as the facts speak of it.
    fn lin(&mut self, st: &State, o: &Operand) -> Option<Lin> {
        match o {
            Operand::Const(Const::Int(c)) => Some(Lin::constant(i128::from(*c))),
            // A sized integer's bits, two's complement for a signed one.
            Operand::Const(Const::Num(n, bits)) => {
                self.bounds(&Ty::Num(*n))?;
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
        let (lo, hi) = self.bounds_of(a).or_else(|| self.bounds_of(b))?;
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

    /// Whether a write to `w` may change `t`.
    fn changes(&self, w: &Place, t: Term) -> bool {
        if t == ZERO {
            return false;
        }
        let d = &self.terms.data[t.0 as usize];
        let w_memory = w.is_indirect() || self.taken[w.local.index()];
        if d.place.local != w.local {
            return w_memory && d.memory && self.may_hold(w, d);
        }
        // By the paths from the one local: the term reads its own place, and each borrow on
        // the way there.
        let path = &d.place.projection;
        let reads = (0..path.len())
            .filter(|&k| path[k] == Projection::Deref)
            .chain([path.len()]);
        for upto in reads {
            if overlap(&w.projection, &path[..upto]) {
                return true;
            }
        }
        // Through another borrow of the same memory: not of another field of one value.
        w_memory && d.memory && !other_field(&w.projection, path) && self.may_hold(w, d)
    }

    /// Whether the value written to `w` may hold the term `t`, which is somewhere else in
    /// memory: not if `w`, reached through borrows alone, is a number, a `bool` or a `char`,
    /// unless the term is an integer of that type (told by its bounds). A length is in a
    /// borrow of a slice or in a `Buf`, and no borrow of a number points there, so `v[i] = x`
    /// leaves what is known of `v.len()`. Through a raw pointer anything may be written.
    fn may_hold(&self, w: &Place, t: &TermData) -> bool {
        let Some(local) = self.body.locals.get(w.local.index()) else {
            return true;
        };
        let mut ty = local.ty.clone();
        let mut variant = 0;
        for proj in &w.projection {
            if *proj == Projection::Deref && !matches!(ty, Ty::Ref(..)) {
                return true;
            }
            match Body::project(self.items, &ty, &mut variant, proj) {
                Some(t) => ty = t,
                None => return true,
            }
        }
        self.holds(&ty, t, 4)
    }

    /// Whether a value of type `ty` may hold the term `t`: an integer of its type (told by
    /// its bounds) in one of its parts, as far as `depth` parts in. A borrow or a `Buf` in it
    /// may hold anything: a length, and whatever a term reaches through it.
    fn holds(&self, ty: &Ty, t: &TermData, depth: u32) -> bool {
        let mut ty = ty.clone();
        while matches!(ty, Ty::Refined(..)) {
            ty = self.items.base(&ty);
        }
        match &ty {
            Ty::Int => t.kind == Kind::Int && (t.least, t.greatest) == (MIN, MAX),
            Ty::Num(n) => {
                t.kind == Kind::Int && !n.is_float() && (t.least, t.greatest) == self.num_range(*n)
            }
            Ty::Bool | Ty::Char | Ty::Unit => false,
            _ if depth == 0 => true,
            Ty::Tuple(parts) => parts.iter().any(|p| self.holds(p, t, depth - 1)),
            Ty::Array(of, _) => self.holds(of, t, depth - 1),
            Ty::Adt(a, ..) => {
                let Some(adt) = self.items.adts.get(*a) else {
                    return true;
                };
                (0..adt.variants.len().fit::<u32>()).any(|v| {
                    (self.items.field_types(&ty, v).iter()).any(|f| self.holds(f, t, depth - 1))
                })
            }
            _ => true,
        }
    }

    /// A write to `w`: the end of the facts of what it may change, but `keep`.
    fn write(&self, st: &mut State, here: &mut InBlock, w: &Place, keep: Option<Term>) {
        let dead = |t: Term| Some(t) != keep && self.changes(w, t);
        st.forget(&dead);
        st.given.retain(|&l, _| l != w.local);
        st.flags.remove(&w.local);
        st.differs.remove(&w.local);
        st.cases.remove(&w.local);
        here.forget(Some(w.local), &dead);
    }

    /// A write of anything in memory: by a call, a drop or a `select`.
    fn clobber(&self, st: &mut State, here: &mut InBlock) {
        let dead = |t: Term| self.terms.data[t.0 as usize].memory;
        st.forget(&dead);
        here.forget(None, &dead);
    }

    /// Notes that `t` is now `value`, which the write of `t`'s place left standing.
    fn define(&self, st: &mut State, t: Term, value: Lin) {
        if value.term == t {
            return;
        }
        if self.terms.data[t.0 as usize].memory {
            st.note_le(&self.terms, t, value.term, value.add);
            st.note_le(&self.terms, value.term, t, -value.add);
        } else if st.same.len() < SAME_ROOM {
            st.same.insert(t, value);
        }
    }

    /// The value at `to` is now the one at `from`: what is known of the parts of `from` is
    /// known of those of `to`, both the body's own.
    fn copy(&mut self, st: &mut State, from: &Place, to: &Place) {
        let mut parts: Vec<Term> = st.same.keys().copied().collect();
        parts.extend(st.le.keys().flat_map(|&(x, y)| [x, y]));
        parts.sort_unstable();
        parts.dedup();
        for t in parts {
            if t == ZERO {
                continue;
            }
            let d = &self.terms.data[t.0 as usize];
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
                && (!self.terms.data[new.0 as usize].memory
                    || (self.asks() && !self.changes(to, value.term)))
            {
                self.define(st, new, value);
            }
        }
    }

    /// Whether `place` stays where it is while its local is not written: a local or a part
    /// of one by fields, or what a borrow in a local whose address is not taken points to,
    /// or a part of that by fields.
    fn stays(&self, place: &Place) -> bool {
        let fields = |path: &[Projection]| path.iter().all(|p| matches!(p, Projection::Field(_)));
        match place.projection.split_first() {
            Some((Projection::Deref, rest)) => {
                fields(rest)
                    && !self.taken[place.local.index()]
                    && matches!(self.body.locals[place.local.index()].ty, Ty::Ref(..))
            }
            _ => fields(&place.projection),
        }
    }

    /// The enum at the local `to` is now the one at the local `from`: the variants that one
    /// may hold, with what holds where it holds each, of the fields of `to` for those of
    /// `from`.
    fn copy_cases(&mut self, st: &mut State, from: Local, to: Local) {
        let Some(cases) = st.cases.get(&from).cloned() else {
            return;
        };
        // A term of `from` as the one of `to`, the way the facts speak of that one.
        let renamed = |pass: &mut Self, st: &State, t: Term| {
            let same = Lin { term: t, add: 0 };
            if t == ZERO {
                return Some(same);
            }
            let d = &pass.terms.data[t.0 as usize];
            if d.place.local != from {
                return Some(same);
            }
            let (kind, mut place) = (d.kind, d.place.clone());
            place.local = to;
            pass.term(kind, &place)
                .filter(|new| !pass.terms.data[new.0 as usize].memory)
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
        st.cases.insert(to, cases);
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
                if self.removes() && p.projection.is_empty() && st.flags.contains_key(&p.local) =>
            {
                let differs = st.differs.get(&p.local).cloned().unwrap_or_default();
                Value::Flagged(st.flags[&p.local].clone(), differs)
            }
            Rvalue::Use(Operand::Copy(p) | Operand::Move(p)) => {
                let p = &self.lent(here, p);
                if let Some(t) = self.term(Kind::Int, p) {
                    Value::Int(st.canon(t))
                } else if let Some(t) = self.term(Kind::Len, p) {
                    Value::Slice(st.canon(t))
                } else if matches!(self.storage(p), Some((_, false))) {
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
                match self.bounds_of(a).zip(self.bounds_of(b)) {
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
            Rvalue::Widen(a, to) if self.removes() && self.bounds(to).is_some() => {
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
            Rvalue::Overflows(op, a, b) => match (self.bounds_of(a), self.bounds_of(b)) {
                (Some(all), Some(same)) if all == same => {
                    Value::Cond(Cond::Overflows(*op, self.lin(st, a), self.lin(st, b), all))
                }
                _ => Value::Unknown,
            },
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
                None if self.stays(p) => Value::Points(p.clone()),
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
        let whole = to.projection.is_empty() && !self.taken[to.local.index()];
        match value {
            Value::Int(l) if !self.changes(to, l.term) => {
                if let Some(t) = self.term(Kind::Int, to) {
                    self.define(st, t, l);
                }
            }
            Value::Slice(l) if !self.changes(to, l.term) => {
                if let Some(t) = self.term(Kind::Len, to) {
                    self.define(st, t, l);
                }
            }
            Value::Parts(from) if from.local != to.local => {
                // One that asks more follows a copy into memory too, as it does an `int`'s.
                let own = matches!(self.storage(to), Some((_, false)));
                if own || (self.asks() && self.storage(to).is_some()) {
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
                        self.define(st, t, l);
                    }
                }
                // It holds this variant, and no other.
                if let Some(v) = variant
                    && whole
                {
                    st.cases.insert(to.local, vec![(v, Vec::new())]);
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
                if !differs.is_empty() && st.flags.contains_key(&to.local) {
                    st.differs.insert(to.local, differs);
                }
            }
            Value::Bool(v) if whole && !self.drop_flag[to.local.index()] => {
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
        (st.le.iter().map(|(&(x, y), &c)| (x, y, c)))
            .take(FLAG_ROOM)
            .collect()
    }

    /// Notes the facts `x != c` that `cond` being true adds, for the `bool` local `local` it
    /// was assigned to, if that has a flag.
    fn differ(&mut self, st: &mut State, local: Local, cond: &Cond) {
        if !self.removes() || !st.flags.contains_key(&local) {
            return;
        }
        let mut adds = State::default();
        self.assume(&mut adds, cond, true);
        if !adds.not.is_empty() {
            st.differs.insert(local, adds.not.into_iter().collect());
        }
    }

    /// Whether this is the pass that removes checks (or says which it would, and why), and
    /// not one that asks more of a body or reads what a function ensures ([`Pass::asks`]):
    /// it alone reads the marks ([`crate::marks`]), and what it follows for them.
    fn removes(&self) -> bool {
        !self.asks() && self.ensuring.is_none()
    }

    /// A mark at index `at` of block `b`: `cond` is true here.
    fn marked(&mut self, b: usize, at: usize, st: &mut State, here: &InBlock, cond: &Operand) {
        if self.report.is_some() {
            self.marked_unread(st, cond);
            return;
        }
        if !self.removes() || self.marks.none || self.marks.without.contains(&(b, at)) {
            return;
        }
        self.marks.used.insert((b, at));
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
            st.dead = true;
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
            Some(of) => (0..self.terms.data.len().fit::<u32>())
                .map(Term)
                .any(|t| t != ZERO && self.changes(of, t) && st.speaks_of(t)),
            None => true,
        };
        st.dead |= known;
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
        if self.named[local.index()] != Named::Widely {
            return;
        }
        if st.flags.len() >= FLAGS
            && let Some((gone, _)) = st.flags.pop_first()
        {
            st.differs.remove(&gone);
        }
        st.flags.insert(local, flag);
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
                // What holds where the local holds the variant it is now known to: the one
                // asked about, or the one left where it is not that one.
                if let Some(cases) = st.cases.get_mut(of) {
                    cases.retain(|(w, _)| (i64::from(*w) == *v) == holds);
                    if let [(_, facts)] = &cases[..] {
                        for (x, y, c) in facts.clone() {
                            let (x, y) = (st.canon(x), st.canon(y));
                            st.note_le(&self.terms, x.term, y.term, c - x.add + y.add);
                        }
                    }
                }
                let Some(some) = self.some.filter(|&s| holds && i64::from(s) == *v) else {
                    return;
                };
                let Some(given) = st.given.remove(of) else {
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
    fn why_not(&mut self, st: &State, cond: &Cond) -> Why {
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
                        if self.why {
                            self.kept.push((b, at, Why::NotFollowed));
                        }
                        continue;
                    };
                    self.read(&st, &cond, *trap, *range);
                    self.ensured_by(&st, (b, at), Ok(&cond), check);
                    if self.proven(&st, &cond, *expected) {
                        // The statement that computed the condition goes too, if only the
                        // `Assert` read it.
                        let alone = self.named[local.index()] == Named::In(b, 2);
                        proven.push((b, at, alone.then_some(computed)));
                        self.both(b, &mut st, &cond, *expected, (*trap, *range));
                    } else {
                        let check = (*trap, *range, &block.statements[computed]);
                        self.cannot_pass(b, &mut st, &cond, *expected, check);
                        if self.why {
                            let why = self.why_not(&st, &cond);
                            self.kept.push((b, at, why));
                        }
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
                t != ZERO
                    && matches!(
                        pass.named[terms.data[t.0 as usize].place.local.index()],
                        Named::In(..)
                    )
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
                let known = self.known(callee, args);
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
                        let to = self.bounds(&self.body.place_ty(self.items, dest));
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
                            self.define(&mut st, t, len);
                        }
                    }
                    (Some(Known::IntoIterSelf), [Operand::Move(p)])
                        if matches!(self.storage(p), Some((_, false)))
                            && matches!(self.storage(dest), Some((_, false)))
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
                            self.define(&mut st, t, len);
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
                            self.define(&mut st, t, from);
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
        let fields = range.filter(|l| !self.taken[l.index()]).and_then(|l| {
            let range = Place::local(l);
            Some((
                self.term(Kind::Int, &range.field(0))?,
                self.term(Kind::Int, &range.field(1))?,
            ))
        });
        let Some((start, end)) = fields else {
            // A `Range` the pass does not follow: one whose borrow the call was given may
            // be counted as the body's own, so nothing is known past the call.
            *st = State {
                dead: st.dead,
                ..State::default()
            };
            *here = InBlock::default();
            return;
        };
        // What `start` is at least: it is no less afterwards, and the `int` given is no
        // less than it was.
        let was = st.canon(start);
        let mut least = vec![];
        if was.term == start {
            for (&(x, y), &c) in st.le.iter() {
                if y == start {
                    least.push(Lin { term: x, add: -c });
                }
            }
        } else {
            least.push(was);
        }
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
        if dest.projection.is_empty() && !self.taken[dest.local.index()] {
            st.given.insert(dest.local, Given { least, below });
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
            self.kept.clear();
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
                    Some(known) if weakened[to] >= GIVE_UP => Some(State {
                        dead: known.dead && st.dead,
                        ..State::default()
                    }),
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
            self.kept.clear();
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

/// Whether a write to the place at path `w` from a local writes the storage at path `read`
/// from the same local, or what the way there reads: not if the two part at different
/// fields, and not if `w` goes on from `read` through a borrow (it writes what that points
/// to).
fn overlap(w: &[Projection], read: &[Projection]) -> bool {
    let same = w.iter().zip(read).take_while(|(a, b)| a == b).count();
    match (w.get(same), read.get(same)) {
        (Some(Projection::Field(a)), Some(Projection::Field(b))) => a == b,
        (Some(_), None) => !w[same..].contains(&Projection::Deref),
        _ => true,
    }
}

/// Whether the places at paths `a` and `b` from one local are different fields of one value:
/// they part at two fields, with no borrow followed after.
fn other_field(a: &[Projection], b: &[Projection]) -> bool {
    let same = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    matches!(
        (a.get(same), b.get(same)),
        (Some(Projection::Field(x)), Some(Projection::Field(y))) if x != y
    ) && !a[same..].contains(&Projection::Deref)
        && !b[same..].contains(&Projection::Deref)
}

/// `Range`'s `next`, an iterator's `into_iter` and `Option`'s `Some`, in the prelude: the
/// one method of `Range`'s impl of `Iterator`, the one method of the impl of `IntoIterator`
/// for every iterator (a type parameter's), and the one variant of `Option` with a field.
fn prelude(items: &ItemTree) -> (Option<FnId>, Option<FnId>, Option<u32>) {
    let method = |trait_: LangTrait, of: &dyn Fn(&Ty) -> bool| {
        let trait_ = items.lang(trait_)?;
        let mut found = items.impls.iter().filter(|i| {
            i.src == moddil_sema::Src::Prelude
                && i.trait_ref.as_ref().is_some_and(|t| t.trait_ == trait_)
                && of(&i.self_ty)
        });
        match (found.next(), found.next()) {
            (Some(i), None) if i.methods.len() == 1 => Some(i.methods[0]),
            _ => None,
        }
    };
    let range = items.lang(LangType::Range);
    let next = method(
        LangTrait::Iterator,
        &|t| matches!(t, Ty::Adt(a, ..) if Some(a) == range.as_ref()),
    );
    let into_iter = method(LangTrait::IntoIterator, &|t| matches!(t, Ty::Param(..)));
    let some = items.lang(LangType::Option).and_then(|o| {
        let variants = &items.adts[o].variants;
        let mut with = (0..variants.len()).filter(|&v| !variants[v].fields.is_empty());
        match (with.next(), with.next()) {
            (Some(v), None) => Some(v.fit::<u32>()),
            _ => None,
        }
    });
    (next, into_iter, some)
}

/// Where each local of `body` is named: in the statements and the terminator of one block,
/// and how many times, or more widely (an argument, the result, a local the body's own
/// tables name).
pub(crate) fn named(body: &Body) -> Vec<Named> {
    let mut named = vec![Named::Nowhere; body.locals.len()];
    for n in named.iter_mut().take(body.arg_count + 1) {
        *n = Named::Widely;
    }
    let widely = (body.flags.iter().flat_map(|(l, p)| [*l, p.local]))
        .chain(body.escape)
        .chain(body.late.iter().map(|(l, _)| *l));
    for l in widely {
        named[l.index()] = Named::Widely;
    }
    for (b, block) in body.blocks.iter().enumerate() {
        let mut name = |l: Local| {
            let n = &mut named[l.index()];
            *n = match *n {
                Named::Nowhere => Named::In(b, 1),
                Named::In(at, k) if at == b => Named::In(b, k + 1),
                _ => Named::Widely,
            };
        };
        let mut place = |p: &Place| {
            name(p.local);
            for proj in &p.projection {
                match proj {
                    Projection::Index(i) => name(*i),
                    Projection::Subslice(from, to) => {
                        name(*from);
                        name(*to);
                    }
                    Projection::Field(_) | Projection::Downcast(_) | Projection::Deref => {}
                }
            }
        };
        let operand = |o: &Operand, place: &mut dyn FnMut(&Place)| match o {
            Operand::Copy(p) | Operand::Move(p) => place(p),
            Operand::Const(_) => {}
        };
        for s in &block.statements {
            match s {
                Statement::Assign(to, r) => {
                    place(to);
                    r.each_operand(&mut |o| operand(o, &mut place));
                    match r {
                        Rvalue::Discriminant(p)
                        | Rvalue::ErrorIs(p, _)
                        | Rvalue::Ref(_, p)
                        | Rvalue::InBounds(_, p)
                        | Rvalue::Len(p)
                        | Rvalue::Holds(p)
                        | Rvalue::SpanOk(_, _, p) => place(p),
                        Rvalue::Use(_)
                        | Rvalue::Unary(..)
                        | Rvalue::Binary(..)
                        | Rvalue::Overflows(..)
                        | Rvalue::NegOverflows(_)
                        | Rvalue::Aggregate(..)
                        | Rvalue::Unsize(..)
                        | Rvalue::Widen(..)
                        | Rvalue::Repeat(..)
                        | Rvalue::ConstArg(_)
                        | Rvalue::StaticRef(_)
                        | Rvalue::StaticBlock(_)
                        | Rvalue::FnPtr(_) => {}
                    }
                }
                Statement::Assert { cond, parts, .. } => {
                    operand(cond, &mut place);
                    for part in parts {
                        place(&part.value);
                        place(&Place::local(part.evaluated));
                    }
                }
                Statement::Suppressed(o)
                | Statement::Observe { value: o, .. }
                | Statement::Assume { cond: o, .. } => {
                    operand(o, &mut place);
                }
                Statement::Trace { note, .. } => {
                    if let Some(o) = note {
                        operand(o, &mut place);
                    }
                }
                Statement::Read(p) | Statement::Destructure(p) => place(p),
                Statement::StorageDead(l) => place(&Place::local(*l)),
                Statement::AllocTaint { place: p, from, .. } => {
                    place(p);
                    place(&Place::local(*from));
                }
            }
        }
        block
            .terminator
            .each_operand(&mut |o| operand(o, &mut place));
        match &block.terminator {
            Terminator::Call { dest, on_error, .. } => {
                place(dest);
                if let Some((error, _)) = on_error {
                    place(error);
                }
            }
            Terminator::Drop { place: p, .. } => place(p),
            Terminator::Select { arms, chosen, .. } => {
                for arm in arms {
                    for p in [&arm.result, &arm.error, &arm.failed]
                        .into_iter()
                        .chain(&arm.send)
                    {
                        place(p);
                    }
                }
                place(chosen);
            }
            Terminator::Escape { slot, .. } => place(slot),
            Terminator::Goto(_)
            | Terminator::SwitchBool { .. }
            | Terminator::Fail(_)
            | Terminator::Trap(..)
            | Terminator::Return
            | Terminator::Resume
            | Terminator::Unreachable => {}
        }
    }
    named
}
