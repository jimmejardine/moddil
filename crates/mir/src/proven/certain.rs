//! The checks that cannot pass (`contract.certain.1`): the facts of [`super`], asked the other
//! way. Where they give that a check's condition is false on every path to it, the check traps
//! whenever it is reached, and that is an error when compiling (E1104).
//!
//! [`certain_checks`] follows the body every instance of a function shares ([`crate::mir`]),
//! which the checker has for every function, so `moddil check`, the language server and a
//! build all report the same. Nothing is removed from that body. What it reports:
//!
//! - an `Assert` of the body whose condition the facts refute: an index or a part out of its
//!   slice, a divisor that is zero, a sum, difference or product that is no `int`, a struct's
//!   invariant;
//! - a call that breaks a `requires` of the function it calls. That check is in the callee's
//!   entry, not the caller's body, so the callee's clauses are read from its own body
//!   ([`summary`]): each comparison of `int`s and lengths its entry asserts, over its
//!   parameters, is asked of the caller's facts and arguments at the call.
//!
//! What keeps it from reporting a check that may pass, or one that is never reached:
//!
//! - a fact holds on every path to its point, and the pass only loses facts (where paths meet,
//!   where a loop's fact weakens, where there is no room for one): with fewer facts, fewer
//!   conditions are refuted. Only the last time the body is followed reports, once the facts
//!   at every block's start have settled;
//! - a block no path reaches is not followed. A point the facts show is not reached reports
//!   nothing and is **dead**, with what follows it: the side of a branch its condition never
//!   takes, what comes after a check that cannot pass, and any point whose facts contradict
//!   each other or give the check's condition both ways;
//! - a value the facts do not speak of has every value of its type: one of a type parameter,
//!   a length that is a const parameter, the result of a call;
//! - cleanup code is not followed, and nothing is reported in a branch of an `if const` on the
//!   target ([`loud`]), in a test, a closure, a const item or code a derive or a template made.

use moddil_cast::Fit;
use std::collections::{HashMap, HashSet};

use moddil_sema::{Callee, Code, Db, Diagnostic, FnId, Item, Owner, Program, Ty};
use moddil_syntax::TextRange;

use super::{Cond, Flag, InBlock, Kind, Known, Lin, MAX, MIN, Pass, State, ZERO};
use crate::{
    BinOp, Body, Call, Const, FnKind, Local, Mono, Operand, Place, Projection, Rvalue, Statement,
    Terminator, TrapClass, mir,
};

/// What the pass that reports keeps.
pub(super) struct Report<'db> {
    db: &'db dyn Db,
    program: Program,
    /// For each block, whether a check in it is reported ([`loud`]).
    loud: Vec<bool>,
    /// Each check a path comes to, as the body was last followed: one for each copy of it
    /// in the body ([`Seen`]).
    seen: Vec<Seen>,
    /// The checks that cleanup code has a copy of, which is not followed: by their places
    /// and classes.
    unwinding: HashSet<(TextRange, TrapClass)>,
    /// Where the `requires` a call breaks is written, if in the body's own file: by the
    /// call's place and the function it runs.
    clauses: HashMap<(TextRange, FnId), TextRange>,
    /// For a `bool` local a call gave that is known to be false: what is known of the
    /// condition the callee gave ([`Summary::result`]).
    told: HashMap<Local, String>,
}

/// A check of the body that a path comes to. A check written once may be in the body several
/// times: a `defer`'s body where each way out of its scope runs it, an `ensures` and a
/// method's invariants at each `return`. It cannot pass only if none of them can
/// ([`reports`]).
struct Seen {
    /// Where it is written, and its class: a call that may break a `requires` is of the
    /// class of a broken one.
    range: TextRange,
    class: TrapClass,
    /// For a call, the function it runs (two calls may be written at one place: a `for`'s
    /// `into_iter` and `next`); `None` for an `Assert`.
    callee: Option<FnId>,
    /// Whether one in its block is reported ([`loud`]).
    loud: bool,
    /// If the facts refute it: what the message says of it, and what is known of its
    /// values. `None` for one that may pass.
    refuted: Option<(String, String)>,
}

/// What the pass that reads a callee's conditions keeps ([`summary`]).
#[derive(Default)]
pub(super) struct Reading {
    summary: Summary,
    /// Whether a parameter may have been written since the entry, and whether anything in
    /// memory may have been: a condition after that is not one of the arguments as given.
    params: bool,
    memory: bool,
}

/// What a function's own body says of every call of it, as far as the pass reads it: the
/// comparisons of `int`s and lengths over its parameters that its entry asserts or it gives.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Summary {
    /// How many arguments a call of it gives: its parameters, then its effects' handlers.
    args: usize,
    /// Each `requires` that is such a comparison, checked on entry before anything is
    /// written.
    requires: Vec<Clause>,
    /// The comparison the function returns, if it does nothing else: a struct's one
    /// invariant.
    result: Option<Clause>,
}

/// A comparison `a op b` over a function's parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Clause {
    op: BinOp,
    a: Side,
    b: Side,
    /// Where it is written in the function's file, and its text there if the file is the
    /// program's.
    range: TextRange,
    text: Option<String>,
}

