//! What a signature permits (`view.borrow.3`): the one reading of a signature that both a call
//! of the function and the check of its body use.
//!
//! At a call the function is taken to do everything its signature permits; in a body only
//! what the signature permits is allowed. [`Permits`] is that: for each argument, whether the
//! result, the error and each other argument's place may come to hold the borrow passed for
//! it, or what it holds. It is made from declared types alone: [`Permits::of_fn`] for a
//! function (for an impl's method, from the trait's declaration, `view.borrow.5`),
//! [`Permits::of_closure`] for a closure's call (`view.borrow.6`). Nothing about a body, or
//! about the types a call gives, goes into one.

use moddil_sema::{Container, ItemTree, Lang, Pred, Seen, TraitRef, Ty};

/// What of an argument may be somewhere after a call.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) enum Flow {
    /// Nothing of it.
    No,
    /// What it holds: the borrows in the value given, or in the value the borrow passed
    /// points to.
    Held,
    /// That, and the borrow passed for it.
    Passed,
}

/// What a signature permits of its arguments (`view.borrow.3`).
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct Permits {
    /// What of each argument the result may hold.
    result: Vec<Flow>,
    /// What of each argument the error may hold.
    error: Vec<Flow>,
    /// `keeps[from][into]`: what of argument `from` the places argument `into` gives `&mut`
    /// access to may keep.
    keeps: Vec<Vec<Flow>>,
    /// Whether each parameter is declared a borrow: what it holds is then what the value it
    /// points to does.
    by_ref: Vec<bool>,
    /// What the result may hold of an argument after the declared ones: a handler.
    rest: Flow,
    /// For a function's: which of its type parameters reach which, and, of each parameter,
    /// the type parameters its declared type names and whether it holds a borrow as written.
    /// Node `reach.len() - 1` is the written borrows.
    reach: Vec<Vec<bool>>,
    named: Vec<(Vec<usize>, bool)>,
    /// Whether each parameter's declared type, or what the borrow it is points to, holds
    /// a borrow as written.
    inner: Vec<bool>,
    /// Which type parameters a bound names.
    asked: Vec<bool>,
    /// The type parameters the declared types of the result, the error and each parameter
    /// name; `None` for one declared to hold borrows as written, which holds any.
    sinks: Vec<Option<Vec<usize>>>,
    /// Of each parameter: that what it holds, or what it points to does, the function only
    /// moves ([`Permits::only_moves`]).
    moves: Vec<bool>,
    /// Of each parameter: that its declared type gives `&mut` access to a place that holds
    /// borrows, which keeps what the other arguments borrow.
    takes: Vec<bool>,
}

/// Where a call may put what an argument holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Sink {
    /// The result.
    Result,
    /// The error.
    Error,
    /// What a parameter gives `&mut` access to.
    Into(usize),
}

impl Permits {
    /// What of argument `i` the result may hold.
    pub(super) fn result(&self, i: usize) -> Flow {
        self.result.get(i).copied().unwrap_or(self.rest)
    }

    /// What of argument `i` the error may hold.
    pub(super) fn error(&self, i: usize) -> Flow {
        self.error.get(i).copied().unwrap_or(Flow::No)
    }

    /// What of argument `from` the places argument `into` reaches may keep.
    pub(super) fn keeps(&self, from: usize, into: usize) -> Flow {
        match self.keeps.get(from) {
            Some(row) => row.get(into).copied().unwrap_or(Flow::No),
            // A handler, given after the declared arguments: kept where a place is declared
            // to keep borrows, as any other argument is (`eff.capture.1`).
            None if self.takes.get(into) == Some(&true) => Flow::Passed,
            None => Flow::No,
        }
    }

    /// What of argument `from` a value of one of the function's type parameters `nodes`
    /// may come to hold, where the function's own types say (`view.borrow.4`); `None` where
    /// the signature is not a function's.
    pub(super) fn params_keep(&self, from: usize, nodes: &[usize]) -> Option<Flow> {
        let c = self.reach.len().checked_sub(1)?;
        let (named, written) = self.named.get(from)?;
        let reaches = |a: usize| nodes.iter().any(|&b| self.reach[a].get(b) == Some(&true));
        Some(if *written && reaches(c) {
            Flow::Passed
        } else if named.iter().copied().any(reaches) {
            Flow::Held
        } else {
            Flow::No
        })
    }

