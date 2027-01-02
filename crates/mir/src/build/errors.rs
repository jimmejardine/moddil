//! Errors: where a raised error goes (the enclosing `try` block, a `catch`, an `errdefer`'s
//! suppression, or out of the function), and `?`, `?!`, `fail`, `try` and `catch` as branches
//! on `Result`s, `Option`s and the error edges of calls.

use moddil_cast::{Fit, Low};
use moddil_sema::hir::{Arm, ExprId, PatKind};
use moddil_sema::{LangType, Propagated, Ty};

use super::Builder;
use super::scopes::ScopeItem;
use moddil_syntax::TextRange;

use crate::{
    AggregateKind, BinOp, BlockId, Const, Local, Operand, Place, Rvalue, Statement, Terminator,
    TraceStep, TrapClass,
};

/// Where an error raised in the code being built goes.
#[derive(Clone, Copy)]
pub(super) enum RaisedTo {
    /// Out of the function or test.
    Out,
    /// Into a `try` block's result: an `Err` (or `None`) in `dest`, then to `join`.
    Try {
        dest: Local,
        join: BlockId,
        depth: usize,
    },
    /// To a `catch`: the error in `err`, then to `dispatch`.
    Catch {
        err: Local,
        dispatch: BlockId,
        depth: usize,
    },
    /// Suppressed: an `errdefer` block's own errors end it, and are dropped.
    Suppress { join: BlockId, depth: usize },
    /// Nowhere: the code is a `defer` block's, which cannot fail (`stmt.defer.1`, E0501), so
    /// a raise there is in code control never reaches (after a `catch` whose arms match
    /// every error). It leaves the block's own scopes only: not the scope the block is run
    /// for, which would run the block again.
    Defer { depth: usize },
}

/// What happens to the error of a call a `?` or `?!` is around.
#[derive(Clone)]
pub(super) enum OnError {
    /// It is passed on, by the `?` at this range with this note, if one is written: a step of
    /// its trace (`err.trace.1`).
    Propagate(Option<(TextRange, Option<ExprId>)>),
    Trap(String),
}