/// One side of a [`Clause`]: a constant, with the `int` or the length at a place of a
/// parameter added if it has one.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Side {
    /// Which value, of which parameter (the first is 0), by which path from it.
    of: Option<(Kind, u32, Vec<Projection>)>,
    add: i128,
    /// How the place's value is named in a message: `amount`, `xs.len()`.
    shown: String,
}

/// A call: of `callee` with `args`, its result to `dest`, written at `range`.
pub(super) struct Called<'a> {
    pub(super) callee: &'a Callee,
    pub(super) args: &'a [Operand],
    pub(super) dest: &'a Place,
    pub(super) range: TextRange,
}

impl Side {
    /// The side as it would be written: `amount`, `n + 1`, `0`.
    fn text(&self) -> String {
        match (&self.of, self.add) {
            (None, c) => c.to_string(),
            (Some(_), 0) => self.shown.clone(),
            (Some(_), c) if c > 0 => format!("{} + {c}", self.shown),
            (Some(_), c) => format!("{} - {}", self.shown, -c),
        }
    }
}

impl Clause {
    /// The clause as it is written, or as it would be.
    fn written(&self) -> String {
        let op = match self.op {
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::Eq => "==",
            _ => "!=",
        };
        (self.text.clone()).unwrap_or_else(|| format!("{} {op} {}", self.a.text(), self.b.text()))
    }
}

/// The checks of `owner`'s body that cannot pass (E1104): of a function of the program's
/// files, as written.
#[salsa::tracked(returns(ref))]
pub(crate) fn certain_checks<'db>(db: &'db dyn Db, owner: Owner<'db>) -> Vec<Diagnostic> {
    let program = owner.program(db);
    let items = moddil_sema::item_tree(db, program);
    // Not a test, whose traps may be what it is there for, nor a closure, which an isolated
    // scope's body is (`contract.certain.2`).
    let Item::Fn(f) = owner.item(db) else {
        return Vec::new();
    };
    let sig = &items.fns[f];
    if !sig.src.is_file() || sig.template.is_some() || sig.is_const_item() {
        return Vec::new();
    }
    let Some(body) = mir(db, owner).as_ref() else {
        return Vec::new();
    };
    let checks = body.blocks.iter().any(|b| {
        !b.cleanup
            && (matches!(b.terminator, Terminator::Call { .. })
                || (b.statements.iter()).any(|s| matches!(s, Statement::Assert { .. })))
    });
    if !checks {
        return Vec::new();
    }
    let mono = Mono::new(db, program, *program.target(db));
    let mut pass = Pass::new(&mono, body);
    pass.report = Some(Report {
        db,
        program,
        loud: loud(body),
        seen: Vec::new(),
        unwinding: unwinding(body),
        clauses: HashMap::new(),
        told: HashMap::new(),
    });
    pass.run();
    let report = pass.report.take();
    report
        .map(|r| reports(&r.seen, &r.unwinding, &r.clauses))
        .unwrap_or_default()
}

/// The checks cleanup code has a copy of, by their places and classes: an `Assert`, and a call,
/// which may break a `requires`. A `defer`'s body runs while a trap or a cancellation unwinds
/// too, from wherever that began. Not a struct's invariant, which is asked however a function
/// is left (`contract.invariant.1`): one that no way of returning or failing leaves holding
/// is reported, whatever unwinding out of the function would find.
fn unwinding(body: &Body) -> HashSet<(TextRange, TrapClass)> {
    let mut all = HashSet::new();
    for block in body.blocks.iter().filter(|b| b.cleanup) {
        for s in &block.statements {
            if let Statement::Assert { trap, range, .. } = s
                && *trap != TrapClass::Invariant
            {
                all.insert((*range, *trap));
            }
        }
        if let Terminator::Call { range, .. } = &block.terminator {
            all.insert((*range, TrapClass::Precondition));
        }
    }
    all
}

/// The diagnostics of the checks `seen`: one for each check written that cannot pass
/// whichever way control comes to it. Every copy of it a path comes to is refuted, one of
/// them where it is reported, and cleanup code has none. Where the copies know different
/// values, the message gives each.
fn reports(
    seen: &[Seen],
    unwinding: &HashSet<(TextRange, TrapClass)>,
    clauses: &HashMap<(TextRange, FnId), TextRange>,
) -> Vec<Diagnostic> {
    let mut checks: Vec<(TextRange, TrapClass, Option<FnId>)> =
        seen.iter().map(|s| (s.range, s.class, s.callee)).collect();
    checks.sort_by_key(|(range, class, callee)| {
        // An `Assert` after the calls written where it is.
        let callee = callee.map_or(usize::MAX, FnId::index);
        (range.start, range.end, *class as u8, callee)
    });
    checks.dedup();
    let mut out = Vec::new();
    for check in checks {
        let copies = || {
            seen.iter()
                .filter(|s| (s.range, s.class, s.callee) == check)
        };
        if unwinding.contains(&(check.0, check.1))
            || copies().any(|s| s.refuted.is_none())
            || !copies().any(|s| s.loud)
        {
            continue;
        }
        let mut ways: Vec<&(String, String)> = Vec::new();
        for way in copies().filter_map(|s| s.refuted.as_ref()) {
            if !ways.contains(&way) {
                ways.push(way);
            }
        }
        let with = |(what, known): &(String, String)| match known.is_empty() {
            true => what.clone(),
            false => format!("{what}: {known}"),
        };
        let message = match &ways[..] {
            [one] => with(one),
            [first, rest @ ..] if rest.iter().all(|w| w.0 == first.0) => {
                let known: Vec<&str> = (ways.iter().map(|w| w.1.as_str()))
                    .filter(|k| !k.is_empty())
                    .collect();
                format!(
                    "{}, whichever way control comes to it: {}",
                    first.0,
                    known.join("; or ")
                )
            }
            _ => ways
                .iter()
                .map(|w| with(w))
                .collect::<Vec<_>>()
                .join("; or "),
        };
        let mut d = Diagnostic::error(Code::E1104, check.0, message);
        if let Some(f) = check.2
            && let Some(&clause) = clauses.get(&(check.0, f))
        {
            d = d.with_label(clause, "the clause it breaks");
        }
        out.push(d);
    }
    out
}