    /// Whether what a value of one of the function's type parameters `of` holds, in the
    /// argument `from`, may be carried to `sink`: the parameter's declared type names one
    /// of them that reaches a type parameter the sink's declared type names
    /// (`view.borrow.4`). With `made`, the argument may hold it in a type a bound made of
    /// such a value, which holds borrows as written. `nodes` are the sink's type parameters,
    /// where the caller knows them better.
    pub(super) fn carries(
        &self,
        of: &[usize],
        made: bool,
        from: usize,
        sink: Sink,
        nodes: Option<&[usize]>,
    ) -> bool {
        let Some(c) = self.reach.len().checked_sub(1) else {
            return true;
        };
        let Some((named, _)) = self.named.get(from) else {
            return true;
        };
        let mut src: Vec<usize> = (named.iter().copied()).filter(|q| of.contains(q)).collect();
        if made && self.inner.get(from) == Some(&true) {
            src.push(c);
        }
        let k = match sink {
            Sink::Result => 0,
            Sink::Error => 1,
            Sink::Into(j) => j + 2,
        };
        let declared = self.sinks.get(k).cloned().flatten();
        let into = match (nodes, &declared) {
            (Some(n), _) => n,
            (None, Some(n)) => n.as_slice(),
            (None, None) => return !src.is_empty(),
        };
        (src.iter()).any(|&q| into.iter().any(|&s| self.reach[q].get(s) == Some(&true)))
    }

    /// Whether the function can change a value of one of its type parameters `nodes`
    /// through what the value holds: a bound names one. A function that asks nothing of a
    /// type only moves its values.
    pub(super) fn asks(&self, nodes: &[usize]) -> bool {
        nodes.iter().any(|&q| self.asked.get(q) != Some(&false))
    }

    /// Whether the function only moves what argument `i` holds, or what it points to does:
    /// its declared type holds borrows only in values of type parameters of which the
    /// signature asks nothing, so that it puts no borrow in what one of them holds
    /// (`view.borrow.4`).
    pub(super) fn only_moves(&self, i: usize) -> bool {
        self.moves.get(i).copied().unwrap_or(false)
    }

    /// Whether parameter `i` is declared a borrow.
    pub(super) fn by_ref(&self, i: usize) -> bool {
        self.by_ref.get(i).copied().unwrap_or(false)
    }

    /// The number of declared parameters.
    pub(super) fn len(&self) -> usize {
        self.by_ref.len()
    }

    /// What the signature of function `func` permits: of the trait's declaration, for an
    /// impl's method.
    pub(super) fn of_fn(items: &ItemTree, func: u32) -> Permits {
        match super::trait_method(items, func) {
            // Its type parameters are the trait's, not those the method is called with.
            Some(t) => {
                let p = Permits::of_decl(items, t);
                Permits {
                    reach: Vec::new(),
                    named: Vec::new(),
                    inner: Vec::new(),
                    asked: Vec::new(),
                    sinks: Vec::new(),
                    moves: Vec::new(),
                    takes: p.takes.clone(),
                    ..p
                }
            }
            None => Permits::of_decl(items, func),
        }
    }

