//! A refined value lent by `&mut` as its base (`refine.base.3`): where a body does it, and
//! the two things that would let the borrow outlive the check made when the call returns.
//!
//! A function written for the base does not know the predicate, so what it was lent is asked
//! when it returns. That holds only if nothing can change the value afterwards: the borrow is
//! given to a call and to nothing else, and the call gives back no borrow of it. [`check`]
//! reports a body's `&mut` borrows of a part of a refined value that are not an argument of a
//! call, and its calls that are lent one and give a view back, or are given a view to keep
//! one in (E0322). (A `&mut` borrow of the whole value where one of its base is expected is a
//! mismatch of types anywhere but in a call's arguments: E0201, found while checking.)

use std::collections::HashSet;

use super::Inference;
use crate::hir::{Body, ExprId, ExprKind};
use crate::items::ItemTree;
use crate::traits::Solver;
use crate::{Callee, Code, Diagnostic, Lang, Ty};

/// The diagnostics for the body's borrows of refined values as their bases that could outlive
/// the check of the call they are lent to.
pub(super) fn check(
    items: &ItemTree,
    body: &Body,
    out: &Inference,
    solver: &mut Solver,
) -> Vec<Diagnostic> {
    let mut cx = Lent {
        items,
        body,
        out,
        solver,
        args: HashSet::new(),
        found: Vec::new(),
    };
    for (e, _) in body.exprs.iter() {
        cx.call(e);
    }
    for (e, x) in body.exprs.iter() {
        if let ExprKind::Ref {
            mutable: true,
            expr,
        } = x.kind
            && !cx.args.contains(&e)
            && let Some(of) = cx.inside(expr)
        {
            cx.found.push(Diagnostic::error(
                Code::E0322,
                x.range,
                format!(
                    "this borrows a part of a `{of}` to change it, which is lent only to a \
                     call, so that the `{of}` is checked when the call returns. Pass the \
                     borrow to the call itself, or assign to the part"
                ),
            ));
        }
    }
    cx.found
}

struct Lent<'a, 'b> {
    items: &'a ItemTree,
    body: &'a Body,
    out: &'a Inference,
    solver: &'a mut Solver<'b>,
    /// The arguments of the calls of functions and methods: where a `&mut` borrow may be lent.
    args: HashSet<ExprId>,
    found: Vec<Diagnostic>,
}

