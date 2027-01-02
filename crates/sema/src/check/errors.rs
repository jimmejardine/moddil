//! Errors (`errors.md`): where each error can go. A body is checked inside a stack of failure
//! contexts: the function's declared errors, a test (any error fails it), a `try` block (which
//! collects them), an `errdefer` block (whose errors are suppressed), or a place where nothing
//! can fail (a `defer` block, a destructor). `fail`, `?`, `?!`, `try` and `catch` are checked
//! here, and so is each call of a function that can fail.

use crate::items::LangType;
use moddil_syntax::TextRange;

use crate::hir::{Arm, ExprId, ExprKind, PatId, PatKind};
use crate::{AdtId, Code, FnId, Ty, exhaust};

use super::Checker;
use super::raised::FailCx;

/// What a `?` or `?!` takes apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Propagated {
    /// A call of a function that can fail.
    Call,
    /// A `Result`.
    Result,
    /// An `Option`.
    Option,
}

impl Checker<'_> {
    /// `members` raised at `range`: they go to the innermost context that takes them.
    pub(super) fn deliver(&mut self, members: &[Ty], range: TextRange) {
        let ds = (self.raised).raise(members, range, &mut self.out.escaping.errors);
        self.out.diagnostics.extend(ds);
    }

    /// `?` on an `Option`'s `None` at `range`: it goes to a function returning `Option`, or to a
    /// `try` block of `Option`s.
    fn deliver_none(&mut self, range: TextRange) {
        if !self.raised.raise_none() {
            self.report(
                Code::E0506,
                range,
                "`?` on an `Option` needs a function that returns an `Option`, or a `try` block of \
                 `Option`s, for `None` to go to: handle it with `match`, or `?!` if it cannot be \
                 `None`",
            );
        }
    }

    /// Whether a call of `func` with type arguments `args` can fail, and so must be marked: the
    /// errors it can fail with, recorded for the `?` or `?!` around it (E0501 if there is none).
    pub(super) fn fallible_call(&mut self, e: ExprId, func: FnId, args: &[Ty], range: TextRange) {
        self.fx_read.push(func);
        let fails = self.fx.fns[func].fails.subst(args);
        let mut fails = self.solver.deep(&fails);
        // An error that is a literal nothing has given a type is of the one it has by itself.
        for m in fails.members() {
            self.solver.table.default_literal(&m);
        }
        // Only an isolated scope's call can fail with `Trapped` (`task.isolate.1`).
        if self.not_isolated(e, func) {
            let trapped = self.items.lang(LangType::Trapped);
            let kept: Vec<Ty> = fails
                .members()
                .into_iter()
                .filter(|m| m.adt().is_none() || m.adt() != trapped)
                .collect();
            fails = Ty::errors(kept);
        }
        let fails = Ty::errors(
            fails
                .members()
                .iter()
                .map(|m| self.norm(m))
                .filter(|m| !m.has_error())
                .collect(),
        );
        if fails == Ty::Never {
            return;
        }
        // A type parameter's errors (`I::Fails`, an iterator's) are not the function's to
        // handle: an unmarked call passes them on, as one of a closure parameter does
        // (`expr.closure.fails.1`, `iter.fails.1`).
        let abstract_fails = fails.members().iter().all(|m| {
            matches!(m, Ty::Assoc(a) if a.name.as_ref() == "Fails"
                && matches!(a.self_ty, Ty::Param(..) | Ty::Assoc(_)))
        });
        // Errors that are a type's not yet inferred (`<S<_> as Iterator>::Fails`): whether the
        // call can fail is not known, so ask for the type rather than claim it fails.
        let undecided = fails
            .members()
            .iter()
            .any(|m| matches!(m, Ty::Assoc(a) if a.self_ty.has_infer()));
        if self.raised.is_marked(e) {
            self.raised.marked_fails(fails);
        } else if abstract_fails {
            self.out.passes_on.insert(e);
            self.deliver(&fails.members(), range);
        } else if undecided {
            self.report(
                Code::E0405,
                range,
                format!(
                    "whether this call can fail depends on a type not known yet (`{fails}`): \
                     annotate the type of what it is called on"
                ),
            );
        } else if self.body.for_nexts.contains(&e) {
            // An `impl Iterator` result shows only what its type says (`type.impl.ret.1`).
            let unsaid = fails.members().iter().any(|m| {
                matches!(m, Ty::Assoc(a) if a.name.as_ref() == "Fails"
                    && matches!(a.self_ty, Ty::Opaque(_)))
            });
            let message = if unsaid {
                "this `for`'s iterator may fail, as its type does not say whether it does: where \
                 the function that gives it declares its result, say that it cannot \
                 (`impl Iterator<Item = T, Fails = !>`) or what it fails with, or pass the \
                 errors on with `for x in it? { … }`"
                    .to_string()
            } else {
                format!(
                    "this `for`'s iterator can fail with `{fails}`: pass the errors on with \
                     `for x in it? {{ … }}`"
                )
            };
            self.report(Code::E0501, range, message);
        } else {
            self.report(
                Code::E0501,
                range,
                format!(
                    "this call can fail with `{fails}`: propagate the error with `?`, handle it \
                     with `try` and `catch`, or say it cannot happen with `?!`"
                ),
            );
        }
    }

    /// What `x` gives once `?` (or `?!`, `bang`) takes it apart: the value, and the errors to
    /// raise (`None` for an `Option`'s absence).
    fn propagate(&mut self, e: ExprId, x: ExprId) -> (Ty, Option<Vec<Ty>>) {
        self.raised.mark(x);
        let t = self.infer(x);
        self.solver.table.default_literal(&t);
        if let Some(fails) = self.raised.unmark() {
            self.out.propagated.insert(e, Propagated::Call);
            return (t, Some(fails.members()));
        }
        let range = self.range(x);
        match self.norm(&t) {
            Ty::Adt(a, _, args) if Some(a) == self.items.lang(LangType::Result) => {
                self.out.propagated.insert(e, Propagated::Result);
                let err = self.norm(&args[1]);
                if let Ty::Infer(_) = err {
                    self.unknown(range, "to propagate its error");
                    return (args[0].clone(), Some(Vec::new()));
                }
                (args[0].clone(), Some(err.members()))
            }
            Ty::Adt(a, _, args) if Some(a) == self.items.lang(LangType::Option) => {
                self.out.propagated.insert(e, Propagated::Option);
                (args[0].clone(), None)
            }
            Ty::Error => (Ty::Error, Some(Vec::new())),
            Ty::Infer(_) => (
                self.unknown(range, "to propagate from it"),
                Some(Vec::new()),
            ),
            t => {
                let t = self.show(&t);
                self.report(
                    Code::E0504,
                    range,
                    format!(
                        "`?` takes apart a call that can fail, a `Result` or an `Option`, and this \
                         is a `{t}`"
                    ),
                );
                (Ty::Error, Some(Vec::new()))
            }
        }
    }

    /// The note after `?` `e`, if it has one: a `&str` or a `String` (`err.trace.1`).
    fn check_note(&mut self, e: ExprId) {
        let Some(&n) = self.body.notes.get(&e) else {
            return;
        };
        let t = self.infer(n);
        let t = self.norm(&t);
        let text = t == self.items.string_ty()
            || matches!(&t, Ty::Ref(_, s) if **s == Ty::Str)
            || t.has_error();
        if !text {
            let shown = self.show(&t);
            self.report(
                Code::E0201,
                self.range(n),
                format!("a note after `?` is text, a `&str` or a `String`, not `{shown}`"),
            );
        }
    }

    /// `x?`.
    pub(super) fn question(&mut self, e: ExprId, x: ExprId) -> Ty {
        let range = self.range(e);
        self.check_note(e);
        let (t, errors) = self.propagate(e, x);
        match errors {
            Some(errors) => self.deliver(&errors, range),
            None => self.deliver_none(range),
        }
        t
    }

    /// A wrapper's call in a wrapped function's body (`attr.around.1`): its errors, if it can
    /// fail, pass on as a marked call's do.
    pub(super) fn pass(&mut self, e: ExprId, x: ExprId) -> Ty {
        let range = self.range(e);
        self.check_note(e);
        self.raised.mark(x);
        let t = self.infer(x);
        if let Some(fails) = self.raised.unmark() {
            self.out.propagated.insert(e, Propagated::Call);
            self.deliver(&fails.members(), range);
        } else if self.body.for_nexts.contains(&x)
            && !t.has_error()
            && !self
                .body
                .for_marks
                .get(&x)
                .is_some_and(|m| self.out.propagated.contains_key(m))
        {
            self.report(
                Code::E0504,
                range,
                "`?` after what a `for` loops over marks a call that gives it and its iterator's \
                 `next`, and neither can fail here: remove the `?`",
            );
        }
        t
    }

    /// `x ?! "reason"`: an error, or `None`, traps.
    pub(super) fn bang(&mut self, e: ExprId, x: ExprId) -> Ty {
        self.propagate(e, x).0
    }

    /// `fail(x)`.
    pub(super) fn fail(&mut self, e: ExprId, x: ExprId) -> Ty {
        let range = self.range(e);
        let t = self.infer(x);
        self.solver.table.default_literal(&t);
        let t = self.show(&t);
        let members = t.members();
        let mut ok = Vec::new();
        let mut ds = Vec::new();
        for m in &members {
            if matches!(m, Ty::Infer(_)) {
                self.unknown(self.range(x), "to fail with it");
            } else if crate::collect::error_type(m, self.range(x), &ok, &mut ds) {
                ok.push(m.clone());
            }
        }
        self.out.diagnostics.extend(ds);
        self.deliver(&ok, range);
        Ty::Never
    }

    /// `discard(r, "reason")`.
    pub(super) fn discard(&mut self, x: ExprId) -> Ty {
        let t = self.infer(x);
        if !self.is_result(&t) && !self.norm(&t).has_error() {
            let t = self.show(&t);
            self.report(
                Code::E0201,
                self.range(x),
                format!("`discard` drops a `Result` on purpose, and this is a `{t}`"),
            );
        }
        Ty::Unit
    }

    /// Whether `t` is a `Result`.
    fn is_result(&mut self, t: &Ty) -> bool {
        matches!(self.norm(t), Ty::Adt(a, ..) if Some(a) == self.items.lang(LangType::Result))
    }

    /// Checks `body` with errors going to `cx`.
    pub(super) fn within(&mut self, cx: FailCx, body: ExprId, expected: &Ty) {
        self.raised.enter(cx);
        self.check(body, expected);
        self.raised.leave();
    }

    /// `try { body }` and `try { body } catch { arms }`.
    pub(super) fn try_expr(&mut self, e: ExprId, body: ExprId, catch: Option<&[Arm]>) -> Ty {
        let range = self.range(e);
        self.raised.enter(FailCx::a_try());
        let t = self.infer(body);
        let (errors, option) = self.raised.leave();
        let Some(arms) = catch else {
            let wrap = if option == Some(true) {
                LangType::Option
            } else {
                LangType::Result
            };
            let Some(adt) = self.items.lang(wrap) else {
                return Ty::Error;
            };
            let args = if option == Some(true) {
                vec![t]
            } else {
                vec![t, Ty::errors(errors)]
            };
            return self.items.adts[adt].ty_with(adt, args);
        };
        if option == Some(true) {
            self.report(
                Code::E0505,
                range,
                "`catch` handles errors, but this block's `?`s are on `Option`s",
            );
        } else if errors.is_empty() {
            self.report(
                Code::E0505,
                range,
                "nothing in this block can fail, so there is nothing to catch",
            );
        }
        let set = Ty::errors(errors.clone());
        self.out.try_errors.insert(e, set.clone());
        let mut result = t;
        let mut rows: Vec<(Option<AdtId>, PatId, bool)> = Vec::new();
        for arm in arms {
            let tested = match &self.body.pats[arm.pat].kind {
                PatKind::OfType { adt, .. } | PatKind::Adt { adt, .. } => Some(*adt),
                _ => None,
            };
            let expected = match tested {
                Some(adt) => match errors.iter().find(|m| m.adt() == Some(adt)) {
                    Some(m) => m.clone(),
                    None => {
                        let name = &self.items.adts[adt].name;
                        let what = if errors.is_empty() {
                            "nothing here can fail".to_string()
                        } else {
                            format!("this block fails only with `{set}`")
                        };
                        self.report(
                            Code::E0505,
                            self.body.pats[arm.pat].range,
                            format!("`{name}` cannot be caught here: {what}"),
                        );
                        Ty::Error
                    }
                },
                None => set.clone(),
            };
            self.check_pat(arm.pat, &expected, None);
            let inner = match &self.body.pats[arm.pat].kind {
                PatKind::OfType { pat, .. } => *pat,
                _ => arm.pat,
            };
            rows.push((tested, inner, arm.guard.is_none()));
            if let Some(g) = arm.guard {
                self.check(g, &Ty::Bool);
            }
            let bt = self.infer(arm.body);
            match self.join(&result, &bt) {
                Some(j) => result = j,
                None => {
                    let (a, b) = (self.show(&result), self.show(&bt));
                    self.report(
                        Code::E0201,
                        self.range(arm.body),
                        format!(
                            "a `catch` arm must have the type of its `try` block: expected `{a}`, \
                             found `{b}`"
                        ),
                    );
                }
            }
        }
        // What the arms do not handle keeps propagating.
        let mut left = Vec::new();
        for m in &errors {
            let pats: Vec<PatId> = rows
                .iter()
                .filter(|(t, _, unguarded)| *unguarded && (t.is_none() || *t == m.adt()))
                .map(|&(_, p, _)| p)
                .collect();
            if !exhaust::covers(self.items, self.body, &self.out, m, &pats) {
                left.push(m.clone());
            }
        }
        self.deliver(&left, range);
        result
    }

    /// Whether the expression statement or `let _` of type `t` drops a `Result` (E0503).
    pub(super) fn dropped_result(&mut self, t: &Ty, range: TextRange) {
        if self.is_result(t) {
            self.report(
                Code::E0503,
                range,
                "this `Result` is dropped unused: handle its error (`?`, `match`), or drop it on \
                 purpose with `discard(r, \"reason\")`",
            );
        }
    }

    /// Whether `e` is `discard(…)`, whose value is `()`.
    pub(super) fn is_discard(&self, e: ExprId) -> bool {
        matches!(self.body.exprs[e].kind, ExprKind::Discard(_))
    }
}

impl Checker<'_> {
    /// Whether call `e` of `func` is of the prelude's `scope` with `isolate` left out or known to
    /// be `false` when checking (`task.isolate.1`).
    fn not_isolated(&self, e: ExprId, func: FnId) -> bool {
        if self.items.prelude_fn("scope") != Some(func) {
            return false;
        }
        let ExprKind::Call { args, .. } = &self.body.exprs[e].kind else {
            return false;
        };
        match self.out.arg_order.get(&e).and_then(|o| o.get(1)) {
            Some(super::ArgSlot::Arg(i)) => args
                .get(*i)
                .is_some_and(|&a| super::known_bool(self.body, self.known_bools, a) == Some(false)),
            _ => true,
        }
    }
}