    /// What the signature of function `func` permits, as it is declared: for an impl's
    /// method, its own, which bounds what it can do with values of its type parameters
    /// (`view.borrow.4`), though its callers see the trait's.
    pub(super) fn of_decl(items: &ItemTree, func: u32) -> Permits {
        let sig = &items.fns[func as usize];
        let params: Vec<&Ty> = sig.params.iter().map(|p| &p.ty).collect();
        let g = Reach::of(items, func);
        let view = |t: &Ty| items.is_view(t) || matches!(t, Ty::Opaque(_));
        // An `impl Trait` result hides what it is made of: any type parameter's value.
        let all: Vec<usize> = (0..g.n).collect();
        let into = |t: &Ty| match t {
            Ty::Opaque(_) => all.clone(),
            t => g.named(t),
        };
        let lends = view(&sig.ret) || sig.ret_lends;
        let (ret, fails) = (into(&sig.ret), into(&sig.fails));
        let result = (params.iter().enumerate())
            .map(|(i, p)| {
                if lends && sig.ret_from.contains(&(i as u32)) {
                    Flow::Passed
                } else if lends && !sig.ret_from.is_empty() && matches!(sig.ret, Ty::Ref(..)) {
                    // A borrow of what those arguments reach: what it points to holds
                    // what another argument does only where they came to hold it.
                    Flow::No
                } else {
                    g.flow(p, &ret)
                }
            })
            .collect();
        // An error declared a view borrows as a result with no `from` does; and, no clause
        // saying which, it may hold what any argument of a type not known holds.
        let error = (params.iter())
            .map(|p| {
                if view(&sig.fails) && view(p) {
                    Flow::Passed
                } else if view(&sig.fails) && !g.named(p).is_empty() {
                    Flow::Held
                } else {
                    g.flow(p, &fails)
                }
            })
            .collect();
        let keeps = (params.iter().enumerate())
            .map(|(i, from)| {
                (params.iter().enumerate())
                    .map(|(j, into)| g.keeps(i == j, from, into))
                    .collect()
            })
            .collect();
        Permits {
            result,
            error,
            keeps,
            by_ref: params.iter().map(|p| matches!(p, Ty::Ref(..))).collect(),
            rest: if view(&sig.ret) {
                Flow::Passed
            } else {
                Flow::No
            },
            named: (params.iter())
                .map(|p| (g.named(p), g.written(p)))
                .collect(),
            asked: g.asked.clone(),
            takes: (params.iter())
                .map(|p| {
                    let seen = items.seen_as(p);
                    seen.keeps_passed || seen.keeps_held
                })
                .collect(),
            moves: (params.iter())
                .map(|p| {
                    let held = match p {
                        Ty::Ref(_, to) => to,
                        other => *other,
                    };
                    let mut own = Vec::new();
                    param_tys(held, &mut own);
                    !items.is_view(held)
                        && !items.may_be_view_but(held, &own)
                        && !g.named(held).iter().any(|&q| g.asked[q])
                })
                .collect(),
            inner: (params.iter())
                .map(|p| match p {
                    Ty::Ref(_, to) => g.written(to),
                    other => g.written(other),
                })
                .collect(),
            sinks: [
                (!(lends && !sig.ret_from.is_empty())).then(|| ret.clone()),
                (!view(&sig.fails)).then(|| fails.clone()),
            ]
            .into_iter()
            .chain(params.iter().map(|p| {
                let seen = items.seen_as(p);
                (!seen.keeps_passed && !seen.keeps_held).then(|| g.named(p))
            }))
            .collect(),
            reach: g.reach,
        }
    }

    /// Which of the type parameters of function `func` reach which, by its own signature
    /// (`view.borrow.4`): `[a][b]` says a value of parameter `a` may be made into, or put
    /// in, a value of parameter `b`; the last is the borrows as written. And the types
    /// whose borrows those are, where the bounds say.
    pub(super) fn reach_of(items: &ItemTree, func: u32) -> (Vec<Vec<bool>>, Option<Vec<Ty>>) {
        let g = Reach::of(items, func);
        (g.reach, g.lent)
    }

