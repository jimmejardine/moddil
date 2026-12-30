//! What a call may carry from one argument into another, or into its result, where the body
//! that makes the call does not see it in their types (`view.borrow.2`).
//!
//! A function keeps a value of a type it does not know (a type parameter, `Self`, an
//! associated type) only where its signature lets one go: in a place whose declared type
//! names that parameter, or one a bound ties to it. The body calling it may know more: that
//! the parameter is a borrow, or a closure that captured one, while the place it could be kept
//! in, or the result, is of a type the body does not know to hold a borrow. [`Carried`] says,
//! for one call, which parameters' values can reach which: by the declared types and the
//! bounds of the function called, with the type arguments the call gives it.

use moddil_sema::{Callee, ClosureTy, Container, ItemTree, Lang, Pred, Solver, Ty};

/// The type parameters of one call's function, and which of them a value of each can reach.
pub(super) struct Carried<'a> {
    items: &'a ItemTree,
    /// The function called: the impl's, where the call names a trait's method and the impl
    /// is known.
    func: u32,
    /// Its type arguments, as the body making the call has them.
    args: Vec<Ty>,
    /// `reach[p]`: the parameters a value of parameter `p` may be kept in a value of.
    reach: Vec<Vec<bool>>,
    /// The closure parameters whose closure gives nothing it captured back in a result of a
    /// type that holds no borrow.
    keeps_own: Vec<bool>,
    /// The closure parameters whose closure may keep what it is given, in what it captured.
    keeps_given: Vec<bool>,
}

impl<'a> Carried<'a> {
    /// For the call of `callee`. `gives` says whether a closure's result, of a type that
    /// holds no borrow as its body has it, may hold what the closure captured, and whether
    /// the closure may keep what it is given in what it captured. With `any`,
    /// an associated type the bounds name is taken to carry what its type does, whatever it
    /// is here: a value of a type that holds no borrow was found holding one.
    pub(super) fn of(
        items: &'a ItemTree,
        callee: &Callee,
        gives: &dyn Fn(&ClosureTy) -> (bool, bool),
        any: bool,
    ) -> Self {
        let declared = callee.func();
        let resolved = match (items.trait_of(declared), callee.args().first()) {
            (Some(_), Some(this)) if matches!(callee, Callee::Trait { .. }) => {
                items.impl_call(declared, this, callee.args())
            }
            _ => None,
        };
        let (func, args) = resolved.unwrap_or_else(|| (declared, callee.args().to_vec()));
        let sig = &items.fns[func as usize];
        let n = sig.generics.params.len().max(args.len());
        let mut cx = Carried {
            items,
            func,
            args,
            reach: (0..n).map(|p| (0..n).map(|q| p == q).collect()).collect(),
            keeps_own: vec![false; n],
            keeps_given: vec![false; n],
        };
        // A trait's method, its impl not known: the impl knows `Self` and the trait's
        // parameters, and may keep a value of one in a value of another.
        if let Container::Trait(t) = sig.container {
            let own = items.traits[t as usize].generics.params.len().min(n);
            for row in cx.reach.iter_mut().take(own) {
                for to in row.iter_mut().take(own) {
                    *to = true;
                }
            }
        }
        let outer: &[Pred] = match sig.container {
            Container::Impl(k) => &items.impls[k as usize].generics.preds,
            Container::Trait(t) => &items.traits[t as usize].generics.preds,
            Container::Free => &[],
        };
        let closure = |t: u32| {
            [Lang::Fn, Lang::FnMut, Lang::FnOnce]
                .into_iter()
                .any(|l| items.lang(l) == Some(t))
        };
        for p in sig.generics.preds.iter().chain(outer) {
            if closure(p.trait_ref.trait_) {
                // A closure may keep what it is given, where the bound gives it a value of
                // a type parameter: its body knows what that borrows. Its results come from
                // what it holds.
                let from = cx.params(&p.ty, true);
                let (gives, keeps) = match cx.given(&p.ty) {
                    Ty::Closure(c) => gives(&c),
                    _ => (true, true),
                };
                if keeps {
                    for &f in &from {
                        cx.keeps_given[f] = true;
                    }
                    for t in p.trait_ref.args.iter() {
                        for a in cx.params(t, true) {
                            for &f in &from {
                                cx.reach[a][f] = true;
                            }
                        }
                    }
                }
                if !gives {
                    for &f in &from {
                        cx.keeps_own[f] = true;
                    }
                    continue;
                }
                for (_, to) in &p.assoc {
                    for q in cx.params(to, true) {
                        for &f in &from {
                            cx.reach[f][q] = true;
                        }
                    }
                }
                continue;
            }
            // Another bound: its impl knows every type it names.
            let mut named = cx.params(&p.ty, any);
            for t in p.trait_ref.args.iter() {
                named.extend(cx.params(t, any));
            }
            for (_, t) in &p.assoc {
                named.extend(cx.params(t, any));
            }
            for &a in &named {
                for &b in &named {
                    cx.reach[a][b] = true;
                }
            }
        }
        // Each parameter reaches what those it reaches do.
        for k in 0..n {
            for a in 0..n {
                for b in 0..n {
                    if cx.reach[a][k] && cx.reach[k][b] {
                        cx.reach[a][b] = true;
                    }
                }
            }
        }
        cx
    }

