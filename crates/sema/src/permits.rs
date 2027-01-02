//! What a signature permits (`view.borrow.3`): the one reading of a signature that both a call
//! of the function and the check of its body use.
//!
//! At a call the function is taken to do everything its signature permits; in a body only
//! what the signature permits is allowed. [`Permits`] is that: for each argument, whether the
//! result, the error and each other argument's place may come to hold the borrow passed for
//! it, or what it holds. It is made from declared types alone: [`Permits::of_fn`] for a
//! function (for an impl's method, from the trait's declaration, `view.borrow.5`),
//! [`Permits::of_closure`] for a closure's call (`view.borrow.6`). Nothing about a body, or
//! about the types a call gives, goes into one. The borrow checker (`moddil-ownership`) reads
//! it, and what a refinement has from its base does ([`crate::Solver`], `refine.base.1`).

use moddil_cast::Fit;

use crate::{
    Container, FnId, ItemTree, Keep, LangTrait, ParamId, Pred, Seen, TraitId, TraitRef, Ty,
};

/// What of an argument may be somewhere after a call.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Flow {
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
pub struct Permits {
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
    pub fn result(&self, i: usize) -> Flow {
        self.result.get(i).copied().unwrap_or(self.rest)
    }

    /// What of argument `i` the error may hold.
    pub fn error(&self, i: usize) -> Flow {
        self.error.get(i).copied().unwrap_or(Flow::No)
    }

    /// What of argument `from` the places argument `into` reaches may keep.
    pub fn keeps(&self, from: usize, into: usize) -> Flow {
        match self.keeps.get(from) {
            Some(row) => row.get(into).copied().unwrap_or(Flow::No),
            // A handler, given after the declared arguments: kept where a place is declared
            // to keep borrows, as any other argument is (`eff.capture.1`).
            None if self.takes.get(into) == Some(&true) => Flow::Passed,
            None => Flow::No,
        }
    }

    /// Whether parameter `i` is declared a borrow.
    pub fn by_ref(&self, i: usize) -> bool {
        self.by_ref.get(i).copied().unwrap_or(false)
    }

    /// Whether, through argument `i`, the function changes only the place the borrow it is
    /// declared points to, and none that what is there holds a borrow of: a `&mut Vec<T>`
    /// of a `T` with no bound, whose values it can only move (`view.borrow.4`).
    pub fn outer(&self, i: usize) -> bool {
        self.outer.get(i).copied().unwrap_or(false)
    }

    /// The number of declared parameters.
    pub fn count(&self) -> usize {
        self.by_ref.len()
    }

    /// What the signature of function `func` permits: of the trait's declaration, for an
    /// impl's method.
    pub fn of_fn(items: &ItemTree, func: FnId) -> Permits {
        match items.declared_by(func) {
            // Its type parameters are the trait's, not those the method is called with.
            Some(t) => Permits::of_decl(items, t),
            None => Permits::of_decl(items, func),
        }
    }