    /// What a closure's call permits (`view.borrow.6`): argument 0 is the closure, holding
    /// what it captured, and the others are as `seen` says the bound declares them. `shared`
    /// says the call has shared access to the closure (`Fn`): it keeps nothing in it;
    /// `borrowed`, that the closure is passed by borrow, not moved into the call.
    pub(super) fn of_closure(seen: &[Seen], shared: bool, borrowed: bool) -> Permits {
        let n = seen.len() + 1;
        // What the closure may keep of an argument: what a type parameter's value holds,
        // not what the bound declares a borrow, or a holder of borrows.
        let given = |s: &Seen| match (s.passed, s.held) {
            _ if s.alone => Flow::No,
            (false, false) => Flow::Passed,
            (true, false) => Flow::Held,
            _ => Flow::No,
        };
        let mut keeps = vec![vec![Flow::No; n]; n];
        for (a, row) in keeps.iter_mut().enumerate() {
            for (b, to) in row.iter_mut().enumerate() {
                *to = match (a, b) {
                    (a, b) if a == b && a > 0 && seen[a - 1].alone => Flow::No,
                    (a, b) if a == b => Flow::Held,
                    // What it captured, into what an argument reaches.
                    (0, _) => Flow::Held,
                    (a, 0) if shared => {
                        let _ = a;
                        Flow::No
                    }
                    (a, 0) => given(&seen[a - 1]),
                    (a, b) if seen[b - 1].keeps_passed || seen[b - 1].keeps_held => {
                        let _ = a;
                        Flow::Passed
                    }
                    (a, _) => given(&seen[a - 1]),
                };
            }
        }
        // The result: what it captured, and all it is given or lent. The error: what it
        // captured and is given, not what it is lent.
        let result = (0..n)
            .map(|i| match i {
                0 => Flow::Held,
                // A scope's handle is lent for the call alone (`task.scope.2`).
                i if seen[i - 1].alone => Flow::No,
                _ => Flow::Passed,
            })
            .collect();
        let error = (0..n)
            .map(|i| match i {
                0 => Flow::Held,
                i => given(&seen[i - 1]),
            })
            .collect();
        Permits {
            result,
            error,
            keeps,
            by_ref: (0..n)
                .map(|i| if i == 0 { borrowed } else { seen[i - 1].passed })
                .collect(),
            rest: Flow::No,
            reach: Vec::new(),
            named: Vec::new(),
            inner: Vec::new(),
            asked: Vec::new(),
            sinks: Vec::new(),
            moves: Vec::new(),
            takes: Vec::new(),
        }
    }

    /// The strictest reading of a closure's own parameters, for one written for no bound
    /// (`view.borrow.6`): everything it is given is lent, and kept only where a parameter's
    /// own type says so.
    pub(super) fn strictest(items: &ItemTree, params: &[Ty]) -> Vec<Seen> {
        (params.iter())
            .map(|t| Seen {
                passed: true,
                held: true,
                ..items.seen_as(t)
            })
            .collect()
    }
}

/// The type parameters `t` names, as types.
fn param_tys(t: &Ty, out: &mut Vec<Ty>) {
    if let Ty::Param(..) = t {
        out.push(t.clone());
        return;
    }
    let _ = t.map(&mut |x| {
        param_tys(x, out);
        x.clone()
    });
}

/// Whether `t` names one of the first `own` type parameters, other than in an associated
/// type, which is a type of its own.
fn made_of(t: &Ty, own: usize) -> bool {
    match t {
        Ty::Param(i, _) => (*i as usize) < own,
        Ty::Assoc(_) => false,
        _ => {
            let mut found = false;
            let _ = t.map(&mut |x| {
                found = found || made_of(x, own);
                x.clone()
            });
            found
        }
    }
}

/// Which declared types reach which (`view.borrow.4`): the type parameters of one signature,
/// and one more node, the borrows the signature writes out (what its lent parameters are and
/// hold).
struct Reach<'a> {
    items: &'a ItemTree,
    /// The number of type parameters; node `n` is the written borrows.
    n: usize,
    reach: Vec<Vec<bool>>,
    /// Which type parameters a bound, a `dyn` type or a function pointer names.
    asked: Vec<bool>,
    /// The types whose borrows a bound lends, or makes a type of: what the written borrows
    /// that reach a type parameter are of. `None` where a bound does not say.
    lent: Option<Vec<Ty>>,
}

impl<'a> Reach<'a> {
    /// Of the signature of function `func`, as it is declared.
    fn of(items: &'a ItemTree, func: u32) -> Self {
        let sig = &items.fns[func as usize];
        let params: Vec<&Ty> = sig.params.iter().map(|p| &p.ty).collect();
        let mut g = Reach::new(items, sig.generics.params.len());
        let outer: &[Pred] = match sig.container {
            Container::Impl(k) => &items.impls[k as usize].generics.preds,
            Container::Trait(t) => {
                // The impl knows `Self` and the trait's parameters, and the types its
                // supertraits name.
                let of = &items.traits[t as usize];
                let own = of.generics.params.len();
                g.tie(&(0..own.min(g.n)).collect::<Vec<_>>());
                for s in &of.supertraits {
                    g.trait_bound(&Ty::Param(0, "Self".into()), s, &[], 0);
                }
                &of.generics.preds
            }
            Container::Free => &[],
        };
        let preds: Vec<&Pred> = sig.generics.preds.iter().chain(outer).collect();
        for p in &preds {
            let shared = preds
                .iter()
                .any(|q| q.ty == p.ty && g.is_closure(q.trait_ref.trait_) == Some(Lang::Fn));
            g.bound(p, shared);
        }
        for t in params.iter().copied().chain([&sig.ret, &sig.fails]) {
            g.named_in(t);
        }
        g.close();
        g
    }

