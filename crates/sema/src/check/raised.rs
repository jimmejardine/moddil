//! Where the errors raised in a body go: a stack of failure contexts, each taking the errors
//! raised in it that no context inside it took, and the calls a `?` or `?!` is around.

use moddil_syntax::TextRange;

use crate::hir::ExprId;
use crate::{Code, Diagnostic, Ty};

/// The contexts around what is being checked, and the errors they have taken.
pub(super) struct Raised {
    /// Where errors raised here go, innermost last.
    contexts: Vec<FailCx>,
    /// The calls a `?` or `?!` is around while each is checked, innermost last, with its errors
    /// once it is found to be one that can fail.
    marks: Vec<(ExprId, Option<Ty>)>,
}

/// Where an error raised here goes.
pub(super) enum FailCx {
    /// Out of the function: its errors, whether it returns an `Option` (so `?` on `None` returns
    /// `None`), whether its errors are inferred (so any error can leave it), and the closure
    /// parameters whose errors a bound on `F::Fails` takes, which cannot leave it
    /// (`expr.closure.fails.2`).
    Fn {
        allowed: Vec<Ty>,
        option: bool,
        infer: bool,
        taken: Vec<Ty>,
    },
    /// Out of a test, which fails.
    Test,
    /// To a `try` block: the errors found so far, and whether its `?`s are on `Option`s (once one
    /// says).
    Try {
        errors: Vec<Ty>,
        option: Option<bool>,
    },
    /// Into an `errdefer` block's suppressed errors.
    Suppressed,
    /// Nowhere: a `defer` block or a destructor.
    Never(&'static str),
    /// Out of a closure: the errors found so far, which become its type's, and whether it
    /// returns an `Option` (so `?` on `None` returns `None`).
    Closure { errors: Vec<Ty>, option: bool },
}

impl FailCx {
    /// A `try` block, before its body is checked.
    pub(super) fn a_try() -> FailCx {
        FailCx::Try {
            errors: Vec::new(),
            option: None,
        }
    }

    /// A closure, before its body is checked: one returning an `Option`, if `option`.
    pub(super) fn closure(option: bool) -> FailCx {
        FailCx::Closure {
            errors: Vec::new(),
            option,
        }
    }
}

/// Whether `m` is the errors of one of the closure parameters `taken`.
fn is_taken(m: &Ty, taken: &[Ty]) -> bool {
    matches!(m, Ty::Assoc(a) if a.name.as_ref() == "Fails" && taken.contains(&a.self_ty))
}

/// Errors `ms`, as a message names them.
fn named<'a>(ms: impl Iterator<Item = &'a Ty>) -> String {
    let ms: Vec<String> = ms.map(|m| format!("`{m}`")).collect();
    ms.join(", ")
}

/// Adds to `errors` those of `members` it has not, each an error type that can be beside them.
fn collect(errors: &mut Vec<Ty>, members: &[Ty], range: TextRange, ds: &mut Vec<Diagnostic>) {
    for m in members {
        if !errors.contains(m) && crate::collect::error_type(m, range, errors, ds) {
            errors.push(m.clone());
        }
    }
}

impl Raised {
    /// For a body whose own errors go to `cx`.
    pub(super) fn new(cx: FailCx) -> Raised {
        Raised {
            contexts: vec![cx],
            marks: Vec::new(),
        }
    }

    /// Goes into `cx`, which takes the errors raised until [`Raised::leave`].
    pub(super) fn enter(&mut self, cx: FailCx) {
        self.contexts.push(cx);
    }

    /// Leaves the context entered last: the errors a `try` block or a closure took (none for
    /// another), and whether a `try` block's `?`s are on `Option`s, if one says.
    pub(super) fn leave(&mut self) -> (Vec<Ty>, Option<bool>) {
        match self.contexts.pop() {
            Some(FailCx::Try { errors, option }) => (errors, option),
            Some(FailCx::Closure { errors, .. }) => (errors, None),
            _ => (Vec::new(), None),
        }
    }

    /// A `?` or `?!` is around `call`, which is checked until [`Raised::unmark`].
    pub(super) fn mark(&mut self, call: ExprId) {
        self.marks.push((call, None));
    }

    /// The errors of the call marked last, if it was one that can fail.
    pub(super) fn unmark(&mut self) -> Option<Ty> {
        self.marks.pop().and_then(|(_, fails)| fails)
    }

