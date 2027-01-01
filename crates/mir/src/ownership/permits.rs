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
    /// Of each parameter declared a `&mut` borrow: that the function cannot change a place
    /// through what the value it points to holds, only the value itself.
    outer: Vec<bool>,
    /// What the result may hold of an argument after the declared ones: a handler.
    rest: Flow,
    /// Of each parameter: that its declared type gives `&mut` access to a place that holds
    /// borrows, which keeps what the other arguments borrow.
    takes: Vec<bool>,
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

    /// Whether parameter `i` is declared a borrow.
    pub(super) fn by_ref(&self, i: usize) -> bool {
        self.by_ref.get(i).copied().unwrap_or(false)
    }

    /// Whether, through argument `i`, the function changes only the place the borrow it is
    /// declared points to, and none that what is there holds a borrow of: a `&mut Vec<T>`
    /// of a `T` with no bound, whose values it can only move (`view.borrow.4`).
    pub(super) fn outer(&self, i: usize) -> bool {
        self.outer.get(i).copied().unwrap_or(false)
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
            Some(t) => Permits::of_decl(items, t),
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
        let into = |t: &Ty| g.named(t);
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
                } else if lends && !sig.ret_from.is_empty() {
                    // The clause names each argument whose borrows, as written, the
                    // result holds (`view.borrow.5`): of another it holds only a value of
                    // a type parameter's type, moved into it.
                    g.moved(p, &ret)
                } else if !lends && items.owns_dyn(&sig.ret) {
                    // A new `dyn` value may be made of anything: of a borrow the function
                    // was lent too, where no `from` clause says which.
                    g.fresh(p)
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
                } else if items.owns_dyn(&sig.fails) {
                    g.fresh(p)
                } else if matches!(p, Ty::Ref(..)) {
                    // No clause says an error holds a borrow the function was lent: one
                    // that is no view holds none, only what the value lent holds.
                    g.flow(p, &fails).min(Flow::Held)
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
            outer: (params.iter())
                .map(|p| match p {
                    Ty::Ref(true, to) => !g.changes(to) && !items.may_take_borrow(to),
                    _ => false,
                })
                .collect(),
            rest: if view(&sig.ret) {
                Flow::Passed
            } else {
                Flow::No
            },
            takes: (params.iter())
                .map(|p| {
                    let seen = items.seen_as(p);
                    seen.keeps_passed || seen.keeps_held
                })
                .collect(),
        }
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
            outer: Vec::new(),
            rest: Flow::No,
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

/// Which declared types reach which (`view.borrow.4`). The nodes are the type parameters of
/// one signature, and two more: the borrows the signature writes out (what its lent
/// parameters are, and what its declared views hold), and the values whose type no
/// signature shows (`dyn Trait`, `impl Trait`), which may hold any borrow.
///
/// `reach[a][b]` says what a value of node `a` holds may come to be held by a value of node
/// `b`. With no bound, nothing a function is given of one type parameter's type becomes a
/// value of another's: it can only move such values. Everything else is taken to reach:
/// a bound ties every type it names, since its impl knows them all; any value may be made
/// a `dyn` value; and what a trait's declaration lets its methods do with a borrow as
/// written, each bound on that trait lets the function do.
pub(super) struct Reach<'a> {
    items: &'a ItemTree,
    /// The number of type parameters; node `n` is the written borrows, node `n + 1` the
    /// values of a type no signature shows.
    n: usize,
    reach: Vec<Vec<bool>>,
    /// The traits whose declarations are being read, or were: one met again adds nothing.
    read: Vec<(u32, Vec<usize>)>,
    /// The types whose borrows the bounds make a type parameter's value of: what a closure
    /// bound lends its closure (`F: Fn(&T) -> U` makes a `U` of a borrow of a `T`, and of
    /// no other borrow). `None` where a bound does not say which: any borrow.
    lent: Option<Vec<Ty>>,
    /// Of each type parameter: that a bound other than a closure's is on it, whose methods
    /// may give a borrow of another type out of a borrow of its value.
    bounded: Vec<bool>,
    /// Of each type parameter: that a closure bound is on it, so that the function can
    /// call a value of it, or that a closure bound gives the closure a value of it.
    called: Vec<bool>,
}