    fn new(items: &'a ItemTree, n: usize) -> Self {
        Reach {
            items,
            n,
            reach: (0..=n).map(|p| (0..=n).map(|q| p == q).collect()).collect(),
            asked: vec![false; n + 1],
            lent: Some(Vec::new()),
        }
    }

    /// A bound lends a value of type `t`, or makes a type of one: a borrow as written.
    fn lends(&mut self, t: &Ty) {
        let plain = |to: &Ty| {
            !self.items.is_view(to) && !to.any(&|x: &Ty| matches!(x, Ty::Dyn(..) | Ty::Infer(_)))
        };
        match (&mut self.lent, t) {
            (Some(lent), Ty::Ref(_, to)) if plain(to) => lent.push((**to).clone()),
            _ => self.lent = None,
        }
    }

    /// Each of `nodes` reaches each other.
    fn tie(&mut self, nodes: &[usize]) {
        for &a in nodes {
            for &b in nodes {
                self.reach[a][b] = true;
            }
        }
    }

    fn is_closure(&self, t: u32) -> Option<Lang> {
        [Lang::Fn, Lang::FnMut, Lang::FnOnce]
            .into_iter()
            .find(|&l| self.items.lang(l) == Some(t))
    }

    /// The type parameters `t` names.
    fn named(&self, t: &Ty) -> Vec<usize> {
        let mut out = Vec::new();
        self.collect(t, &mut out);
        out
    }

    fn collect(&self, t: &Ty, out: &mut Vec<usize>) {
        if let Ty::Param(i, _) = t {
            if (*i as usize) < self.n {
                out.push(*i as usize);
            }
            return;
        }
        // The types directly inside this one are those `map` gives.
        let _ = t.map(&mut |x| {
            self.collect(x, out);
            x.clone()
        });
    }

    /// Whether `t` holds a borrow as it is written.
    fn written(&self, t: &Ty) -> bool {
        self.items.is_view(t)
    }

    /// One bound of the signature; `shared` says a bound on the same type is `Fn`, whose
    /// call has shared access to the closure.
    fn bound(&mut self, p: &Pred, shared: bool) {
        let Some(_) = self.is_closure(p.trait_ref.trait_) else {
            let assoc: Vec<&Ty> = p.assoc.iter().map(|(_, t)| t).collect();
            self.trait_bound(&p.ty, &p.trait_ref, &assoc, 0);
            return;
        };
        // A closure bound (`view.borrow.6`): what its arguments name reaches the closure
        // (unless the call has only shared access), its result and its error, and each
        // other; the closure reaches them.
        let of = self.named(&p.ty);
        for &f in &of {
            self.asked[f] = true;
        }
        let args: Vec<&Ty> = match p.trait_ref.args.first() {
            Some(Ty::Tuple(ts)) => ts.iter().collect(),
            _ => Vec::new(),
        };
        let mut given = Vec::new();
        for a in &args {
            given.extend(self.named(a));
        }
        // Its result, and its error; what it is lent may be in its result alone.
        let mut out = Vec::new();
        let mut result = Vec::new();
        for (i, t) in &p.assoc {
            out.extend(self.named(t));
            if *i == 0 {
                result.extend(self.named(t));
            }
        }
        self.tie(&given);
        for &g in &given {
            self.asked[g] = true;
            for &f in &of {
                self.reach[f][g] = true;
                if !shared {
                    self.reach[g][f] = true;
                }
            }
        }
        for &o in &out {
            for &f in given.iter().chain(&of) {
                self.reach[f][o] = true;
            }
        }
        // What the closure is lent may be in its result: what the function was lent.
        // A scope's handle is not: it is lent for the call alone (`task.scope.2`).
        for a in args {
            if self.written(a) && !self.items.scope_handle(a) {
                self.lends(a);
                for &o in &result {
                    self.reach[self.n][o] = true;
                }
            }
        }
    }

