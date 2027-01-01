//! Closures (`expressions/closures.md`): their types, calls of them, and what they capture.
//!
//! A closure is checked in its enclosing body, so it shares its inference: its parameters' types
//! come from what it is written for (the bound on the parameter it is passed to) or from how they
//! are used. Its errors are collected as a `try` block's are, and become its type's `Fails`; its
//! effects are met where it is written. Once the body's types are known, each closure's captures
//! are found from how its body uses the enclosing locals, and so whether it is `Fn`, `FnMut` or
//! only `FnOnce`.

use crate::items::Lang;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use crate::hir::{ExprId, ExprKind, LocalId, PatId, Stmt};
use crate::items::SelfKind;
use crate::ty::{AssocTy, ClosureKind, ClosureTy, TraitRef};
use crate::{Callee, Code, Ty};

use super::errors::FailCx;
use super::needs::Evidence;
use super::{Checker, index};

/// How a closure captures a local of the enclosing body.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CaptureMode {
    /// By a shared borrow: it only reads it.
    Shared,
    /// By an `&mut` borrow: it changes it.
    Mut,
    /// By value: it moves it out.
    Move,
}

/// What a closure captures.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Capture {
    /// A local of the enclosing body, and how.
    Local(LocalId, CaptureMode),
    /// A handler its body's calls use: the enclosing function's own, or one a `with` around the
    /// closure installs (a copy of the borrow).
    Evidence(Evidence),
}

/// How an expression's value is used, for finding captures.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Use {
    /// Its value is taken.
    Value,
    /// It is a place that is read, or borrowed with `&`.
    Read,
    /// It is a place that is changed, or borrowed with `&mut`.
    Write,
}

/// A closure being checked: the expected type it is written for, if one is known.
pub(super) struct Hint(pub(super) Ty);