/// What `owner`'s body, a function's, says of every call of it.
#[salsa::tracked(returns(ref))]
fn summary<'db>(db: &'db dyn Db, owner: Owner<'db>) -> Summary {
    let program = owner.program(db);
    let Some(body) = mir(db, owner).as_ref() else {
        return Summary::default();
    };
    let mono = Mono::new(db, program, *program.target(db));
    let mut summary = Pass::new(&mono, body).summarise();
    // Each clause as it is written, if a file of the program's has it.
    if let Some(file) = body.src.file()
        && let Some(file) = program.files(db).get(file.index())
    {
        let text = file.source.text(db);
        for clause in &mut summary.requires {
            let (from, to) = (clause.range.start as usize, clause.range.end as usize);
            clause.text = (text.get(from..to))
                .map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|t| !t.is_empty() && t.len() <= 80);
        }
    }
    summary
}

/// For each block of `body`, whether a check in it is reported: whether it is reached
/// whatever the target is. A block one side of an `if const` on the target alone leads to is
/// compiled for some targets only, and what it does there is not this program's on another
/// (`comptime.target.1`).
fn loud(body: &Body) -> Vec<bool> {
    let n = body.blocks.len();
    let on_target = |b: usize| {
        matches!(
            body.blocks[b].terminator,
            Terminator::SwitchBool {
                cond: Operand::Const(Const::Target(_)),
                ..
            }
        )
    };
    let switches: Vec<usize> = (0..n).filter(|&b| on_target(b)).collect();
    if switches.is_empty() {
        return vec![true; n];
    }
    // The blocks reached where each such branch goes the way `side` says, or no way.
    let reached = |side: &dyn Fn(usize) -> Option<bool>| {
        let mut seen = vec![false; n];
        let mut todo = vec![0];
        seen[0] = true;
        while let Some(b) = todo.pop() {
            let next = body.blocks[b].terminator.successors();
            let next = match (&body.blocks[b].terminator, on_target(b)) {
                (Terminator::SwitchBool { then, else_, .. }, true) => match side(b) {
                    Some(true) => vec![*then],
                    Some(false) => vec![*else_],
                    None => Vec::new(),
                },
                _ => next.to_vec(),
            };
            for to in next {
                if !std::mem::replace(&mut seen[to.index()], true) {
                    todo.push(to.index());
                }
            }
        }
        seen
    };
    // Past a few of them, every way through is too many: only what none leads to.
    if switches.len() > 6 {
        return reached(&|_| None);
    }
    let mut loud = vec![true; n];
    for ways in 0..1u32 << switches.len() {
        let seen = reached(&|b| {
            let at = switches.iter().position(|&s| s == b)?;
            Some(ways >> at & 1 == 1)
        });
        for (l, s) in loud.iter_mut().zip(seen) {
            *l &= s;
        }
    }
    loud
}

/// Whether a check of this class that cannot pass is reported where it is: one the language
/// makes, not one written to trap (an `assert`, `contract.certain.2`), and not a `requires`,
/// which is reported at the call that breaks it.
fn reported(class: TrapClass) -> bool {
    matches!(
        class,
        TrapClass::Overflow
            | TrapClass::DivisionByZero
            | TrapClass::IndexOutOfBounds
            | TrapClass::Invariant
            | TrapClass::Refinement
    )
}

/// A range of values, as a message says it: `5`, `at least 5`. Nothing for every value from
/// `floor` up, nor for a bound so far out that it says little.
fn say((least, greatest): (i128, i128), floor: i128) -> Option<String> {
    const FAR: i128 = 1 << 62;
    match (least > floor.max(-FAR), greatest < FAR) {
        _ if least == greatest => Some(least.to_string()),
        (true, true) => Some(format!("from {least} to {greatest}")),
        (true, false) => Some(format!("at least {least}")),
        (false, true) => Some(format!("at most {greatest}")),
        (false, false) => None,
    }
}