    /// A bound that is no closure's, or a `dyn` type: its impl knows every type it names.
    fn trait_bound(&mut self, of: &Ty, trait_ref: &TraitRef, assoc: &[&Ty], depth: u32) {
        let mut named = self.named(of);
        let mut written = false;
        for t in trait_ref.args.iter().chain(assoc.iter().copied()) {
            named.extend(self.named(t));
            if self.written(t) {
                written = true;
                self.lends(t);
            }
        }
        // A method whose result holds what a parameter declared a borrow lends, by its
        // `from` (`item.fn.ret-borrow.2`), makes a value of the types its result names of
        // a borrow as written.
        let own = 1 + trait_ref.args.len();
        for &m in &self.items.traits[trait_ref.trait_ as usize].methods {
            let sig = &self.items.fns[m as usize];
            if !sig.ret_lends {
                continue;
            }
            let from: Vec<&Ty> = (sig.ret_from.iter())
                .filter_map(|&i| sig.params.get(i as usize).map(|p| &p.ty))
                .filter(|t| self.written(t))
                .collect();
            let made = made_of(&sig.ret, own);
            if from.is_empty() || !made {
                continue;
            }
            written = true;
            for t in from {
                if t.any(&|x: &Ty| matches!(x, Ty::Param(..))) {
                    self.lent = None;
                } else {
                    self.lends(t);
                }
            }
        }
        if written {
            named.push(self.n);
        }
        self.tie(&named);
        for &q in &named {
            self.asked[q] = true;
        }
        if depth > 8 {
            return;
        }
        // Its supertraits, with the bound's types for the trait's parameters.
        let mut args = vec![of.clone()];
        args.extend(trait_ref.args.iter().cloned());
        let supers = &self.items.traits[trait_ref.trait_ as usize].supertraits;
        for s in supers {
            let s = s.subst(&args);
            self.trait_bound(of, &s, &[], depth + 1);
        }
    }

    /// The `dyn` types and function pointers `t` names: each is a bound on what it names.
    fn named_in(&mut self, t: &Ty) {
        match t {
            Ty::Dyn(tr, assoc) => {
                let assoc: Vec<&Ty> = assoc.iter().map(|(_, t)| t).collect();
                self.trait_bound(&Ty::Unit, tr, &assoc, 0);
            }
            Ty::FnPtr(..) => {
                let mut named = self.named(t);
                if self.written(t) {
                    named.push(self.n);
                    self.lent = None;
                }
                self.tie(&named);
                for &q in &named {
                    self.asked[q] = true;
                }
            }
            _ => {}
        }
        let _ = t.map(&mut |x| {
            self.named_in(x);
            x.clone()
        });
    }

    /// Reaching composes.
    fn close(&mut self) {
        let n = self.n + 1;
        for k in 0..n {
            for a in 0..n {
                for b in 0..n {
                    if self.reach[a][k] && self.reach[k][b] {
                        self.reach[a][b] = true;
                    }
                }
            }
        }
    }

    /// What of an argument declared `from` a value of a type naming `into` may hold: what it
    /// holds, where a type parameter it names reaches one of `into`; the borrow passed too,
    /// where it is lent and the written borrows reach one.
    fn flow(&self, from: &Ty, into: &[usize]) -> Flow {
        let reaches = |a: usize| into.iter().any(|&b| self.reach[a][b]);
        if self.written(from) && reaches(self.n) {
            Flow::Passed
        } else if self.named(from).into_iter().any(reaches) {
            Flow::Held
        } else {
            Flow::No
        }
    }

    /// What of an argument declared `from` the places an argument declared `into` gives
    /// `&mut` access to may keep; `same` says they are one argument, whose own borrow is
    /// never kept in what it reaches.
    fn keeps(&self, same: bool, from: &Ty, into: &Ty) -> Flow {
        // A scope's handle holds what its tasks borrow, each apart from the others: nothing
        // takes a borrow out of it but a task's result (`task.scope.2`).
        if same && self.items.scope_handle(into) {
            return Flow::No;
        }
        if same {
            return Flow::Held;
        }
        let seen = self.items.seen_as(into);
        if seen.keeps_passed || seen.keeps_held {
            return Flow::Passed;
        }
        self.flow(from, &self.named(into))
    }
}

