//! The MIR validator: the invariants of a [`Body`] that its consumers (the ownership checks, the
//! interpreter, the back ends) rely on, checked in one place.
//!
//! [`validate`] reports every [`Violation`] of a body, each a [`Rule`] and where it is broken. It
//! reads a body as data and never panics on a broken one, so it is also what to run on a body
//! a new pass produced. On the body of a generic function, whose types name its type
//! parameters, it checks what is certain and guesses nothing: whether a call of `T`'s method
//! can fail, or whether a `T::Output` is the `int` assigned to it, is known once `T` is.
//!
//! In a debug build every body the [`crate::mir`] and [`crate::mir_for`] queries give is
//! validated, and a violation panics there, naming the body and showing it. The conformance
//! runner validates every body of each file's program ([`validate_all`]) in any build.
//!
//! What it does not check: that unwinding from inside cleanup code goes on down the chain and
//! never back (the cleanup of the scope node at a cleanup block's statement); the values a
//! body computes; and what the ownership checks are for.

use moddil_cast::Fit;
use std::fmt;

use moddil_sema::{Db, Effects, Item, ItemTree, Owner, Program, Ty};

use crate::{
    AggregateKind, BinOp, BlockId, Body, Const, Local, Operand, Place, Projection, Rvalue,
    Statement, Terminator,
};

mod drops;

/// How far a body has come, which decides what it may still hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// As [`crate::mir`] builds it: its `if const` conditions on the target are undecided
    /// ([`Const::Target`]), and its types may name its type parameters.
    Built,
    /// As [`crate::mir_for`] gives it to a runner: no [`Const::Target`] is left, and its drops
    /// are elaborated ([`Rule::DropFlag`], [`Rule::DropInit`]). The blocks of a branch not
    /// taken, and those nothing reaches, are still there, emptied.
    ForTarget,
    /// An instance: a body for a target whose types are concrete, so no type in it is or
    /// holds a `Param` or an `Assoc`: what [`crate::Mono::code`] gives, an item's instance or
    /// a type's glue.
    Instance,
}

/// An invariant of a body.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Rule {
    /// The body has an entry block, a return local and a local for each argument.
    Shape,
    /// A block named by a terminator or by the cleanup table exists.
    BlockInRange,
    /// A local named by a place, a statement, `late` or `escape` exists.
    LocalInRange,
    /// A block has a source range and a scope node for each of its statements.
    ParallelLengths,
    /// A scope node (of a statement or a terminator) has an entry in the cleanup table, which
    /// has one for node 0 at least.
    NodeInRange,
    /// A string literal's or a target condition's index is in the body's table.
    ConstInRange,
    /// The cleanup table names cleanup blocks only.
    CleanupTable,
    /// An edge stays on its side: no block that is not cleanup code goes to a cleanup block
    /// (unwinding alone reaches one), and no cleanup block goes back to the others.
    CleanupEdge,
    /// Unwinding from cleanup code (from a call, a drop or an assertion of it) goes on down
    /// the chain: to cleanup code that does not come back to where it unwound from.
    CleanupChain,
    /// `resume` ends cleanup code only; cleanup code returns only in a body with an escape
    /// slot, and never fails or escapes.
    CleanupEnd,
    /// The locals of `cleanup_locals` are locals after the arguments, used by cleanup code only.
    CleanupLocal,
    /// Every block is reached from the entry or from the cleanup table ([`Phase::Built`]).
    Reachable,
    /// No type is or holds `Ty::Error`, an inference variable, a unit of measure or an opaque
    /// result type: a local's, or one a statement or a callee names. (A trait's method's
    /// `impl Trait` result stays, as an associated type does, while its `Self` is not known:
    /// `type.impl.ret.3`.)
    Type,
    /// Each projection of a place applies to the type before it: a field that exists, a
    /// variant that exists, a borrow or pointer dereferenced, an array or slice indexed by an
    /// `int` local.
    PlaceType,
    /// A statement's or terminator's operands have the types it needs: a `bool` condition, an
    /// `int` index, an aggregate's fields, a value of the type of the place it is assigned to.
    /// The types are the same but for what MIR leaves to its runners: a refined type is its
    /// base, an error moves between an error set and its members, a borrow is given as a raw
    /// pointer, and an anonymous impl's value is its method's closure's captures.
    OperandType,
    /// A call names a function that exists, with as many arguments as its parameters and
    /// effects (or more, of a variadic C function), and has an error edge exactly when the function
    /// can fail, where its errors are known without the instance: none for one that cannot, one of
    /// the errors' type for one that can. (A `scope` given `const false` for `isolate` is not
    /// isolated, and cannot fail with `Trapped`: `task.isolate.1`.) On an instance, the call's
    /// result goes to a place of the type the callee gives.
    Call,
    /// A `Fail` raises an error of the body's error set ([`Body::fails`]), where the types
    /// are known.
    Fails,
    /// The lexical scopes are a tree: the first is the body's own and has no parent, each
    /// other is in one before it, and covers source its parent covers. A local's scope is one
    /// of them.
    Scopes,
    /// A `select`'s arm has the places its operation needs: an `int` to say which arm was
    /// chosen, a `bool` that says whether it failed, and the `Option` holding the value to
    /// send exactly when it sends. It is not cleanup code's.
    Select,
    /// No `if const` condition on the target is left ([`Phase::ForTarget`] and later), and
    /// before that one is only the condition of a branch.
    TargetDecided,
    /// No type is or holds a type parameter or an unresolved associated type
    /// ([`Phase::Instance`]).
    Concrete,
    /// Once drops are elaborated ([`Phase::ForTarget`] and later): no `Holds` is left, and a
    /// drop flag ([`Body::flags`]) is a `bool` local after the arguments, for a path of fields
    /// and variants into a local, assigned `bool` constants only.
    DropFlag,
    /// Once drops are elaborated: a `Drop` of a place that is not reached through a borrow
    /// runs only where the place holds a value on every path there, or behind a branch on its
    /// drop flag, which the body set and cleared with the place. Nothing is left for a runner
    /// to find out.
    DropInit,
    /// The blocks of a call put in place ([`Body::inlined`]) are blocks of the body that are
    /// not cleanup code and no other call's; the call it is inside is one before it. Control
    /// comes into them at the first alone, from outside or from where a call put in inside
    /// it returns, and leaves them from the last alone, or for a call put in inside it: so
    /// what counts the call in the first takes it off in the last.
    Inlined,
    /// A mark (`Statement::Assume`, `crate::marks`) reads a `bool` local that is the result
    /// of the one call that ends the block before it and nothing else writes: a call of a
    /// refinement's predicate (its `check`, or `Refined::__keeps`) that cannot fail, given
    /// one borrow the block makes. It is not in cleanup code. An instance
    /// ([`Phase::Instance`]) has none: each is taken out, or is an `Assert` there.
    Mark,
}