impl Builder<'_> {
    /// The prelude's `Result` or `Option` with arguments `args`, variant `variant` built from
    /// `value`.
    pub(super) fn wrap(&mut self, dest: Local, name: LangType, variant: u32, value: Vec<Operand>) {
        let adt = self.items.lang(name).expect("a prelude type");
        let path = self.items.adts[adt].path(variant);
        self.cfg.assign(
            dest,
            Rvalue::Aggregate(AggregateKind::Adt { adt, variant, path }, value),
        );
    }

    /// What is built until [`Builder::raised_here`] raises its errors to `to`, which is given how
    /// many scopes stay open there: one more than now, which holds the errors on their way.
    fn raising(&mut self, to: impl FnOnce(usize) -> RaisedTo) {
        self.scopes.open();
        self.hold_raised(to(self.scopes.depth()));
    }

    /// The errors raised from now on go to `to`, and are held here while the scopes they leave
    /// are undone.
    pub(super) fn hold_raised(&mut self, to: RaisedTo) {
        let held = self.raised.len().fit::<u32>();
        self.raised.push(Vec::new());
        self.scopes.push(ScopeItem::Raised(held));
        self.cfg.node = self.scopes.node();
        self.raised_to.push((to, held));
    }

    /// The end of what [`Builder::raising`] began.
    fn raised_here(&mut self) {
        self.raised_to.pop();
        self.scopes.close_keeping();
        self.cfg.node = self.scopes.node();
    }

    /// Raises the error `err` where it goes (`err.question.1`): leaving the scopes in between
    /// runs their `errdefer` blocks.
    pub(super) fn raise(&mut self, err: Operand, ty: &Ty) {
        // The error is kept outside every scope, so dropping their values leaves it.
        // One local for the errors of a type raised to one place.
        let (to, held) = *self.raised_to.last().expect("a target");
        let same = self.raised[held as usize].iter().copied();
        let e = match same.into_iter().find(|&e| self.cfg.local_ty(e) == *ty) {
            Some(e) => e,
            None => {
                let e = self.cfg.new_local(ty.clone(), None);
                self.raised[held as usize].push(e);
                e
            }
        };
        self.cfg.assign(e, Rvalue::Use(err));
        match to {
            RaisedTo::Out => {
                self.leave_scopes_as(0, true);
                self.cfg
                    .terminate(Terminator::Fail(Operand::Move(Place::local(e))));
            }
            RaisedTo::Try { dest, join, depth } => {
                self.leave_scopes_as(depth, true);
                self.clear_trace();
                self.wrap(
                    dest,
                    LangType::Result,
                    1,
                    vec![Operand::Move(Place::local(e))],
                );
                self.cfg.terminate(Terminator::Goto(join));
            }
            RaisedTo::Catch {
                err,
                dispatch,
                depth,
            } => {
                self.leave_scopes_as(depth, true);
                self.cfg
                    .assign(err, Rvalue::Use(Operand::Move(Place::local(e))));
                self.cfg.terminate(Terminator::Goto(dispatch));
            }
            RaisedTo::Defer { depth } => {
                self.leave_scopes_as(depth, true);
                self.cfg
                    .terminate(Terminator::Fail(Operand::Move(Place::local(e))));
            }
            RaisedTo::Suppress { join, depth } => {
                self.leave_scopes_as(depth, true);
                self.cfg
                    .push(Statement::Suppressed(Operand::Move(Place::local(e))));
                self.clear_trace();
                self.cfg.terminate(Terminator::Goto(join));
            }
        }
    }

    /// A step of the trace at `range`, with the note after the `?` evaluated now, if it has one:
    /// a `&str`, or a `String` borrowed as one for the step and dropped after (`err.trace.1`).
    /// The prelude's and derived code's steps are left out (a raise there begins the trace empty).
    fn trace_with_note(&mut self, step: TraceStep, range: TextRange, note: Option<ExprId>) {
        if !self.cfg.traced() {
            if step == TraceStep::Raise {
                self.clear_trace();
            }
            return;
        }
        let mark = self.scopes.mark();
        let note = note.map(|n| {
            let ty = self.ty(n);
            let t = self.temp(ty.clone());
            self.eval_into(t, n);
            if ty == self.items.string_ty() {
                let as_str = self
                    .items
                    .builtin_method(&ty, "as_str")
                    .expect("the prelude's `String::as_str`");
                let b = self.temp(Ty::reference(false, ty.clone()));
                self.cfg.assign(b, Rvalue::Ref(false, Place::local(t)));
                let s = self.temp(Ty::reference(false, Ty::Str));
                let callee = moddil_sema::Callee::Fn {
                    func: as_str,
                    args: Vec::new(),
                };
                self.call_into(
                    None,
                    callee,
                    Place::local(s),
                    vec![Operand::Move(Place::local(b))],
                    range,
                );
                Operand::Copy(Place::local(s))
            } else {
                Operand::Copy(Place::local(t))
            }
        });
        self.cfg.push(Statement::Trace { step, range, note });
        self.drop_temps(mark);
    }

    /// The error is raised at `range`: its trace begins there (`err.trace.1`). In the prelude's
    /// or derived code it begins empty, at the file's code it comes back to.
    pub(super) fn raise_step(&mut self, range: TextRange) {
        self.trace_with_note(TraceStep::Raise, range, None);
    }

    /// The error being raised was handled: its trace goes (`err.trace.1`).
    fn clear_trace(&mut self) {
        self.trace_step(TraceStep::Clear);
    }

    /// A step of the trace with no place of its own.
    fn trace_step(&mut self, step: TraceStep) {
        self.cfg.push(Statement::Trace {
            step,
            range: TextRange::default(),
            note: None,
        });
    }

    /// `?` on `None`: the function returns `None`, or the `try` block is `None`. Absence is not
    /// an error, so `errdefer` blocks do not run.
    fn raise_none(&mut self) {
        match self.raised_to.last().expect("a target").0 {
            RaisedTo::Try { dest, join, depth } => {
                self.leave_scopes_as(depth, false);
                self.wrap(dest, LangType::Option, 0, Vec::new());
                self.cfg.terminate(Terminator::Goto(join));
            }
            _ => {
                self.wrap(Local::RETURN, LangType::Option, 0, Vec::new());
                self.leave_scopes_as(0, false);
                self.cfg.terminate(Terminator::Return);
            }
        }
    }

    /// `x?` (`trap` is `None`) or `x ?! "reason"`, into `dest`.
    pub(super) fn question(&mut self, e: ExprId, x: ExprId, dest: Local, trap: Option<&str>) {
        let step = (self.range(e), self.hir.notes.get(&e).copied());
        let action = match trap {
            Some(r) => OnError::Trap(r.to_string()),
            None => OnError::Propagate(Some(step)),
        };
        match self.types.propagated(e) {
            Some(Propagated::Call) => {
                self.on_error.insert(x, action);
                self.eval_into(dest, x);
            }
            Some(kind @ (Propagated::Result | Propagated::Option)) => {
                let place = self.scrutinee(x);
                let d = self.temp(Ty::Int);
                self.cfg.assign(d, Rvalue::Discriminant(place.clone()));
                // `Ok` is variant 0 of `Result`; `Some` is variant 1 of `Option`.
                let (good, bad) = if kind == Propagated::Result {
                    (0, 1)
                } else {
                    (1, 0)
                };
                let is_good = self.temp(Ty::Bool);
                self.cfg.assign(
                    is_good,
                    Rvalue::Binary(
                        BinOp::Eq,
                        Operand::Copy(Place::local(d)),
                        Operand::Const(Const::Int(good)),
                    ),
                );
                let bad_bb = self.cfg.new_block();
                self.cfg
                    .branch(Operand::Copy(Place::local(is_good)), bad_bb);
                let value = place.downcast(good.low::<u32>()).field(0);
                let ty = self.ty(e);
                let op = self.use_place(value, &ty);
                self.cfg.assign(dest, Rvalue::Use(op));
                let join = self.cfg.new_block();
                self.cfg.terminate_into(Terminator::Goto(join), bad_bb);
                match (kind, action) {
                    (_, OnError::Trap(r)) => {
                        self.cfg
                            .terminate(Terminator::Trap(TrapClass::Unexpected, r));
                    }
                    (Propagated::Option, OnError::Propagate(_)) => self.raise_none(),
                    (_, OnError::Propagate(_)) => {
                        // The error is raised here, from the `Result`.
                        self.trace_with_note(TraceStep::Raise, step.0, step.1);
                        let err_ty = match self.ty(x) {
                            Ty::Adt(_, _, args) => args[1].clone(),
                            _ => Ty::Error,
                        };
                        let err = place.downcast(bad.fit::<u32>()).field(0);
                        let op = self.use_place(err, &err_ty);
                        self.raise(op, &err_ty);
                    }
                }
                self.cfg.continue_in(join);
            }
            None => unreachable!("a checked `?`"),
        }
    }

    /// The error edge of a call of a function that can fail with `fails`: where its error
    /// goes, if the call is marked with `?` or `?!` (`on_error` was recorded for it).
    pub(super) fn error_edge(&mut self, e: Option<ExprId>, fails: &Ty) -> Option<(Local, OnError)> {
        if *fails == Ty::Never {
            return None;
        }
        let action = match e {
            Some(e) if self.types.passes_on(e) => OnError::Propagate(None),
            e => e.and_then(|e| self.on_error.remove(&e))?,
        };
        let err = self.cfg.new_local(fails.clone(), None);
        Some((err, action))
    }

    /// Builds what happens on a call's error edge: the error in `err` propagates or traps.
    pub(super) fn on_error_block(&mut self, err: Local, action: OnError) {
        let ty = self.cfg.local_ty(err);
        match action {
            OnError::Propagate(step) => {
                if let Some((range, note)) = step {
                    self.trace_with_note(TraceStep::Pass, range, note);
                }
                self.raise(Operand::Move(Place::local(err)), &ty);
            }
            OnError::Trap(r) => self
                .cfg
                .terminate(Terminator::Trap(TrapClass::Unexpected, r)),
        }
    }

    /// `try { body }` into `dest`: `Ok` or `Some` of its value, or the `Err` or `None` its `?`s
    /// give (`err.try.1`).
    pub(super) fn try_block(&mut self, dest: Local, body: ExprId, option: bool) {
        let join = self.cfg.new_block();
        self.raising(|depth| RaisedTo::Try { dest, join, depth });
        let t = self.temp(self.ty(body));
        self.eval_into(t, body);
        self.raised_here();
        let ty = self.ty(body);
        let op = self.use_place(Place::local(t), &ty);
        if option {
            self.wrap(dest, LangType::Option, 1, vec![op]);
        } else {
            self.wrap(dest, LangType::Result, 0, vec![op]);
        }
        self.cfg.terminate_into(Terminator::Goto(join), join);
    }

    /// `try { body } catch { arms }` into `dest` (`err.catch.1`): an error the arms do not
    /// match keeps propagating.
    pub(super) fn try_catch(&mut self, e: ExprId, dest: Local, body: ExprId, arms: &[Arm]) {
        let set = self.types.try_errors(e).unwrap_or(Ty::Error);
        // The error caught, which the scope drops unless an arm moves it out (an arm of `_`
        // leaves it there).
        let err = self.temp(set.clone());
        let dispatch = self.cfg.new_block();
        let join = self.cfg.new_block();
        self.raising(|depth| RaisedTo::Catch {
            err,
            dispatch,
            depth,
        });
        self.eval_into(dest, body);
        self.raised_here();
        self.cfg.terminate_into(Terminator::Goto(join), dispatch);
        let place = Place::local(err);
        for arm in arms {
            let next = self.cfg.new_block();
            let tested = match &self.hir.pats[arm.pat].kind {
                PatKind::OfType { adt, .. } | PatKind::Adt { adt, .. } => Some(*adt),
                _ => None,
            };
            // The arm matches the member it tests for, as that member (`(err as Missing)`).
            let mut matched = place.clone();
            if let Some(adt) = tested
                && let Ty::Errors(members) = &set
                && let Some(k) = members.iter().position(|m| m.adt() == Some(adt))
            {
                let is = self.temp(Ty::Bool);
                self.cfg
                    .assign(is, Rvalue::ErrorIs(place.clone(), members[k].clone()));
                self.cfg.branch(Operand::Copy(Place::local(is)), next);
                matched = place.downcast(k.fit::<u32>());
            }
            let moved = self.match_pat(arm.pat, &matched, next);
            if let Some(g) = arm.guard {
                let c = self.operand(g, &[]);
                self.guard_branch(c, &moved, next, self.range(g));
            }
            // The arm takes the error's suppressed errors, which go when it is left however it
            // is (`err.suppressed.1`); then the error is handled, and its trace goes.
            self.scopes.open();
            self.cfg.open_scope(self.range(arm.body));
            self.pop_prelude("__catch_begin");
            self.scopes.push(ScopeItem::CatchEnd);
            self.cfg.node = self.scopes.node();
            self.clear_trace();
            self.eval_into(dest, arm.body);
            let depth = self.scopes.depth() - 1;
            self.leave_scopes(depth);
            self.scopes.close();
            self.cfg.close_scope();
            self.cfg.node = self.scopes.node();
            self.cfg.terminate_into(Terminator::Goto(join), next);
        }
        // No arm matched: the error keeps propagating.
        self.raise(Operand::Move(place), &set);
        self.cfg.continue_in(join);
    }

    /// A `defer` block's body, run where its scope is left.
    pub(super) fn run_defer(&mut self, body: ExprId) {
        self.raising(|depth| RaisedTo::Defer { depth });
        let t = self.temp(Ty::Unit);
        self.eval_into(t, body);
        self.raised_here();
    }

    /// An `errdefer` block's body, run while its scope is left with an error: its own errors
    /// are suppressed (`stmt.errdefer.1`).
    pub(super) fn run_errdefer(&mut self, body: ExprId) {
        let join = self.cfg.new_block();
        // The error going on keeps its trace; the block's own errors trace apart.
        self.trace_step(TraceStep::Enter);
        // One that consumes a linear value runs only while each it names still holds its value:
        // consumed already, there is nothing left to clean up (`lin.errdefer.1`).
        for l in self.linear_locals_in(body) {
            let t = self.temp(Ty::Bool);
            self.cfg.assign(t, Rvalue::Holds(Place::local(l)));
            self.cfg.branch(Operand::Copy(Place::local(t)), join);
        }
        self.raising(|depth| RaisedTo::Suppress { join, depth });
        let t = self.temp(Ty::Unit);
        self.eval_into(t, body);
        self.raised_here();
        self.cfg.terminate_into(Terminator::Goto(join), join);
        self.trace_step(TraceStep::Leave);
    }

    /// The locals of linear types that expression `body` names, each once.
    fn linear_locals_in(&mut self, body: ExprId) -> Vec<Local> {
        let within = self.hir.exprs[body].range;
        let named: Vec<moddil_sema::hir::LocalId> = self
            .hir
            .exprs
            .iter()
            .filter(|(_, x)| x.range.start >= within.start && x.range.end <= within.end)
            .filter_map(|(_, x)| match x.kind {
                moddil_sema::hir::ExprKind::Local(l) => Some(l),
                _ => None,
            })
            .collect();
        let mut out = Vec::new();
        for l in named {
            let local = self.local(l);
            let ty = self.cfg.local_ty(local);
            if !out.contains(&local) && self.solver.is_linear(&ty) {
                out.push(local);
            }
        }
        out
    }

    /// Registers an `errdefer` block in the innermost scope.
    pub(super) fn errdefer(&mut self, body: ExprId) {
        self.scopes.push(ScopeItem::ErrDefer(body));
        self.cfg.node = self.scopes.node();
    }
}