#[cfg(test)]
mod tests {
    use moddil_sema::{Database, Program};

    use super::*;

    /// A row: a signature, and what it permits. `result` and `error` are for each parameter;
    /// `keeps` is each `(from, into, flow)` asked.
    struct Row {
        text: &'static str,
        name: &'static str,
        result: &'static [Flow],
        error: &'static [Flow],
        keeps: &'static [(usize, usize, Flow)],
    }

    const TRAITS: &str = "struct Node { v: int }\n\
        view Collect { out: Vec<&Node> }\n\
        trait Sink<T> { fn put(&mut self, x: T); }\n\
        trait Visitor { fn visit(&mut self, n: &Node); }\n\
        trait Taker<N> { fn take(&mut self, n: N); }\n\
        trait Plain { fn plain(s: &str) -> Self; }\n\
        trait Tied { fn tied(s: &str) -> Self from s; fn too(s: &str) -> Self; }\n\
        trait Step { type Item; fn step(&mut self) -> Option<Self::Item>; }\n\
        trait Lend { type Item; fn lend(&mut self) -> Option<Self::Item> from self; }\n\
        impl Visitor for Collect { fn visit(&mut self, n: &Node) {} }\n\
        impl Taker<&Node> for Collect { fn take(&mut self, n: &Node) {} }\n";

    use Flow::{Held, No, Passed};