/// A broken invariant of a body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Violation {
    /// The rule broken.
    pub rule: Rule,
    /// The block it is broken in, if it is in one.
    pub block: Option<BlockId>,
    /// The statement of the block, by its index; `None` for the terminator, or the block
    /// itself.
    pub statement: Option<usize>,
    /// What is wrong.
    pub detail: String,
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.block, self.statement) {
            (Some(b), Some(s)) => write!(f, "{b:?}[{s}]: ")?,
            (Some(b), None) => write!(f, "{b:?}: ")?,
            _ => {}
        }
        write!(f, "{} ({:?})", self.detail, self.rule)
    }
}

/// Checks `body`, of `program`, against the invariants of `phase`: every violation, in the
/// order of its blocks, or `Ok` if there is none.
pub fn validate(
    db: &dyn Db,
    program: Program,
    body: &Body,
    phase: Phase,
) -> Result<(), Vec<Violation>> {
    validate_under(db, program, body, phase, &[])
}

/// [`validate`], of the body of generic code whose bounds in scope are `bounds`: what they say of
/// a type parameter that is a refinement ([`Validator::plain`]).
fn validate_under(
    db: &dyn Db,
    program: Program,
    body: &Body,
    phase: Phase,
    bounds: &[moddil_sema::Pred],
) -> Result<(), Vec<Violation>> {
    let mut v = Validator {
        bounds,
        items: moddil_sema::item_tree(db, program),
        fx: moddil_sema::effects(db, program),
        body,
        phase,
        at: (None, None),
        cleanup: false,
        found: Vec::new(),
    };
    v.body();
    if v.found.is_empty() {
        Ok(())
    } else {
        Err(v.found)
    }
}

/// The violations of `body`, one a line under its name, for a panic or a test's failure.
pub fn report(body: &Body, violations: &[Violation]) -> String {
    let mut s = format!("MIR of `{}` is not valid:", body.name);
    for v in violations {
        s.push_str(&format!("\n  {v}"));
    }
    s
}

/// The bounds in scope in the code of `owner`.
fn bounds_of<'db>(db: &'db dyn Db, owner: Owner<'db>) -> &'db [moddil_sema::Pred] {
    match owner.item(db).owner() {
        Item::Fn(f) => {
            &moddil_sema::item_tree(db, owner.program(db)).fns[f]
                .generics
                .preds
        }
        _ => &[],
    }
}

/// In a debug build: panics if `body`, that of `owner`, is not valid for `phase`.
pub(crate) fn debug_validate_of<'db>(
    db: &'db dyn Db,
    owner: Owner<'db>,
    body: &Body,
    phase: Phase,
) {
    if cfg!(debug_assertions) {
        debug_report(
            body,
            validate_under(db, owner.program(db), body, phase, bounds_of(db, owner)),
        );
    }
}

/// In a debug build: panics if `body`, an instance's or no item's, is not valid for `phase`.
pub(crate) fn debug_validate(db: &dyn Db, program: Program, body: &Body, phase: Phase) {
    if cfg!(debug_assertions) {
        debug_report(body, validate(db, program, body, phase));
    }
}

/// Panics if there are violations of `body` `found`.
fn debug_report(body: &Body, found: Result<(), Vec<Violation>>) {
    if let Err(found) = found {
        panic!("{}\n{body:?}", report(body, &found));
    }
}

/// Validates the body of each of `owners` and of their closures, as built ([`Phase::Built`])
/// and as compiled for `target` ([`Phase::ForTarget`]): the [`report`] of each that is not
/// valid. An owner with no MIR (its file has errors) is passed over. (In a debug build the
/// queries that give the bodies have validated them already, and panicked with the report.)
pub fn validate_all<'db>(
    db: &'db dyn Db,
    owners: &[Owner<'db>],
    target: moddil_syntax::target::Target,
) -> Vec<String> {
    let mut reports = Vec::new();
    for &owner in owners {
        let program = owner.program(db);
        let hir = &moddil_sema::body(db, owner).body;
        let closures = hir.exprs.iter().filter_map(|(e, x)| match x.kind {
            // A closure, or a `const { }` block, which is built as one.
            moddil_sema::hir::ExprKind::Closure { .. }
            | moddil_sema::hir::ExprKind::ConstBlock(_) => Some(Owner::new(
                db,
                program,
                Item::closure(owner.item(db), e.into_raw().into_u32()),
            )),
            _ => None,
        });
        for o in std::iter::once(owner).chain(closures) {
            let mut found = Vec::new();
            let bounds = bounds_of(db, o);
            let Some(built) = crate::mir(db, o) else {
                continue;
            };
            if let Err(vs) = validate_under(db, program, built, Phase::Built, bounds) {
                found = vs;
            }
            if let Some(decided) = crate::mir_for(db, o, target)
                && let Err(vs) = validate_under(db, program, decided, Phase::ForTarget, bounds)
            {
                let more: Vec<Violation> = vs.into_iter().filter(|v| !found.contains(v)).collect();
                found.extend(more);
            }
            if !found.is_empty() {
                reports.push(report(built, &found));
            }
        }
    }
    reports
}

struct Validator<'a> {
    items: &'a ItemTree,
    /// The bounds in scope, in generic code.
    bounds: &'a [moddil_sema::Pred],
    fx: &'a Effects,
    body: &'a Body,
    phase: Phase,
    /// The block and statement being checked.
    at: (Option<BlockId>, Option<usize>),
    /// Whether that block is cleanup code.
    cleanup: bool,
    found: Vec<Violation>,
}

