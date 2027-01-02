//! A callee's `ensures` as facts where a call of it returns (`contract.ensures.1`): the function
//! checks each before it returns, so past the call it holds, and the checks it implies in the
//! caller are proven by it.
//!
//! [`ensures`] reads a function's clauses from the body every instance of it shares
//! ([`crate::mir`]), not from its source: what it gives is what that body checks. A clause is
//! read where the body asserts it ([`TrapClass::Postcondition`]), as the facts of [`super`]
//! have its condition there: a comparison of `int`s and lengths, or the comparisons an `&&`
//! of them gives. Each side is a constant and, if it has one, a value the caller can name:
//!
//! - the **result** (`result`, a field of it, the length of a slice it is a borrow of);
//! - a **parameter's** value, or what is reached from it by fields and borrows. A parameter
//!   the body never writes and whose address it never takes is the argument still. What is
//!   read through a borrow is read where the clause is checked: the value the call left;
//! - a value **kept on entry**: what `old(e)` names, or any local written once, before the
//!   body wrote a parameter or anything in memory.
//!
//! A clause is given only if every way to a `return` passes its check and then writes nothing
//! it reads: not the result's local, and, for a clause that reads memory, nothing in memory
//! (the clauses are checked once the body's scopes are left and its `defer` blocks have run,
//! but the parameters are dropped after them). So the body need not be trusted to check a
//! clause the way the builder does today: one it does not check at every `return` is not
//! read. A function a closure may `escape` to returns from its cleanup code
//! (`expr.escape.1`), where its clauses are checked but not read, and so gives none.
//!
//! [`Pass::ensured`] and [`Pass::ensure`] note the clauses at a call the pass that removes
//! checks follows: one that names an instance of a function with a body, which no runner does
//! itself ([`Call::Direct`]). The values a clause reads of the arguments are those before the
//! call; the others, after everything the call may write is taken to be written. The way a
//! call leaves by an error is given nothing. A method called through `dyn` names no function,
//! and a trait's own clauses (`contract.trait.1`), checked in a function of their own, are not
//! read.
//!
//! A function may take its own `ensures` for a fact at a call of itself. That is sound: if a
//! check removed were to fail, take the first to in a run; every fact it was proven by is of a
//! call that returned before it, whose own checks, removed or not, passed; so it passes.

use moddil_cast::Fit;
use moddil_sema::FnId;
use std::collections::{BTreeSet, HashMap};

use moddil_sema::{Callee, Db, Item, Owner};
use moddil_syntax::TextRange;

use super::facts::{Kind, Le, Lin, State, ZERO};
use super::places::{Known, Places};
use super::{Cond, Goal, InBlock, Pass, order};
use crate::{
    BinOp, Call, Const, Local, Mono, Operand, Place, Projection, Rvalue, Statement, Terminator,
    TrapClass, mir,
};

/// What a function's body ensures of every call of it that returns, as far as the pass reads
/// it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Ensures {
    /// How many arguments a call of it gives: its parameters, then its effects' handlers.
    args: usize,
    clauses: Vec<Clause>,
}

/// A comparison `a op b` that holds when the function returns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Clause {
    op: BinOp,
    a: Side,
    b: Side,
    /// Where the `ensures` it is of is written in the function's file, and its text there if
    /// the file is the program's.
    range: TextRange,
    text: Option<String>,
}

impl Clause {
    /// Whether it says what `other` does.
    fn says(&self, other: &Clause) -> bool {
        (self.op, &self.a, &self.b) == (other.op, &other.a, &other.b)
    }

    fn sides(&self) -> [&Side; 2] {
        [&self.a, &self.b]
    }
}

/// One side of a [`Clause`]: a constant, with a value the caller can name added if it has
/// one.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Side {
    of: Option<Of>,
    add: i128,
}

/// A value a clause reads.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Of {
    /// The result, or a parameter (the first is 0).
    base: Base,
    /// Which value of the place `path` leads to from it.
    kind: Kind,
    path: Vec<Projection>,
    /// Whether it is in memory, in the function's body: reached through a borrow, or in a
    /// local whose address is taken.
    memory: bool,
    /// Whether it is the value on entry, not the one where the clause is checked.
    entry: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Base {
    Result,
    Param(u32),
}