impl Checker<'_> {
    /// The stored closure type `o`'s function says its result is (`expr.closure.result.1`).
    pub(super) fn opaque_fn(&self, o: &crate::ty::OpaqueTy) -> Option<Ty> {
        let f = self.items.fns.get(o.func as usize)?;
        f.opaque_fn.as_ref().map(|d| d.subst(&o.args))
    }

    /// The closure traits, by index: `FnOnce`, `FnMut` and `Fn`.
    pub(super) fn closure_trait(&self, t: u32) -> Option<ClosureKind> {
        let lang = |n| self.items.lang(n);
        if lang(Lang::Fn) == Some(t) {
            Some(ClosureKind::Fn)
        } else if lang(Lang::FnMut) == Some(t) {
            Some(ClosureKind::FnMut)
        } else if lang(Lang::FnOnce) == Some(t) {
            Some(ClosureKind::FnOnce)
        } else {
            None
        }
    }

    /// `<ty as FnOnce<args>>::name`: a closure's `Output` (index 0) or `Fails` (index 1).
    pub(super) fn closure_assoc(&self, ty: &Ty, args: &Ty, index: u32) -> Ty {
        let once = self
            .items
            .lang(Lang::FnOnce)
            .expect("the prelude's `FnOnce`");
        Ty::Assoc(Arc::new(AssocTy {
            self_ty: ty.clone(),
            trait_ref: TraitRef {
                trait_: once,
                name: "FnOnce".into(),
                args: vec![args.clone()].into(),
            },
            index,
            name: if index == 0 { "Output" } else { "Fails" }.into(),
        }))
    }

    /// The parameters' and result types the expected type `hint` gives a closure, from the bound
    /// on the type parameter it is passed for.
    fn closure_hint(&mut self, hint: Option<&Ty>, n: usize) -> (Vec<Ty>, Option<Ty>) {
        let Some(h) = hint.map(|h| self.norm(h)) else {
            return (Vec::new(), None);
        };
        // A stored closure's type (`dyn Fn(A) -> R`).
        if let Ty::Dyn(tr, fixed) = &h
            && self.closure_trait(tr.trait_).is_some()
        {
            let params = match tr.args.first().map(|a| self.norm(a)) {
                Some(Ty::Tuple(ts)) => ts.to_vec(),
                _ => Vec::new(),
            };
            let ret = fixed.iter().find(|(k, _)| *k == 0).map(|(_, t)| t.clone());
            return if params.len() == n {
                (params, ret)
            } else {
                (Vec::new(), ret)
            };
        }
        let mut params = Vec::new();
        if let Some(args) = self.obligations.closure_args(&mut self.solver, &h, |t| {
            self.items.lang(Lang::Fn) == Some(t)
                || self.items.lang(Lang::FnMut) == Some(t)
                || self.items.lang(Lang::FnOnce) == Some(t)
        }) {
            params = match self.norm(&args) {
                Ty::Tuple(ts) => ts.to_vec(),
                _ => Vec::new(),
            };
        }
        let mut ret = None;
        for (a, b, _) in &self.assoc_eqs {
            if let Ty::Assoc(x) = a
                && x.name.as_ref() == "Output"
                && matches!(h, Ty::Infer(_))
                && self.solver.norm(&x.self_ty) == h
            {
                ret = Some(b.clone());
            }
        }
        if params.len() != n {
            params = Vec::new();
        }
        (params, ret)
    }

    /// The control effects a closure bound lists for `hint`, the type a closure is checked as,
    /// if a call's bound gave it some (`expr.closure.control.1`).
    fn bound_control_of(&mut self, hint: &Ty) -> Option<crate::Control> {
        let h = self.norm(hint);
        let found = self
            .bound_control
            .iter()
            .filter(|(t, _)| self.solver.norm(t) == h)
            .fold(0, |c, (_, x)| c | x);
        (found != 0).then_some(found)
    }

    /// `|p, …| body` (`expr.closure.1`).
    pub(super) fn closure_expr(
        &mut self,
        e: ExprId,
        params: &[(PatId, Option<Ty>)],
        ret: Option<&Ty>,
        body: ExprId,
    ) -> Ty {
        let mut hint = self.hint.take().map(|h| h.0);
        // A closure the function returns as `impl Fn…` is a stored one (`expr.closure.result.1`).
        let mut returned = false;
        if let Some((_, d)) = self.opaque_hint.clone()
            && self.result_closures.contains(&e)
        {
            hint = Some(d);
            returned = true;
        }
        let (hint_params, hint_ret) = match self.sig_hint.take() {
            Some(sig) => sig,
            None => self.closure_hint(hint.as_ref(), params.len()),
        };
        // What its callers see of it: the trait's method, or the bound it is written for.
        let seen = self.seen_hint.take().or_else(|| match &hint {
            Some(h) if !matches!(h, Ty::Dyn(..)) => {
                let h = self.norm(h);
                // Each bound on the type says a part: `Fn(&S) -> &T` is a bound for the
                // parameters and one, `FnOnce`'s, for the result.
                let of: Vec<_> = (self.bound_seen.iter())
                    .filter(|(t, ..)| self.solver.norm(t) == h)
                    .collect();
                let once = of.iter().all(|(_, _, once)| *once);
                (of.iter().find(|(_, seen, _)| seen.len() == params.len()))
                    .map(|(_, seen, _)| (seen.clone(), once))
            }
            _ => None,
        });
        if let Some(seen) = seen
            && seen.0.len() == params.len()
        {
            self.out.closure_seen.insert(e, seen);
        }
        let mut ptys = Vec::new();
        for (i, (pat, ty)) in params.iter().enumerate() {
            let t = match ty {
                Some(t) => {
                    let t = self.instantiate(t);
                    if let Some(h) = hint_params.get(i) {
                        self.solver.unify(&t, h);
                    }
                    t
                }
                // The type the bound gives, with its associated types worked out: an
                // adaptor's item (`<Map<I, F> as Iterator>::Item`) names the whole adaptor,
                // and the closure's type would hold the type it is an argument of again.
                None => match hint_params.get(i) {
                    Some(h) => self.solver.deep(h),
                    None => self.fresh(),
                },
            };
            self.check_pat(*pat, &t, None);
            self.deferred.push(super::finish::Deferred::Irrefutable(
                *pat,
                "a closure's parameter",
            ));
            ptys.push(t);
        }
        let rt = match ret {
            Some(t) => {
                let t = self.instantiate(t);
                if let Some(h) = &hint_ret {
                    self.solver.unify(&t, h);
                }
                t
            }
            None => match hint_ret {
                Some(h) => self.solver.deep(&h),
                None => self.fresh(),
            },
        };
        let option =
            matches!(self.norm(&rt), Ty::Adt(a, ..) if Some(a) == self.items.lang(Lang::Option));
        let saved_ret = std::mem::replace(&mut self.ret, rt.clone());
        let saved_range = self.ret_range.take();
        let saved_loops = std::mem::take(&mut self.loops);
        self.fail_cx.push(FailCx::Closure {
            errors: Vec::new(),
            option,
        });
        // A closure written for a `Box<dyn Fn… with …>`: its type meets its control effects
        // (`expr.closure.stored.1`).
        let stored = match &hint {
            Some(h @ Ty::Dyn(..)) => {
                let depth = self.installs.iter().map(|(_, fx)| fx.len()).sum();
                self.stored_ctx.push((e, h.dyn_control(), depth));
                true
            }
            // A closure passed for a bound that lists control effects: its caller's
            // (`expr.closure.control.1`).
            Some(h) => match self.bound_control_of(h) {
                Some(control) => {
                    let depth = self.installs.iter().map(|(_, fx)| fx.len()).sum();
                    self.stored_ctx.push((e, control, depth));
                    true
                }
                None => false,
            },
            _ => false,
        };
        self.checking_closures.push(index(e) as u32);
        self.check(body, &rt);
        self.checking_closures.pop();
        if stored {
            self.stored_ctx.pop();
        }
        let Some(FailCx::Closure { errors, .. }) = self.fail_cx.pop() else {
            unreachable!("the closure's context")
        };
        self.ret = saved_ret;
        self.ret_range = saved_range;
        self.loops = saved_loops;
        self.closures.push(e);
        let made = Ty::Closure(Arc::new(ClosureTy {
            owner: self.owner,
            expr: index(e) as u32,
            args: self.owner_args.clone().into(),
            params: ptys.into(),
            ret: rt,
            fails: Ty::errors(errors),
            kind: ClosureKind::Fn,
            captures: Arc::from([]),
        }));
        if returned && let Some(d) = hint {
            self.stored.push((made.clone(), d, self.range(e)));
        }
        made
    }

    /// `impl Trait { fn … }` (`expr.anon-impl.1`): each method is checked as a closure for the
    /// trait's method's signature; its errors must be ones the trait's method lists.
    pub(super) fn anon_impl(
        &mut self,
        e: ExprId,
        trait_ref: &TraitRef,
        methods: &[(u32, ExprId)],
    ) -> Ty {
        let mut args = vec![Ty::Error];
        args.extend(trait_ref.args.iter().cloned());
        let mut out = Vec::new();
        for &(func, closure) in methods {
            let sig = &self.items.fns[func as usize];
            let params: Vec<Ty> = sig
                .params
                .iter()
                .skip(1)
                .map(|p| p.ty.subst(&args))
                .collect();
            let ret = sig.ret.subst(&args);
            let fails = sig.fails.subst(&args);
            let seen = (sig.params.iter().skip(1))
                .map(|p| self.items.seen_as(&p.ty))
                .collect();
            self.sig_hint = Some((params, Some(ret)));
            self.seen_hint = Some((seen, false));
            let t = self.infer(closure);
            self.anon_fails.push((closure, fails));
            out.push((func, t));
        }
        let made = Ty::Anon(Arc::new(crate::ty::AnonTy {
            owner: self.owner,
            expr: index(e) as u32,
            trait_ref: trait_ref.clone(),
            methods: out.into(),
        }));
        // What the trait asks of a type that implements it, by what the type holds: asked of
        // the impl, once what it captures is known.
        for sup in crate::traits::with_supertraits(self.items, &made, trait_ref) {
            if [Lang::Owned, Lang::Copy, Lang::Clone]
                .into_iter()
                .any(|l| self.items.lang(l) == Some(sup.trait_))
            {
                let range = self.range(e);
                self.require(made.clone(), sup, range);
            }
        }
        made
    }

    /// A call of a closure, or of a value of a type parameter bounded by a closure trait
    /// (`expr.closure.call.1`): its result type, or `None` if `callee` is neither.
    pub(super) fn closure_call(
        &mut self,
        e: ExprId,
        callee: ExprId,
        args: &[ExprId],
    ) -> Option<Ty> {
        let range = self.range(e);
        let t = self.infer(callee);
        let mut t = self.norm(&t);
        // And through a borrow of it, as a field is read through one (`expr.closure.call.1`).
        let through = match &t {
            Ty::Ref(_, to) => Some(self.norm(to)),
            _ => None,
        };
        if let Some(to) = &through {
            t = to.clone();
        }
        // A stored closure is called through its box (`expr.closure.stored.1`).
        if let Ty::Adt(b, _, xs) = &t
            && Some(*b) == self.items.lang(Lang::Box)
            && let d @ Ty::Dyn(..) = self.norm(&xs[0])
        {
            t = d;
        }
        // A closure a function returned as `impl Fn…` is called as the stored one its result
        // type describes (`expr.closure.result.1`).
        let described = match &t {
            Ty::Opaque(o) => self
                .opaque_fn(o)
                .filter(|d| matches!(d, Ty::Dyn(tr, _) if self.closure_trait(tr.trait_).is_some())),
            Ty::Dyn(..) => Some(t.clone()),
            _ => None,
        };
        let (params, ret, fails, tuple) = match &described {
            Some(d @ Ty::Dyn(tr, _)) if self.closure_trait(tr.trait_).is_some() => {
                let d = d.clone();
                let bound = tr.args.first().cloned().unwrap_or(Ty::Unit);
                let params = match &bound {
                    Ty::Tuple(ts) => ts.to_vec(),
                    Ty::Unit => Vec::new(),
                    t => vec![t.clone()],
                };
                let ret = self.closure_assoc(&d, &bound, 0);
                let fails = self.closure_assoc(&d, &bound, 1);
                // Its type's control effects are this call's.
                self.record_needs(e, d.dyn_control(), Vec::new(), range);
                (params, self.norm(&ret), self.norm(&fails), bound)
            }
            _ => match &t {
                Ty::Closure(c) => {
                    let tuple = Ty::tuple(c.params.to_vec());
                    (c.params.to_vec(), c.ret.clone(), c.fails.clone(), tuple)
                }
                // A C function pointer (`type.fnptr.1`): its signature, which cannot fail, called
                // only in an `unsafe` block, as a C function is: nothing checks what it runs.
                Ty::FnPtr(ps, r) => {
                    if !self.body.in_unsafe.contains(&e) {
                        self.report(
                            Code::E0218,
                            range,
                            "a `fn` value is called only in an `unsafe(\"why\") { … }` block: \
                             nothing checks what it runs",
                        );
                    }
                    if !self.items.is_c_scalar(&t) {
                        self.report(
                            Code::E0222,
                            range,
                            format!(
                                "a `fn` value takes and gives C's types, a struct being \
                                 `#[repr(C)]` with fields of C's types: `{t}` does not"
                            ),
                        );
                    }
                    let tuple = Ty::tuple(ps.to_vec());
                    (ps.to_vec(), (**r).clone(), Ty::Never, tuple)
                }
                Ty::Param(..) => {
                    let bound = self
                        .solver
                        .env
                        .iter()
                        .filter(|p| p.ty == t)
                        .filter(|p| self.closure_trait(p.trait_ref.trait_).is_some())
                        .map(|p| p.trait_ref.args.first().cloned().unwrap_or(Ty::Unit))
                        .next()?;
                    let params = match &bound {
                        Ty::Tuple(ts) => ts.to_vec(),
                        _ => Vec::new(),
                    };
                    let ret = self.closure_assoc(&t, &bound, 0);
                    let fails = self.closure_assoc(&t, &bound, 1);
                    // The control effects its bound lists are this call's
                    // (`expr.closure.control.1`).
                    let control = self
                        .solver
                        .env
                        .iter()
                        .filter(|p| p.ty == t)
                        .fold(0, |c, p| c | p.control);
                    if control != 0 {
                        self.record_needs(e, control, Vec::new(), range);
                    }
                    (params, ret, fails, bound)
                }
                _ => return None,
            },
        };
        if through.is_some() {
            self.out.field_derefs.insert(e);
        }
        if args.len() != params.len() {
            self.report(
                Code::E0202,
                range,
                format!(
                    "this closure takes {} argument{}, but {} {} given",
                    params.len(),
                    if params.len() == 1 { "" } else { "s" },
                    args.len(),
                    if args.len() == 1 { "was" } else { "were" },
                ),
            );
        }
        // A closure's parameters have no names a call could give (`expr.call.named.1`).
        for &a in args {
            if self.body.labels.contains_key(&a) {
                self.report(
                    Code::E0215,
                    self.range(a),
                    "a closure's call names no arguments: pass them in order",
                );
            }
        }
        for (i, &a) in args.iter().enumerate() {
            match params.get(i) {
                Some(p) => {
                    self.check(a, p);
                }
                None => {
                    self.infer(a);
                }
            }
        }
        let fails = self.solver.deep(&fails);
        // A closure parameter's errors are not the function's to handle: an unmarked call of one
        // passes them on, and its caller's call is marked (`expr.closure.fails.1`); so does one
        // whose bound names them with an effect variable (`expr.closure.effects.2`).
        let passes_on = matches!(t, Ty::Param(..))
            && fails
                .members()
                .iter()
                .all(|m| matches!(m, Ty::Assoc(_) | Ty::Param(..)));
        if fails != Ty::Never {
            if self.marked == Some(e) {
                self.call_fails = Some(fails);
            } else if passes_on {
                self.out.passes_on.insert(e);
                self.deliver(&fails.members(), range);
            } else {
                let shown = self.show(&fails);
                self.report(
                    Code::E0501,
                    range,
                    format!(
                        "this call can fail with `{shown}`: propagate the error with `?`, handle \
                         it with `try` and `catch`, or say it cannot happen with `?!`"
                    ),
                );
            }
        }
        self.closure_calls.push((e, callee, t, tuple));
        Some(self.norm(&ret))
    }

    /// Settles the bounds' fixed associated types (`F: FnOnce<…, Output = R>` makes the
    /// closure's result `R`) once their types are known.
    pub(super) fn settle_assoc_eqs(&mut self) {
        let eqs = std::mem::take(&mut self.assoc_eqs);
        let mut keep = Vec::new();
        for (a, b, range) in eqs {
            let n = self.norm(&a);
            if let Ty::Assoc(x) = &n
                && matches!(self.norm(&x.self_ty), Ty::Infer(_))
            {
                keep.push((a, b, range));
                continue;
            }
            // A closure's errors fit a bound that names them when each is among them
            // (`expr.closure.effects.2`); an effect variable takes them as they are.
            if matches!(&a, Ty::Assoc(x) if x.name.as_ref() == "Fails") {
                let b = self.solver.deep(&b);
                let n = self.solver.deep(&n);
                if !b.any(&|t| matches!(t, Ty::Infer(_))) {
                    let allowed = b.members();
                    let extra: Vec<String> = n
                        .members()
                        .iter()
                        .filter(|m| !allowed.contains(m) && !m.has_error())
                        .map(|m| format!("`{}`", self.show(m)))
                        .collect();
                    if !extra.is_empty() {
                        let most = if b == Ty::Never {
                            "it cannot fail".to_string()
                        } else {
                            format!("it fails with `{}` at most", self.show(&b))
                        };
                        self.report(
                            Code::E0502,
                            range,
                            format!(
                                "this closure can fail with {}, which its bound's effects do not \
                                 list: {most}",
                                extra.join(", ")
                            ),
                        );
                    }
                    continue;
                }
            }
            if !self.solver.unify(&n, &b) {
                let (n, b) = (self.show(&n), self.show(&b));
                self.report(
                    Code::E0201,
                    range,
                    format!("expected `{b}`, as the bound says, found `{n}`"),
                );
            }
        }
        self.assoc_eqs.extend(keep);
    }

    /// A stored closure's captures (`expr.closure.stored.1`): each local moved in (copied, if it
    /// is `Copy`), none a borrow and no handler it uses (E0802), since it may run after the
    /// function it is written in has returned. A closure the function returns may keep a
    /// borrowed parameter, as its result may (`expr.closure.result.2`): the borrow checker ties
    /// the result to the arguments it borrows.
    fn own_captures(&mut self, c: ExprId, captures: &mut [Capture]) {
        let range = self.range(c);
        let returned = self.result_closures.contains(&c);
        for cap in captures.iter_mut() {
            match cap {
                Capture::Local(l, m) => {
                    *m = CaptureMode::Move;
                    let t = self.solver.deep(&self.out.local_types[index(*l)]);
                    let param = self.body.params.contains(l);
                    // The escape slot: a stored closure may run after the function has returned,
                    // so it cannot leave it (`expr.escape.2`).
                    if self.body.escape == Some(*l) {
                        self.report(
                            Code::E0803,
                            range,
                            "a stored closure may run after the function it is written in has \
                             returned, so it cannot `escape` from it",
                        );
                        continue;
                    }
                    if self.items.is_view(&t) && !(returned && param) {
                        let name = self.body.locals[*l].name.clone();
                        self.report(
                            Code::E0802,
                            range,
                            format!(
                                "a stored closure owns what it captures, and `{name}` holds a \
                                 borrow, which could outlive what it borrows"
                            ),
                        );
                    }
                }
                // A handler it uses is borrowed, as any closure borrows one: the box is then a
                // view of it, which the borrow checker keeps inside the handler's `with`
                // (`expr.closure.stored.1`).
                Capture::Evidence(_) => {}
            }
        }
    }

    /// A task may not outlive the handlers it uses (`task.with.1`): one spawned into a scope
    /// whose closure is outside a `with` that installs a handler the task uses is E0610.
    fn check_spawns(&mut self) {
        let alloc = self.items.lang(Lang::Alloc);
        // The `with Alloc` blocks: a task started in one allocates from its allocator
        // (`alloc.task.1`).
        let allocs: Vec<moddil_syntax::TextRange> = self
            .body
            .exprs
            .iter()
            .filter(|(_, x)| {
                matches!(&x.kind, ExprKind::With { handlers, .. } if handlers.iter().any(|h| {
                    matches!(&h.effect, Ty::Dyn(tr, _) if Some(tr.trait_) == alloc)
                }))
            })
            .map(|(_, x)| x.range)
            .collect();
        for (_, scope, task) in std::mem::take(&mut self.spawns) {
            let ExprKind::Local(l) = self.body.exprs[scope].kind else {
                continue;
            };
            let Some(opened) = self.body.locals[l].closure else {
                continue;
            };
            let at = self.body.exprs[opened].range;
            let spawned = self.range(task);
            let within = |r: moddil_syntax::TextRange, x: moddil_syntax::TextRange| {
                r.start <= x.start && x.end <= r.end
            };
            if allocs.iter().any(|&w| within(w, spawned) && !within(w, at)) {
                self.report(
                    Code::E0610,
                    spawned,
                    "this task is started in a `with Alloc` block and allocates from its \
                     allocator, but its scope was opened outside the block, so the task could \
                     outlive the allocator: open the scope inside the block",
                );
                continue;
            }
            let installs: Vec<ExprId> = self
                .out
                .captures
                .get(&task)
                .into_iter()
                .flatten()
                .filter_map(|c| match c {
                    Capture::Evidence(Evidence::Install(w, _)) => Some(*w),
                    _ => None,
                })
                .collect();
            for w in installs {
                let around = self.body.exprs[w].range;
                if !(around.start <= at.start && at.end <= around.end) {
                    self.report(
                        Code::E0610,
                        self.range(task),
                        "this task uses a handler a `with` around it installs, but its scope was \
                         opened outside that `with`, so the task could outlive the handler: open \
                         the scope inside the `with`",
                    );
                    break;
                }
            }
        }
    }

    /// Finds what each closure captures and so its kind, completes the closures' types, chooses
    /// the method each closure call runs, and checks the kinds the bounds need.
    pub(super) fn finish_closures(&mut self) {
        if self.closures.is_empty() && self.closure_calls.is_empty() && self.kind_reqs.is_empty() {
            // No closure is written here: none of the traits asked is asked of one.
            let reqs = std::mem::take(&mut self.copy_reqs);
            let of_closure = reqs.iter().any(|(t, _, _)| {
                let t = self.solver.deep(t);
                self.holds_closure(&t)
            });
            if !of_closure {
                return;
            }
            self.copy_reqs = reqs;
        }
        self.finish_closures_inner();
        self.check_spawns();
    }

    fn finish_closures_inner(&mut self) {
        let finals = self.complete_closures();
        self.complete_types(&finals);
        self.find_closure_calls(&finals);
        self.check_anon_fails();
        self.ask_copies_again(&finals);
        // The bounds of the types a closure is given for (`struct W<T: Owned>`), asked again.
        if !self.items.adts.iter().all(|a| a.generics.preds.is_empty()) {
            self.ask_type_bounds_again();
        }
        self.check_kinds(&finals);
    }

    /// The type of each closure the body writes, by its expression, with its kind and what it
    /// captures.
    fn complete_closures(&mut self) -> HashMap<u32, Arc<ClosureTy>> {
        let parents: HashMap<ExprId, Option<ExprId>> = self
            .body
            .exprs
            .iter()
            .filter_map(|(id, x)| match &x.kind {
                ExprKind::Closure { parent, .. } => Some((id, *parent)),
                _ => None,
            })
            .collect();
        let mut finals: HashMap<u32, Arc<ClosureTy>> = HashMap::new();
        let mut kinds: HashMap<ExprId, ClosureKind> = HashMap::new();
        // The closures kept in a box, which own what they capture (`expr.closure.stored.1`).
        let stored: BTreeSet<u32> = std::mem::take(&mut self.stored)
            .into_iter()
            .filter_map(|(t, _, _)| match self.solver.deep(&t) {
                Ty::Closure(c) => Some(c.expr),
                _ => None,
            })
            .collect();
        // An anonymous impl's methods, which share one capture (`expr.anon-impl.2`).
        let of_anon: BTreeSet<ExprId> = self
            .body
            .exprs
            .iter()
            .filter_map(|(_, x)| match &x.kind {
                ExprKind::AnonImpl { methods, .. } => Some(methods.iter().map(|&(_, c)| c)),
                _ => None,
            })
            .flatten()
            .collect();
        for &c in &self.closures.clone() {
            let ExprKind::Closure { body, .. } = &self.body.exprs[c].kind else {
                continue;
            };
            let (kind, mut captures) =
                self.captured(c, *body, &parents, &kinds, of_anon.contains(&c));
            kinds.insert(c, kind);
            if stored.contains(&(index(c) as u32)) {
                self.own_captures(c, &mut captures);
            }
            let types = self.capture_types(&captures, &finals);
            let Ty::Closure(old) = &self.out.expr_types[index(c)] else {
                continue;
            };
            let mut new = old.map(&mut |t| finalize(t, &finals));
            new.kind = kind;
            new.captures = types.into();
            finals.insert(index(c) as u32, Arc::new(new));
            self.out.captures.insert(c, captures);
        }
        self.share_anon_captures(&mut finals);
        finals
    }

    /// The kind of closure `c`, and what its body `body` captures. `parents` is the closure each
    /// closure is written in, `kinds` the kinds of those completed, and `of_anon` whether it is
    /// an anonymous impl's method.
    fn captured(
        &self,
        c: ExprId,
        body: ExprId,
        parents: &HashMap<ExprId, Option<ExprId>>,
        kinds: &HashMap<ExprId, ClosureKind>,
        of_anon: bool,
    ) -> (ClosureKind, Vec<Capture>) {
        let mut walk = Walk {
            cx: self,
            closure: c,
            parents,
            kinds,
            locals: BTreeMap::new(),
            borrowed: BTreeSet::new(),
            visited: BTreeSet::new(),
        };
        walk.expr(body, Use::Value);
        // A `Copy` local that never changes and is only used by value is held as a copy,
        // which nothing can tell from a borrow of it but how long the closure may live
        // (`expr.closure.capture.2`).
        let copied: BTreeSet<LocalId> = walk
            .locals
            .iter()
            .filter(|&(l, m)| {
                *m == CaptureMode::Shared
                    && !of_anon
                    && !walk.borrowed.contains(l)
                    && !self.body.locals[*l].mutable
                    && self.body.escape != Some(*l)
                    && walk.is_copy(&self.out.local_types[index(*l)])
            })
            .map(|(&l, _)| l)
            .collect();
        let (locals, visited) = (walk.locals, walk.visited);
        let kind = if locals.values().any(|m| *m == CaptureMode::Move) {
            ClosureKind::FnOnce
        } else if locals.values().any(|m| *m == CaptureMode::Mut) {
            ClosureKind::FnMut
        } else {
            ClosureKind::Fn
        };
        let mut captures: Vec<Capture> = (locals.iter())
            .map(|(&l, &m)| match copied.contains(&l) {
                true => Capture::Local(l, CaptureMode::Move),
                false => Capture::Local(l, m),
            })
            .collect();
        captures.extend(self.captured_evidence(&visited));
        (kind, captures)
    }

    /// The evidence a closure whose body's expressions are `visited` takes from around it.
    fn captured_evidence(&self, visited: &BTreeSet<ExprId>) -> Vec<Capture> {
        let mut evidence = BTreeSet::new();
        for x in visited {
            for ev in self.out.evidence(*x) {
                match *ev {
                    Evidence::Param(i) if i != usize::MAX => {
                        evidence.insert((0, i, 0));
                    }
                    Evidence::Install(w, k) if !visited.contains(&w) => {
                        evidence.insert((1, index(w), k));
                    }
                    _ => {}
                }
            }
        }
        let installs: HashMap<usize, ExprId> = self
            .body
            .exprs
            .iter()
            .map(|(id, _)| (index(id), id))
            .collect();
        let capture = |(kind, a, b)| {
            Capture::Evidence(match kind {
                0 => Evidence::Param(a),
                _ => Evidence::Install(installs[&a], b),
            })
        };
        evidence.into_iter().map(capture).collect()
    }

    /// Completes the closures in every type the body recorded.
    fn complete_types(&mut self, finals: &HashMap<u32, Arc<ClosureTy>>) {
        let f = |t: &Ty| finalize(t, finals);
        for t in &mut self.out.expr_types {
            *t = f(t);
        }
        for t in &mut self.out.pat_types {
            *t = f(t);
        }
        for t in &mut self.out.local_types {
            *t = f(t);
        }
        for c in self.out.calls.values_mut() {
            *c = c.map(&mut |t| f(t));
        }
    }

    /// The method each closure call runs: by the closure's kind, or the strongest bound.
    fn find_closure_calls(&mut self, finals: &HashMap<u32, Arc<ClosureTy>>) {
        for (e, callee, t, tuple) in std::mem::take(&mut self.closure_calls) {
            let t = finalize(&self.solver.deep(&t), finals);
            let tuple = super::finish::erase(&self.solver.deep(&tuple));
            let tuple = finalize(&tuple, finals);
            let kind = self.called_kind(&t);
            // One that changes what it holds is reached with no shared borrow on the way
            // (`(hs[i])(x)` of a `Vec<Box<dyn FnMut(int)>>`).
            if kind == ClosureKind::FnMut {
                self.check_unique(callee);
            }
            let key = match kind {
                ClosureKind::Fn => Lang::Fn,
                ClosureKind::FnMut => Lang::FnMut,
                ClosureKind::FnOnce => Lang::FnOnce,
            };
            let Some(tr) = self.items.lang(key) else {
                continue;
            };
            let func = self.items.traits[tr as usize].methods[0];
            self.out.calls.insert(
                e,
                Callee::Trait {
                    func,
                    args: vec![t, tuple],
                },
            );
        }
    }

    /// The closure trait a call of a value of type `t` goes through.
    fn called_kind(&self, t: &Ty) -> ClosureKind {
        let of_trait = |tr: u32| self.closure_trait(tr).unwrap_or(ClosureKind::FnOnce);
        match t {
            Ty::Closure(c) => c.kind,
            Ty::Dyn(tr, _) => of_trait(tr.trait_),
            Ty::Opaque(o) => match self.opaque_fn(o) {
                Some(Ty::Dyn(tr, _)) => of_trait(tr.trait_),
                _ => ClosureKind::FnOnce,
            },
            _ => (self.solver.env.iter())
                .filter(|p| p.ty == *t)
                .filter_map(|p| self.closure_trait(p.trait_ref.trait_))
                .min()
                .unwrap_or(ClosureKind::FnOnce),
        }
    }

    /// An anonymous impl's methods fail only as the trait's do.
    fn check_anon_fails(&mut self) {
        for (closure, allowed) in std::mem::take(&mut self.anon_fails) {
            let Ty::Closure(c) = &self.out.expr_types[index(closure)] else {
                continue;
            };
            let allowed = allowed.members();
            let extra: Vec<String> = c
                .fails
                .members()
                .iter()
                .filter(|m| !allowed.contains(m))
                .map(|m| format!("`{m}`"))
                .collect();
            if !extra.is_empty() {
                self.report(
                    Code::E0502,
                    self.body.exprs[closure].range,
                    format!(
                        "this method fails with {}, which the trait's method does not list",
                        extra.join(", ")
                    ),
                );
            }
        }
    }

    /// Whether a value of type `t` may hold a closure.
    fn holds_closure(&self, t: &Ty) -> bool {
        (self.items).holds_where(t, &|x| matches!(x, Ty::Closure(_) | Ty::Anon(_)))
    }

    /// `Copy`, `Clone` and `Owned` asked of a closure before its captures were known, asked
    /// again (`expr.closure.copy.1`, `alloc.owned.1`).
    fn ask_copies_again(&mut self, finals: &HashMap<u32, Arc<ClosureTy>>) {
        for (t, trait_ref, range) in std::mem::take(&mut self.copy_reqs) {
            let t = finalize(&self.solver.deep(&t), finals);
            if !self.holds_closure(&t) {
                continue;
            }
            let tr = trait_ref.trait_;
            let trait_ref = TraitRef {
                args: (trait_ref.args.iter())
                    .map(|a| finalize(&self.solver.deep(a), finals))
                    .collect(),
                ..trait_ref
            };
            if self.solver.implements(&t, &trait_ref) == crate::traits::Answer::No {
                // Reported already, where it did not turn on what the closure captures.
                let told = (self.out.diagnostics.iter())
                    .any(|d| d.code == Code::E0402 && d.range == range);
                if told {
                    continue;
                }
                let shown = self.show(&t);
                let why = self.why_not_copied(tr);
                self.report(
                    Code::E0402,
                    range,
                    format!("`{shown}` does not implement `{}`: {why}", trait_ref.name),
                );
            }
        }
    }

    /// Why a closure may not implement trait `tr`, or the impl that gives a type with one may
    /// not apply, for a message.
    fn why_not_copied(&self, tr: u32) -> &'static str {
        let is = |l: Lang| self.items.lang(l) == Some(tr);
        if is(Lang::Owned) {
            "a closure is `Owned` only if it borrows nothing: each local it uses is \
             moved in, and holds no borrow itself, and it uses no handler from around it"
        } else if is(Lang::Copy) || is(Lang::Clone) {
            "a closure is `Copy` and `Clone` only if it changes nothing it holds and \
             holds only `Copy` values"
        } else {
            "the impl that gives it asks of the closure what it has only by what it \
             captures: a closure is `Owned` only if it borrows nothing, and `Copy` \
             and `Clone` only if it changes nothing it holds and holds only `Copy` \
             values"
        }
    }

    /// The bounds of the types the body names, where one is given a closure.
    fn ask_type_bounds_again(&mut self) {
        let at: Vec<(Ty, moddil_syntax::TextRange)> = (self.out.expr_types.iter())
            .zip(self.body.exprs.iter())
            .map(|(t, (_, e))| (t.clone(), e.range))
            .chain(
                (self.out.pat_types.iter())
                    .zip(self.body.pats.iter())
                    .map(|(t, (_, p))| (t.clone(), p.range)),
            )
            .filter(|(t, _)| self.holds_closure(t) && t.any(&|x| matches!(x, Ty::Adt(..))))
            .collect();
        let mut seen: Vec<Ty> = Vec::new();
        for (t, range) in at {
            if seen.contains(&t) {
                continue;
            }
            seen.push(t.clone());
            for (named, bound) in self.solver.unmet_type_bounds(&t) {
                let message = format!("`{named}` needs `{bound}`");
                let told = (self.out.diagnostics.iter())
                    .any(|d| d.code == Code::E0402 && d.message == message);
                if !told {
                    self.report(Code::E0402, range, message);
                }
            }
        }
    }

    /// The kinds the bounds need of the closures given for them.
    fn check_kinds(&mut self, finals: &HashMap<u32, Arc<ClosureTy>>) {
        for (t, tr, range) in std::mem::take(&mut self.kind_reqs) {
            let t = finalize(&self.solver.deep(&t), finals);
            let (Ty::Closure(c), Some(need)) = (&t, self.closure_trait(tr)) else {
                continue;
            };
            if c.kind > need {
                let (has, why) = match c.kind {
                    ClosureKind::FnMut => ("`FnMut`", "it changes what it captures"),
                    _ => ("only `FnOnce`", "it moves out what it captures"),
                };
                let need = match need {
                    ClosureKind::Fn => "`Fn`",
                    _ => "`FnMut`",
                };
                self.report(
                    Code::E0801,
                    range,
                    format!("this closure is {has}, since {why}, but {need} is needed here"),
                );
            }
        }
    }
}

