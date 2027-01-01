//! Blocks and their statements.

use crate::hir::{ExprId, PatKind, Stmt};
use crate::{Code, Ty};

use super::Checker;
use super::finish::Deferred;
use super::raised::FailCx;

/// The most types a value's type holds, written out (`type.size.2`).
const TYPE_PARTS: u32 = 1 << 14;

/// Counts the types in `t` off `left`, as far as it lasts.
fn count_parts(t: &Ty, left: &mut u32) {
    if *left == 0 {
        return;
    }
    *left -= 1;
    let _ = t.map(&mut |x| {
        count_parts(x, left);
        Ty::Unit
    });
}

impl Checker<'_> {
    /// `t`, the type inferred for the value `init` a `let` binds; an error in its place
    /// (E0233) if, written out, it holds more types than any program means (`type.size.2`):
    /// each of `let b = P { a: &a, b: &a };`, `let c = P { a: &b, b: &b };` and so on
    /// doubles it, and the next would take twice as long to check again.
    fn written_out(&mut self, init: ExprId, t: Ty) -> Ty {
        let whole = self.solver.table.resolve(&t);
        let mut left = TYPE_PARTS;
        count_parts(&whole, &mut left);
        if left > 0 {
            return t;
        }
        self.report(
            Code::E0233,
            self.range(init),
            format!(
                "the type of this value, written out, holds more than {TYPE_PARTS} types: \
                 name a part of it (a struct, a `Box<dyn …>`) to make it smaller"
            ),
        );
        Ty::Error
    }

    pub(super) fn block(&mut self, stmts: &[Stmt], tail: Option<ExprId>) -> Ty {
        let mut diverges = false;
        for s in stmts {
            match *s {
                Stmt::Let {
                    pat,
                    ref ty,
                    init,
                    else_,
                } => {
                    let t = match (ty, init) {
                        (Some(ty), Some(init)) => {
                            let ty = self.instantiate(ty);
                            self.check(init, &ty);
                            ty
                        }
                        (None, Some(init)) => {
                            let t = self.infer(init);
                            self.unsized_value(init);
                            self.written_out(init, t)
                        }
                        // `let x;`: the type written, or the one its assignments give
                        // (`stmt.let.uninit.1`).
                        (ty, None) => {
                            if let PatKind::Bind { local, .. } = self.body.pats[pat].kind {
                                self.late.insert(local);
                            }
                            match ty {
                                Some(ty) => self.instantiate(ty),
                                None => self.fresh(),
                            }
                        }
                    };
                    diverges |= self.norm(&t) == Ty::Never;
                    if matches!(self.body.pats[pat].kind, PatKind::Wild) {
                        let at = self.body.pats[pat].range;
                        self.dropped_result(&t, at);
                    }
                    self.check_pat(pat, &t, None);
                    match else_ {
                        None => self
                            .deferred
                            .push(Deferred::Irrefutable(pat, "`let` without `else`")),
                        Some(x) => {
                            let et = self.infer(x);
                            let et = self.norm(&et);
                            if !matches!(et, Ty::Never | Ty::Error) {
                                let et = self.show(&et);
                                self.report(
                                    Code::E0210,
                                    self.range(x),
                                    format!(
                                        "the `else` block of `let … else` must not finish \
                                         normally (end it with `return`, `break` or \
                                         `continue`), but it has type `{et}`"
                                    ),
                                );
                            }
                        }
                    }
                }
                // `defer` cannot fail; `errdefer`'s errors are suppressed (`stmt.defer.1`,
                // `stmt.errdefer.1`).
                Stmt::Defer(body) => {
                    self.within(FailCx::Never("a `defer` block"), body, &Ty::Unit);
                }
                Stmt::ErrDefer(body) => {
                    self.within(FailCx::Suppressed, body, &Ty::Unit);
                }
                Stmt::Expr {
                    expr,
                    semi,
                    observe,
                } => {
                    let t = self.infer(expr);
                    let t = self.norm(&t);
                    diverges |= t == Ty::Never;
                    if !observe && !self.is_discard(expr) {
                        self.dropped_result(&t, self.range(expr));
                    }
                    // A value followed by a `// =>` expectation is used by it.
                    if !semi && !observe && !self.coerce(&t, &Ty::Unit) {
                        let t = self.show(&t);
                        self.report(
                            Code::E0201,
                            self.range(expr),
                            format!(
                                "expected `()`, found `{t}`: a value in the middle of a block \
                                 needs a `;` after it"
                            ),
                        );
                    }
                }
            }
        }
        match tail {
            Some(t) => self.infer(t),
            None if diverges => Ty::Never,
            None => Ty::Unit,
        }
    }
}