impl Of {
    /// Whether the caller reads it before the call: an argument as it gave it. If not, it is
    /// what the call left: the result, or what is in memory where the clause is checked.
    fn before(&self) -> bool {
        matches!(self.base, Base::Param(_)) && (self.entry || !self.memory)
    }
}

/// What the pass that reads a function's `ensures` keeps ([`ensures`]).
pub(super) struct Ensuring {
    /// The local the clauses name the result by: the one local the result is moved into to
    /// be checked, which nothing else writes.
    result: Option<Local>,
    /// For each local, whether the body never writes it and never takes its address: such a
    /// parameter is the argument given, wherever it is read.
    fixed: Vec<bool>,
    /// Whether it is written by one statement, and its address never taken.
    once: Vec<bool>,
    /// For each block, whether a way to its start may have written a parameter or anything
    /// in memory.
    late: Vec<bool>,
    /// For each local, whether its address is taken, by anything
    /// ([`crate::Body::address_taken`]).
    taken: Vec<bool>,
    /// The locals that keep a value read on entry, by which value of theirs it is.
    olds: HashMap<(Kind, Local), Side>,
    /// Each check of an `ensures` a path comes to, as the body was last followed, by its
    /// block and index, with the clauses read of it.
    read: Vec<(usize, usize, Vec<Clause>)>,
}

/// What `owner`'s body, a function's, ensures of every call of it that returns.
#[salsa::tracked(returns(ref))]
fn ensures<'db>(db: &'db dyn Db, owner: Owner<'db>) -> Ensures {
    let program = owner.program(db);
    let Some(body) = mir(db, owner).as_ref() else {
        return Ensures::default();
    };
    let mono = Mono::new(db, program, *program.target(db));
    let places = Places::new(&mono, body, false);
    let goal = Goal::Ensure(Ensuring::of(&places));
    let mut found = Pass::over(places, goal).ensures();
    // Each clause as it is written, if a file of the program's has it.
    if let Some(file) = body.src.file()
        && let Some(file) = program.files(db).get(file.index())
    {
        let text = file.source.text(db);
        for clause in &mut found.clauses {
            let (from, to) = (clause.range.start as usize, clause.range.end as usize);
            clause.text = (text.get(from..to))
                .map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|t| !t.is_empty() && t.len() <= 80);
        }
    }
    found
}

/// What the pass that removes checks keeps of the clauses it notes.
#[derive(Default)]
pub(super) struct Noted<'db> {
    /// What the call that ends each block runs, if its clauses are read.
    calls: HashMap<usize, Option<(FnId, &'db Ensures)>>,
    /// The clauses noted, each by its function and its index among that one's.
    pub(super) used: BTreeSet<(FnId, usize)>,
    /// A clause that is not noted, and whether none is: to find what each one proves
    /// ([`super::left`]).
    pub(super) without: Vec<(FnId, usize)>,
    pub(super) none: bool,
}

/// A side of a clause as the caller has it.
#[derive(Clone, Copy)]
enum Value {
    /// A term and a constant, of the facts past the call.
    Lin(Lin),
    /// Somewhere from the first to the second.
    Within(i128, i128),
}

/// The clauses of a call, with the sides read before it.
pub(super) struct Pending<'db> {
    func: FnId,
    all: &'db Ensures,
    before: Vec<[Option<Value>; 2]>,
}

/// Whether a write to `to` writes memory: through a borrow, or to a local whose address
/// is taken (`taken`, by anything: [`crate::Body::address_taken`]).
fn in_memory(taken: &[bool], to: &Place) -> bool {
    to.is_indirect() || taken[to.local.index()]
}

/// The local `to = r` moves the result into, if it does that: the whole of it, to be
/// named by the clauses.
fn takes_result(to: &Place, r: &Rvalue) -> Option<Local> {
    match r {
        Rvalue::Use(Operand::Move(from))
            if from.local == Local::RETURN
                && from.projection.is_empty()
                && to.projection.is_empty()
                && to.local != Local::RETURN =>
        {
            Some(to.local)
        }
        _ => None,
    }
}