impl Checker<'_> {
    /// The types of captures `captures`: a borrow of each local borrowed, each local moved in,
    /// and a borrow of each handler.
    fn capture_types(
        &self,
        captures: &[Capture],
        finals: &HashMap<u32, Arc<ClosureTy>>,
    ) -> Vec<Ty> {
        captures
            .iter()
            .map(|cap| match *cap {
                Capture::Local(l, m) => {
                    let t = finalize(&self.out.local_types[index(l)], finals);
                    match m {
                        CaptureMode::Shared => Ty::reference(false, t),
                        CaptureMode::Mut => Ty::reference(true, t),
                        CaptureMode::Move => t,
                    }
                }
                Capture::Evidence(Evidence::Param(i)) => {
                    Ty::reference(false, self.own.get(i).cloned().unwrap_or(Ty::Error))
                }
                Capture::Evidence(Evidence::Install(w, k)) => match &self.body.exprs[w].kind {
                    ExprKind::With { handlers, .. } => {
                        Ty::reference(false, handlers[k].effect.clone())
                    }
                    _ => Ty::Error,
                },
            })
            .collect()
    }

    /// An anonymous impl captures once for all its methods (`expr.anon-impl.2`): each local any
    /// of them uses, as the strongest of their uses needs (owned, if the impl is boxed), and each
    /// handler, in one list every method's closure takes as its captures. The impl's value is
    /// that list. A `&self` method may only read what the impl owns, and no method moves out of
    /// it (E0801).
    fn share_anon_captures(&mut self, finals: &mut HashMap<u32, Arc<ClosureTy>>) {
        let anons: Vec<(ExprId, Vec<(u32, ExprId)>)> = self
            .body
            .exprs
            .iter()
            .filter_map(|(id, x)| match &x.kind {
                ExprKind::AnonImpl { methods, .. } => Some((id, methods.clone())),
                _ => None,
            })
            .collect();
        for (anon, methods) in anons {
            let mut locals: BTreeMap<LocalId, CaptureMode> = BTreeMap::new();
            let mut evidence: Vec<Evidence> = Vec::new();
            for &(_, c) in &methods {
                for cap in self.out.captures.get(&c).cloned().unwrap_or_default() {
                    match cap {
                        Capture::Local(l, m) => {
                            let e = locals.entry(l).or_insert(m);
                            *e = (*e).max(m);
                        }
                        Capture::Evidence(ev) if !evidence.contains(&ev) => evidence.push(ev),
                        Capture::Evidence(_) => {}
                    }
                }
            }
            let mut shared: Vec<Capture> =
                locals.iter().map(|(&l, &m)| Capture::Local(l, m)).collect();
            shared.extend(evidence.into_iter().map(Capture::Evidence));
            if self.stored_anons.contains(&anon) {
                self.own_captures(anon, &mut shared);
            }
            let owned: BTreeSet<LocalId> = shared
                .iter()
                .filter_map(|c| match c {
                    Capture::Local(l, CaptureMode::Move) => Some(*l),
                    _ => None,
                })
                .collect();
            let types = self.capture_types(&shared, finals);
            for &(func, c) in &methods {
                // What this method does with what it captures.
                let own = self.out.captures.get(&c).cloned().unwrap_or_default();
                let by_ref = self.items.fns[func as usize].self_kind == Some(SelfKind::Ref);
                let moves = own.iter().find_map(|cap| match cap {
                    Capture::Local(l, CaptureMode::Move) => Some(*l),
                    _ => None,
                });
                let changes = own.iter().find_map(|cap| match cap {
                    Capture::Local(l, CaptureMode::Mut) if owned.contains(l) => Some(*l),
                    _ => None,
                });
                if let Some(l) = moves {
                    let n = self.body.locals[l].name.clone();
                    self.report(
                        Code::E0801,
                        self.body.exprs[c].range,
                        format!(
                            "this method moves `{n}` out of the impl, which a method of an \
                             anonymous impl cannot: the impl keeps it for its next call"
                        ),
                    );
                } else if let (true, Some(l)) = (by_ref, changes) {
                    let n = self.body.locals[l].name.clone();
                    self.report(
                        Code::E0801,
                        self.body.exprs[c].range,
                        format!(
                            "this method takes `&self`, so it cannot change `{n}`, which the \
                             impl owns: only a `&mut self` method can"
                        ),
                    );
                }
                if let Some(old) = finals.get(&(index(c) as u32)).cloned() {
                    let mut new = (*old).clone();
                    new.captures = types.clone().into();
                    finals.insert(index(c) as u32, Arc::new(new));
                }
                self.out.captures.insert(c, shared.clone());
            }
        }
    }
}

