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
//!
//! A struct with invariants is the same (`contract.invariant.1`): outside the functions of
//! its own impls, a field of it lent by `&mut` is checked when the call returns, and a call
//! of one of its own functions that is lent the struct checks it when it returns. So the
//! same borrows and calls are reported for it, and a pattern that binds a field of it by a
//! `&mut` borrow, which no call is lent. In a function of its own impls only the structs the
//! function holds ([`own_structs`]) are free of that; one reached any other way, and any in a
//! closure, is as it is outside.

use std::collections::HashSet;

use super::Inference;
use crate::hir::{Body, ExprId, ExprKind, FmtPiece, LocalId, PatId, PatKind, Stmt};
use crate::items::{Container, ItemTree};
use crate::permits::{Flow, Permits};
use crate::traits::Solver;
use crate::{Callee, Code, Diagnostic, LangTrait, ParamId, Ty};

/// The structs a function of a struct's own impls holds, which it may leave with their
/// invariants broken while it runs (`contract.invariant.1`): the locals of its body that are
/// one, or are parameters that borrow one (`self`, `s: &mut S`, `mut s: S`). The struct is the
/// local's own value, or what the parameter borrows, and nothing reached from there: an
/// element, what is in an `Option`, another struct's field or what a view borrows is not held,
/// nor is anything in a closure's body, whose locals are to be left out. `local` gives each
/// local's type. Of a function of no struct's impls, none.
///
/// What is held is known, so the builder of its MIR can ask it wherever it is used whole, and
/// no list of the ways out of the function is needed (`moddil_mir`'s `build::own`).
pub fn own_structs(
    items: &ItemTree,
    body: &Body,
    owner: crate::Item,
    local: &dyn Fn(LocalId) -> Ty,
) -> Vec<LocalId> {
    let crate::Item::Fn(f) = owner else {
        return Vec::new();
    };
    let Container::Impl(k) = items.fns[f].container else {
        return Vec::new();
    };
    let Some(own) = items.impls[k].self_ty.adt() else {
        return Vec::new();
    };
    if !items.has_invariants(own) {
        return Vec::new();
    }
    (body.locals.iter())
        .map(|(l, _)| l)
        .filter(|&l| match local(l) {
            Ty::Ref(_, t) => t.adt() == Some(own) && body.params.contains(&l),
            t => t.adt() == Some(own),
        })
        .collect()
}

/// The expressions written in a closure's body, in the body given.
fn in_closures(body: &Body) -> HashSet<ExprId> {
    let mut found = HashSet::new();
    let mut todo: Vec<ExprId> = (body.exprs.iter())
        .filter_map(|(_, x)| match x.kind {
            ExprKind::Closure { body, .. } => Some(body),
            _ => None,
        })
        .collect();
    while let Some(e) = todo.pop() {
        if found.insert(e) {
            todo.extend(body.exprs[e].kind.parts());
        }
    }
    found
}

