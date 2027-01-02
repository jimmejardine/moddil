//! The closures a body writes and calls, and what is found of each on the way: their types are
//! complete only once what they capture is known, when the body is checked
//! ([`super::Checker::finish_closures`]).

use std::collections::{BTreeSet, HashSet};

use crate::Ty;
use crate::hir::ExprId;
use crate::traits::Solver;

/// A call of a value that is called as a closure is.
pub(super) struct ClosureCall {
    pub(super) call: ExprId,
    pub(super) callee: ExprId,
    /// The callee's type.
    pub(super) ty: Ty,
    /// Its arguments' types, as one tuple.
    pub(super) tuple: Ty,
}

/// The closures of a body.
#[derive(Default)]
pub(super) struct Written {
    closures: Vec<ExprId>,
    calls: Vec<ClosureCall>,
    stored: Vec<Ty>,
    stored_anons: HashSet<ExprId>,
    results: HashSet<ExprId>,
    methods: Vec<(ExprId, Ty)>,
}

impl Written {
    /// Closure `e` is checked, and so are those in it.
    pub(super) fn add(&mut self, e: ExprId) {
        self.closures.push(e);
    }

    /// The closures checked so far, innermost first.
    pub(super) fn closures(&self) -> &[ExprId] {
        &self.closures
    }

    /// Whether no closure is written, and none called.
    pub(super) fn is_empty(&self) -> bool {
        self.closures.is_empty() && self.calls.is_empty()
    }

    pub(super) fn add_call(&mut self, call: ClosureCall) {
        self.calls.push(call);
    }

    /// The calls found, which are found again no more.
    pub(super) fn take_calls(&mut self) -> Vec<ClosureCall> {
        std::mem::take(&mut self.calls)
    }

    /// A closure of type `t` is kept in a `Box<dyn Fn…>`: it owns what it captures
    /// (`expr.closure.stored.1`).
    pub(super) fn store(&mut self, t: Ty) {
        self.stored.push(t);
    }

    /// The closures kept in a box, as their types name them.
    pub(super) fn stored(&self, solver: &mut Solver) -> BTreeSet<u32> {
        (self.stored.iter())
            .filter_map(|t| match solver.deep(t) {
                Ty::Closure(c) => Some(c.expr),
                _ => None,
            })
            .collect()
    }

    /// Anonymous impl `e` is kept in a `Box<dyn Trait>`: it owns what it captures
    /// (`expr.anon-impl.2`).
    pub(super) fn store_anon(&mut self, e: ExprId) {
        self.stored_anons.insert(e);
    }

    pub(super) fn is_stored_anon(&self, e: ExprId) -> bool {
        self.stored_anons.contains(&e)
    }

    /// The body gives `closures` as its value or returns them, its result being an `impl Fn…`
    /// (`expr.closure.result.1`).
    pub(super) fn add_results(&mut self, closures: impl IntoIterator<Item = ExprId>) {
        self.results.extend(closures);
    }

    pub(super) fn is_result(&self, e: ExprId) -> bool {
        self.results.contains(&e)
    }

    /// Closure `e` is an anonymous impl's method, whose trait's method allows the errors
    /// `allowed`.
    pub(super) fn add_method(&mut self, e: ExprId, allowed: Ty) {
        self.methods.push((e, allowed));
    }

    /// The anonymous impls' methods found, which are found again no more.
    pub(super) fn take_methods(&mut self) -> Vec<(ExprId, Ty)> {
        std::mem::take(&mut self.methods)
    }
}