/// `t` with each closure type in `finals` completed.
fn finalize(t: &Ty, finals: &HashMap<u32, Arc<ClosureTy>>) -> Ty {
    match t {
        Ty::Closure(c) => match finals.get(&c.expr) {
            Some(f) => Ty::Closure(f.clone()),
            None => Ty::Closure(Arc::new(c.map(&mut |x| finalize(x, finals)))),
        },
        t => t.map(&mut |x| finalize(x, finals)),
    }
}

/// A walk over a closure's body, finding the enclosing locals it uses and how.
struct Walk<'w, 'a> {
    cx: &'w Checker<'a>,
    closure: ExprId,
    parents: &'w HashMap<ExprId, Option<ExprId>>,
    kinds: &'w HashMap<ExprId, ClosureKind>,
    locals: BTreeMap<LocalId, CaptureMode>,
    /// The captured locals the body borrows somewhere, not only uses by value.
    borrowed: BTreeSet<LocalId>,
    visited: BTreeSet<ExprId>,
}

impl Walk<'_, '_> {
    /// Whether local `l` is declared outside the closure.
    fn outside(&self, l: LocalId) -> bool {
        let mut at = self.cx.body.locals[l].closure;
        while let Some(c) = at {
            if c == self.closure {
                return false;
            }
            at = self.parents.get(&c).copied().flatten();
        }
        true
    }