impl<'db> Pass<'_, 'db> {
    /// The checks seen so far were of facts that had not settled: they are seen again.
    pub(super) fn forget_found(&mut self) {
        if let Some(report) = &mut self.report {
            report.seen.clear();
        }
        self.forget_read();
    }

    /// A check in block `b` that a path comes to: one that cannot pass, with what the
    /// message says and what is known, or one that may.
    fn see(
        &mut self,
        b: usize,
        (range, class, callee): (TextRange, TrapClass, Option<FnId>),
        refuted: Option<(String, String)>,
    ) {
        if let Some(report) = &mut self.report {
            report.seen.push(Seen {
                range,
                class,
                callee,
                loud: report.loud[b],
                refuted,
            });
        }
    }

    /// What the message says of an `Assert` of `class` that cannot pass.
    fn traps(class: TrapClass) -> String {
        format!("this traps whenever it runs, {}", class.name())
    }

    /// Whether the facts give that `cond` is `value`, wherever control comes here.
    fn certainly(&mut self, st: &State, cond: &Cond, value: bool) -> bool {
        let zero = Lin::constant(0);
        match (cond, value) {
            (Cond::InBounds(i, len), false) => {
                st.le(&self.terms, i.plus(1), zero) || st.le(&self.terms, *len, *i)
            }
            (Cond::SpanOk(a, b, len), false) => {
                st.le(&self.terms, a.plus(1), zero)
                    || st.le(&self.terms, b.plus(1), *a)
                    || st.le(&self.terms, len.plus(1), *b)
            }
            (Cond::Overflows(op, a, b, all), true) => {
                let ((a0, a1), (b0, b1)) = (self.range(st, a, *all), self.range(st, b, *all));
                // Facts that contradict each other give no range: nothing is certain.
                if a0 > a1 || b0 > b1 {
                    return false;
                }
                // The type's bounds: the result is past one of them whatever the operands are.
                let (lo, hi) = *all;
                match op {
                    BinOp::Add => a0.saturating_add(b0) > hi || a1.saturating_add(b1) < lo,
                    BinOp::Sub => a0.saturating_sub(b1) > hi || a1.saturating_sub(b0) < lo,
                    BinOp::Mul => {
                        let all =
                            [(a0, b0), (a0, b1), (a1, b0), (a1, b1)].map(|(x, y)| x.checked_mul(y));
                        all.iter().all(|x| x.is_some_and(|x| x > hi))
                            || all.iter().all(|x| x.is_some_and(|x| x < lo))
                    }
                    // The least value by -1 alone, of a type that has values below zero.
                    BinOp::Div => lo < 0 && (a0, a1) == (lo, lo) && (b0, b1) == (-1, -1),
                    _ => false,
                }
            }
            (Cond::Variant(..), _) => false,
            _ => self.proven(st, cond, value),
        }
    }

    /// Whether the facts `st` can all hold: no two contradict each other. Where they cannot,
    /// no path comes to the point they are of.
    fn consistent(&self, st: &State) -> bool {
        if st.cases.values().any(|c| c.is_empty()) {
            return false;
        }
        let exact = |x: super::Term, c: i128| {
            let x = st.canon(x);
            st.range(&self.terms, x) == (c, c)
        };
        if st.not.iter().any(|&(x, c)| exact(x, c)) {
            return false;
        }
        if st.le.is_empty() {
            return true;
        }
        // No way round the facts' steps, and what each term is between, is shorter than
        // nothing.
        let reach = st.le.reach(&self.terms);
        let steps = &reach.steps;
        let mut far = vec![0i128; steps.nodes.len()];
        for _ in 0..=steps.nodes.len() {
            let mut changed = false;
            let mut step = |far: &mut Vec<i128>, from: usize, to: usize, c: i128| {
                if far[from] + c < far[to] {
                    far[to] = far[from] + c;
                    changed = true;
                }
            };
            for &(a, b, c) in &steps.steps {
                step(&mut far, a as usize, b as usize, c);
            }
            for (i, &(greatest, least)) in steps.bounds.iter().enumerate() {
                if i != steps.zero {
                    step(&mut far, i, steps.zero, greatest);
                    step(&mut far, steps.zero, i, least);
                }
            }
            if !changed {
                return true;
            }
        }
        false
    }

    /// An `Assert` of `cond`, which the facts do not prove: one that cannot pass if they
    /// refute it, and nothing after it is reached then.
    pub(super) fn cannot_pass(
        &mut self,
        b: usize,
        st: &mut State,
        cond: &Cond,
        expected: bool,
        (class, range, computed): (TrapClass, TextRange, &Statement),
    ) {
        if self.report.is_none() || st.dead {
            return;
        }
        if !self.certainly(st, cond, !expected) {
            if reported(class) {
                self.see(b, (range, class, None), None);
            }
            return;
        }
        if reported(class) && self.consistent(st) {
            let known = self.values(st, cond, computed, class);
            self.see(b, (range, class, None), Some((Self::traps(class), known)));
        }
        st.dead = true;
    }

    /// An `Assert` the facts prove: if they refute it too, they contradict each other, and
    /// no path comes here.
    pub(super) fn both(
        &mut self,
        b: usize,
        st: &mut State,
        cond: &Cond,
        expected: bool,
        (class, range): (TrapClass, TextRange),
    ) {
        if self.report.is_none() || st.dead {
            return;
        }
        if self.certainly(st, cond, !expected) {
            st.dead = true;
        } else if reported(class) {
            self.see(b, (range, class, None), None);
        }
    }

    /// An `Assert` that the `bool` `cond` gives is `expected`, with no condition known in its
    /// block: one that cannot pass if it is never that, as a call's result may be known not
    /// to be.
    pub(super) fn never(
        &mut self,
        b: usize,
        st: &mut State,
        here: &InBlock,
        cond: &Operand,
        expected: bool,
        (class, range): (TrapClass, TextRange),
    ) {
        let Some(report) = &self.report else {
            return;
        };
        if st.dead {
            return;
        }
        let (never_true, never_false) = Self::constant(st, here, cond);
        if !(if expected { never_true } else { never_false }) {
            if reported(class) {
                self.see(b, (range, class, None), None);
            }
            return;
        }
        let local = match cond {
            Operand::Copy(p) | Operand::Move(p) => p.local,
            Operand::Const(_) => Local(u32::MAX),
        };
        // Only what a call told of is reported: its callee's condition, refuted at the call.
        if let Some(known) = report.told.get(&local).cloned()
            && reported(class)
            && self.consistent(st)
        {
            self.see(b, (range, class, None), Some((Self::traps(class), known)));
        }
        st.dead = true;
    }

    /// A branch on `cond`: the side its condition never takes is not reached. `yes` and `no`
    /// are the facts before it, for each side.
    pub(super) fn taken_by(&mut self, yes: &mut State, no: &mut State, cond: &Cond) {
        if self.report.is_none() {
            return;
        }
        if self.certainly(no, cond, false) {
            yes.dead = true;
        }
        if self.certainly(no, cond, true) {
            no.dead = true;
        }
    }

    /// A branch on an operand with no condition known in its block: a constant, or a local
    /// known never to be true or never false.
    pub(super) fn taken_of(
        &mut self,
        yes: &mut State,
        no: &mut State,
        here: &InBlock,
        cond: &Operand,
    ) {
        if self.report.is_none() {
            return;
        }
        match Self::constant(no, here, cond) {
            (true, _) => yes.dead = true,
            (_, true) => no.dead = true,
            _ => {}
        }
    }

    /// Whether the `bool` an operand gives is never true, and whether it is never false.
    fn constant(st: &State, here: &InBlock, o: &Operand) -> (bool, bool) {
        match o {
            Operand::Const(Const::Bool(v)) => (!v, *v),
            Operand::Copy(p) | Operand::Move(p) if p.projection.is_empty() => {
                match (here.bools.get(&p.local), st.flags.get(&p.local)) {
                    (Some(v), _) => (!v, *v),
                    (None, Some(flag)) => (flag.yes.is_none(), flag.no.is_none()),
                    (None, None) => (false, false),
                }
            }
            _ => (false, false),
        }
    }

    /// Whether this is a pass that asks more of a body than which checks pass: one that
    /// reports, or one that reads a callee's conditions. Such a pass follows a little more
    /// than the one that removes checks does ([`Pass::lent`], a `bool` copied).
    pub(super) fn asks(&self) -> bool {
        self.report.is_some() || self.reading.is_some()
    }

    /// `p` as the place it is, where it reads through a borrow this block made of a place
    /// that stays where it is: `*r` is `x.f` after `r = &x.f`.
    pub(super) fn lent(&self, here: &InBlock, p: &Place) -> Place {
        match (p.projection.split_first(), here.points.get(&p.local)) {
            (Some((Projection::Deref, rest)), Some(of)) if self.asks() => {
                let mut place = of.clone();
                place.projection.extend_from_slice(rest);
                place
            }
            _ => p.clone(),
        }
    }

    /// What is known of the values of `cond`, which the facts refute, for a message.
    /// `computed` is the statement that computed it.
    fn values(
        &mut self,
        st: &State,
        cond: &Cond,
        computed: &Statement,
        class: TrapClass,
    ) -> String {
        let what = match computed {
            Statement::Assign(_, Rvalue::InBounds(_, p) | Rvalue::SpanOk(_, _, p))
                if matches!(self.body.place_ty(self.items, p), Ty::Array(..)) =>
            {
                "an array"
            }
            _ => "a slice",
        };
        let terms = &self.terms;
        let range = |l: &Lin| st.range(terms, *l);
        let exact = |l: &Lin| Some(range(l)).filter(|(a, b)| a == b).map(|(a, _)| a);
        let zero = Lin::constant(0);
        match cond {
            Cond::InBounds(i, len) => {
                let (i0, i1) = range(i);
                let (_, len1) = range(len);
                let index = match exact(i) {
                    Some(i) => format!("index {i}"),
                    None if i1 < 0 => format!("an index of at most {i1}"),
                    None => format!("an index of at least {i0}"),
                };
                let length = match exact(len) {
                    Some(len) => format!("length {len}"),
                    None => format!("length at most {len1}"),
                };
                if i1 < 0 {
                    format!("{index} of {what}")
                } else if i0 >= len1 {
                    format!("{index} of {what} of {length}")
                } else {
                    format!("the index is not below the length of {what}")
                }
            }
            Cond::SpanOk(a, b, len) => {
                let part = match (exact(a), exact(b)) {
                    (Some(a), Some(b)) => format!("the part {a}..{b}"),
                    _ => "the part".to_string(),
                };
                if st.le(terms, a.plus(1), zero) {
                    format!("{part} of {what} starts below 0")
                } else if st.le(terms, b.plus(1), *a) {
                    format!("{part} of {what} ends before it starts")
                } else {
                    match (say(range(b), 0), say(range(len), 0)) {
                        (Some(to), Some(len)) if exact(b).is_some() => {
                            format!("{part} of {what} ends at {to}, and the length is {len}")
                        }
                        (Some(to), Some(len)) => {
                            format!(
                                "{part} of {what} ends past the length: its end is {to}, and \
                                 the length is {len}"
                            )
                        }
                        _ => format!("{part} of {what} ends past the length"),
                    }
                }
            }
            Cond::Overflows(op, a, b, all) => {
                let sign = match op {
                    BinOp::Add => "+",
                    BinOp::Sub => "-",
                    BinOp::Mul => "*",
                    _ => "/",
                };
                let (a, b) = (self.range(st, a, *all), self.range(st, b, *all));
                // What the result is not: a sized type is told by its bounds alone.
                let of = match *all {
                    (MIN, MAX) => "an `int`".to_string(),
                    (lo, hi) => format!("a number of its type, from {lo} to {hi}"),
                };
                match (say(a, all.0), say(b, all.0)) {
                    (Some(x), Some(y)) if a.0 == a.1 && b.0 == b.1 => {
                        format!("`{x} {sign} {y}` is not {of}")
                    }
                    (Some(x), Some(y)) => format!(
                        "the result of `{sign}` is not {of}, the left operand being {x} and \
                         the right {y}"
                    ),
                    _ => format!("the result of `{sign}` is not {of}"),
                }
            }
            Cond::Compare(..) if class == TrapClass::DivisionByZero => {
                "the divisor is 0".to_string()
            }
            Cond::Compare(..) | Cond::Variant(..) => "its condition does not hold".to_string(),
        }
    }

    /// The function a call of `callee` runs and what its body says of every call, if it is
    /// one function with a body whose conditions are worth reading: one with a `requires`, or
    /// a struct's invariants.
    fn summary_of(&self, callee: &Callee) -> Option<(FnId, &'db Summary)> {
        let report = self.report.as_ref()?;
        let f = match callee {
            Callee::Fn { func, .. } => *func,
            Callee::Trait { .. } => {
                if callee.args().iter().any(Ty::has_param) {
                    return None;
                }
                match &*self.mono.call(callee, &[]) {
                    Call::Direct(instance, None) => match instance.item {
                        Item::Fn(f) => f,
                        _ => return None,
                    },
                    _ => return None,
                }
            }
        };
        if !matches!(self.mono.kind(f), FnKind::Body(None)) {
            return None;
        }
        let owner = Owner::new(report.db, report.program, Item::Fn(f));
        let sig = &self.items.fns[f];
        let read =
            sig.name == "__holds" || !moddil_sema::body(report.db, owner).body.requires.is_empty();
        read.then(|| (f, summary(report.db, owner)))
    }

    /// One side of a callee's clause, as the facts here speak of it for the arguments `args`.
    fn side_here(
        &mut self,
        st: &State,
        here: &InBlock,
        side: &Side,
        args: &[Operand],
    ) -> Option<Lin> {
        let Some((kind, param, path)) = &side.of else {
            return Some(Lin::constant(side.add));
        };
        match args.get(*param as usize)? {
            Operand::Const(Const::Int(c)) if path.is_empty() && *kind == Kind::Int => {
                Some(Lin::constant(i128::from(*c) + side.add))
            }
            Operand::Const(_) => None,
            Operand::Copy(p) | Operand::Move(p) => {
                // Through a borrow made in this block of a place that stays where it is,
                // the place itself.
                let lent = match path.first() {
                    Some(Projection::Deref) if p.projection.is_empty() => (here.points)
                        .get(&p.local)
                        .cloned()
                        .or_else(|| here.borrows.get(&p.local).map(|l| Place::local(*l))),
                    _ => None,
                };
                let mut place = match &lent {
                    Some(of) => of.clone(),
                    None => p.clone(),
                };
                let rest = &path[usize::from(lent.is_some())..];
                place.projection.extend_from_slice(rest);
                let term = self.term(*kind, &place)?;
                Some(st.canon(term).plus(side.add))
            }
        }
    }

    /// A callee's clause as a condition of the facts here, for the arguments `args`, and what
    /// is known of the values it names.
    fn clause_here(
        &mut self,
        st: &State,
        here: &InBlock,
        clause: &Clause,
        args: &[Operand],
    ) -> Option<(Cond, Vec<String>)> {
        let a = self.side_here(st, here, &clause.a, args)?;
        let b = self.side_here(st, here, &clause.b, args)?;
        let mut known = Vec::new();
        for (side, lin) in [(&clause.a, a), (&clause.b, b)] {
            let Some((kind, ..)) = &side.of else {
                continue;
            };
            let floor = if *kind == Kind::Int { MIN } else { 0 };
            if let Some(value) = say(st.range(&self.terms, lin.plus(-side.add)), floor) {
                known.push(format!("`{}` is {value}", side.shown));
            }
        }
        Some((Cond::Compare(clause.op, a, b), known))
    }

    /// A call in block `b`, before anything it writes is
    /// taken to be written: reported if the arguments break a `requires` of the function it
    /// runs, whatever they are. It gives what the call's result is, if that is a condition of
    /// the callee's the facts refute: `false`.
    pub(super) fn called(
        &mut self,
        b: usize,
        st: &mut State,
        here: &InBlock,
        Called {
            callee,
            args,
            dest,
            range,
        }: Called<'_>,
    ) -> Option<bool> {
        let report = self.report.as_mut()?;
        report.told.remove(&dest.local);
        if st.dead {
            return None;
        }
        let (f, summary) = self.summary_of(callee)?;
        // The arguments are the callee's parameters, one for one.
        if summary.args != args.len() {
            return None;
        }
        let mut may_pass = !summary.requires.is_empty();
        for clause in &summary.requires {
            let Some((cond, known)) = self.clause_here(st, here, clause, args) else {
                continue;
            };
            if self.certainly(st, &cond, false)
                && !self.certainly(st, &cond, true)
                && self.consistent(st)
            {
                // The values are of the callee's names, not of any the caller has.
                let name = &self.items.fns[f].name;
                let known = match &known[..] {
                    [] => String::new(),
                    [one] => format!("`{name}`'s {one}"),
                    [one, other, ..] => format!("`{name}`'s {one} and its {other}"),
                };
                let what = format!(
                    "this call breaks `requires {}` of `{name}` whenever it runs",
                    clause.written()
                );
                self.see(
                    b,
                    (range, TrapClass::Precondition, Some(f)),
                    Some((what, known)),
                );
                // A second label at the clause, where the one file has both.
                let same_file = self.items.fns[f].src == self.body.src;
                if let Some(report) = self.report.as_mut().filter(|_| same_file) {
                    report.clauses.insert((range, f), clause.range);
                }
                st.dead = true;
                may_pass = false;
                break;
            }
        }
        if may_pass {
            self.see(b, (range, TrapClass::Precondition, Some(f)), None);
        }
        if st.dead {
            return None;
        }
        let clause = summary.result.as_ref()?;
        if !dest.projection.is_empty() || self.taken[dest.local.index()] {
            return None;
        }
        let (cond, known) = self.clause_here(st, here, clause, args)?;
        let refuted = self.certainly(st, &cond, false)
            && !self.certainly(st, &cond, true)
            && self.consistent(st);
        if !refuted {
            return None;
        }
        let known = if known.is_empty() {
            format!("`{}` does not hold", clause.written())
        } else {
            format!(
                "`{}` does not hold: {}",
                clause.written(),
                known.join(" and ")
            )
        };
        (self.report.as_mut()?).told.insert(dest.local, known);
        Some(false)
    }

    /// A call of `callee` returned, into `dest`: no path comes there if it is a function that
    /// never returns.
    pub(super) fn came_back(&self, st: &mut State, callee: &Callee, dest: &Place) {
        if self.report.is_some()
            && ((self.items.fns.get(callee.func())).is_some_and(|f| f.ret == Ty::Never)
                || self.body.place_ty(self.items, dest) == Ty::Never)
        {
            st.dead = true;
        }
    }

    /// What a `bool` local a call gave is known to be, as a fact of the local.
    pub(super) fn given(&self, st: &mut State, local: Local, value: bool) {
        let flag = Flag {
            yes: value.then(Vec::new),
            no: (!value).then(Vec::new),
        };
        self.flag(st, local, flag);
    }

    /// The comparisons `body`'s entry asserts as its `requires`, and the one it returns if
    /// it does nothing else: those of the blocks from its entry that one way alone leads
    /// through, over its parameters as they were given.
    fn summarise(mut self) -> Summary {
        self.reading = Some(Reading::default());
        let (mut st, mut b) = (State::default(), 0);
        let mut seen = vec![false; self.body.blocks.len()];
        while !std::mem::replace(&mut seen[b], true) {
            let mut out = Vec::new();
            self.block(b, st, &mut |to, st| out.push((to, st)), &mut Vec::new());
            let straight = matches!(
                self.body.blocks[b].terminator,
                Terminator::Goto(_) | Terminator::Call { on_error: None, .. }
            );
            match out.pop() {
                Some((to, next)) if straight && out.is_empty() => (b, st) = (to, next),
                _ => break,
            }
        }
        let mut summary = self.reading.take().map(|r| r.summary).unwrap_or_default();
        summary.args = self.body.arg_count;
        summary
    }

    /// One side of a comparison in the body being read, if it is of a parameter as given.
    fn side(&self, st: Option<&State>, lin: Lin) -> Option<Side> {
        if lin.term == ZERO {
            return Some(Side {
                of: None,
                add: lin.add,
                shown: String::new(),
            });
        }
        let reading = self.reading.as_ref()?;
        let d = &self.terms.data[lin.term.0 as usize];
        let param = d.place.local.index();
        if reading.params
            || (d.memory && reading.memory)
            || d.kind == Kind::BufLen
            || !(1..=self.body.arg_count).contains(&param)
        {
            return None;
        }
        // How it is named: the parameter and the fields from it, or the fields of `self`. A
        // parameter that is a pattern has no name: the value has the name the pattern binds
        // it to, if a local of that name holds it, and is the argument by its number if not.
        let named =
            (self.body.locals[param].name.clone()).filter(|n| !n.starts_with('{') && n != "_");
        let bound = || {
            let (same, locals) = (&st?.same, &self.body.locals);
            same.iter().find_map(|(t, of)| {
                let place = &self.terms.data[t.0 as usize].place;
                let is =
                    *of == Lin {
                        term: lin.term,
                        add: 0,
                    } && place.projection.is_empty();
                (locals[place.local.index()].name.clone())
                    .filter(|n| is && !n.starts_with('{') && n != "_")
            })
        };
        if named.is_none()
            && let Some(name) = bound()
        {
            return Some(Side {
                of: Some((d.kind, (param - 1).fit::<u32>(), d.place.projection.clone())),
                add: lin.add,
                shown: match d.kind {
                    Kind::Int => name,
                    _ => format!("{name}.len()"),
                },
            });
        }
        let mut shown = named.or_else(|| Some(format!("(argument {param})")));
        for (k, proj) in d.place.projection.iter().enumerate() {
            let Projection::Field(n) = proj else {
                continue;
            };
            let field = match self.body.prefix_ty(self.items, &d.place, k) {
                Ty::Adt(a, ..) if !self.items.adts[a].is_enum => {
                    (self.items.adts[a].variants.first())
                        .and_then(|v| v.fields.get(*n as usize))
                        .map(|f| f.name.clone())
                }
                _ => None,
            };
            let field = field.unwrap_or_else(|| n.to_string());
            shown = Some(match shown {
                Some(s) if s != "self" => format!("{s}.{field}"),
                _ => field,
            });
        }
        let shown = shown.unwrap_or_else(|| "a value".to_string());
        Some(Side {
            of: Some((d.kind, (param - 1).fit::<u32>(), d.place.projection.clone())),
            add: lin.add,
            shown: match d.kind {
                Kind::Int => shown,
                _ => format!("{shown}.len()"),
            },
        })
    }

    /// A clause of the body being read, if both its sides are of the parameters as given.
    fn clause(&self, st: Option<&State>, cond: &Cond, range: TextRange) -> Option<Clause> {
        let Cond::Compare(op, a, b) = cond else {
            return None;
        };
        Some(Clause {
            op: *op,
            a: self.side(st, *a)?,
            b: self.side(st, *b)?,
            range,
            text: None,
        })
    }

    /// An `Assert` of `class` in the body being read, before its condition is looked at. One
    /// that is no `requires` may trap first: what a clause computes (`requires n + 1 > 0`
    /// overflows for the greatest `n`), so that clause and those after it are not read, or
    /// a call would be said to break one of them where it traps otherwise.
    pub(super) fn asserted(&mut self, class: TrapClass) {
        if class != TrapClass::Precondition
            && let Some(reading) = &mut self.reading
        {
            reading.params = true;
        }
    }

    /// An `Assert` of `cond` in the body being read, where the facts are `st`: a `requires`,
    /// if it is of that class.
    pub(super) fn read(&mut self, st: &State, cond: &Cond, class: TrapClass, range: TextRange) {
        if self.reading.is_none() || class != TrapClass::Precondition {
            return;
        }
        if let Some(clause) = self.clause(Some(st), cond, range)
            && let Some(reading) = &mut self.reading
        {
            reading.summary.requires.push(clause);
        }
    }

    /// The body being read returns, from a block that knows these conditions.
    pub(super) fn returned(&mut self, here: &InBlock) {
        if self.reading.is_none() {
            return;
        }
        let result = (here.conds.get(&Local::RETURN))
            .and_then(|(cond, _)| self.clause(None, cond, TextRange::default()));
        if let Some(reading) = &mut self.reading {
            reading.summary.result = result;
        }
    }

    /// The body being read writes `to`.
    pub(super) fn wrote(&mut self, to: &Place) {
        let memory = to.is_indirect() || self.taken[to.local.index()];
        let param = (1..=self.body.arg_count).contains(&to.local.index());
        if let Some(reading) = &mut self.reading {
            reading.memory |= memory;
            reading.params |= param;
        }
    }

    /// The body being read calls a function, which may write what is in memory unless it is
    /// one known not to, and its result goes to `dest`.
    pub(super) fn wrote_by_call(&mut self, known: Option<Known>, dest: &Place) {
        let reads = matches!(
            known,
            Some(Known::SliceLen | Known::BufLen | Known::BufSlice | Known::Convert(_))
        );
        if !reads {
            self.wrote_all();
        }
        self.wrote(dest);
    }

    /// The body being read does what may write anything.
    pub(super) fn wrote_all(&mut self) {
        if let Some(reading) = &mut self.reading {
            reading.memory = true;
            reading.params = true;
        }
    }
}