impl Lent<'_, '_> {
    /// If `e` is a call of a function or method: notes its arguments, and reports it if it
    /// is lent a refined value as its base and what it is lent could be changed after it
    /// returns.
    fn call(&mut self, e: ExprId) {
        let (receiver, args) = match &self.body.exprs[e].kind {
            ExprKind::Call { args, .. } => (None, args.as_slice()),
            ExprKind::MethodCall { receiver, args, .. } => (Some(*receiver), args.as_slice()),
            _ => return,
        };
        let Some(callee) = self.out.callee(e) else {
            return;
        };
        // A closure's call takes its arguments as one tuple: none of them is lent.
        if let Callee::Trait { func, .. } = callee
            && let Some(t) = self.items.trait_of(*func)
            && [Lang::Fn, Lang::FnMut, Lang::FnOnce]
                .iter()
                .any(|&l| self.items.lang(l) == Some(t))
        {
            return;
        }
        let sig = &self.items.fns[callee.func() as usize];
        let own = usize::from(receiver.is_some());
        // Each written argument with the parameter it is given for.
        let mut given: Vec<(ExprId, usize)> = Vec::new();
        match self.out.arg_order(e) {
            Some(order) => {
                for (k, slot) in order.iter().enumerate() {
                    if let super::ArgSlot::Arg(i) = *slot
                        && let Some(&a) = args.get(i)
                    {
                        given.push((a, k + own));
                    }
                }
            }
            None => given.extend(args.iter().enumerate().map(|(i, &a)| (a, i + own))),
        }
        let mut lent = None;
        let mut keeps = false;
        if let Some(r) = receiver {
            let adjust = self.out.adjust(e);
            let through = self.out.method_deref(e).is_some();
            let rt = self.out.expr(r);
            let by_mut = match (adjust.autoref, &rt) {
                (Some(true), _) => true,
                (None, Ty::Ref(true, _)) => !adjust.deref,
                _ => false,
            } || (through
                && matches!(sig.params.first().map(|p| &p.ty), Some(Ty::Ref(true, _))));
            if by_mut {
                let place = match &rt {
                    Ty::Ref(_, t) => (**t).clone(),
                    t => t.clone(),
                };
                let found = if through {
                    matches!(place, Ty::Refined(..))
                        .then_some(place)
                        .or_else(|| self.inside(r))
                } else {
                    self.as_base(callee, 0, &place).or_else(|| self.inside(r))
                };
                lent = lent.or(found);
            }
        }
        for &(a, k) in &given {
            self.args.insert(a);
            let (place, inside) = match self.body.exprs[a].kind {
                ExprKind::Ref {
                    mutable: true,
                    expr,
                } => (self.out.expr(expr), self.inside(expr)),
                _ => match self.out.expr(a) {
                    Ty::Ref(true, t) => ((*t).clone(), None),
                    _ => continue,
                },
            };
            match self.as_base(callee, k, &place).or(inside) {
                Some(of) => lent = lent.or(Some(of)),
                // A view the call may change: it could be given the borrow to keep.
                None => keeps |= self.items.is_view(&place),
            }
        }
        let Some(of) = lent else { return };
        let result = self.out.expr(e);
        let why = if self.items.is_view(&result) {
            format!("gives back a `{result}`, which may borrow it still")
        } else if keeps {
            "is given a view by `&mut`, which may keep a borrow of it".to_string()
        } else {
            return;
        };
        self.found.push(Diagnostic::error(
            Code::E0322,
            self.body.exprs[e].range,
            format!(
                "this call is lent a `{of}` as its base, to change it, and {why}: the `{of}` \
                 is checked when the call returns, and could be changed after that. Make the \
                 changed value with `{of}::new`"
            ),
        ));
    }

    /// The refined type `place`, if a call of `callee` that is given a `&mut` borrow of a
    /// value of it for parameter `k` takes it as its base: the parameter's type is another,
    /// or the function is one of a trait the refinement has from its base (`refine.base.2`).
    fn as_base(&mut self, callee: &Callee, k: usize, place: &Ty) -> Option<Ty> {
        let Ty::Refined(..) = place else { return None };
        let sig = &self.items.fns[callee.func() as usize];
        let declared = &sig.params.get(k)?.ty;
        let Ty::Ref(true, to) = self.solver.deep(&declared.subst(callee.args())) else {
            return None;
        };
        if *to != *place {
            return Some(place.clone());
        }
        let Callee::Trait { func, args } = callee else {
            return None;
        };
        let this = matches!(declared, Ty::Ref(true, t) if matches!(**t, Ty::Param(0, _)));
        let tr = self.items.trait_ref_of(*func, args)?;
        (this && self.solver.inherits(place, &tr)).then(|| place.clone())
    }

    /// The refined type the place `e` is a part of, if it is one reached as a part of the
    /// refinement's base: an element (`v[i]`), or what it dereferences to (`*b`).
    fn inside(&mut self, e: ExprId) -> Option<Ty> {
        let whole = |t: Ty| match t {
            Ty::Ref(_, t) => (*t).clone(),
            t => t,
        };
        let (base, of) = match self.body.exprs[e].kind {
            ExprKind::Index { base, .. } | ExprKind::Slice { base, .. } => {
                (base, whole(self.out.expr(base)))
            }
            ExprKind::Field { base, .. } => (base, whole(self.out.expr(base))),
            ExprKind::Deref(base) => (base, self.out.expr(base)),
            _ => return None,
        };
        match of {
            Ty::Refined(..) => Some(of),
            _ => self.inside(base),
        }
    }
}