    /// Whether a value of `t` is copied, not moved, when used. A closure's captures are not
    /// known yet here, so one is taken as moved (`expr.closure.copy.1`).
    fn is_copy(&self, t: &Ty) -> bool {
        !t.any(&|x| matches!(x, Ty::Closure(_)))
            && crate::traits::Solver::new(self.cx.items, &self.cx.solver.env).is_copy(t)
    }

    fn capture(&mut self, l: LocalId, u: Use) {
        if !self.outside(l) {
            return;
        }
        let t = &self.cx.out.local_types[index(l)];
        let mode = match u {
            Use::Write => CaptureMode::Mut,
            Use::Read => CaptureMode::Shared,
            Use::Value if matches!(t, Ty::Ref(true, _)) => CaptureMode::Mut,
            Use::Value if self.is_copy(t) => CaptureMode::Shared,
            Use::Value => CaptureMode::Move,
        };
        if u != Use::Value {
            self.borrowed.insert(l);
        }
        let e = self.locals.entry(l).or_insert(mode);
        *e = (*e).max(mode);
    }

    fn stmt(&mut self, s: &Stmt) {
        match *s {
            Stmt::Let { init, else_, .. } => {
                if let Some(x) = init {
                    self.expr(x, Use::Value);
                }
                if let Some(x) = else_ {
                    self.expr(x, Use::Value);
                }
            }
            Stmt::Expr { expr, .. } => self.expr(expr, Use::Read),
            Stmt::Defer(x) | Stmt::ErrDefer(x) => self.expr(x, Use::Value),
        }
    }