/// The diagnostics for the body's borrows of refined values as their bases that could outlive
/// the check of the call they are lent to.
pub(super) fn check(
    items: &ItemTree,
    body: &Body,
    out: &Inference,
    solver: &mut Solver,
    owner: crate::Item,
) -> Vec<Diagnostic> {
    let own = own_structs(items, body, owner, &|l| out.local(l));
    let mut cx = Lent {
        items,
        owner,
        body,
        out,
        solver,
        in_closures: match own.is_empty() {
            true => HashSet::new(),
            false => in_closures(body),
        },
        own,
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
    cx.own_result(owner);
    cx.read_out();
    cx.bound_by_mut();
    cx.found
}

/// What an argument is to a call that may be lent a refined value.
#[derive(Default)]
struct Role {
    /// The refined value, or struct with invariants, it lends the call.
    lent: Option<Ty>,
    /// A struct with invariants it lends to code that may be the struct's own, by a type
    /// parameter or a `dyn` value.
    soft: Option<Ty>,
    /// Whether a `&mut` borrow could be kept in what it gives the call.
    holds: bool,
}

/// What of argument `k` is somewhere after the call if the borrow lent for it is: the borrow
/// passed for a parameter that is declared one, and for another (a `T`, which the borrow is the
/// value of) what the value holds.
fn outlasts(permits: &Permits, k: usize) -> Flow {
    match permits.by_ref(k) {
        true => Flow::Passed,
        false => Flow::Held,
    }
}

struct Lent<'a, 'b> {
    items: &'a ItemTree,
    /// The item whose body it is.
    owner: crate::Item,
    body: &'a Body,
    out: &'a Inference,
    solver: &'a mut Solver<'b>,
    /// The locals that are structs the body's function may leave broken ([`own_structs`]).
    own: Vec<LocalId>,
    /// The expressions in closures, if there are such locals: none is held there.
    in_closures: HashSet<ExprId>,
    /// The arguments of the calls of functions, methods and closures: where a `&mut` borrow
    /// may be lent.
    args: HashSet<ExprId>,
    found: Vec<Diagnostic>,
}

impl Lent<'_, '_> {
    /// If `e` is a call of a function or method: notes its arguments, and reports it if it
    /// is lent a refined value as its base and what it is lent could be changed after it
    /// returns.
    fn call(&mut self, e: ExprId) {
        let (receiver, args) = match &self.body.exprs[e].kind {
            &ExprKind::Call { callee, ref args } if self.calls_closure(e, callee) => {
                return self.closure_call(e, callee, args);
            }
            ExprKind::Call { args, .. } => (None, args.as_slice()),
            ExprKind::MethodCall { receiver, args, .. } => (Some(*receiver), args.as_slice()),
            _ => return,
        };
        let Some(callee) = self.out.callee(e) else {
            return;
        };
        // A closure trait's method, named, takes its arguments as one tuple: none of them is
        // lent.
        if let Callee::Trait { func, .. } = callee
            && let Some(t) = self.items.trait_of(*func)
            && [LangTrait::Fn, LangTrait::FnMut, LangTrait::FnOnce]
                .iter()
                .any(|&l| self.items.lang(l) == Some(t))
        {
            return;
        }
        let sig = &self.items.fns[callee.func()];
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
        // What each argument is to the call.
        let mut roles: Vec<(usize, Role)> = Vec::new();
        if let Some(r) = receiver {
            let adjust = self.out.adjust(e);
            let through = self.out.derefs().method(e).is_some();
            let rt = self.out.expr(r);
            let by_mut = match (adjust.autoref, &rt) {
                (Some(true), _) => true,
                (None, Ty::Ref(true, _)) => !adjust.deref,
                _ => false,
            } || (through
                && matches!(sig.params.first().map(|p| &p.ty), Some(Ty::Ref(true, _))));
            let mut role = Role::default();
            if by_mut {
                let place = match &rt {
                    Ty::Ref(_, t) => (**t).clone(),
                    t => t.clone(),
                };
                role.lent = if through {
                    // What the receiver dereferences to (`b.clear()`, `b` a `Box` of a
                    // refined `Vec`) is what the method is lent.
                    let target = self.out.derefs().method(e).and_then(|d| {
                        let made = &self.items.fns[d.func()].ret;
                        match self.solver.deep(&made.subst(d.args())) {
                            Ty::Ref(_, t) => Some((*t).clone()),
                            _ => None,
                        }
                    });
                    (target.and_then(|t| self.as_base(callee, 0, &t, None)))
                        .or_else(|| matches!(place, Ty::Refined(..)).then_some(place.clone()))
                        .or_else(|| self.inside(r))
                } else {
                    self.as_base(callee, 0, &place, Some(r))
                        .or_else(|| self.inside(r))
                };
                if role.lent.is_none() {
                    role.soft = self.maybe_own(callee, 0, &place, Some(r));
                }
            }
            // It may be where the borrow is kept (`v.push(&mut p)`, `v` a `Vec<&mut int>`).
            let shared = adjust.autoref == Some(false)
                || (adjust.autoref.is_none() && matches!(rt, Ty::Ref(false, _)));
            role.holds = match &rt {
                t if shared => self.items.may_keep_shared(t),
                Ty::Ref(true, t) => self.items.may_change(t) || self.items.may_keep_shared(t),
                t if by_mut => self.items.may_change(t) || self.items.may_keep_shared(t),
                t => self.items.may_keep(t),
            };
            roles.push((0, role));
        }
        for &(a, k) in &given {
            self.args.insert(a);
            let mut role = Role::default();
            match self.borrowed(a) {
                Ok((place, inside)) => {
                    let at = Some(self.borrowed_at(a));
                    role.lent = self.as_base(callee, k, &place, at).or(inside);
                    if role.lent.is_none() {
                        role.soft = self.maybe_own(callee, k, &place, at);
                    }
                    role.holds =
                        self.items.may_change(&place) || self.items.may_keep_shared(&place);
                }
                // A value that reaches somewhere a borrow can be put: a view that holds a
                // `&mut` view, a closure that captured one.
                Err(t) => role.holds = self.items.may_keep(&t),
            }
            roles.push((k, role));
        }
        if !roles
            .iter()
            .any(|(_, r)| r.lent.is_some() || r.soft.is_some())
        {
            return;
        }
        let permits = Permits::of_fn(self.items, callee.func());
        let result = self.out.expr(e);
        let error = self.solver.deep(&sig.fails.subst(callee.args()));
        for (k, role) in &roles {
            let keeps = (roles.iter()).any(|(j, other)| {
                j != k && other.holds && permits.keeps(*k, *j) >= outlasts(&permits, *k)
            });
            if let Some(of) = &role.lent {
                if let Some(why) = self.why_outlives(&permits, *k, &result, &error, keeps) {
                    return self.outlives(e, of, &why);
                }
            } else if let Some(of) = &role.soft
                && keeps
            {
                // That code gives no borrow of a field back, but may hand one on.
                self.found.push(Diagnostic::error(
                    Code::E0322,
                    self.body.exprs[e].range,
                    format!(
                        "this call lends a `{of}` to code that may be the `{of}`'s own, and \
                         is given something a `&mut` borrow can be kept in, which may keep a \
                         borrow of a field: the `{of}`'s invariants are checked when its own \
                         function returns, and it could be changed after that"
                    ),
                ));
                return;
            }
        }
    }

    /// How the borrow lent for argument `k` of a call may outlive it, by what the call's
    /// signature permits: in its result, of type `result`, or its error, if one of those can hold
    /// a `&mut` borrow, or, if `keeps`, in another argument.
    fn why_outlives(
        &self,
        permits: &Permits,
        k: usize,
        result: &Ty,
        error: &Ty,
        keeps: bool,
    ) -> Option<String> {
        let least = outlasts(permits, k);
        if permits.result(k) >= least && self.items.may_change(result) {
            return Some(format!(
                "gives back a `{result}`, which may borrow it still"
            ));
        }
        if permits.error(k) >= least && self.items.may_change(error) {
            return Some(format!(
                "may fail with a `{error}`, which may borrow it still"
            ));
        }
        keeps.then(|| {
            "is given something a `&mut` borrow can be kept in, which may keep a borrow of it"
                .to_string()
        })
    }

    /// Reports call `e`, which is lent the refined value or the struct with invariants `of` and
    /// could leave a borrow of it, by `why`.
    fn outlives(&mut self, e: ExprId, of: &Ty, why: &str) {
        let message = match of {
            Ty::Refined(..) => format!(
                "this call is lent a `{of}` as its base, to change it, and {why}: the `{of}` \
                 is checked when the call returns, and could be changed after that. Make the \
                 changed value with `{of}::new`"
            ),
            _ => format!(
                "this call is lent a `{of}`, or a field of one, to change it, and {why}: the \
                 `{of}`'s invariants are checked when the call returns, and it could be \
                 changed after that"
            ),
        };
        self.found.push(Diagnostic::error(
            Code::E0322,
            self.body.exprs[e].range,
            message,
        ));
    }

    /// Reports each `&mut` borrow a refined value holds that is read out of it (`let q =
    /// g.r;`, `Keep { r: g.r }`): reading one lends it again and leaves it where it is, so
    /// what it points to, which the predicate may have read, could be changed through the copy
    /// with the refined value in use again after it. Given to a call it is lent as any part
    /// is, and the call asks (`set(g.r, 1)`).
    fn read_out(&mut self) {
        let body = self.body;
        // The expressions whose value is not used: a part of it is, what it points to is, it is
        // written, or an operator or a hole of `fmt` reads it where it is.
        let mut looked: HashSet<ExprId> = HashSet::new();
        for (e, x) in body.exprs.iter() {
            match &x.kind {
                ExprKind::Field { base: x, .. }
                | ExprKind::Index { base: x, .. }
                | ExprKind::Slice { base: x, .. }
                | ExprKind::Deref(x)
                | ExprKind::Ref { expr: x, .. }
                | ExprKind::MethodCall { receiver: x, .. }
                | ExprKind::Assign { target: x, .. }
                // What a pattern binds of it is `bound_by_mut`'s.
                | ExprKind::Match { scrutinee: x, .. }
                | ExprKind::Let { init: x, .. } => {
                    looked.insert(*x);
                }
                ExprKind::Block { stmts, .. } => {
                    looked.extend(stmts.iter().filter_map(|s| match s {
                        Stmt::Let { init, .. } => *init,
                        _ => None,
                    }));
                }
                ExprKind::Binary(_, l, r) if self.out.callee(e).is_none() => {
                    looked.extend([*l, *r]);
                }
                ExprKind::Compare { first, rest } => {
                    looked.insert(*first);
                    looked.extend(rest.iter().map(|&(_, x)| x));
                }
                ExprKind::Fmt(pieces) => looked.extend(pieces.iter().filter_map(|p| match p {
                    FmtPiece::Hole(h, _) => Some(*h),
                    FmtPiece::Lit(_) => None,
                })),
                _ => {}
            }
        }
        for (e, x) in body.exprs.iter() {
            if looked.contains(&e)
                || self.args.contains(&e)
                || !matches!(
                    x.kind,
                    ExprKind::Field { .. } | ExprKind::Index { .. } | ExprKind::Deref(_)
                )
                || !matches!(self.out.expr(e), Ty::Ref(true, _))
            {
                continue;
            }
            if let Some(of @ Ty::Refined(..)) = self.inside(e) {
                self.found.push(Diagnostic::error(
                    Code::E0322,
                    x.range,
                    format!(
                        "this takes a `&mut` borrow out of a `{of}`, which still holds it: what \
                         it points to could be changed with the `{of}` not checked. Give it to \
                         a call, which checks the `{of}` when it returns, or assign through it \
                         where it is"
                    ),
                ));
            }
        }
    }

    /// Reports each name a pattern binds by which a part of a refined value, or a field of a
    /// struct with invariants, could be changed with nothing checked: one that is a `&mut`
    /// borrow of the part, or, in a refined value, a `&mut` borrow the value holds, which
    /// binding it lends again and leaves where it is.
    fn bound_by_mut(&mut self) {
        let body = self.body;
        // Each pattern of a part of such a value, with the value's type: those inside a
        // pattern that matches one, and those that match a part of one where it is (`match g.r
        // { … }`).
        let mut parts: Vec<(PatId, Ty)> = Vec::new();
        let held = self.held_pats();
        for (p, x) in body.pats.iter() {
            let inner: Vec<PatId> = match &x.kind {
                PatKind::Adt { fields, .. } => fields.iter().map(|&(_, q)| q).collect(),
                PatKind::Tuple { pats, .. } => pats.clone(),
                PatKind::Slice { pats, rest_pat, .. } => {
                    pats.iter().chain(rest_pat).copied().collect()
                }
                _ => continue,
            };
            let of = match self.out.pat(p) {
                Ty::Ref(_, t) => (*t).clone(),
                t => t,
            };
            if matches!(of, Ty::Refined(..)) || (!held.contains(&p) && self.guarded(&of, None)) {
                parts.extend(inner.into_iter().map(|q| (q, of.clone())));
            }
        }
        for (_, x) in body.exprs.iter() {
            let (value, pats): (ExprId, Vec<PatId>) = match &x.kind {
                ExprKind::Match { scrutinee, arms } => {
                    (*scrutinee, arms.iter().map(|a| a.pat).collect())
                }
                ExprKind::Let { pat, init } => (*init, vec![*pat]),
                ExprKind::Block { stmts, .. } => {
                    for s in stmts {
                        if let Stmt::Let {
                            pat,
                            init: Some(init),
                            ..
                        } = s
                            && let Some(of @ Ty::Refined(..)) = self.inside(*init)
                        {
                            parts.push((*pat, of));
                        }
                    }
                    continue;
                }
                _ => continue,
            };
            if let Some(of @ Ty::Refined(..)) = self.inside(value) {
                parts.extend(pats.into_iter().map(|p| (p, of.clone())));
            }
        }
        let mut seen = HashSet::new();
        for (p, of) in parts {
            let refined = matches!(of, Ty::Refined(..));
            let mut binds = Vec::new();
            self.mut_binds(p, refined, &mut binds);
            for b in binds {
                if !seen.insert(b) {
                    continue;
                }
                let message = if refined {
                    format!(
                        "this binds a `&mut` borrow of a part of a `{of}`, or one it holds, which \
                         could change it with the `{of}` not checked. Assign to the part, or \
                         give the borrow to a call, which checks the `{of}` when it returns"
                    )
                } else {
                    format!(
                        "this binds a `&mut` borrow of a field of a `{of}`, which could \
                         change the field with none of the `{of}`'s invariants checked. \
                         Assign to the field, or change it in a method of `{of}`"
                    )
                };
                (self.found).push(Diagnostic::error(Code::E0322, body.pats[b].range, message));
            }
        }
    }

    /// Reports the body's function if it is one of the impls of a struct with invariants
    /// that gives back a `&mut` borrow of a struct it was lent, or may fail with one: the borrow
    /// would outlive the check made where the function returns.
    fn own_result(&mut self, owner: crate::Item) {
        let (crate::Item::Fn(f), Some(&one)) = (owner, self.own.first()) else {
            return;
        };
        let own = match self.out.local(one) {
            Ty::Ref(_, t) => t.adt(),
            t => t.adt(),
        };
        let sig = &self.items.fns[f];
        let lent = |k: usize| match &sig.params.get(k)?.ty {
            Ty::Ref(true, t) if t.adt() == own => Some((**t).clone()),
            _ => None,
        };
        let found = if sig.ret_lends || self.items.holds_mut_borrow(&sig.ret) {
            (sig.ret_from.iter())
                .find_map(|&k| lent(k as usize))
                .map(|of| (of, sig.ret_range.unwrap_or(sig.name_range), "gives back"))
        } else {
            None
        };
        // An error says nothing of which parameter it borrows: any of them, if it may.
        let found = found.or_else(|| {
            let permits = Permits::of_fn(self.items, f);
            (0..sig.params.len())
                .filter(|&k| {
                    permits.error(k) == Flow::Passed && self.items.holds_mut_borrow(&sig.fails)
                })
                .find_map(lent)
                .map(|of| (of, sig.name_range, "may fail with"))
        });
        let Some((of, at, how)) = found else { return };
        if self.guarded(&of, None) {
            self.found.push(Diagnostic::error(
                Code::E0322,
                at,
                format!(
                    "this function of `{of}`'s impls {how} a `&mut` borrow of the `{of}` it \
                     was lent, which could change it after its invariants are checked, where \
                     the function returns. Give back a value, or take a closure that changes it"
                ),
            ));
        }
    }

    /// Whether `ty`, the type of what the expression `at` is or borrows, is a struct with
    /// invariants that is checked where code like this changes it (`contract.invariant.1`):
    /// one the body's function does not hold.
    fn guarded(&mut self, ty: &Ty, at: Option<ExprId>) -> bool {
        if !matches!(ty, Ty::Adt(..)) || at.is_some_and(|e| self.held(e)) {
            return false;
        }
        let Some(tr) = self.items.lang_ref(LangTrait::Invariant) else {
            return false;
        };
        matches!(self.solver.implements(ty, &tr), crate::Answer::Yes(_))
    }

    /// Whether the expression `e` is a struct the body's function holds ([`own_structs`]), or the
    /// borrow of one that a parameter is.
    fn held(&self, e: ExprId) -> bool {
        let of = match self.body.exprs[e].kind {
            ExprKind::Deref(x) => x,
            _ => e,
        };
        matches!(self.body.exprs[of].kind, ExprKind::Local(l) if self.own.contains(&l))
            && !self.in_closures.contains(&e)
    }

    /// The patterns that match a struct the body's function holds, itself or through a borrow of
    /// it made there (`let Span { lo, .. } = &mut self;`).
    fn held_pats(&self) -> HashSet<PatId> {
        let body = self.body;
        let matched = |e: ExprId| match body.exprs[e].kind {
            ExprKind::Ref { expr, .. } => self.held(expr),
            _ => self.held(e),
        };
        let mut todo: Vec<PatId> = (body.param_pats.iter())
            .filter(|(l, _)| self.own.contains(l))
            .map(|&(_, p)| p)
            .collect();
        for (_, x) in body.exprs.iter() {
            match &x.kind {
                ExprKind::Match { scrutinee, arms } if matched(*scrutinee) => {
                    todo.extend(arms.iter().map(|a| a.pat));
                }
                &ExprKind::Let { pat, init } if matched(init) => todo.push(pat),
                ExprKind::Block { stmts, .. } => {
                    todo.extend(stmts.iter().filter_map(|s| match *s {
                        Stmt::Let {
                            pat,
                            init: Some(init),
                            ..
                        } if matched(init) => Some(pat),
                        _ => None,
                    }));
                }
                _ => {}
            }
        }
        let mut found = HashSet::new();
        while let Some(p) = todo.pop() {
            found.insert(p);
            match &body.pats[p].kind {
                PatKind::Or(pats) => todo.extend(pats),
                &PatKind::Bind { sub: Some(p), .. } | &PatKind::Ref { pat: p, .. } => todo.push(p),
                _ => {}
            }
        }
        found
    }

    /// What argument `a` is a borrow of, as an expression: what it borrows, or itself.
    fn borrowed_at(&self, a: ExprId) -> ExprId {
        match self.body.exprs[a].kind {
            ExprKind::Ref { expr, .. } => expr,
            _ => a,
        }
    }

    /// What argument `a` borrows by `&mut`, if it is such a borrow: the type of the place, and
    /// the refined value or struct with invariants that the place is a part of. The argument's
    /// own type, if it is no such borrow.
    fn borrowed(&mut self, a: ExprId) -> Result<(Ty, Option<Ty>), Ty> {
        match self.body.exprs[a].kind {
            ExprKind::Ref {
                mutable: true,
                expr,
            } => Ok((self.out.expr(expr), self.inside(expr))),
            _ => match self.out.expr(a) {
                // A `&mut` borrow a refined value holds (`set(g.r, 1)`) lends what the
                // predicate may have read.
                Ty::Ref(true, t) => {
                    let held = self.inside(a).filter(|t| matches!(t, Ty::Refined(..)));
                    Ok(((*t).clone(), held))
                }
                t => Err(t),
            },
        }
    }

    /// Whether call `e` is of a value `f`, a closure, and not of a function named.
    fn calls_closure(&self, e: ExprId, f: ExprId) -> bool {
        let named = matches!(
            self.body.exprs[f].kind,
            ExprKind::Fn { .. } | ExprKind::AssocFn { .. } | ExprKind::TraitFn { .. }
        );
        let Some(Callee::Trait { func, .. }) = self.out.callee(e) else {
            return false;
        };
        let closures = [LangTrait::Fn, LangTrait::FnMut, LangTrait::FnOnce];
        let of = self.items.trait_of(*func);
        !named && of.is_some_and(|t| closures.iter().any(|&l| self.items.lang(l) == Some(t)))
    }

    /// [`Lent::call`] of a closure `f`: lent a refined value as a function is, and asked about
    /// as one when it returns. What could outlive that is the same: a borrow in the result, in
    /// another argument, or in what the closure captured.
    fn closure_call(&mut self, e: ExprId, f: ExprId, args: &[ExprId]) {
        let params = match self.out.callee(e).and_then(|c| c.args().get(1)) {
            Some(t) => self.solver.deep(t),
            None => return,
        };
        let Ty::Tuple(params) = params else { return };
        let mut roles: Vec<Role> = Vec::new();
        for (&a, param) in args.iter().zip(params.iter()) {
            self.args.insert(a);
            roles.push(match self.borrowed(a) {
                Ok((place, inside)) => {
                    let as_base = matches!(place, Ty::Refined(..))
                        && matches!(param, Ty::Ref(true, to) if **to != place);
                    Role {
                        holds: self.items.may_change(&place) || self.items.may_keep_shared(&place),
                        lent: as_base.then_some(place).or(inside),
                        soft: None,
                    }
                }
                Err(t) => Role {
                    holds: self.items.may_keep(&t),
                    ..Role::default()
                },
            });
        }
        if !roles.iter().any(|r| r.lent.is_some()) {
            return;
        }
        let known = self.closure_keeps(&self.out.expr(f));
        // One whose captures are not seen keeps what its bound, or its type, says it may: its
        // body is held to that (`view.borrow.6`).
        let permits = known.is_none().then(|| self.closure_permits(e, &params));
        let result = self.out.expr(e);
        for (k, role) in roles.iter().enumerate() {
            let Some(of) = &role.lent else { continue };
            let others = |to: &dyn Fn(usize) -> bool| {
                (roles.iter().enumerate()).any(|(j, other)| j != k && other.holds && to(j))
            };
            let keeps = match &permits {
                None => known == Some(true) || others(&|_| true),
                // The closure is the first argument of its call.
                Some(p) => {
                    let least = outlasts(p, k + 1);
                    p.keeps(k + 1, 0) >= least || others(&|j| p.keeps(k + 1, j + 1) >= least)
                }
            };
            let why = if self.items.may_change(&result) {
                format!("gives back a `{result}`, which may borrow it still")
            } else if keeps {
                "is of a closure that may keep a borrow of it, in what it captured or is given"
                    .to_string()
            } else {
                continue;
            };
            return self.outlives(e, of, &why);
        }
    }

    /// What call `e` of a closure whose captures are not seen permits, given `params`: a type
    /// parameter's bounds say it, and the type of a stored one.
    fn closure_permits(&self, e: ExprId, params: &[Ty]) -> Permits {
        let items = self.items;
        let callee = self.out.callee(e);
        let of = callee.and_then(|c| c.args().first());
        let bounds = match self.owner {
            crate::Item::Fn(f) => items.closure_bounds(f),
            _ => Vec::new(),
        };
        let shared = callee
            .and_then(|c| items.trait_of(c.func()))
            .is_some_and(|t| items.lang(LangTrait::Fn) == Some(t));
        Permits::of_called(items, &bounds, of, params, (shared, true))
    }

    /// Whether a `&mut` borrow given to a closure of type `f` may be kept in what it captured,
    /// of a closure of this body, whose captures are written in its type; `None` of any other (a
    /// type parameter, a stored one).
    fn closure_keeps(&self, f: &Ty) -> Option<bool> {
        let f = match f {
            Ty::Ref(_, to) => &**to,
            f => f,
        };
        let Ty::Closure(c) = f else { return None };
        // A borrow it captured is one it is given; what it owns it may change too.
        Some(c.captures.iter().any(|t| {
            self.items.may_keep(t) || (!matches!(t, Ty::Ref(..)) && self.items.may_change(t))
        }))
    }

    /// The struct with invariants that a call of `callee`, given a `&mut` borrow of a `place`
    /// for parameter `k`, may run a function of the impls of: `place` is one and the
    /// parameter's type is a type parameter with a bound, whose trait's functions are the
    /// struct's own; or `place` is a `dyn` value of a trait that such a struct, not the
    /// body's own, has an impl of.
    fn maybe_own(
        &mut self,
        callee: &Callee,
        k: usize,
        place: &Ty,
        at: Option<ExprId>,
    ) -> Option<Ty> {
        if let Ty::Dyn(tr, _) = place {
            let items = self.items;
            let of = (items.impls.iter())
                .filter(|i| i.trait_ref.as_ref().is_some_and(|t| t.trait_ == tr.trait_))
                .map(|i| i.self_ty.clone())
                .find(|t| self.guarded(t, None));
            return of;
        }
        if !self.guarded(place, at) {
            return None;
        }
        let sig = &self.items.fns[callee.func()];
        let param = match &sig.params.get(k)?.ty {
            Ty::Ref(true, t) => (**t).clone(),
            t => t.clone(),
        };
        let Ty::Param(..) = param else { return None };
        let outer = match sig.container {
            Container::Impl(n) => &self.items.impls[n].generics.preds[..],
            _ => &[],
        };
        (sig.generics.preds.iter().chain(outer))
            .any(|p| p.ty == param)
            .then(|| place.clone())
    }

    /// The bindings in pattern `p` that bind a `&mut` borrow of what they match, and, if
    /// `held`, those whose value is a `&mut` borrow.
    fn mut_binds(&self, p: PatId, held: bool, found: &mut Vec<PatId>) {
        match &self.body.pats[p].kind {
            &PatKind::Bind { sub, .. } => {
                if self.out.binds_borrow(p) == Some(true)
                    || (held
                        && self.out.binds_borrow(p).is_none()
                        && matches!(self.out.pat(p), Ty::Ref(true, _)))
                {
                    found.push(p);
                }
                if let Some(s) = sub {
                    self.mut_binds(s, held, found);
                }
            }
            PatKind::Tuple { pats, .. } | PatKind::Or(pats) => {
                for &q in pats {
                    self.mut_binds(q, held, found);
                }
            }
            PatKind::Adt { fields, .. } => {
                for &(_, q) in fields {
                    self.mut_binds(q, held, found);
                }
            }
            PatKind::Slice { pats, rest_pat, .. } => {
                for &q in pats.iter().chain(rest_pat) {
                    self.mut_binds(q, held, found);
                }
            }
            &PatKind::Refined { pat, .. }
            | &PatKind::OfType { pat, .. }
            | &PatKind::Ref { pat, .. } => self.mut_binds(pat, held, found),
            _ => {}
        }
    }

    /// The refined type `place`, if a call of `callee` that is given a `&mut` borrow of a
    /// value of it for parameter `k` takes it as its base: the parameter's type is another,
    /// or the function is one of a trait the refinement has from its base (`refine.base.2`).
    fn as_base(&mut self, callee: &Callee, k: usize, place: &Ty, at: Option<ExprId>) -> Option<Ty> {
        // A struct with invariants lent to a function of its own impls, which may give back
        // or hand on a borrow of a field as this body may not.
        if let Ty::Adt(a, ..) = place {
            let sig = &self.items.fns[callee.func()];
            // One of its impls, or a trait's function called for it, which its impl is.
            let own = match (sig.container, callee) {
                (Container::Impl(n), _) => self.items.impls[n].self_ty.adt() == Some(*a),
                (_, Callee::Trait { args, .. }) => {
                    matches!(args.first().map(|t| self.solver.deep(t)), Some(t) if t == *place)
                }
                _ => false,
            };
            let lent = matches!(sig.params.get(k).map(|p| &p.ty), Some(Ty::Ref(true, _)));
            return (own && lent && self.guarded(place, at)).then(|| place.clone());
        }
        let Ty::Refined(..) = place else { return None };
        let sig = &self.items.fns[callee.func()];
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
        let this =
            matches!(declared, Ty::Ref(true, t) if matches!(**t, Ty::Param(ParamId::SELF, _)));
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
            ExprKind::Field { base, .. } => {
                // The struct the field is of, reached through `Deref` or not.
                let (of, at) = match self.out.derefs().field(e) {
                    Some((_, t)) => (whole(t.clone()), None),
                    None => (whole(self.out.expr(base)), Some(base)),
                };
                if self.guarded(&of, at) {
                    return Some(of);
                }
                (base, whole(self.out.expr(base)))
            }
            ExprKind::Deref(base) => (base, self.out.expr(base)),
            _ => return None,
        };
        match of {
            Ty::Refined(..) => Some(of),
            _ => self.inside(base),
        }
    }
}
