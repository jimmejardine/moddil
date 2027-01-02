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

struct Lent<'a, 'b> {
    items: &'a ItemTree,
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
        let mut lent = None;
        // A struct with invariants lent to code that may be its own, by a type parameter or
        // a `dyn` value: that code gives no borrow of a field back, but may hand one on.
        let mut soft = None;
        // Whether something it is given could keep the borrow: `keeps`, whatever the
        // function is, or `moved`, unless it can only move what it was given there.
        let mut keeps = false;
        let mut moved = false;
        // Whether each borrow lent is one to the function: its parameter is declared a
        // `&mut` borrow, not a type parameter that the borrow is the value of.
        let mut as_borrows = true;
        let declared = |k: usize| sig.params.get(k).map(|p| &p.ty);
        let mut receiver_lent = false;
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
            if by_mut {
                let place = match &rt {
                    Ty::Ref(_, t) => (**t).clone(),
                    t => t.clone(),
                };
                let found = if through {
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
                receiver_lent = found.is_some();
                as_borrows &= !receiver_lent || matches!(declared(0), Some(Ty::Ref(true, _)));
                if found.is_none()
                    && let Some(of) = self.maybe_own(callee, 0, &place, Some(r))
                {
                    soft = soft.or(Some(of));
                    receiver_lent = true;
                }
                lent = lent.or(found);
            }
            // A receiver that is not what is lent may be where the borrow is kept
            // (`v.push(&mut p)`, `v` a `Vec<&mut int>`).
            if !receiver_lent {
                let shared = adjust.autoref == Some(false)
                    || (adjust.autoref.is_none() && matches!(rt, Ty::Ref(false, _)));
                // Borrowed shared, it keeps one only in a cell (`m.set(&mut p)`, `m` a
                // `Mutex<Option<&mut int>>`).
                let holds = match &rt {
                    t if shared => self.items.may_keep_shared(t),
                    Ty::Ref(true, t) => self.items.may_change(t) || self.items.may_keep_shared(t),
                    t if by_mut => self.items.may_change(t) || self.items.may_keep_shared(t),
                    t => self.items.may_keep(t),
                };
                if holds {
                    match declared(0) {
                        Some(d) if self.only_moves_in(callee, d) => moved = true,
                        _ => keeps = true,
                    }
                }
            }
        }
        for &(a, k) in &given {
            self.args.insert(a);
            let (place, inside) = match self.borrowed(a) {
                Ok(given) => given,
                // A value that reaches somewhere a borrow can be put: a view that holds a
                // `&mut` view, a closure that captured one.
                Err(t) => {
                    if self.items.may_keep(&t) {
                        match declared(k) {
                            Some(d) if self.only_moves_in(callee, d) => moved = true,
                            _ => keeps = true,
                        }
                    }
                    continue;
                }
            };
            let at = Some(self.borrowed_at(a));
            let found = self.as_base(callee, k, &place, at).or(inside);
            if found.is_none()
                && let Some(of) = self.maybe_own(callee, k, &place, at)
            {
                soft = soft.or(Some(of));
                continue;
            }
            match found {
                Some(of) => {
                    as_borrows &= matches!(declared(k), Some(Ty::Ref(true, _)));
                    lent = lent.or(Some(of));
                }
                // Something the call may change, which a borrow can be put in: it could be
                // given the borrow to keep.
                None if self.items.may_change(&place) || self.items.may_keep_shared(&place) => {
                    match declared(k) {
                        Some(d) if self.only_moves_in(callee, d) => moved = true,
                        _ => keeps = true,
                    }
                }
                None => {}
            }
        }
        let Some(of) = lent else {
            if let Some(of) = soft
                && keeps
            {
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
            }
            return;
        };
        let result = self.out.expr(e);
        // A function that is lent the borrow as a borrow puts it nowhere it can only move
        // values to and from: a `&mut T` is no `T`.
        keeps |= moved && !as_borrows;
        let gives =
            self.items.may_change(&result) && !(as_borrows && self.only_moves(callee, &sig.ret));
        let why = if gives {
            format!("gives back a `{result}`, which may borrow it still")
        } else if keeps {
            "is given something a `&mut` borrow can be kept in, which may keep a borrow of it"
                .to_string()
        } else {
            return;
        };
        self.outlives(e, &of, &why);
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
    /// that gives back a `&mut` borrow of a struct it was lent: the borrow would outlive the
    /// check made where the function returns.
    fn own_result(&mut self, owner: crate::Item) {
        let (crate::Item::Fn(f), Some(&one)) = (owner, self.own.first()) else {
            return;
        };
        let own = match self.out.local(one) {
            Ty::Ref(_, t) => t.adt(),
            t => t.adt(),
        };
        let sig = &self.items.fns[f];
        if !(sig.ret_lends || self.items.holds_mut_borrow(&sig.ret)) {
            return;
        }
        let from = sig
            .ret_from
            .iter()
            .find_map(|&k| match &sig.params.get(k as usize)?.ty {
                Ty::Ref(true, t) if t.adt() == own => Some((**t).clone()),
                _ => None,
            });
        let Some(of) = from else { return };
        if self.guarded(&of, None) {
            self.found.push(Diagnostic::error(
                Code::E0322,
                sig.ret_range.unwrap_or(sig.name_range),
                format!(
                    "this function of `{of}`'s impls gives back a `&mut` borrow of the \
                     `{of}` it was lent, which could change it after its invariants are \
                     checked, where the function returns. Give back a value, or take a \
                     closure that changes it"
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
        let mut lent = None;
        let mut keeps = self.closure_keeps(&self.out.expr(f));
        for (&a, param) in args.iter().zip(params.iter()) {
            self.args.insert(a);
            let (place, inside) = match self.borrowed(a) {
                Ok(given) => given,
                Err(t) => {
                    keeps |= self.items.may_keep(&t);
                    continue;
                }
            };
            let as_base = matches!(place, Ty::Refined(..))
                && matches!(param, Ty::Ref(true, to) if **to != place);
            match as_base.then(|| place.clone()).or(inside) {
                Some(of) => lent = lent.or(Some(of)),
                None => {
                    keeps |= self.items.may_change(&place) || self.items.may_keep_shared(&place);
                }
            }
        }
        let Some(of) = lent else { return };
        let result = self.out.expr(e);
        let why = if self.items.may_change(&result) {
            format!("gives back a `{result}`, which may borrow it still")
        } else if keeps {
            "is of a closure that may keep a borrow of it, in what it captured or is given"
                .to_string()
        } else {
            return;
        };
        self.outlives(e, &of, &why);
    }

    /// Whether a `&mut` borrow given to a closure of type `f` may be kept in what it captured:
    /// that is known of a closure of this body, whose captures are written in its type, and of
    /// no other (a type parameter, a stored one).
    fn closure_keeps(&self, f: &Ty) -> bool {
        let f = match f {
            Ty::Ref(_, to) => &**to,
            f => f,
        };
        let Ty::Closure(c) = f else { return true };
        // A borrow it captured is one it is given; what it owns it may change too.
        c.captures.iter().any(|t| {
            self.items.may_keep(t) || (!matches!(t, Ty::Ref(..)) && self.items.may_change(t))
        })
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

    /// Whether `callee` can put no `&mut` borrow in a value of `declared`, the type it
    /// declares for a parameter or its result: it is the function itself (not a trait's,
    /// whose impl may know more), and the type holds nothing a borrow can be put in but
    /// values of the function's type parameters that nothing is asked of, which it can only
    /// move and drop (`push`'s `value: T`, `pop`'s `Option<T>`, `swap`'s `&mut T`). A
    /// parameter is asked of where any bound names it, the type bounded or not (`G:
    /// FnOnce(&mut int) -> T` makes a `T` of a borrow), or a parameter's `dyn` value or
    /// function pointer does.
    fn only_moves(&self, callee: &Callee, declared: &Ty) -> bool {
        let Callee::Fn { func, .. } = callee else {
            return false;
        };
        let sig = &self.items.fns[*func];
        let outer = match sig.container {
            Container::Impl(n) => &self.items.impls[n].generics.preds[..],
            _ => &[],
        };
        let open = |i: ParamId| {
            let it = |t: &Ty| t.any(&|t| matches!(t, Ty::Param(j, _) if *j == i));
            // In what a value of the type holds too: a field's `dyn Trait<T>`.
            let made = |t: &Ty| {
                self.items.holds_where(t, &|t| {
                    matches!(
                        t,
                        Ty::Dyn(..) | Ty::FnPtr(..) | Ty::Closure(_) | Ty::Anon(_) | Ty::Opaque(_)
                    ) && it(t)
                })
            };
            !(sig.generics.preds.iter().chain(outer)).any(|p| {
                it(&p.ty) || p.trait_ref.args.iter().any(it) || p.assoc.iter().any(|(_, t)| it(t))
            }) && !sig.params.iter().any(|p| made(&p.ty))
        };
        self.items.holds_no_borrow(declared, &open)
    }

    /// [`Lent::only_moves`] of a parameter: of what it borrows, if it is declared a `&mut`
    /// borrow, which is the function's to change, not to keep a borrow in.
    fn only_moves_in(&self, callee: &Callee, declared: &Ty) -> bool {
        match declared {
            Ty::Ref(true, to) => self.only_moves(callee, to),
            other => self.only_moves(callee, other),
        }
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