    /// What the signature of function `func` permits, as it is declared: for an impl's
    /// method, its own, which bounds what it can do with values of its type parameters
    /// (`view.borrow.4`), though its callers see the trait's.
    fn of_decl(items: &ItemTree, func: FnId) -> Permits {
        let sig = &items.fns[func];
        let params: Vec<&Ty> = sig.params.iter().map(|p| &p.ty).collect();
        let g = Reach::of(items, func);
        let view = |t: &Ty| items.is_view(t) || matches!(t, Ty::Opaque(_));
        let into = |t: &Ty| g.named(t);
        let lends = view(&sig.ret) || sig.ret_lends;
        let (ret, fails) = (into(&sig.ret), into(&sig.fails));
        let result = (params.iter().enumerate())
            .map(|(i, p)| {
                if lends && sig.ret_from.contains(&i.fit::<u32>()) {
                    Flow::Passed
                } else if lends && !sig.ret_from.is_empty() && matches!(sig.ret, Ty::Ref(..)) {
                    // A borrow of what those arguments reach: what it points to holds
                    // what another argument does only where they came to hold it.
                    Flow::No
                } else if g.given(i, &ret) {
                    Flow::Passed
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
        let error = (params.iter().enumerate())
            .map(|(i, p)| {
                if (view(&sig.fails) && view(p)) || g.given(i, &fails) {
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
                    .map(|(j, into)| {
                        let said = sig.params[j].from.contains(&i.fit::<u32>())
                            || g.given(i, &g.named(into));
                        if said && i != j {
                            return Flow::Passed;
                        }
                        g.keeps(i == j, from, into)
                    })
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
    pub fn of_closure(seen: &[Seen], shared: bool, borrowed: bool) -> Permits {
        let n = seen.len() + 1;
        let given = |s: &Seen| match s.keep {
            Keep::No => Flow::No,
            Keep::Held => Flow::Held,
            Keep::Passed => Flow::Passed,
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

    /// What a call permits of a closure of type `of` whose body is not seen, given `params`
    /// (`view.borrow.6`): what its bound among `bounds` ([`ItemTree::closure_bounds`]) lets it
    /// keep; or, of a stored one (a `dyn` value), what its type does. `shared` and `borrowed`
    /// are [`Permits::of_closure`]'s.
    ///
    /// A stored closure was written for no bound, so its body is held to the types it was
    /// written with and not to this function's (a `&mut Vec<&String>` for the `&mut T` here): it
    /// may put what it is lent in a place of a type parameter's type, which may hold a borrow.
    pub fn of_called(
        items: &ItemTree,
        bounds: &[(Ty, Vec<Seen>)],
        of: Option<&Ty>,
        params: &[Ty],
        (shared, borrowed): (bool, bool),
    ) -> Permits {
        let bound = (bounds.iter())
            .find(|(t, seen)| Some(t) == of && seen.len() == params.len())
            .map(|(_, seen)| seen);
        let seen: Vec<Seen> = (params.iter().enumerate())
            .map(|(i, t)| {
                let seen = items.seen_as(t);
                match bound {
                    Some(bound) => Seen {
                        keep: seen.keep.max(bound[i].keep),
                        ..seen
                    },
                    None => Seen {
                        keeps_passed: seen.keeps_passed
                            || matches!(t, Ty::Ref(true, to) if items.may_be_view_but(to, &[])),
                        ..seen
                    },
                }
            })
            .collect();
        Permits::of_closure(&seen, shared, borrowed)
    }

    /// The strictest reading of a closure's own parameters, for one written for no bound
    /// (`view.borrow.6`): everything it is given is lent, and kept only where a parameter's
    /// own type says so.
    pub fn strictest(items: &ItemTree, params: &[Ty]) -> Vec<Seen> {
        (params.iter())
            .map(|t| Seen {
                passed: true,
                held: true,
                keep: Keep::No,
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
pub struct Reach<'a> {
    items: &'a ItemTree,
    /// The number of type parameters; node `n` is the written borrows, node `n + 1` the
    /// values of a type no signature shows.
    n: usize,
    reach: Vec<Vec<bool>>,
    /// The traits whose declarations are being read, or were: one met again adds nothing.
    read: Vec<(TraitId, Vec<usize>)>,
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
    /// What the `from` clauses of closure bounds say: a parameter, and a type parameter whose
    /// closure may keep its borrow, and what it holds (`view.borrow.6`).
    given: Vec<(u32, usize)>,
    /// For the graph a body is read with ([`Reach::of_body`]): the types whose closures may keep
    /// a borrow they are given, as a `from` clause or the declaration of the trait says.
    kept: Vec<Ty>,
    /// The types with a `Fn` bound.
    shared: Vec<Ty>,
    /// The trait whose declaration of a method is read, as its callers see it. A method's
    /// `from` clause says what that method keeps, and nothing of the trait's others.
    declares: Option<TraitId>,
}

impl<'a> Reach<'a> {
    /// Of the signature of function `func`, as it is declared.
    pub fn of(items: &'a ItemTree, func: FnId) -> Self {
        Self::read(items, func, false)
    }

    /// The same for the body of `func`: which borrows may be where, whatever its callers are
    /// told. The `from` clauses, which say what the borrows of some parameters do, are read
    /// here as what any borrow may do: the body is then held to the signature
    /// ([`Permits`]).
    pub fn of_body(items: &'a ItemTree, func: FnId) -> Self {
        Self::read(items, func, true)
    }

    /// Whether the signature says by a `from` clause that the borrow of parameter `param` may
    /// be in a value of one of the nodes `into`: a closure may keep it, and what that
    /// reaches.
    fn given(&self, param: usize, into: &[usize]) -> bool {
        (self.given.iter())
            .any(|&(p, f)| p as usize == param && into.iter().any(|&b| self.reach[f][b]))
    }

    fn read(items: &'a ItemTree, func: FnId, body: bool) -> Self {
        let sig = &items.fns[func];
        let params: Vec<&Ty> = sig.params.iter().map(|p| &p.ty).collect();
        let mut g = Reach::new(items, sig.generics.params.len());
        if body {
            let keeps = |s: &Seen| (s.passed || s.held) && s.keep == Keep::Passed;
            g.kept = (items.closure_bounds(func).into_iter())
                .filter(|(_, seen)| seen.iter().any(keeps))
                .map(|(t, _)| t)
                .collect();
        }
        g.declares = match sig.container {
            Container::Trait(t) if !body => Some(t),
            _ => None,
        };
        let outer: &[Pred] = match sig.container {
            Container::Impl(k) => &items.impls[k].generics.preds,
            Container::Trait(t) => {
                // The impl knows `Self` and the trait's parameters, and what the trait's
                // declaration says of them: its supertraits, its associated types' bounds
                // and its other methods.
                let of = &items.traits[t];
                let own = of.generics.params.len().min(g.n);
                let args: Vec<Ty> = (of.generics.params.iter().enumerate())
                    .take(own)
                    .map(|(i, p)| Ty::Param(ParamId::new(i), p.name.as_str().into()))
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
                .any(|q| q.ty == p.ty && g.is_closure(q.trait_ref.trait_) == Some(LangTrait::Fn));
            if shared && !g.shared.contains(&p.ty) {
                g.shared.push(p.ty.clone());
            }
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
            given: Vec::new(),
            kept: Vec::new(),
            shared: Vec::new(),
            declares: None,
        }
    }

    /// Whether `t` is a type parameter whose closures are called with shared access alone
    /// (`Fn`), so that they keep nothing they are called with (`view.borrow.6`), and with no
    /// bound but closures': what they fail with may hold it all the same.
    pub fn keeps_nothing(&self, t: &Ty) -> bool {
        self.shared.contains(t)
            && matches!(t, Ty::Param(i, _) if self.bounded.get(i.index()) == Some(&false))
    }

    /// Whether what a value of node `a` holds may come to be held by a value of node `b`.
    pub fn reaches(&self, a: usize, b: usize) -> bool {
        self.reach[a][b]
    }

    /// The node of the borrows as written.
    pub fn written_node(&self) -> usize {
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
    pub fn lends_of(&self, place: &Ty) -> bool {
        let Some(lent) = &self.lent else {
            return true;
        };
        let opaque = self.items.holds_where(place, &|t| match t {
            Ty::Param(i, _) => self.bounded.get(i.index()) != Some(&false),
            Ty::Assoc(_) | Ty::Dyn(..) | Ty::Opaque(_) | Ty::Infer(_) => true,
            _ => false,
        });
        opaque || self.items.holds_lent(place, lent)
    }

    fn is_closure(&self, t: TraitId) -> Option<LangTrait> {
        [LangTrait::Fn, LangTrait::FnMut, LangTrait::FnOnce]
            .into_iter()
            .find(|&l| self.items.lang(l) == Some(t))
    }

    /// The nodes `t` names: the type parameters a value of it may hold, reach or be made of
    /// ([`ItemTree::held`]), and the node of hidden values if one may be a `dyn Trait` that
    /// may hold a borrow, or an `impl Trait`. Every node, where the type cannot be followed.
    pub fn named(&self, t: &Ty) -> Vec<usize> {
        let held = self.items.held(t);
        if held.open {
            return (0..self.n + 2).collect();
        }
        let mut out = Vec::new();
        for p in held.parts() {
            match &p.ty {
                Ty::Param(i, _) if i.index() < self.n => out.push(i.index()),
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
        // What a `from` clause says of an argument: the closure may keep it.
        for &p in p.from.iter().flat_map(|(_, from)| from) {
            self.given.extend(of.iter().chain(&out).map(|&f| (p, f)));
        }
        if self.kept.contains(&p.ty) {
            let w = self.written_node();
            for &f in of.iter().chain(&out) {
                self.reach[w][f] = true;
            }
            self.lent = None;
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
        // A borrow a closure is called with, of what holds none (`&str`), is only lent to it
        // (`view.borrow.6`). In a place that holds borrows (`&mut Vec<&int>`) it may put one
        // it captured.
        let closure = self.is_closure(trait_ref.trait_).is_some();
        for t in trait_ref.args.iter() {
            named.extend(self.named(t));
            written |= match t {
                Ty::Tuple(ts) if closure => ts.iter().any(|p| !self.lent_only(p)),
                t => self.written(t),
            };
        }
        // And one it is called with it may give back as a value of a type not known here, or
        // put in a place of one it is called with too: it was written for no bound that says
        // less ([`Permits::of_called`]).
        if let Some(Ty::Tuple(ts)) = trait_ref.args.first()
            && closure
        {
            let gives = assoc.iter().any(|t| !self.named(t).is_empty());
            let place = |p: &Ty| matches!(p, Ty::Ref(true, to) if !self.named(to).is_empty());
            written |= (ts.iter().enumerate()).any(|(i, p)| {
                let beside = || ts.iter().enumerate().any(|(j, q)| i != j && place(q));
                self.written(p) && !self.items.scope_handle(p) && (gives || beside())
            });
        }
        for &t in assoc {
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
        let decl = &self.items.traits[trait_ref.trait_];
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
        let decl = &self.items.traits[trait_ref.trait_];
        // Its supertraits, with the bound's types for the trait's parameters.
        for s in &decl.supertraits {
            let fixed: Vec<Ty> = s.assoc.iter().map(|(_, t)| t.subst(&args)).collect();
            self.trait_bound(
                of,
                &s.trait_ref.subst(&args),
                &fixed.iter().collect::<Vec<_>>(),
                depth + 1,
            );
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

    /// Whether a parameter declared `p` shows no borrow but the one it is passed as.
    fn lent_only(&self, p: &Ty) -> bool {
        match p {
            Ty::Ref(_, to) => !self.written(to),
            other => !self.written(other),
        }
    }

    /// What the declaration of trait `t` lets its methods do with the values of the types
    /// the trait names (`view.borrow.5`). First, put a borrow as written in one, or take one
    /// out: a method takes a value or a place that holds borrows as written (not a borrow
    /// that is only lent, `&Node`); gives a place that holds them; or has a `from` clause
    /// that makes its result, which is no borrow, of one (`item.fn.ret-borrow.2`). Second,
    /// the same of a hidden value: a method takes or gives a `dyn` value that may hold a
    /// borrow, or gives an `impl Trait`.
    fn trait_writes(&self, t: TraitId) -> (bool, bool) {
        self.trait_writes_in(t, &mut vec![t])
    }

    fn trait_writes_in(&self, t: TraitId, seen: &mut Vec<TraitId>) -> (bool, bool) {
        let (mut writes, mut hides) = (false, false);
        for &m in &self.items.traits[t].methods {
            let sig = &self.items.fns[m];
            let opaque = matches!(sig.ret, Ty::Opaque(_));
            let keeps = self.declares != Some(t) && sig.params.iter().any(|p| !p.from.is_empty());
            writes |= sig.ret_lends
                || keeps
                || opaque
                || self.items.may_take_borrow(&sig.ret)
                || sig.params.iter().any(|p| !self.lent_only(&p.ty));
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
    pub fn changes(&self, ty: &Ty) -> bool {
        let hit = |t: &Ty| match t {
            Ty::Ref(true, _)
            | Ty::Assoc(_)
            | Ty::Dyn(..)
            | Ty::Opaque(_)
            | Ty::Infer(_)
            | Ty::Closure(_)
            | Ty::Anon(_) => true,
            Ty::Param(i, _) => {
                let i = i.index();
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

    /// Whether the argument declared `from` is a borrow of a type that is known and holds no
    /// borrow (`&str`), and the places `into` gives `&mut` access to hold borrows only in the
    /// `dyn` values they own (`&mut Vec<Box<dyn Observer>>`). Such a place is taken to keep
    /// the borrow only where the declaration of the values' trait lets a method keep one:
    /// the body shows every other borrow put there, and is refused it.
    fn only_lent(&self, from: &Ty, into: &Ty) -> bool {
        let place = match into {
            Ty::Ref(_, to) => to,
            other => other,
        };
        let plain = matches!(from, Ty::Ref(_, to) if !self.written(to));
        plain && !self.written(place) && self.fresh(from) == Flow::No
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
        if (seen.keeps_passed || seen.keeps_held) && !self.only_lent(from, into) {
            return Flow::Passed;
        }
        if !self.changes(into) {
            return Flow::No;
        }
        self.flow(from, &self.named(into))
    }
}

#[cfg(test)]
mod tests;