impl<'a> Places<'a, '_> {
    /// What block `b`'s terminator writes: whether anything in memory, and the places.
    fn ends_writing(&self, b: usize) -> (bool, Vec<&'a Place>) {
        match &self.body().blocks[b].terminator {
            Terminator::Call {
                callee,
                args,
                dest,
                on_error,
                ..
            } => {
                // (A mark's call reads too: a refinement's predicate, `crate::marks`.)
                let reads = matches!(
                    self.known(callee, args),
                    Some(Known::SliceLen | Known::BufLen | Known::BufSlice)
                ) || self.body().mark_call(b);
                let places = [dest].into_iter().chain(on_error.iter().map(|(p, _)| p));
                (!reads, places.collect())
            }
            Terminator::Drop { place, .. } => (true, vec![place]),
            Terminator::Select { arms, chosen, .. } => {
                let mut places = vec![chosen];
                for arm in arms {
                    places.extend([&arm.result, &arm.error, &arm.failed]);
                    places.extend(&arm.send);
                }
                (true, places)
            }
            Terminator::Escape { slot, .. } => (true, vec![slot]),
            Terminator::Goto(_)
            | Terminator::SwitchBool { .. }
            | Terminator::Fail(_)
            | Terminator::Trap(..)
            | Terminator::Return
            | Terminator::Resume
            | Terminator::Unreachable => (false, Vec::new()),
        }
    }
}

impl Ensuring {
    /// What the body's own statements say of its locals, before it is followed.
    fn of(places: &Places<'_, '_>) -> Ensuring {
        let body = places.body();
        let n = body.locals.len();
        // A local a call the pass knows borrows is written by it, and is not the body's own
        // here.
        let taken = body.address_taken();
        let mut writes = vec![0u32; n];
        let mut results: Vec<Local> = Vec::new();
        let mut in_cleanup = 0;
        for (b, block) in body.blocks.iter().enumerate() {
            for s in &block.statements {
                let Statement::Assign(to, r) = s else {
                    continue;
                };
                if to.is_indirect() {
                    continue;
                }
                writes[to.local.index()] += 1;
                if let Some(result) = takes_result(to, r) {
                    results.push(result);
                    in_cleanup += u32::from(block.cleanup);
                }
            }
            for place in places.ends_writing(b).1 {
                if !place.is_indirect() {
                    writes[place.local.index()] += 1;
                }
            }
        }
        // The one local the result is moved into, written nowhere else, and not in cleanup
        // code.
        results.sort_unstable();
        let moves = results.len().fit::<u32>();
        results.dedup();
        let result = match results[..] {
            [r] if writes[r.index()] == moves
                && in_cleanup == 0
                && r.index() > body.arg_count
                && !taken[r.index()]
                && !taken[Local::RETURN.index()] =>
            {
                Some(r)
            }
            _ => None,
        };
        // Whether a way to each block's start may have written a parameter or memory.
        let early = |to: &Place| {
            !(in_memory(&taken, to) || (1..=body.arg_count).contains(&to.local.index()))
        };
        let mut late = vec![false; body.blocks.len()];
        let mut todo: Vec<usize> = Vec::new();
        for (b, block) in body.blocks.iter().enumerate() {
            let (memory, written) = places.ends_writing(b);
            let quiet = !memory
                && written.into_iter().all(early)
                && (block.statements.iter())
                    .all(|s| !matches!(s, Statement::Assign(to, _) if !early(to)));
            if !quiet {
                todo.push(b);
            }
        }
        while let Some(b) = todo.pop() {
            for to in body.blocks[b].terminator.successors() {
                if !std::mem::replace(&mut late[to.index()], true) {
                    todo.push(to.index());
                }
            }
        }
        Ensuring {
            result,
            fixed: (0..n).map(|l| writes[l] == 0 && !taken[l]).collect(),
            once: (0..n).map(|l| writes[l] == 1 && !taken[l]).collect(),
            late,
            taken,
            olds: HashMap::new(),
            read: Vec::new(),
        }
    }

    /// The checks read so far were of facts that had not settled: they are read again.
    pub(super) fn forget(&mut self) {
        self.read.clear();
        self.olds.clear();
    }
}