    /// How a call of `callee` calls it, if it is a closure: the strongest way its type gives,
    /// and, for one reached through a borrow, whether that is a `&mut` borrow
    /// (`expr.closure.call.1`).
    fn called_as(&self, callee: ExprId) -> Option<(ClosureKind, Option<bool>)> {
        let (of, borrowed) = match &self.cx.out.expr_types[index(callee)] {
            Ty::Ref(mutable, to) => (&**to, Some(*mutable)),
            t => (t, None),
        };
        let described = match of {
            Ty::Opaque(o) => self.cx.opaque_fn(o),
            _ => None,
        };
        let of = match described.as_ref().unwrap_or(of) {
            Ty::Adt(b, _, xs) if Some(*b) == self.cx.items.lang(Lang::Box) => &xs[0],
            t => t,
        };
        let kind = match of {
            Ty::Closure(c) => (self.kinds.iter())
                .find(|(x, _)| index(**x) as u32 == c.expr)
                .map_or(ClosureKind::FnOnce, |(_, k)| *k),
            Ty::Dyn(tr, _) => self.cx.closure_trait(tr.trait_)?,
            // A closure parameter, as the strongest of its bounds lets it be called.
            t @ Ty::Param(..) => (self.cx.solver.env.iter())
                .filter(|p| p.ty == *t)
                .filter_map(|p| self.cx.closure_trait(p.trait_ref.trait_))
                .min()
                .unwrap_or(ClosureKind::FnMut),
            _ => return None,
        };
        Some((kind, borrowed))
    }