    /// The one function from signatures to permissions (`view.borrow.3` to `view.borrow.6`),
    /// for each form of signature: what a result and an error may hold of each argument, and
    /// what a place one argument reaches may keep of another.
    const ROWS: &[Row] = &[
        // A result declared a borrow holds the borrow passed; one that is not holds none.
        Row {
            text: "fn f(x: &Vec<int>) -> &int { &x[0] }",
            name: "f",
            result: &[Passed],
            error: &[No],
            keeps: &[],
        },
        Row {
            text: "fn f(x: &Vec<int>) -> int { x[0] }",
            name: "f",
            result: &[No],
            error: &[No],
            keeps: &[],
        },
        Row {
            text: "fn f(x: &Vec<int>) -> Vec<int> { [] }",
            name: "f",
            result: &[No],
            error: &[No],
            keeps: &[],
        },
        // `from` names the parameters a result borrows.
        Row {
            text: "fn f(x: &Vec<int>, y: &Vec<int>) -> &int from x { &x[0] }",
            name: "f",
            result: &[Passed, No],
            error: &[No, No],
            keeps: &[],
        },
        // A type parameter's value carries what it holds, never the borrow passed.
        Row {
            text: "fn f<T>(xs: &mut Vec<T>) -> Option<T> { xs.pop() }",
            name: "f",
            result: &[Held],
            error: &[No],
            keeps: &[],
        },
        Row {
            text: "fn f<T>(x: T) -> T { x }",
            name: "f",
            result: &[Held],
            error: &[No],
            keeps: &[],
        },
        // An error is as a result with no `from`.
        Row {
            text: "fn f<E>(e: E) with fail(E) { fail(e) }",
            name: "f",
            result: &[No],
            error: &[Held],
            keeps: &[],
        },
        // A place keeps what its declared type says, of another argument.
        Row {
            text: "fn f(slot: &mut Option<&Vec<int>>, x: &Vec<int>) {}",
            name: "f",
            result: &[No, No],
            error: &[No, No],
            keeps: &[(1, 0, Passed), (0, 1, No)],
        },
        Row {
            text: "fn f<T>(slot: &mut Option<T>, v: T) {}",
            name: "f",
            result: &[No, No],
            error: &[No, No],
            keeps: &[(1, 0, Held)],
        },
        Row {
            text: "fn f<T>(slot: &mut Option<T>, x: &Vec<int>) {}",
            name: "f",
            result: &[No, No],
            error: &[No, No],
            keeps: &[(1, 0, No)],
        },
        Row {
            text: "fn f(slot: &mut Option<int>, x: &Vec<int>) {}",
            name: "f",
            result: &[No, No],
            error: &[No, No],
            keeps: &[(1, 0, No)],
        },
        // Type parameters no bound relates do not reach each other.
        Row {
            text: "fn f<T, U>(a: &mut T, b: U) {}",
            name: "f",
            result: &[No, No],
            error: &[No, No],
            keeps: &[(1, 0, No)],
        },
        // A bound relates them; one that names a borrow's type takes lent borrows too.
        Row {
            text: "fn f<T, S: Sink<T>>(s: &mut S, x: T) {}",
            name: "f",
            result: &[No, No],
            error: &[No, No],
            keeps: &[(1, 0, Held)],
        },
        Row {
            text: "fn f<S: Sink<&Vec<int>>>(s: &mut S, x: &Vec<int>) {}",
            name: "f",
            result: &[No, No],
            error: &[No, No],
            keeps: &[(1, 0, Passed)],
        },
        Row {
            text: "fn f<S: Sink<int>>(s: &mut S, x: &Vec<int>) {}",
            name: "f",
            result: &[No, No],
            error: &[No, No],
            keeps: &[(1, 0, No)],
        },
        // A closure bound: what it is given reaches its result, and so the place that takes it.
        Row {
            text: "fn f<T, U, F: Fn(U) -> T>(slot: &mut Option<T>, x: U, f: F) {}",
            name: "f",
            result: &[No, No, No],
            error: &[No, No, No],
            keeps: &[(1, 0, Held), (2, 0, Held)],
        },
        Row {
            text: "fn f<T, U, F: Fn(&T) -> U>(xs: &Vec<T>, f: F) -> Vec<U> { [] }",
            name: "f",
            result: &[Passed, Held],
            error: &[No, No],
            keeps: &[],
        },
        // (That `R: Owned` holds none of it is its type's to say, where the result is put.)
        Row {
            text: "fn f<R: Owned, F: Fn(&Vec<int>) -> R>(x: &Vec<int>, f: F) -> R { f(x) }",
            name: "f",
            result: &[Passed, Held],
            error: &[No, No],
            keeps: &[],
        },
        // A trait's declaration is the signature of each impl's method.
        Row {
            text: "",
            name: "visit",
            result: &[No, No],
            error: &[No, No],
            keeps: &[(1, 0, No)],
        },
        Row {
            text: "",
            name: "take",
            result: &[No, No],
            error: &[No, No],
            keeps: &[(1, 0, Held)],
        },
        Row {
            text: "",
            name: "plain",
            result: &[No],
            error: &[No],
            keeps: &[],
        },
        Row {
            text: "",
            name: "tied",
            result: &[Passed],
            error: &[No],
            keeps: &[],
        },
        // What one method of a trait makes `Self` of, another can, by calling it.
        Row {
            text: "",
            name: "too",
            result: &[Passed],
            error: &[No],
            keeps: &[],
        },
        Row {
            text: "",
            name: "step",
            result: &[Held],
            error: &[No],
            keeps: &[],
        },
        Row {
            text: "",
            name: "lend",
            result: &[Passed],
            error: &[No],
            keeps: &[],
        },
    ];

    #[test]
    fn a_signature_permits_what_the_rules_say() {
        let mut wrong = Vec::new();
        for row in ROWS {
            let db = Database::default();
            let text = format!("{TRAITS}{}\n", row.text);
            let program = Program::single(&db, "t.moddil".to_string(), text);
            let items = moddil_sema::item_tree(&db, program);
            // The last function of the name: an impl's method, after its trait's.
            let f = (items.fns.iter())
                .rposition(|f| f.name == row.name && f.src.is_file())
                .unwrap_or_else(|| panic!("no `{}`", row.name)) as u32;
            let permits = Permits::of_fn(items, f);
            let n = row.result.len();
            let result: Vec<Flow> = (0..n).map(|i| permits.result(i)).collect();
            let error: Vec<Flow> = (0..n).map(|i| permits.error(i)).collect();
            let keeps: Vec<(usize, usize, Flow)> = (row.keeps.iter())
                .map(|&(from, into, _)| (from, into, permits.keeps(from, into)))
                .collect();
            if result != row.result || error != row.error || keeps != row.keeps {
                wrong.push(format!(
                    "`{}` {}: result {result:?}, error {error:?}, keeps {keeps:?}",
                    row.name, row.text
                ));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }
}