impl<'db> Pass<'_, 'db> {
    /// Whether `to = r`, in the body being read, gives the result to the local its clauses
    /// name it by: that local is then spoken of by itself, not as what the result was made of.
    pub(super) fn names_result(&self, to: &Place, r: &Rvalue) -> bool {
        (self.goal.ensuring())
            .is_some_and(|e| e.result.is_some() && takes_result(to, r) == e.result)
    }

    /// One side of a comparison in the body being read, if the caller can name its value.
    fn ensured_side(&self, lin: Lin) -> Option<Side> {
        if lin.term == ZERO {
            return Some(Side {
                of: None,
                add: lin.add,
            });
        }
        let e = self.goal.ensuring()?;
        let d = self.terms.of(lin.term);
        if d.kind == Kind::BufLen {
            return None;
        }
        let local = d.place.local;
        if d.place.projection.is_empty()
            && let Some(old) = e.olds.get(&(d.kind, local))
        {
            return Some(Side {
                of: old.of.clone(),
                add: old.add + lin.add,
            });
        }
        let base = if Some(local) == e.result {
            Base::Result
        } else if (1..=self.body.arg_count).contains(&local.index()) && e.fixed[local.index()] {
            Base::Param((local.index() - 1).fit::<u32>())
        } else {
            return None;
        };
        Some(Side {
            of: Some(Of {
                base,
                kind: d.kind,
                path: d.place.projection.clone(),
                memory: d.memory,
                entry: false,
            }),
            add: lin.add,
        })
    }

    /// `to` was assigned at index `at` of block `b`, in the body being read: if that is the
    /// one write of a local that is no parameter, of a value read before the body wrote a
    /// parameter or anything in memory, the local keeps a value of the arguments as they were
    /// given (`old(e)`), and has no other wherever it is read. It is spoken of by itself from
    /// here, and read as that value where a clause names it.
    pub(super) fn kept_on_entry(&mut self, st: &mut State, b: usize, at: usize, to: &Place) {
        let Goal::Ensure(e) = &self.goal else {
            return;
        };
        let body = self.body;
        let quiet = |to: &Place| {
            !(in_memory(&e.taken, to) || (1..=body.arg_count).contains(&to.local.index()))
        };
        // Not a parameter: it has the argument before its one write, which a way to a
        // clause may not pass.
        if !to.projection.is_empty()
            || to.local.index() <= body.arg_count
            || !e.once[to.local.index()]
            || e.late[b]
            || (body.blocks[b].statements[..at].iter())
                .any(|s| matches!(s, Statement::Assign(to, _) if !quiet(to)))
        {
            return;
        }
        for kind in [Kind::Int, Kind::Len] {
            let Some(t) = self.term(kind, to) else {
                continue;
            };
            let Some(value) = st.part(t) else {
                continue;
            };
            let of = if value.term == ZERO {
                None
            } else {
                let d = self.terms.of(value.term);
                let param = d.place.local.index();
                if d.kind == Kind::BufLen || !(1..=body.arg_count).contains(&param) {
                    continue;
                }
                let fixed = self.goal.ensuring().is_some_and(|e| e.fixed[param]);
                Some(Of {
                    base: Base::Param((param - 1).fit::<u32>()),
                    kind: d.kind,
                    path: d.place.projection.clone(),
                    memory: d.memory,
                    // A parameter never written is on entry what it is ever after.
                    entry: d.memory || !fixed,
                })
            };
            let side = Side { of, add: value.add };
            if let Goal::Ensure(e) = &mut self.goal {
                e.olds.insert((kind, to.local), side);
            }
        }
    }

    /// An `Assert` of the body being read, at index `at` of block `b`: the clauses it gives
    /// if it is an `ensures`. `cond` is its condition if the block computed it, and `local`
    /// the `bool` it reads if not: an `&&`'s, of which the facts `st` say what holds where it
    /// is true.
    pub(super) fn ensured_by(
        &mut self,
        st: &State,
        (b, at): (usize, usize),
        cond: Result<&Cond, &Operand>,
        (class, expected, range): (TrapClass, bool, TextRange),
    ) {
        if self.goal.ensuring().is_none() || class != TrapClass::Postcondition {
            return;
        }
        let mut clauses = Vec::new();
        let mut clause = |pass: &Self, op: BinOp, a: Lin, b: Lin| {
            if let (Some(a), Some(b)) = (pass.ensured_side(a), pass.ensured_side(b)) {
                let text = None;
                clauses.push(Clause {
                    op,
                    a,
                    b,
                    range,
                    text,
                });
            }
        };
        match cond {
            _ if !expected => {}
            Ok(Cond::Compare(op, x, y)) => clause(self, *op, *x, *y),
            Err(Operand::Copy(p) | Operand::Move(p)) if p.projection.is_empty() => {
                let facts: Vec<Le> = (st.flag(p.local))
                    .and_then(|flag| flag.yes.clone())
                    .unwrap_or_default();
                for (x, y, c) in facts {
                    let (x, y) = (st.canon(x), st.canon(y));
                    clause(self, BinOp::Le, x, y.plus(c));
                }
            }
            Ok(_) | Err(_) => {}
        }
        if let Goal::Ensure(e) = &mut self.goal {
            e.read.push((b, at, clauses));
        }
    }

    /// What the body ensures: each clause read that every way to a `return` checks, and
    /// writes nothing of afterwards.
    pub(super) fn ensures(mut self) -> Ensures {
        self.run();
        let Some(e) = self.goal.ensuring() else {
            return Ensures::default();
        };
        let mut clauses: Vec<Clause> = Vec::new();
        for (_, _, read) in &e.read {
            for clause in read {
                if !clauses.iter().any(|c| c.says(clause)) {
                    clauses.push(clause.clone());
                }
            }
        }
        clauses.retain(|c| self.returns_with(e, c));
        Ensures {
            args: self.body.arg_count,
            clauses,
        }
    }

    /// Whether every way to a `return` of the body checks `clause` and then writes nothing
    /// it reads.
    fn returns_with(&self, e: &Ensuring, clause: &Clause) -> bool {
        let body = self.body;
        let of = || clause.sides().into_iter().filter_map(|s| s.of.as_ref());
        let memory = of().any(|of| of.memory && !of.entry);
        let result = of().any(|of| of.base == Base::Result);
        // Whether a write to `to` by the statement `s`, if it is one, may change what the
        // clause read.
        let writes = |to: &Place, s: Option<&Statement>| {
            if memory && in_memory(&e.taken, to) {
                return true;
            }
            if !result || to.is_indirect() {
                return false;
            }
            // The result goes back where it is returned from, and nowhere else.
            let back = matches!(
                s,
                Some(Statement::Assign(to, Rvalue::Use(Operand::Move(from))))
                    if to.projection.is_empty()
                        && from.projection.is_empty()
                        && Some(from.local) == e.result
            );
            Some(to.local) == e.result || (to.local == Local::RETURN && !back)
        };
        let checked = |b: usize, at: usize| {
            (e.read.iter()).any(|(rb, rat, read)| {
                (*rb, *rat) == (b, at) && read.iter().any(|c| c.says(clause))
            })
        };
        // Whether the clause holds, of what it read, where each block ends, given whether
        // it does at its start.
        let through = |b: usize, mut holds: bool| {
            for (at, s) in body.blocks[b].statements.iter().enumerate() {
                match s {
                    Statement::Assign(to, _) if writes(to, Some(s)) => holds = false,
                    Statement::Assert { .. } if checked(b, at) => holds = true,
                    _ => {}
                }
            }
            let (all, places) = self.places.ends_writing(b);
            holds && !(memory && all) && !places.into_iter().any(|p| writes(p, None))
        };
        // It holds at a block's start if it does where every block that goes there ends:
        // taken to hold everywhere but the entry, until that is so.
        let blocks = order(body);
        let mut starts = vec![true; body.blocks.len()];
        starts[0] = false;
        loop {
            let mut changed = false;
            for &b in &blocks {
                if through(b, starts[b]) {
                    continue;
                }
                for to in body.blocks[b].terminator.successors() {
                    changed |= std::mem::replace(&mut starts[to.index()], false);
                }
            }
            if !changed {
                break;
            }
        }
        // Every `return` of the body, not only those a way through its blocks comes to:
        // the one unwinding ends at where a closure `escape`d to the function
        // (`expr.escape.1`) is in cleanup code, whose checks are not read.
        let mut reached = vec![false; body.blocks.len()];
        for &b in &blocks {
            reached[b] = true;
        }
        let mut returns = (0..body.blocks.len())
            .filter(|&b| matches!(body.blocks[b].terminator, Terminator::Return))
            .peekable();
        returns.peek().is_some() && returns.all(|b| through(b, reached[b] && starts[b]))
    }

    /// The function the call that ends block `b` runs and what it ensures, if the pass
    /// notes that: it is the one that removes checks, and the call names an instance of a
    /// function with a body that no runner does itself, which has clauses the pass reads.
    fn ensured_of(&mut self, b: usize, callee: &Callee) -> Option<(FnId, &'db Ensures)> {
        let Goal::Remove(removing) = &self.goal else {
            return None;
        };
        if removing.noted.none {
            return None;
        }
        if let Some(known) = removing.noted.calls.get(&b) {
            return *known;
        }
        let found = (|| {
            let Call::Direct(instance, None) = &*self.mono.call(callee, &[]) else {
                return None;
            };
            let Item::Fn(f) = instance.item else {
                return None;
            };
            let (db, program) = (self.mono.db(), self.mono.program());
            let owner = Owner::new(db, program, Item::Fn(f));
            if moddil_sema::body(db, owner).body.ensures.is_empty() {
                return None;
            }
            let all = ensures(db, owner);
            (!all.clauses.is_empty()).then_some((f, all))
        })();
        if let Goal::Remove(removing) = &mut self.goal {
            removing.noted.calls.insert(b, found);
        }
        found
    }

    /// The place in the caller's body a clause's value is at, for a call given `args` whose
    /// result goes to `dest`.
    fn ensured_place(here: &InBlock, of: &Of, args: &[Operand], dest: &Place) -> Option<Place> {
        let (mut place, rest) = match of.base {
            Base::Result => (dest.clone(), &of.path[..]),
            Base::Param(param) => match args.get(param as usize)? {
                Operand::Const(_) => return None,
                Operand::Copy(p) | Operand::Move(p) => {
                    // Through a borrow made in this block of a place that stays where it
                    // is, the place itself.
                    let lent = match of.path.first() {
                        Some(Projection::Deref) if p.projection.is_empty() => (here.points)
                            .get(&p.local)
                            .cloned()
                            .or_else(|| here.borrows.get(&p.local).map(|l| Place::local(*l))),
                        _ => None,
                    };
                    match lent {
                        Some(of_place) => (of_place, &of.path[1..]),
                        None => (p.clone(), &of.path[..]),
                    }
                }
            },
        };
        place.projection.extend_from_slice(rest);
        Some(place)
    }

    /// A call of `callee` with `args`, which ends block `b`, before anything it writes is
    /// taken to be written: the clauses it ensures if it returns, with what they read of the
    /// arguments as they are given. A value the call may write, or whose place its result
    /// goes to, is known past the call only by the least and the greatest it can be here.
    pub(super) fn ensured(
        &mut self,
        b: usize,
        st: &State,
        here: &InBlock,
        callee: &Callee,
        args: &[Operand],
        dest: &Place,
    ) -> Option<Pending<'db>> {
        let (func, all) = self.ensured_of(b, callee)?;
        // The arguments are the callee's parameters, one for one.
        if all.args != args.len() {
            return None;
        }
        let mut before = Vec::new();
        for clause in &all.clauses {
            let mut sides = [None, None];
            for (side, value) in clause.sides().into_iter().zip(&mut sides) {
                let Some(of) = side.of.as_ref().filter(|of| of.before()) else {
                    continue;
                };
                let Base::Param(param) = of.base else {
                    continue;
                };
                let lin = match args.get(param as usize) {
                    Some(Operand::Const(Const::Int(c)))
                        if of.path.is_empty() && of.kind == Kind::Int =>
                    {
                        Some(Lin::constant(i128::from(*c)))
                    }
                    _ => Self::ensured_place(here, of, args, dest)
                        .and_then(|place| self.term(of.kind, &place))
                        .map(|t| st.canon(t)),
                };
                let Some(lin) = lin.map(|l| l.plus(side.add)) else {
                    continue;
                };
                let stays = lin.term == ZERO
                    || (!self.terms.of(lin.term).memory && !self.changes(dest, lin.term));
                *value = Some(if stays {
                    Value::Lin(lin)
                } else {
                    let (least, greatest) = st.range(&self.terms, lin);
                    Value::Within(least, greatest)
                });
            }
            before.push(sides);
        }
        Some(Pending { func, all, before })
    }

    /// The call returned, into `dest`, and what it may write is taken to be written: each
    /// clause it ensures is a fact from here.
    pub(super) fn ensure(
        &mut self,
        st: &mut State,
        here: &InBlock,
        pending: Option<Pending<'db>>,
        args: &[Operand],
        dest: &Place,
    ) {
        let Some(Pending { func, all, before }) = pending else {
            return;
        };
        for (k, (clause, before)) in all.clauses.iter().zip(before).enumerate() {
            if (self.goal.removing()).is_some_and(|r| r.noted.without.contains(&(func, k))) {
                continue;
            }
            let mut sides = [None, None];
            for ((side, before), value) in clause.sides().into_iter().zip(before).zip(&mut sides) {
                *value = match &side.of {
                    None => Some(Value::Lin(Lin::constant(side.add))),
                    Some(of) if of.before() => before,
                    // What the call left: the result where it was put, or what is in
                    // memory, which nothing has written since the clause was checked.
                    Some(of) => Self::ensured_place(here, of, args, dest)
                        .and_then(|place| self.term(of.kind, &place))
                        .filter(|&t| {
                            of.base == Base::Result
                                || (self.terms.of(t).memory && !self.changes(dest, t))
                        })
                        .map(|t| Value::Lin(st.canon(t).plus(side.add))),
                };
            }
            let [Some(a), Some(b)] = sides else {
                continue;
            };
            let terms = &self.terms;
            let constant = Lin::constant;
            match (a, b) {
                (Value::Lin(a), Value::Lin(b)) => st.assume(terms, clause.op, a, b),
                (Value::Lin(a), Value::Within(least, greatest)) => match clause.op {
                    BinOp::Lt | BinOp::Le => st.assume(terms, clause.op, a, constant(greatest)),
                    BinOp::Gt | BinOp::Ge => st.assume(terms, clause.op, a, constant(least)),
                    BinOp::Eq => {
                        st.assume(terms, BinOp::Le, a, constant(greatest));
                        st.assume(terms, BinOp::Ge, a, constant(least));
                    }
                    BinOp::Ne if least == greatest => {
                        st.assume(terms, BinOp::Ne, a, constant(least));
                    }
                    _ => {}
                },
                (Value::Within(least, greatest), Value::Lin(b)) => match clause.op {
                    BinOp::Lt | BinOp::Le => st.assume(terms, clause.op, constant(least), b),
                    BinOp::Gt | BinOp::Ge => st.assume(terms, clause.op, constant(greatest), b),
                    BinOp::Eq => {
                        st.assume(terms, BinOp::Le, constant(least), b);
                        st.assume(terms, BinOp::Ge, constant(greatest), b);
                    }
                    BinOp::Ne if least == greatest => {
                        st.assume(terms, BinOp::Ne, constant(least), b);
                    }
                    _ => {}
                },
                (Value::Within(..), Value::Within(..)) => continue,
            }
            if let Goal::Remove(removing) = &mut self.goal {
                removing.noted.used.insert((func, k));
            }
        }
    }

    /// The clause `k` of function `func`, as a message names it: `` `ensures result >= 0`
    /// of `abs` ``.
    pub(super) fn ensured_name(&self, func: FnId, k: usize) -> String {
        let name = &self.items.fns[func].name;
        let found = (self.goal.removing()).and_then(|removing| {
            (removing.noted.calls.values().flatten()).find(|(f, _)| *f == func)
        });
        match found.and_then(|(_, all)| all.clauses.get(k)?.text.as_ref()) {
            Some(text) => format!("`ensures {text}` of `{name}`"),
            None => format!("an `ensures` of `{name}`"),
        }
    }
}