    /// The function's declared type for parameter `i` of the call.
    pub(super) fn declared(&self, i: usize) -> Option<&'a Ty> {
        self.items.fns[self.func as usize]
            .params
            .get(i)
            .map(|p| &p.ty)
    }

    /// The function's declared result type.
    pub(super) fn result(&self) -> &'a Ty {
        &self.items.fns[self.func as usize].ret
    }

    /// `declared`, as the body making the call has it.
    fn given(&self, declared: &Ty) -> Ty {
        let t = declared.subst(&self.args);
        if t.any(&|x| matches!(x, Ty::Assoc(_))) {
            Solver::new(self.items, &[]).deep(&t)
        } else {
            t
        }
    }

    /// The type parameters `declared` names. Unless `all`, not those named only in an
    /// associated type that, here, holds no borrow: its values hold none the body knows of.
    fn params(&self, declared: &Ty, all: bool) -> Vec<usize> {
        let mut out = Vec::new();
        self.collect(declared, all, &mut out);
        out
    }

    fn collect(&self, t: &Ty, all: bool, out: &mut Vec<usize>) {
        match t {
            Ty::Param(i, _) => out.push(*i as usize),
            Ty::Assoc(_) if !all && !self.items.is_view(&self.given(t)) => {}
            _ => {
                // `Ty::any` visits each type inside this one; the types directly inside are
                // those `map` gives.
                let _ = t.map(&mut |x| {
                    self.collect(x, all, out);
                    x.clone()
                });
            }
        }
    }

    /// Whether a value given for a parameter declared `from` may hold a borrow the function
    /// can keep in a value of a type it does not know: `from` names a type parameter that is,
    /// here, a type that holds borrows, or, with `any`, one not known here.
    fn carriers(&self, from: &Ty, any: bool) -> Vec<usize> {
        let mut named = self.params(from, any);
        named.retain(|&p| {
            self.args
                .get(p)
                .is_some_and(|a| self.items.is_view(a) || (any && self.items.may_be_view(a)))
        });
        named
    }

    /// Whether what is given for a parameter declared `from` may be kept in a value of the
    /// declared type `to`: a type parameter `from` names, that is here a type that holds
    /// borrows (or, with `any`, one not known here), reaches one `to` names. `result` says
    /// `to` is the function's result, which a closure that keeps what it captures gives
    /// nothing to.
    pub(super) fn reaches(&self, from: &Ty, to: &Ty, any: bool, result: bool) -> bool {
        let to = self.params(to, true);
        self.carriers(from, any).into_iter().any(|p| {
            to.iter().any(|&q| {
                self.reach.get(p).is_some_and(|r| r.get(q) == Some(&true))
                    && !(result && p == q && self.keeps_own[p])
            })
        })
    }

    /// Whether the function can change a value of a type parameter `to` names through what
    /// it holds: a bound that is no closure's names the parameter, the parameter is a closure
    /// that may keep what it is given, or the function is a trait's method whose impl is not
    /// known. A function that asks nothing of a type only moves its values.
    pub(super) fn asks(&self, to: &Ty) -> bool {
        let sig = &self.items.fns[self.func as usize];
        if matches!(sig.container, Container::Trait(_)) {
            return true;
        }
        let outer: &[Pred] = match sig.container {
            Container::Impl(k) => &self.items.impls[k as usize].generics.preds,
            _ => &[],
        };
        let to = self.params(to, true);
        if to.iter().any(|&q| self.keeps_given.get(q) == Some(&true)) {
            return true;
        }
        let closure = |t: u32| {
            [Lang::Fn, Lang::FnMut, Lang::FnOnce]
                .into_iter()
                .any(|l| self.items.lang(l) == Some(t))
        };
        let asked =
            (sig.generics.preds.iter().chain(outer)).filter(|p| !closure(p.trait_ref.trait_));
        asked.into_iter().any(|p| {
            let mut named = self.params(&p.ty, true);
            for t in p.trait_ref.args.iter() {
                named.extend(self.params(t, true));
            }
            named.iter().any(|q| to.contains(q))
        })
    }
}