impl<'a> Reach<'a> {
    /// Of the signature of function `func`, as it is declared.
    pub(super) fn of(items: &'a ItemTree, func: u32) -> Self {
        let sig = &items.fns[func as usize];
        let params: Vec<&Ty> = sig.params.iter().map(|p| &p.ty).collect();
        let mut g = Reach::new(items, sig.generics.params.len());
        let outer: &[Pred] = match sig.container {
            Container::Impl(k) => &items.impls[k as usize].generics.preds,
            Container::Trait(t) => {
                // The impl knows `Self` and the trait's parameters, and what the trait's
                // declaration says of them: its supertraits, its associated types' bounds
                // and its other methods.
                let of = &items.traits[t as usize];
                let own = of.generics.params.len().min(g.n);
                let args: Vec<Ty> = (of.generics.params.iter().enumerate())
                    .take(own)
                    .map(|(i, p)| Ty::Param(i as u32, p.name.as_str().into()))
                    .collect();
                if let Some(this) = args.first() {
                    let tr = TraitRef {
                        trait_: t,
                        name: of.name.as_str().into(),
                        args: args[1..].iter().cloned().collect(),
                    };
                    g.trait_bound(this, &tr, &[], 0);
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
            reach: (0..n + 2)
                .map(|p| (0..n + 2).map(|q| p == q).collect())
                .collect(),
            read: Vec::new(),
            lent: Some(Vec::new()),
            bounded: vec![false; n],
            called: vec![false; n],
        }
    }

    /// Whether what a value of node `a` holds may come to be held by a value of node `b`.
    pub(super) fn reaches(&self, a: usize, b: usize) -> bool {
        self.reach[a][b]
    }

    /// The node of the borrows as written.
    pub(super) fn written_node(&self) -> usize {
        self.n
    }

    /// The node of the values of a type no signature shows.
    fn hidden(&self) -> usize {
        self.n + 1
    }

    /// Each of `nodes` reaches each other.
    fn tie(&mut self, nodes: &[usize]) {
        for &a in nodes {
            for &b in nodes {
                self.reach[a][b] = true;
            }
        }
    }

    /// Every node reaches every other: what is read when a declaration is nested too deep
    /// to follow.
    fn tie_all(&mut self) {
        for row in &mut self.reach {
            row.fill(true);
        }
        self.lent = None;
    }

    /// Whether a borrow of a place of type `place` may be one the bounds make a type
    /// parameter's value of (`view.borrow.4`): the place holds a value of a type a closure
    /// bound lends, where a borrow of the place can reach. The function cannot pass a
    /// borrow of another type for it: it is checked with the types it declares. A place
    /// that holds a value of a type not known here may hold one, unless that is a type
    /// parameter with no bound but a closure's, which gives no borrow of another type.
    pub(super) fn lends_of(&self, place: &Ty) -> bool {
        let Some(lent) = &self.lent else {
            return true;
        };
        let opaque = self.items.holds_where(place, &|t| match t {
            Ty::Param(i, _) => self.bounded.get(*i as usize) != Some(&false),
            Ty::Assoc(_) | Ty::Dyn(..) | Ty::Opaque(_) | Ty::Infer(_) => true,
            _ => false,
        });
        opaque || self.items.holds_lent(place, lent)
    }

    fn is_closure(&self, t: u32) -> Option<Lang> {
        [Lang::Fn, Lang::FnMut, Lang::FnOnce]
            .into_iter()
            .find(|&l| self.items.lang(l) == Some(t))
    }

    /// The nodes `t` names: the type parameters a value of it may hold, reach or be made of
    /// ([`ItemTree::held`]), and the node of hidden values if one may be a `dyn Trait` that
    /// may hold a borrow, or an `impl Trait`. Every node, where the type cannot be followed.
    pub(super) fn named(&self, t: &Ty) -> Vec<usize> {
        let held = self.items.held(t);
        if held.open {
            return (0..self.n + 2).collect();
        }
        let mut out = Vec::new();
        for p in held.parts() {
            match &p.ty {
                Ty::Param(i, _) if (*i as usize) < self.n => out.push(*i as usize),
                Ty::Dyn(..) if self.items.may_be_view(&p.ty) => out.push(self.hidden()),
                // An `impl Trait` hides what it is made of: any type parameter's value too.
                Ty::Opaque(_) => out.extend((0..self.n).chain([self.hidden()])),
                _ => {}
            }
        }
        out.sort_unstable();
        out.dedup();
        out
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
            if let Some(c) = self.called.get_mut(f) {
                *c = true;
            }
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
        // The closure is written for the types it is given, as no code here is: it can
        // change a place through a value of one.
        for &g in &given {
            if let Some(c) = self.called.get_mut(g) {
                *c = true;
            }
        }
        self.tie(&given);
        for &g in &given {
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
        let w = self.written_node();
        for a in args {
            if self.written(a) && !self.items.scope_handle(a) {
                let plain = match a {
                    Ty::Ref(_, to) => {
                        !self.written(to)
                            && !(self.items)
                                .holds_where(to, &|x| matches!(x, Ty::Dyn(..) | Ty::Infer(_)))
                    }
                    _ => false,
                };
                match (&mut self.lent, a) {
                    (Some(lent), Ty::Ref(_, to)) if plain => lent.push((**to).clone()),
                    _ => self.lent = None,
                }
                for &o in &result {
                    self.reach[w][o] = true;
                }
                // A place it is lent that holds borrows as written keeps what the closure
                // captured; and the closure, unless the call has only shared access to
                // it, what the place holds.
                let seen = self.items.seen_as(a);
                if seen.keeps_passed || seen.keeps_held {
                    for &f in &of {
                        self.reach[f][w] = true;
                    }
                }
                if !shared && seen.held {
                    for &f in &of {
                        self.reach[w][f] = true;
                    }
                }
            }
        }
    }

    /// A bound that is no closure's, or a `dyn` type: its impl knows every type it names,
    /// so each reaches each other; and the borrows as written do too, where the trait's
    /// declaration lets a method put one in a value of those types, or take one out
    /// ([`Reach::trait_writes`]).
    fn trait_bound(&mut self, of: &Ty, trait_ref: &TraitRef, assoc: &[&Ty], depth: u32) {
        let mut named = self.named(of);
        let mut written = false;
        for t in trait_ref.args.iter().chain(assoc.iter().copied()) {
            named.extend(self.named(t));
            written |= self.written(t);
        }
        let (writes, hides) = self.trait_writes(trait_ref.trait_);
        if written || writes {
            named.push(self.written_node());
            self.lent = None;
        }
        // A trait with a method may give a borrow of another type out of a borrow of the
        // value.
        let decl = &self.items.traits[trait_ref.trait_ as usize];
        if !decl.methods.is_empty() {
            for &q in &named {
                if let Some(b) = self.bounded.get_mut(q) {
                    *b = true;
                }
            }
        }
        if hides {
            named.push(self.hidden());
        }
        named.sort_unstable();
        named.dedup();
        self.tie(&named);
        let key = (trait_ref.trait_, named.clone());
        if self.read.contains(&key) {
            return;
        }
        self.read.push(key);
        if depth > 16 {
            self.tie_all();
            return;
        }
        let mut args = vec![of.clone()];
        args.extend(trait_ref.args.iter().cloned());
        let decl = &self.items.traits[trait_ref.trait_ as usize];
        // Its supertraits, with the bound's types for the trait's parameters.
        for s in &decl.supertraits {
            let s = s.subst(&args);
            self.trait_bound(of, &s, &[], depth + 1);
        }
        // The bounds of its associated types: its impl's types meet them, and the function
        // may use them (`item.trait.assoc.bound.1`).
        for p in decl.assoc_bounds.iter().flatten() {
            let ty = p.ty.subst(&args);
            let tr = p.trait_ref.subst(&args);
            let fixed: Vec<Ty> = p.assoc.iter().map(|(_, t)| t.subst(&args)).collect();
            if self.is_closure(tr.trait_).is_some() {
                let pred = Pred {
                    ty,
                    trait_ref: tr,
                    assoc: (p.assoc.iter().zip(fixed))
                        .map(|((i, _), t)| (*i, t))
                        .collect(),
                    ..p.clone()
                };
                self.bound(&pred, false);
            } else {
                self.trait_bound(&ty, &tr, &fixed.iter().collect::<Vec<_>>(), depth + 1);
            }
        }
        // The bounds the trait declares on its own parameters.
        for p in &decl.generics.preds {
            let ty = p.ty.subst(&args);
            let tr = p.trait_ref.subst(&args);
            let fixed: Vec<Ty> = p.assoc.iter().map(|(_, t)| t.subst(&args)).collect();
            if self.is_closure(tr.trait_).is_none() {
                self.trait_bound(&ty, &tr, &fixed.iter().collect::<Vec<_>>(), depth + 1);
            }
        }
    }

    /// What the declaration of trait `t` lets its methods do with the values of the types
    /// the trait names (`view.borrow.5`). First, put a borrow as written in one, or take one
    /// out: a method takes a value or a place that holds borrows as written (not a borrow
    /// that is only lent, `&Node`); gives a place that holds them; or has a `from` clause
    /// that makes its result, which is no borrow, of one (`item.fn.ret-borrow.2`). Second,
    /// the same of a hidden value: a method takes or gives a `dyn` value that may hold a
    /// borrow, or gives an `impl Trait`.
    fn trait_writes(&self, t: u32) -> (bool, bool) {
        self.trait_writes_in(t, &mut vec![t])
    }

    fn trait_writes_in(&self, t: u32, seen: &mut Vec<u32>) -> (bool, bool) {
        let lent_only = |p: &Ty| match p {
            Ty::Ref(_, to) => !self.written(to),
            other => !self.written(other),
        };
        let (mut writes, mut hides) = (false, false);
        for &m in &self.items.traits[t as usize].methods {
            let sig = &self.items.fns[m as usize];
            let opaque = matches!(sig.ret, Ty::Opaque(_));
            writes |= sig.ret_lends
                || opaque
                || self.items.may_take_borrow(&sig.ret)
                || sig.params.iter().any(|p| !lent_only(&p.ty));
            hides |= opaque
                || self.items.owns_dyn(&sig.ret)
                || sig.params.iter().any(|p| self.items.owns_dyn(&p.ty));
            // A `dyn` value it is lent, or gives a borrow of: what that trait's declaration
            // lets its methods do.
            let mut lent = Vec::new();
            for ty in sig.params.iter().map(|p| &p.ty).chain([&sig.ret]) {
                let held = self.items.held(ty);
                // A type that cannot be followed may hold what writes and what hides.
                if held.open {
                    return (true, true);
                }
                for p in held.parts() {
                    if let Ty::Dyn(tr, fixed) = &p.ty {
                        let names = (tr.args.iter().chain(fixed.iter().map(|(_, t)| t))).any(|a| {
                            (self.items)
                                .holds_where(a, &|x| matches!(x, Ty::Param(..) | Ty::Assoc(_)))
                        });
                        lent.push((tr.trait_, names));
                    }
                }
            }
            for (d, names) in lent {
                if seen.contains(&d) {
                    continue;
                }
                seen.push(d);
                let (w, h) = self.trait_writes_in(d, seen);
                writes |= w;
                hides |= h || names;
            }
        }
        (writes, hides)
    }

    /// The `dyn` types and function pointers a value of type `t` may hold, reach or name
    /// ([`ItemTree::held`]: in a field too): each is a bound on what it names.
    fn named_in(&mut self, t: &Ty) {
        let held = self.items.held(t);
        if held.open {
            self.tie_all();
            return;
        }
        for p in held.parts() {
            match &p.ty {
                Ty::Dyn(tr, assoc) => {
                    let assoc: Vec<&Ty> = assoc.iter().map(|(_, t)| t).collect();
                    self.trait_bound(&p.ty, tr, &assoc, 0);
                }
                Ty::FnPtr(..) => {
                    let mut named = self.named(&p.ty);
                    if self.written(&p.ty) {
                        named.push(self.written_node());
                        self.lent = None;
                    }
                    self.tie(&named);
                }
                _ => {}
            }
        }
    }

    /// Reaching composes.
    fn close(&mut self) {
        let n = self.reach.len();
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
    /// holds, where a node it names reaches one of `into`; the borrow passed too, where it
    /// is lent and the written borrows reach one.
    fn flow(&self, from: &Ty, into: &[usize]) -> Flow {
        let reaches = |a: usize| into.iter().any(|&b| self.reach[a][b]);
        // The borrow passed, where the bounds may make a value of it: a borrow that is
        // only lent, of a type they lend.
        let lends = match from {
            Ty::Ref(_, to) if !self.written(to) => self.lends_of(to),
            _ => true,
        };
        if self.written(from) && reaches(self.written_node()) && lends {
            Flow::Passed
        } else if self.named(from).into_iter().any(reaches) {
            Flow::Held
        } else {
            Flow::No
        }
    }

    /// What of an argument declared `from` a value of a type naming `into` may hold where
    /// it holds no borrow as written of it: what a value of a type parameter's type the
    /// argument holds does, where that type reaches one of `into`.
    fn moved(&self, from: &Ty, into: &[usize]) -> Flow {
        let own = |q: &usize| *q < self.n;
        let reaches = |a: usize| into.iter().filter(|q| own(q)).any(|&b| self.reach[a][b]);
        if self.named(from).into_iter().filter(own).any(reaches) {
            Flow::Held
        } else {
            Flow::No
        }
    }

    /// Whether the function can change a place through a value of type `ty`, other than
    /// one a holder of borrows shows: the type shows a `&mut` borrow, or may hide one in a
    /// type not known here that a bound gives the function a method of, or lets it call.
    /// With no bound it can only move such a value or let it go (`view.borrow.4`), and a
    /// caller's place it has shared access to, or its own copy of a value, keeps nothing
    /// the caller sees.
    pub(super) fn changes(&self, ty: &Ty) -> bool {
        let hit = |t: &Ty| match t {
            Ty::Ref(true, _)
            | Ty::Assoc(_)
            | Ty::Dyn(..)
            | Ty::Opaque(_)
            | Ty::Infer(_)
            | Ty::Closure(_)
            | Ty::Anon(_) => true,
            Ty::Param(i, _) => {
                let i = *i as usize;
                self.lent.is_none()
                    || self.bounded.get(i) != Some(&false)
                    || self.called.get(i) != Some(&false)
            }
            _ => false,
        };
        // In what it holds by value too: a view's `&mut` field (`view Out<T> { o: &mut
        // Option<T> }`).
        self.items.holds_where(ty, &hit)
    }

    /// What of an argument declared `from` a new hidden value may hold: all of it, where
    /// the argument's type holds one not known here, whose borrows the body cannot see. Of
    /// an argument whose type is known the body shows every borrow that reaches the value,
    /// so it holds none but by a `from` clause.
    fn fresh(&self, from: &Ty) -> Flow {
        let unknown = self.items.held(from).any(|p| {
            matches!(
                p.ty,
                Ty::Param(..)
                    | Ty::Assoc(_)
                    | Ty::Dyn(..)
                    | Ty::Opaque(_)
                    | Ty::Infer(_)
                    | Ty::Closure(_)
                    | Ty::FnPtr(..)
            )
        });
        if !unknown {
            Flow::No
        } else if self.written(from) {
            Flow::Passed
        } else {
            Flow::Held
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
        if !self.changes(into) {
            return Flow::No;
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
        impl Taker<&Node> for Collect { fn take(&mut self, n: &Node) {} }\n\
        trait Get { fn get(&self) -> int; }\n\
        trait Kept: Owned { fn get(&self) -> int; }\n\
        trait Has { type S: Sink<&Vec<int>>; fn has(&mut self) -> &mut Self::S; }\n\
        trait Place { fn place(&mut self) -> &mut Option<&Vec<int>>; }\n\
        view Hole<T> { o: &mut Option<T> }\n";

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
        // A `dyn` value may hold all it was made with: of an argument whose type is known,
        // what a `from` clause names, since the body shows the rest; of one whose type is
        // not, all of it. A place that owns one keeps what it is given (`view.borrow.4`);
        // a trait that is `Owned` says neither.
        Row {
            text: "fn f(x: &Vec<int>) -> Box<dyn Get> {}",
            name: "f",
            result: &[No],
            error: &[No],
            keeps: &[],
        },
        Row {
            text: "fn f(x: &Vec<int>) -> Box<dyn Get> from x {}",
            name: "f",
            result: &[Passed],
            error: &[No],
            keeps: &[],
        },
        Row {
            text: "fn f<T: Get>(x: &T, y: Box<dyn Get>) -> Box<dyn Get> {}",
            name: "f",
            result: &[Passed, Held],
            error: &[No, No],
            keeps: &[],
        },
        Row {
            text: "fn f(out: &mut Vec<Box<dyn Get>>, x: &Vec<int>) {}",
            name: "f",
            result: &[No, No],
            error: &[No, No],
            keeps: &[(1, 0, Passed)],
        },
        Row {
            text: "fn f(out: &mut Vec<Box<dyn Kept>>, x: &Vec<int>) -> Box<dyn Kept> {}",
            name: "f",
            result: &[No, No],
            error: &[No, No],
            keeps: &[(1, 0, No)],
        },
        // A bound ties what the bounds of its trait's associated types name, and the
        // borrows as written where a method gives a place that holds them.
        Row {
            text: "fn f<H: Has>(h: &mut H, x: &Vec<int>) {}",
            name: "f",
            result: &[No, No],
            error: &[No, No],
            keeps: &[(1, 0, Passed)],
        },
        Row {
            text: "fn f<H: Place>(h: &mut H, x: &Vec<int>) {}",
            name: "f",
            result: &[No, No],
            error: &[No, No],
            keeps: &[(1, 0, Passed)],
        },
        // With no bound a value is only moved: nothing else is kept in it, or through it.
        Row {
            text: "fn f<T>(xs: &mut Vec<T>, x: &Vec<int>, y: T) {}",
            name: "f",
            result: &[No, No, No],
            error: &[No, No, No],
            keeps: &[(1, 0, No), (2, 0, Held), (0, 2, No), (1, 2, No)],
        },
        // A view given by value gives `&mut` access to what its fields borrow.
        Row {
            text: "fn f<T>(x: Hole<T>, y: T, z: &Vec<int>) {}",
            name: "f",
            result: &[No, No, No],
            error: &[No, No, No],
            keeps: &[(1, 0, Held), (2, 0, No)],
        },
        Row {
            text: "fn f<T, F: FnMut(&mut T)>(x: &mut T, f: F) {}",
            name: "f",
            result: &[No, No],
            error: &[No, No],
            keeps: &[(1, 0, Held)],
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