impl Validator<'_> {
    /// `t` with each refined type in it as its base: in generic code, a type parameter that is a
    /// refinement as the base its bounds give it (`T: Refined<Base = int>`, as an `int`), and one
    /// they give none, whose base is only `T::Base`, as the parameter that is of.
    fn plain(&self, t: &Ty) -> Ty {
        self.plain_within(t, &[])
    }

    /// [`Validator::plain`], of a type inside the bases of the type parameters `within`: a bound
    /// may say that a parameter's base holds itself, which no type's does, so there is no value of
    /// it (`!`).
    fn plain_within(&self, t: &Ty, within: &[Ty]) -> Ty {
        let mut t = t.clone();
        let mut within = within.to_vec();
        loop {
            t = match &t {
                Ty::Refined(..) => self.items.base(&t),
                Ty::Assoc(a) if self.is_refined(&a.trait_ref) => a.self_ty.clone(),
                Ty::Param(..) if within.contains(&t) => return Ty::Never,
                Ty::Param(..) => match self.given_base(&t) {
                    Some(base) => {
                        within.push(t);
                        base
                    }
                    None => break,
                },
                _ => break,
            };
        }
        t.map(&mut |x| self.plain_within(x, &within))
    }

    /// Whether `tr` is the prelude's `Refined`.
    fn is_refined(&self, tr: &moddil_sema::TraitRef) -> bool {
        self.items.lang(moddil_sema::LangTrait::Refined) == Some(tr.trait_)
    }

    /// What the bounds in scope say the base of type parameter `t` is, if they do: in one of it,
    /// or through a trait whose supertrait says it.
    fn given_base(&self, t: &Ty) -> Option<Ty> {
        if self.bounds.is_empty() {
            return None;
        }
        let refined = self.items.lang_ref(moddil_sema::LangTrait::Refined)?;
        let mut solver = moddil_sema::Solver::new(self.items, self.bounds);
        if !matches!(solver.implements(t, &refined), moddil_sema::Answer::Yes(_)) {
            return None;
        }
        let base = solver.deep(&Ty::Assoc(std::sync::Arc::new(moddil_sema::AssocTy {
            self_ty: t.clone(),
            trait_ref: refined,
            index: 0,
            name: "Base".into(),
        })));
        (!matches!(&base, Ty::Assoc(a) if a.self_ty == *t)).then_some(base)
    }

    fn fail(&mut self, rule: Rule, detail: impl Into<String>) {
        self.found.push(Violation {
            rule,
            block: self.at.0,
            statement: self.at.1,
            detail: detail.into(),
        });
    }

    fn body(&mut self) {
        let body = self.body;
        if body.blocks.is_empty() {
            self.fail(Rule::Shape, "no entry block");
        }
        if body.locals.len() <= body.arg_count {
            self.fail(
                Rule::Shape,
                format!(
                    "{} arguments, but {} locals with the return value",
                    body.arg_count,
                    body.locals.len()
                ),
            );
        }
        let cl = &body.cleanup_locals;
        if !cl.is_empty() && (cl.start <= body.arg_count || cl.end > body.locals.len()) {
            self.fail(
                Rule::CleanupLocal,
                format!(
                    "the cleanup locals are {cl:?}, of {} locals with {} arguments",
                    body.locals.len(),
                    body.arg_count
                ),
            );
        }
        for (i, l) in body.locals.iter().enumerate() {
            self.ty(&l.ty, &format!("_{i}"));
            if l.scope.index() >= body.scopes.len() {
                self.fail(
                    Rule::Scopes,
                    format!(
                        "_{i} is declared in scope {}, of {}",
                        l.scope.0,
                        body.scopes.len()
                    ),
                );
            }
        }
        self.cleanup_chain();
        if body.scopes.is_empty() {
            self.fail(Rule::Scopes, "no scope of the body's own");
        }
        for (i, s) in body.scopes.iter().enumerate() {
            match s.parent {
                None if i == 0 => {}
                None => self.fail(Rule::Scopes, format!("scope {i} is in none")),
                Some(p) if p.index() >= i => {
                    self.fail(
                        Rule::Scopes,
                        format!("scope {i} is in scope {}, which is not before it", p.0),
                    );
                }
                Some(p) => {
                    let outer = body.scopes[p.index()].span;
                    if s.span.start < outer.start || outer.end < s.span.end {
                        self.fail(
                            Rule::Scopes,
                            format!(
                                "scope {i} covers {:?}, and scope {}, which it is in, {outer:?}",
                                s.span, p.0
                            ),
                        );
                    }
                }
            }
        }
        for &(l, _) in &body.late {
            self.local(l);
            if l.index() <= body.arg_count {
                self.fail(
                    Rule::Shape,
                    format!("{l:?}, declared without a value, is not a `let`'s local"),
                );
            }
        }
        if let Some(slot) = body.escape {
            self.local(slot);
        }
        self.cleanup_table();
        self.inlined();
        for (b, block) in body.blocks.iter().enumerate() {
            self.at = (Some(BlockId(b.fit::<u32>())), None);
            self.cleanup = block.cleanup;
            let n = block.statements.len();
            if block.spans.len() != n || block.nodes.len() != n {
                self.fail(
                    Rule::ParallelLengths,
                    format!(
                        "{n} statements, {} spans, {} scope nodes",
                        block.spans.len(),
                        block.nodes.len()
                    ),
                );
            }
            for (k, s) in block.statements.iter().enumerate() {
                self.at.1 = Some(k);
                if let Some(&node) = block.nodes.get(k) {
                    self.node(node);
                }
                self.statement(s);
            }
            self.at.1 = None;
            self.node(block.terminator_node);
            self.terminator(&block.terminator);
        }
        self.at = (None, None);
        if self.phase == Phase::Built {
            self.reachable();
        } else if self.found.is_empty() {
            // On a body sound so far: what follows reads its places and blocks as they are.
            for (rule, block, statement, detail) in drops::check(body) {
                self.found.push(Violation {
                    rule,
                    block: Some(block),
                    statement,
                    detail,
                });
            }
        }
    }

    /// The cleanup table: an entry for node 0 at least, each a cleanup block.
    fn inlined(&mut self) {
        let body = self.body;
        let n = body.blocks.len();
        let mut of: Vec<Option<usize>> = vec![None; n];
        for (k, call) in body.inlined.iter().enumerate() {
            let (from, to) = (call.blocks.start as usize, call.blocks.end as usize);
            if from + 2 > to || to > n {
                self.fail(
                    Rule::Inlined,
                    format!("call {k} put in has the blocks {:?}, of {n}", call.blocks),
                );
                return;
            }
            if call.parent.is_some_and(|p| p as usize >= k) {
                self.fail(
                    Rule::Inlined,
                    format!("call {k} put in is inside a later one"),
                );
            }
            for b in from..to {
                if body.blocks[b].cleanup || of[b].is_some() {
                    self.fail(
                        Rule::Inlined,
                        format!("bb{b} of call {k} put in is cleanup code or another call's"),
                    );
                }
                of[b] = Some(k);
            }
        }
        if body.inlined.is_empty() {
            return;
        }
        let inside = |inner: Option<usize>, outer: Option<usize>| {
            inner.is_some_and(|k| body.inlined[k].parent.map(|p| p as usize) == outer)
        };
        for (b, block) in body.blocks.iter().enumerate() {
            for to in block.terminator.successors() {
                let to = to.index();
                if to >= n || of[b] == of[to] {
                    continue;
                }
                // Into a call: at its first block, from the code it is in. Out of one: from
                // its last, to the code it is in.
                let enters =
                    of[to].is_some_and(|k| body.inlined[k].entry() == to) && inside(of[to], of[b]);
                let returns =
                    of[b].is_some_and(|k| body.inlined[k].exit() == b) && inside(of[b], of[to]);
                if !enters && !returns {
                    self.at = (Some(BlockId(b.fit::<u32>())), None);
                    self.fail(
                        Rule::Inlined,
                        format!("bb{b} goes to bb{to}, across the blocks of a call put in"),
                    );
                }
            }
        }
        self.at = (None, None);
    }

    fn cleanup_table(&mut self) {
        let body = self.body;
        if body.cleanups.is_empty() {
            self.fail(
                Rule::NodeInRange,
                "the cleanup table has no entry for node 0",
            );
        }
        for (n, &c) in body.cleanups.iter().enumerate() {
            match body.blocks.get(c.index()) {
                None => self.fail(
                    Rule::BlockInRange,
                    format!(
                        "node {n}'s cleanup is {c:?}, of {} blocks",
                        body.blocks.len()
                    ),
                ),
                Some(block) if !block.cleanup => self.fail(
                    Rule::CleanupTable,
                    format!("node {n}'s cleanup, {c:?}, is not a cleanup block"),
                ),
                Some(_) => {}
            }
        }
    }

    /// Every block is reached from the entry or the cleanup table.
    fn reachable(&mut self) {
        let body = self.body;
        let mut seen = vec![false; body.blocks.len()];
        let mut todo: Vec<BlockId> = vec![BlockId(0)];
        todo.extend(body.cleanups.iter().copied());
        while let Some(b) = todo.pop() {
            match seen.get_mut(b.index()) {
                Some(s) if !*s => *s = true,
                _ => continue,
            }
            todo.extend(body.blocks[b.index()].terminator.successors());
        }
        for (b, s) in seen.iter().enumerate() {
            if !s {
                self.at = (Some(BlockId(b.fit::<u32>())), None);
                self.fail(Rule::Reachable, "nothing reaches the block");
            }
        }
        self.at = (None, None);
    }

    fn node(&mut self, node: u32) {
        // An empty table is reported once.
        let n = self.body.cleanups.len();
        if node as usize >= n && n > 0 {
            self.fail(
                Rule::NodeInRange,
                format!("scope node {node}, of {n} in the cleanup table"),
            );
        }
    }

    /// `l` exists, and is one the block may use.
    fn local(&mut self, l: Local) -> bool {
        let n = self.body.locals.len();
        if l.index() >= n {
            self.fail(Rule::LocalInRange, format!("{l:?}, of {n} locals"));
            return false;
        }
        if self.at.0.is_some() && !self.cleanup && self.body.cleanup_locals.contains(&l.index()) {
            self.fail(
                Rule::CleanupLocal,
                format!("{l:?} is a cleanup local, used outside cleanup code"),
            );
        }
        true
    }

    /// Unwinding from cleanup code goes on down the chain ([`Rule::CleanupChain`]).
    fn cleanup_chain(&mut self) {
        let body = self.body;
        // Where unwinding from each cleanup block's code that can unwind begins.
        let unwinds = |block: &crate::BasicBlock| {
            let asserts = (block.statements.iter().zip(&block.nodes))
                .filter(|(s, _)| matches!(s, Statement::Assert { .. }))
                .map(|(_, n)| *n);
            let ends = matches!(
                block.terminator,
                Terminator::Call { .. } | Terminator::Drop { .. }
            )
            .then_some(block.terminator_node);
            let mut to: Vec<usize> = asserts
                .chain(ends)
                .filter_map(|n| body.cleanups.get(n as usize))
                .map(|b| b.index())
                .filter(|&b| b < body.blocks.len())
                .collect();
            to.sort_unstable();
            to.dedup();
            to
        };
        // The cleanup blocks control or unwinding gets to from a block, by the block.
        let mut reached: std::collections::HashMap<usize, Vec<bool>> =
            std::collections::HashMap::new();
        for (x, block) in body.blocks.iter().enumerate() {
            if !block.cleanup {
                continue;
            }
            for from in unwinds(block) {
                let seen = reached.entry(from).or_insert_with(|| {
                    let mut seen = vec![false; body.blocks.len()];
                    let mut work = vec![from];
                    while let Some(b) = work.pop() {
                        if std::mem::replace(&mut seen[b], true) {
                            continue;
                        }
                        let block = &body.blocks[b];
                        work.extend(
                            (block.terminator.successors().into_iter())
                                .map(|s| s.index())
                                .filter(|&s| s < body.blocks.len()),
                        );
                        work.extend(unwinds(block));
                    }
                    seen
                });
                if seen[x] {
                    self.found.push(Violation {
                        rule: Rule::CleanupChain,
                        block: Some(BlockId(x.fit::<u32>())),
                        statement: None,
                        detail: format!(
                            "unwinding from this cleanup code begins at bb{from}, which comes \
                             back to it"
                        ),
                    });
                }
            }
        }
    }

    fn block(&mut self, b: BlockId) {
        let Some(to) = self.body.blocks.get(b.index()) else {
            let n = self.body.blocks.len();
            self.fail(Rule::BlockInRange, format!("{b:?}, of {n} blocks"));
            return;
        };
        if to.cleanup != self.cleanup {
            let (from, into) = if self.cleanup {
                ("cleanup code", "a block that is not")
            } else {
                ("a block that is not cleanup code", "a cleanup block")
            };
            self.fail(Rule::CleanupEdge, format!("{from} goes to {b:?}, {into}"));
        }
    }

    /// A type the body names: one MIR may hold at this phase.
    fn ty(&mut self, t: &Ty, of: &str) {
        let items = self.items;
        let instance = self.phase == Phase::Instance;
        let bad = |x: &Ty| match x {
            Ty::Error => Some("an error type"),
            Ty::Infer(_) => Some("an inference variable"),
            // A trait's method's `impl Trait` result is the impl's for its `Self`, once that
            // is known (`type.impl.ret.3`): as an associated type, it stays until then.
            Ty::Opaque(o)
                if !instance
                    && o.args.iter().any(Ty::has_param)
                    && items.fns.get(o.func).is_some_and(|f| {
                        matches!(f.container, moddil_sema::Container::Trait(_))
                    }) =>
            {
                None
            }
            Ty::Opaque(_) => Some("an opaque result type"),
            Ty::Quantity(..) | Ty::Units(_) => Some("a unit"),
            _ => None,
        };
        // `any` stops at the first; find which it was.
        let found = std::cell::Cell::new(None);
        t.any(&|x| {
            found.set(bad(x));
            found.get().is_some()
        });
        if let Some(what) = found.get() {
            self.fail(Rule::Type, format!("the type of {of}, `{t:?}`, has {what}"));
        }
        if self.phase == Phase::Instance && t.has_param() {
            self.fail(
                Rule::Concrete,
                format!("the type of {of}, `{t:?}`, is not concrete"),
            );
        }
        // So a back end reads an array's length off its type.
        let unknown = |x: &Ty| matches!(x, Ty::Array(_, n) if !matches!(**n, Ty::Len(k) if k >= 0));
        if self.phase == Phase::Instance && t.any(&unknown) {
            self.fail(
                Rule::Concrete,
                format!("the type of {of}, `{t:?}`, has an array of a length that is not a number"),
            );
        }
    }

    /// The type of `place`, if every projection applies to what is before it; reports the first
    /// that does not.
    fn place(&mut self, place: &Place) -> Option<Ty> {
        if !self.local(place.local) {
            return None;
        }
        let mut ty = self.body.locals[place.local.index()].ty.clone();
        let mut variant = 0;
        for (k, proj) in place.projection.iter().enumerate() {
            match proj {
                Projection::Index(i) => self.index(*i),
                Projection::Subslice(a, b) => {
                    self.index(*a);
                    self.index(*b);
                }
                _ => {}
            }
            match Body::project(self.items, &ty, &mut variant, proj) {
                Some(t) => ty = t,
                None => {
                    self.fail(
                        Rule::PlaceType,
                        format!(
                            "in `{place:?}`, projection {k} ({proj:?}) does not apply to `{ty:?}`"
                        ),
                    );
                    return None;
                }
            }
        }
        Some(ty)
    }

    /// A local used as an index: an `int`.
    fn index(&mut self, i: Local) {
        if self.local(i) {
            let t = &self.body.locals[i.index()].ty;
            if *t != Ty::Int {
                self.fail(
                    Rule::PlaceType,
                    format!("the index {i:?} is a `{t:?}`, not an `int`"),
                );
            }
        }
    }

    /// The type of `op`, if its place has one.
    fn operand(&mut self, op: &Operand) -> Option<Ty> {
        match op {
            Operand::Copy(p) | Operand::Move(p) => self.place(p),
            Operand::Const(c) => Some(match *c {
                Const::Int(_) => Ty::Int,
                Const::Num(n, _) => Ty::Num(n),
                Const::Bool(_) => Ty::Bool,
                Const::Unit => Ty::Unit,
                Const::Char(_) => Ty::Char,
                Const::Str(i) => {
                    let n = self.body.strs.len();
                    if i as usize >= n {
                        self.fail(Rule::ConstInRange, format!("str{i}, of {n} strings"));
                    }
                    Ty::reference(false, Ty::Str)
                }
                Const::Target(i) => {
                    let n = self.body.targets.len();
                    if i as usize >= n {
                        self.fail(Rule::ConstInRange, format!("target{i}, of {n} conditions"));
                    }
                    self.fail(
                        Rule::TargetDecided,
                        if self.phase == Phase::Built {
                            format!("target{i} is not the condition of a branch")
                        } else {
                            format!("target{i} is undecided")
                        },
                    );
                    Ty::Bool
                }
            }),
        }
    }

    /// `op` is a `want`, as far as its type is known.
    fn expect(&mut self, op: &Operand, want: &Ty, what: &str) {
        if let Some(t) = self.operand(op) {
            self.same(&t, want, what);
        }
    }

    /// A value of type `got` is used where a `want` is: the same type, as far as that is
    /// decided on a body whose types name type parameters.
    fn same(&mut self, got: &Ty, want: &Ty, what: &str) {
        if !self.fits(got, want) {
            self.fail(
                Rule::OperandType,
                format!("{what} is a `{got:?}`, not a `{want:?}`"),
            );
        }
    }

    fn fits(&self, got: &Ty, want: &Ty) -> bool {
        if got == want {
            return true;
        }
        // An associated type (or a trait's method's opaque result) may be written out on one
        // side and resolved on the other; a value of `!` is never made; a bad type is
        // reported as one.
        let open = |t: &Ty| {
            t.any(&|x| {
                matches!(
                    x,
                    Ty::Assoc(_) | Ty::Error | Ty::Infer(_) | Ty::Opaque(_) | Ty::Never
                )
            })
        };
        if open(got) || open(want) {
            return true;
        }
        // A refined value is its base's (`refine.base.1`).
        let (got, want) = (self.plain(got), self.plain(want));
        if open(&got) || open(&want) {
            return true;
        }
        // A `dyn Trait + Owned` where a `dyn Trait` is wanted (`type.box.dyn.owned.1`).
        if got == want || got.is_but_for_owned(&want) {
            return true;
        }
        match (&got, &want) {
            // A `&mut` borrow is given where a shared one is wanted (`borrow.coerce.1`):
            // a result, a `let` with a type, a field.
            (Ty::Ref(true, a), Ty::Ref(false, b)) => self.fits(a, b),
            // A borrow is given as a raw pointer (`type.ptr.1`).
            (Ty::Ref(_, a), Ty::Ptr(_, b)) | (Ty::Ptr(true, a), Ty::Ptr(false, b)) => a == b,
            // An error moves between an error set and a set or a type of its members, as a
            // `try` block or a caller sees it.
            (Ty::Errors(_), _) | (_, Ty::Errors(_)) => {
                let want = want.members();
                got.members().iter().any(|m| want.contains(m))
            }
            // An anonymous impl's value is its captures, which each method's closure has
            // (`expr.anon-impl.2`).
            (Ty::Closure(_), Ty::Anon(a)) => a.methods.iter().any(|(_, c)| *c == got),
            (Ty::Unit, Ty::Anon(a)) => a.methods.is_empty(),
            _ => false,
        }
    }

    fn statement(&mut self, s: &Statement) {
        match s {
            Statement::Assign(place, rvalue) => {
                let dest = self.place(place);
                self.rvalue(rvalue, dest.as_ref());
            }
            Statement::Assert { cond, parts, .. } => {
                self.expect(cond, &Ty::Bool, "an assert's condition");
                for p in parts {
                    self.place(&p.value);
                    if self.local(p.evaluated) {
                        let t = self.body.locals[p.evaluated.index()].ty.clone();
                        self.same(&t, &Ty::Bool, "whether an assert's part was evaluated");
                    }
                }
            }
            Statement::Assume { cond, ty, .. } => {
                self.expect(cond, &Ty::Bool, "a mark's condition");
                self.ty(ty, "a mark's refinement");
                self.mark(cond);
            }
            Statement::Read(p) | Statement::Destructure(p) => {
                self.place(p);
            }
            Statement::Suppressed(o) | Statement::Observe { value: o, .. } => {
                self.operand(o);
            }
            Statement::Trace { note, .. } => {
                if let Some(n) = note {
                    self.expect(n, &Ty::reference(false, Ty::Str), "a trace's note");
                }
            }
            Statement::StorageDead(l) => {
                self.local(*l);
            }
            Statement::AllocTaint { place, from, .. } => {
                self.place(place);
                self.local(*from);
            }
        }
    }

    /// A mark that reads `cond` ([`Rule::Mark`]), in the block being checked.
    fn mark(&mut self, cond: &Operand) {
        let body = self.body;
        if self.phase == Phase::Instance {
            self.fail(Rule::Mark, "a mark is left in an instance");
            return;
        }
        if self.cleanup {
            self.fail(Rule::Mark, "a mark in cleanup code");
        }
        let Operand::Copy(read) = cond else {
            self.fail(
                Rule::Mark,
                "a mark moves its condition, or reads a constant",
            );
            return;
        };
        let here = self.at.0.map(|b| b.index());
        let calls: Vec<usize> = (0..body.blocks.len())
            .filter(|&b| {
                body.mark_call(b)
                    && matches!(&body.blocks[b].terminator,
                        Terminator::Call { dest, target, .. }
                            if dest == read && Some(target.index()) == here)
            })
            .collect();
        let [call] = calls[..] else {
            self.fail(
                Rule::Mark,
                format!(
                    "{} calls that end the block before a mark give its condition",
                    calls.len()
                ),
            );
            return;
        };
        let written = body.blocks.iter().enumerate().any(|(b, block)| {
            let assigned = (block.statements.iter())
                .any(|s| matches!(s, Statement::Assign(to, _) if to.local == read.local));
            let given = match &block.terminator {
                Terminator::Call { dest, on_error, .. } => {
                    (b != call && dest.local == read.local)
                        || matches!(on_error, Some((error, _)) if error.local == read.local)
                }
                _ => false,
            };
            assigned || given
        });
        if written {
            self.fail(
                Rule::Mark,
                "a mark's condition is written by more than its call",
            );
        }
        let Terminator::Call {
            callee, on_error, ..
        } = &body.blocks[call].terminator
        else {
            return;
        };
        let Some(sig) = self.items.fns.get(callee.func()) else {
            return;
        };
        let predicate = match callee {
            moddil_sema::Callee::Fn { .. } => {
                matches!(sig.refine(), Some((_, false))) && sig.name != "holds"
            }
            moddil_sema::Callee::Trait { func, .. } => {
                sig.name == "__keeps"
                    && self
                        .items
                        .lang(moddil_sema::LangTrait::Refined)
                        .is_some_and(|t| self.items.traits[t].methods.contains(func))
            }
        };
        if !predicate {
            self.fail(
                Rule::Mark,
                format!(
                    "a mark's call is of `{}`, no refinement's predicate",
                    sig.name
                ),
            );
        }
        if on_error.is_some() || body.mark_borrow(call).is_none() {
            self.fail(
                Rule::Mark,
                "a mark's call can fail, or is not given one borrow its block makes",
            );
        }
    }

    /// `rvalue`, assigned to a place of type `dest` (if that is known).
    fn rvalue(&mut self, rvalue: &Rvalue, dest: Option<&Ty>) {
        // What the rvalue gives, where its operands say.
        let gives: Option<Ty> = match rvalue {
            Rvalue::Use(a) | Rvalue::Unary(_, a) => self.operand(a),
            Rvalue::Binary(op, a, b) => {
                let (ta, tb) = (self.operand(a), self.operand(b));
                let shift = matches!(op, BinOp::Shl | BinOp::Shr);
                if let (Some(ta), Some(tb), false) = (&ta, &tb, shift) {
                    self.same(tb, ta, "a binary operation's right operand");
                }
                match op {
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                        Some(Ty::Bool)
                    }
                    _ => ta,
                }
            }
            Rvalue::Overflows(_, a, b) => {
                self.operand(a);
                self.operand(b);
                Some(Ty::Bool)
            }
            Rvalue::NegOverflows(a) => {
                self.operand(a);
                Some(Ty::Bool)
            }
            Rvalue::Aggregate(kind, ops) => self.aggregate(kind, ops, dest),
            Rvalue::Discriminant(p) | Rvalue::Len(p) => {
                self.place(p);
                Some(Ty::Int)
            }
            Rvalue::ErrorIs(p, t) => {
                if let Some(Ty::Errors(members)) = self.place(p)
                    && !members.contains(t)
                {
                    self.fail(
                        Rule::OperandType,
                        format!("`error_is` of `{t}`, no member of the set"),
                    );
                }
                Some(Ty::Bool)
            }
            Rvalue::Holds(p) => {
                self.place(p);
                Some(Ty::Bool)
            }
            Rvalue::Ref(mutable, p) => self.place(p).map(|t| Ty::reference(*mutable, t)),
            Rvalue::Unsize(a, t) => {
                self.operand(a);
                self.ty(t, "an `Unsize`");
                None
            }
            Rvalue::Widen(a, t) => {
                self.operand(a);
                self.ty(t, "a `Widen`");
                Some(t.clone())
            }
            Rvalue::Repeat(a, n) => {
                self.ty(n, "a repeated array's length");
                self.operand(a).map(|t| Ty::array(t, n.clone()))
            }
            Rvalue::ConstArg(t) => {
                self.ty(t, "a const argument");
                None
            }
            Rvalue::InBounds(i, p) => {
                self.expect(i, &Ty::Int, "an index");
                self.place(p);
                Some(Ty::Bool)
            }
            Rvalue::SpanOk(a, b, p) => {
                self.expect(a, &Ty::Int, "a span's start");
                self.expect(b, &Ty::Int, "a span's end");
                self.place(p);
                Some(Ty::Bool)
            }
            Rvalue::StaticRef(callee) => {
                self.callee(callee);
                None
            }
            Rvalue::StaticBlock(_) => None,
            Rvalue::FnPtr(f) => {
                let n = self.items.fns.len();
                if f.index() >= n {
                    self.fail(Rule::Call, format!("`fn_ptr` of #{f}, of {n} functions"));
                }
                None
            }
        };
        if let (Some(gives), Some(dest)) = (gives, dest) {
            self.same(&gives, dest, "the value assigned");
        }
    }

    /// An aggregate's fields against what it builds; its type, where the fields give it.
    fn aggregate(
        &mut self,
        kind: &AggregateKind,
        ops: &[Operand],
        dest: Option<&Ty>,
    ) -> Option<Ty> {
        let tys: Vec<Option<Ty>> = ops.iter().map(|o| self.operand(o)).collect();
        match kind {
            AggregateKind::Tuple => {
                let tys: Option<Vec<Ty>> = tys.into_iter().collect();
                tys.map(Ty::tuple)
            }
            AggregateKind::Array => {
                if let Some(Ty::Array(elem, _)) = dest {
                    for t in tys.iter().flatten() {
                        self.same(t, elem, "an array's element");
                    }
                }
                None
            }
            AggregateKind::Adt { adt, variant, .. } => {
                let Some(def) = self.items.adts.get(*adt) else {
                    let n = self.items.adts.len();
                    self.fail(
                        Rule::OperandType,
                        format!("an aggregate of #{adt}, of {n} structs and enums"),
                    );
                    return None;
                };
                let Some(v) = def.variants.get(*variant as usize) else {
                    self.fail(
                        Rule::OperandType,
                        format!("variant {variant} of `{}`, which has no such", def.name),
                    );
                    return None;
                };
                if v.fields.len() != ops.len() {
                    self.fail(
                        Rule::OperandType,
                        format!(
                            "{} values for the {} fields of `{}`",
                            ops.len(),
                            v.fields.len(),
                            def.name
                        ),
                    );
                    return None;
                }
                let dest = self.items.plain(dest?);
                if matches!(dest, Ty::Assoc(_) | Ty::Never) {
                    return None;
                }
                if dest.adt() != Some(*adt) {
                    self.fail(
                        Rule::OperandType,
                        format!("a `{}` is built into a `{dest:?}`", def.name),
                    );
                    return None;
                }
                let fields = self.items.field_types(&dest, *variant);
                for (t, f) in tys.iter().zip(&fields) {
                    if let Some(t) = t {
                        self.same(t, f, "a field's value");
                    }
                }
                None
            }
            AggregateKind::Closure(t) => {
                self.ty(t, "a closure");
                Some(t.clone())
            }
        }
    }

    /// A callee: a function that exists, its type arguments types MIR may hold.
    fn callee(&mut self, callee: &moddil_sema::Callee) -> bool {
        let n = self.items.fns.len();
        if callee.func().index() >= n {
            self.fail(
                Rule::Call,
                format!("a call of #{}, of {n} functions", callee.func()),
            );
            return false;
        }
        for t in callee.args() {
            self.ty(t, "a callee's type argument");
        }
        true
    }

    fn terminator(&mut self, t: &Terminator) {
        match t {
            Terminator::Goto(b) => self.block(*b),
            Terminator::SwitchBool { cond, then, else_ } => {
                match cond {
                    // An `if const` on the target, until it is decided.
                    Operand::Const(Const::Target(i)) if self.phase == Phase::Built => {
                        let n = self.body.targets.len();
                        if *i as usize >= n {
                            self.fail(Rule::ConstInRange, format!("target{i}, of {n} conditions"));
                        }
                    }
                    _ => self.expect(cond, &Ty::Bool, "a branch's condition"),
                }
                self.block(*then);
                self.block(*else_);
            }
            Terminator::Call {
                callee,
                name,
                args,
                dest,
                target,
                on_error,
                ..
            } => {
                for a in args {
                    self.operand(a);
                }
                let result = self.place(dest);
                self.block(*target);
                let error = on_error.as_ref().map(|(p, b)| {
                    self.block(*b);
                    self.place(p)
                });
                if self.callee(callee) {
                    self.call(callee, name, args, result.as_ref(), error);
                }
            }
            Terminator::Fail(e) => {
                if let Some(raised) = self.operand(e) {
                    let known = |t: &Ty| !t.any(&|x| matches!(x, Ty::Assoc(_) | Ty::Error));
                    let set = self.body.fails.members();
                    let outside = raised.members().into_iter().find(|m| !set.contains(m));
                    if let Some(m) = outside
                        && known(&raised)
                        && known(&self.body.fails)
                    {
                        self.fail(
                            Rule::Fails,
                            format!(
                                "a `{m:?}` is raised, and the body's errors are `{:?}`",
                                self.body.fails
                            ),
                        );
                    }
                }
                if self.cleanup {
                    self.fail(Rule::CleanupEnd, "cleanup code fails");
                }
            }
            Terminator::Select {
                arms,
                chosen,
                target,
                ..
            } => {
                if self.cleanup {
                    self.fail(Rule::Select, "cleanup code waits in a `select`");
                }
                for arm in arms {
                    self.operand(&arm.handle);
                    self.place(&arm.result);
                    self.place(&arm.error);
                    if let Some(t) = self.place(&arm.failed)
                        && t != Ty::Bool
                    {
                        self.fail(Rule::Select, format!("an arm failed is a `{t:?}`"));
                    }
                    let held = arm.send.as_ref().map(|p| self.place(p));
                    let option = self.items.lang(moddil_sema::LangType::Option);
                    match (arm.op, held) {
                        (crate::SelectOp::Send, None) => {
                            self.fail(Rule::Select, "an arm that sends has no value to send");
                        }
                        (crate::SelectOp::Send, Some(Some(t)))
                            if t.adt().is_none() || t.adt() != option =>
                        {
                            self.fail(
                                Rule::Select,
                                format!("the value an arm sends is held as a `{t:?}`"),
                            );
                        }
                        (crate::SelectOp::Send, Some(_)) | (_, None) => {}
                        (_, Some(_)) => {
                            self.fail(Rule::Select, "an arm that does not send has a value");
                        }
                    }
                }
                if let Some(t) = self.place(chosen)
                    && t != Ty::Int
                {
                    self.fail(Rule::Select, format!("the arm chosen is a `{t:?}`"));
                }
                self.block(*target);
            }
            Terminator::Trap(..) | Terminator::Unreachable => {}
            Terminator::Drop { place, target, .. } => {
                self.place(place);
                self.block(*target);
            }
            Terminator::Return => {
                if self.cleanup && self.body.escape.is_none() {
                    self.fail(
                        Rule::CleanupEnd,
                        "cleanup code returns, in a body with no escape slot",
                    );
                }
            }
            Terminator::Resume => {
                if !self.cleanup {
                    self.fail(Rule::CleanupEnd, "`resume` outside cleanup code");
                }
            }
            Terminator::Escape { slot, value } => {
                self.place(slot);
                self.operand(value);
                if self.cleanup {
                    self.fail(Rule::CleanupEnd, "cleanup code escapes");
                }
            }
        }
    }

    /// A call of `callee` (which exists) with `args`, the type of where its result goes and,
    /// if it has an error edge, the type of where its error goes.
    fn call(
        &mut self,
        callee: &moddil_sema::Callee,
        name: &str,
        given: &[Operand],
        result: Option<&Ty>,
        error: Option<Option<Ty>>,
    ) {
        let f = callee.func();
        let sig = &self.items.fns[f];
        let Some(fx) = self.fx.fns.get(f) else {
            return;
        };
        let args = given.len();
        // On an instance the callee's signature is in the call's own types: its result is
        // what the call's result place holds.
        if self.phase == Phase::Instance
            && let Some(got) = result
        {
            let ret = sig.ret.subst(callee.args());
            let ret = moddil_sema::Solver::new(self.items, &[]).deep(&ret);
            if !self.fits(got, &ret) {
                self.fail(
                    Rule::Call,
                    format!("`{name}` gives a `{ret:?}`, and its result goes to a `{got:?}`"),
                );
            }
        }
        let want = sig.params.len() + fx.needs.len();
        // A variadic C function takes more (`ffi.variadic.1`).
        if args != want && !(sig.is_variadic() && args > want) {
            self.fail(
                Rule::Call,
                format!(
                    "`{name}` is given {args} arguments, and takes {} with {} effects",
                    sig.params.len(),
                    fx.needs.len()
                ),
            );
        }
        // The errors the function can fail with, if they are known without the instance:
        // `T`'s method's are known once `T` is.
        let mut fails = fx.fails.subst(callee.args());
        if fails.any(&|t| matches!(t, Ty::Assoc(_))) {
            fails = moddil_sema::Solver::new(self.items, &[]).deep(&fails);
        }
        if fails == Ty::Never {
            if error.is_some() {
                self.fail(
                    Rule::Call,
                    format!("`{name}` cannot fail, and its call has an error edge"),
                );
            }
            return;
        }
        if fails.has_param() {
            return;
        }
        match error {
            None => {
                // Only an isolated scope's call can fail with `Trapped` (`task.isolate.1`),
                // and one with no error edge says it is not isolated.
                let mut left = fails.members();
                let plain = Operand::Const(Const::Bool(false));
                if self.items.prelude_fn("scope") == Some(callee.func())
                    && given.get(crate::SCOPE_ISOLATE) == Some(&plain)
                {
                    let trapped = self.items.lang(moddil_sema::LangType::Trapped);
                    left.retain(|m| m.adt().is_none() || m.adt() != trapped);
                }
                if !left.is_empty() {
                    self.fail(
                        Rule::Call,
                        format!(
                            "`{name}` can fail with `{fails:?}`, and its call has no error edge"
                        ),
                    );
                }
            }
            Some(Some(t)) => self.same(&t, &fails, "where a call's error goes"),
            Some(None) => {}
        }
    }
}

#[cfg(test)]
mod tests;