    fn expr(&mut self, e: ExprId, u: Use) {
        self.visited.insert(e);
        let kind = self.cx.body.exprs[e].kind.clone();
        match kind {
            ExprKind::Local(l) => self.capture(l, u),
            // The escape slot, written through a shared borrow, so the closure stays `Fn`
            // (`expr.escape.1`).
            ExprKind::Escape { value, slot } => {
                self.capture(slot, Use::Read);
                self.expr(value, Use::Value);
            }
            ExprKind::Ref { mutable, expr } => {
                self.expr(expr, if mutable { Use::Write } else { Use::Read });
            }
            ExprKind::Index { base, index: i } => {
                let ft = &self.cx.out.expr_types[index(e)];
                let inner = match u {
                    Use::Value if !self.is_copy(ft) => Use::Value,
                    Use::Write => Use::Write,
                    _ => Use::Read,
                };
                self.expr(base, inner);
                self.expr(i, Use::Value);
            }
            // A part of what it slices, which is borrowed: changed through, or read.
            ExprKind::Slice {
                base, start, end, ..
            } => {
                self.expr(
                    base,
                    if u == Use::Write {
                        Use::Write
                    } else {
                        Use::Read
                    },
                );
                for x in [start, end].into_iter().flatten() {
                    self.expr(x, Use::Value);
                }
            }
            ExprKind::Field { base, .. } => {
                let ft = &self.cx.out.expr_types[index(e)];
                // Through `Deref`, the base is borrowed (`expr.field.deref.1`).
                let through = self.cx.out.field_through.contains_key(&e);
                let inner = match u {
                    Use::Value if !through && !self.is_copy(ft) => Use::Value,
                    Use::Write => Use::Write,
                    _ => Use::Read,
                };
                // A `Copy` field read by value out of a local: the local is not borrowed for
                // longer than the read, so a copy of it serves (`expr.closure.capture.2`).
                if u == Use::Value
                    && inner == Use::Read
                    && !through
                    && let ExprKind::Local(l) = self.cx.body.exprs[base].kind
                {
                    self.visited.insert(base);
                    let was = self.borrowed.contains(&l);
                    self.capture(l, Use::Read);
                    if !was {
                        self.borrowed.remove(&l);
                    }
                } else {
                    self.expr(base, inner);
                }
            }
            ExprKind::Deref(x) => self.expr(
                x,
                if u == Use::Write {
                    Use::Write
                } else {
                    Use::Read
                },
            ),
            ExprKind::Assign { target, value, .. } => {
                self.expr(target, Use::Write);
                self.expr(value, Use::Value);
            }
            ExprKind::MethodCall { receiver, args, .. } => {
                let adjust = self.cx.out.adjust(e);
                let r = match adjust.autoref {
                    Some(true) => Use::Write,
                    Some(false) => Use::Read,
                    None if adjust.deref => Use::Read,
                    None => Use::Value,
                };
                self.expr(receiver, r);
                for a in args {
                    self.expr(a, Use::Value);
                }
            }
            ExprKind::Call { callee, args } => {
                // Calling a closure the body can name borrows it, or moves it, as its kind says.
                let u = match self.called_as(callee) {
                    Some((ClosureKind::FnMut, None | Some(true))) => Use::Write,
                    Some((ClosureKind::FnOnce, None)) => Use::Value,
                    // Through a borrow that does not let it be called so: reported where
                    // it is called.
                    _ => Use::Read,
                };
                self.expr(callee, u);
                for a in args {
                    self.expr(a, Use::Value);
                }
            }
            ExprKind::Block { stmts, tail, .. } => {
                for s in &stmts {
                    self.stmt(s);
                }
                if let Some(t) = tail {
                    self.expr(t, u);
                }
            }
            ExprKind::Select(arms) => {
                for a in arms {
                    self.expr(a.op, Use::Value);
                    self.expr(a.body, u);
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                self.expr(scrutinee, Use::Read);
                for a in arms {
                    if let Some(g) = a.guard {
                        self.expr(g, Use::Value);
                    }
                    self.expr(a.body, u);
                }
            }
            ExprKind::Let { init, .. } => self.expr(init, Use::Read),
            // A hole is written through `Display::fmt(&self, …)`: it is borrowed.
            ExprKind::Fmt(pieces) => {
                for p in pieces {
                    if let crate::hir::FmtPiece::Hole(h, spec) = p {
                        self.expr(h, Use::Read);
                        for x in [spec.width_arg, spec.precision_arg].into_iter().flatten() {
                            self.expr(x, Use::Read);
                        }
                    }
                }
            }
            ExprKind::Closure { body, .. } => self.expr(body, Use::Value),
            ExprKind::AnonImpl { methods, .. } => {
                for (_, c) in methods {
                    self.expr(c, Use::Value);
                }
            }
            ExprKind::With { handlers, body } => {
                for h in handlers {
                    self.expr(h.value, Use::Value);
                }
                self.expr(body, u);
            }
            ExprKind::Try { body, catch } => {
                self.expr(body, u);
                for a in catch.iter().flatten() {
                    if let Some(g) = a.guard {
                        self.expr(g, Use::Value);
                    }
                    self.expr(a.body, u);
                }
            }
            // A comparison borrows what it compares (`PartialEq::eq(&self, &other)`), as the
            // checker has it outside a closure.
            ExprKind::Compare { first, rest } => {
                self.expr(first, Use::Read);
                for (_, x) in rest {
                    self.expr(x, Use::Read);
                }
            }
            other => {
                for x in children(&other) {
                    self.expr(x, Use::Value);
                }
                // The note after a `?` (`err.trace.1`).
                if let Some(&n) = self.cx.body.notes.get(&e) {
                    self.expr(n, Use::Value);
                }
            }
        }
    }
}

/// The sub-expressions of an expression kind not handled on its own above, all used by value.
fn children(k: &ExprKind) -> Vec<ExprId> {
    match k {
        ExprKind::Tuple(xs) | ExprKind::Array(xs) => xs.clone(),
        ExprKind::RepeatN(x, n) => vec![*x, *n],
        ExprKind::Adt { fields, .. } => fields.iter().map(|&(_, x)| x).collect(),
        ExprKind::If { cond, then, else_ } => {
            let mut v = vec![*cond, *then];
            v.extend(*else_);
            v
        }
        ExprKind::Loop { body } => vec![*body],
        ExprKind::While { cond, body } => vec![*cond, *body],
        ExprKind::Break { value, .. } | ExprKind::Return(value) => value.iter().copied().collect(),
        ExprKind::Escape { value, .. } => vec![*value],
        ExprKind::Assert(x)
        | ExprKind::Question(x)
        | ExprKind::Pass(x)
        | ExprKind::Bang(x, _)
        | ExprKind::Fail(x)
        | ExprKind::Discard(x)
        | ExprKind::Repeat(x, _)
        | ExprKind::ConstBlock(x)
        | ExprKind::Unary(_, x) => vec![*x],
        ExprKind::Binary(_, a, b) | ExprKind::Logic(_, a, b) => vec![*a, *b],
        _ => Vec::new(),
    }
}