    /// Whether `call` has a `?` or `?!` of its own around it.
    pub(super) fn is_marked(&self, call: ExprId) -> bool {
        self.marks.last().is_some_and(|(c, _)| *c == call)
    }

    /// The call marked last can fail with `fails`.
    pub(super) fn marked_fails(&mut self, fails: Ty) {
        if let Some((_, f)) = self.marks.last_mut() {
            *f = Some(fails);
        }
    }

    /// `members` raised at `range`: they go to the innermost context. Those that leave a
    /// function whose errors are inferred are added to `escaping`. What is wrong with them there
    /// is given.
    pub(super) fn raise(
        &mut self,
        members: &[Ty],
        range: TextRange,
        escaping: &mut Vec<Ty>,
    ) -> Vec<Diagnostic> {
        let mut ds = Vec::new();
        if members.is_empty() {
            return ds;
        }
        let Some(cx) = self.contexts.last_mut() else {
            return ds;
        };
        match cx {
            FailCx::Test | FailCx::Suppressed => {}
            FailCx::Try {
                option: Some(true), ..
            } => ds.push(Diagnostic::error(
                Code::E0506,
                range,
                "this `try` block's `?`s are on `Option`s, so it cannot also fail with an error",
            )),
            FailCx::Try { errors, option } => {
                collect(errors, members, range, &mut ds);
                *option = Some(false);
            }
            FailCx::Closure { errors, .. } => collect(errors, members, range, &mut ds),
            FailCx::Never(why) => ds.push(Diagnostic::error(
                Code::E0501,
                range,
                format!(
                    "{why} cannot fail, so the error {} must be handled here",
                    named(members.iter())
                ),
            )),
            FailCx::Fn {
                allowed,
                infer,
                taken,
                ..
            } => {
                // A closure parameter's errors that a bound takes are the function's to handle:
                // they do not leave it (`expr.closure.fails.2`).
                let (held, rest): (Vec<Ty>, Vec<Ty>) =
                    members.iter().cloned().partition(|m| is_taken(m, taken));
                if !held.is_empty() {
                    ds.push(Diagnostic::error(
                        Code::E0502,
                        range,
                        format!(
                            "the errors {} are taken by a bound on them, so this function handles \
                             them: catch them with `try … catch`",
                            named(held.iter())
                        ),
                    ));
                }
                if !rest.is_empty() {
                    leave_fn(&rest, allowed, *infer, range, escaping, &mut ds);
                }
            }
        }
        ds
    }

    /// An `Option`'s `None` raised: whether the innermost context takes it, a function or closure
    /// returning an `Option` or a `try` block of `Option`s.
    pub(super) fn raise_none(&mut self) -> bool {
        match self.contexts.last_mut() {
            Some(FailCx::Fn { option, .. } | FailCx::Closure { option, .. }) => *option,
            Some(FailCx::Try { option, .. }) => {
                let ok = *option != Some(false);
                *option = Some(true);
                ok
            }
            _ => false,
        }
    }
}

/// `members` leave a function at `range`, whose signature lists `allowed`, or whose errors are
/// inferred (`infer`), those it does not write going to `escaping`.
fn leave_fn(
    members: &[Ty],
    allowed: &[Ty],
    infer: bool,
    range: TextRange,
    escaping: &mut Vec<Ty>,
    ds: &mut Vec<Diagnostic>,
) {
    if infer {
        let mut all = allowed.to_vec();
        all.extend(escaping.iter().cloned());
        let had = all.len();
        let members: Vec<Ty> = (members.iter().filter(|m| !m.has_error()).cloned()).collect();
        collect(&mut all, &members, range, ds);
        escaping.extend(all.drain(had..));
        return;
    }
    if allowed.is_empty() {
        ds.push(Diagnostic::error(
            Code::E0501,
            range,
            format!(
                "this function cannot fail (it has no `with fail(…)`), so the error {} must be \
                 handled here",
                named(members.iter())
            ),
        ));
        return;
    }
    let missing = named((members.iter()).filter(|m| !allowed.contains(m) && !m.has_error()));
    if !missing.is_empty() {
        ds.push(Diagnostic::error(
            Code::E0502,
            range,
            format!(
                "this function's `with fail(…)` does not list {missing}: add it, or handle it here"
            ),
        ));
    }
}
