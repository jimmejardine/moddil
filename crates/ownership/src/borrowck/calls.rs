//! What a call is given and gives back, by the signature of what it calls (`view.borrow.3`).

use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use moddil_mir::{Body, Operand, Place, Rvalue, Statement};
use moddil_sema::{
    Callee, ClosureTy, Container, FnId, ItemTree, LangTrait, LangType, Seen, Src, Ty,
};

use super::facts::Facts;
use super::holders::Holders;
use moddil_sema::permits::{Flow, Permits};

/// What the signatures of the functions a body calls permit.
pub(super) struct Callees<'a> {
    /// What the callers of a closure see of its parameters ([`super::closure_contract`]).
    contract: &'a dyn Fn(&ClosureTy) -> Vec<Seen>,
    /// What the closures given for the body's type parameters may keep of each argument
    /// ([`ItemTree::closure_bounds`]).
    bounds: Vec<(Ty, Vec<Seen>)>,
    /// Those of the functions called so far.
    permits: HashMap<FnId, Rc<Permits>>,
}

impl<'a> Callees<'a> {
    pub(super) fn new(
        contract: &'a dyn Fn(&ClosureTy) -> Vec<Seen>,
        bounds: Vec<(Ty, Vec<Seen>)>,
    ) -> Self {
        Callees {
            contract,
            bounds,
            permits: HashMap::new(),
        }
    }

    /// What the signature of `callee` permits (`view.borrow.3`). A closure's call: what the
    /// bound declares, read off the argument types the body has for the call, or, for a
    /// closure whose type is known, what the bound it was written for declares.
    fn permits_of(&mut self, items: &ItemTree, callee: &Callee) -> Rc<Permits> {
        let func = callee.func();
        let closure = closure_trait(items, func);
        if let Some(kind) = closure {
            let sig = &items.fns[func];
            let by_ref = matches!(sig.params.first(), Some(p) if matches!(p.ty, Ty::Ref(..)));
            let seen = match (callee.args().first(), callee.args().get(1)) {
                (Some(Ty::Closure(c)), _) => (self.contract)(c),
                (of, Some(Ty::Tuple(ts))) => {
                    let seen = ts.iter().map(|t| items.seen_as(t));
                    // A closure the function is given: what the bounds let it keep.
                    match self.bounds.iter().find(|(t, _)| Some(t) == of) {
                        Some((_, bound)) if bound.len() == ts.len() => (seen.zip(bound))
                            .map(|(s, b)| Seen {
                                keep: s.keep.max(b.keep),
                                ..s
                            })
                            .collect(),
                        _ => seen.collect(),
                    }
                }
                _ => Vec::new(),
            };
            return Rc::new(Permits::of_closure(&seen, kind == LangTrait::Fn, by_ref));
        }
        if let Some(p) = self.permits.get(&func) {
            return p.clone();
        }
        let p = Rc::new(Permits::of_fn(items, func));
        self.permits.insert(func, p.clone());
        p
    }
}

/// A call of a body.
pub(super) struct Call<'a> {
    callee: &'a Callee,
    /// What the signature called permits.
    permits: Rc<Permits>,
    /// The arguments of the signature: a closure's are passed as one tuple, and each part of it
    /// is one (`view.borrow.6`).
    passed: Vec<Operand>,
    /// That those after the first are still one tuple, whose parts are not known.
    merged: bool,
    /// Which arguments are of a type the callee does not know ([`unknown_to`]).
    unknown: Vec<bool>,
}

impl<'a> Call<'a> {
    /// The call of `callee` that ends block `b`, given `args`.
    pub(super) fn new(
        facts: &Facts<'_>,
        callees: &mut Callees<'_>,
        b: usize,
        callee: &'a Callee,
        args: &[Operand],
    ) -> Self {
        let permits = callees.permits_of(facts.items, callee);
        let spread = closure_args(facts.body, facts.items, b, callee, args);
        let merged = spread.is_none() && closure_trait(facts.items, callee.func()).is_some();
        let passed = spread.unwrap_or_else(|| args.to_vec());
        let count = if merged {
            permits.count()
        } else {
            passed.len()
        };
        Call {
            callee,
            permits,
            passed,
            merged,
            unknown: unknown_to(facts.items, callee, count, merged),
        }
    }

    /// How many arguments the signature has.
    pub(super) fn count(&self) -> usize {
        self.unknown.len()
    }

    /// Whether which of its arguments is which is not known after the first ([`Call::kept`] says
    /// of the second what there is to say of all of them).
    pub(super) fn is_merged(&self) -> bool {
        self.merged
    }

    /// The loans each argument holds.
    pub(super) fn flows(&self, facts: &Facts<'_>, h: &Holders) -> Vec<BTreeSet<usize>> {
        (0..self.count())
            .map(|i| {
                let arg = self.passed.get(if self.merged { i.min(1) } else { i });
                arg.map(|a| facts.flows(a, h)).unwrap_or_default()
            })
            .collect()
    }

    /// The loans, among those `before` each argument holds, of arguments whose types the callee
    /// does not know.
    pub(super) fn unknown(&self, before: &[BTreeSet<usize>]) -> BTreeSet<usize> {
        (before.iter().zip(&self.unknown))
            .filter(|(_, u)| **u)
            .flat_map(|(f, _)| f.iter().copied())
            .collect()
    }

    /// Whether it starts a task of a scope, its first argument.
    pub(super) fn spawns(&self, items: &ItemTree) -> bool {
        is_spawn(items, self.callee.func())
    }

    /// Whether it is `&s[a..b]` of text (`text.pos.1`).
    pub(super) fn slices_text(&self, items: &ItemTree) -> bool {
        is_text_between(items, self.callee.func())
    }

    /// What the call may put where argument `into` leads, `before` being the loans each argument
    /// holds: the places it changes through the argument, and the loans they may keep, of the
    /// other arguments and of the argument itself, which may be moved within what it reaches.
    pub(super) fn kept(
        &self,
        facts: &Facts<'_>,
        before: &[BTreeSet<usize>],
        into: usize,
        h: &Holders,
    ) -> (BTreeSet<usize>, [BTreeSet<usize>; 2]) {
        let (permits, merged, count) = (&self.permits, self.merged, before.len());
        // What the other arguments hold, and what the argument itself does,
        // which may be moved within what it reaches.
        let mut given = [BTreeSet::new(), BTreeSet::new()];
        for (from, f) in before.iter().enumerate() {
            let flow = if merged && from > 0 && into > 0 {
                // Which of the tuple's parts is which is not known here.
                (1..count)
                    .flat_map(|a| (1..count).map(move |b| (a, b)))
                    .filter(|(a, b)| a != b)
                    .map(|(a, b)| permits.keeps(a, b))
                    .max()
                    .unwrap_or(Flow::No)
                    .max(Flow::Held)
            } else {
                permits.keeps(from, into)
            };
            let same = (from == into) as usize;
            given[same].extend(self.carried(facts, from, flow, f, h));
        }
        // The places the call may change through the argument: where its
        // signature shows it changes only what the borrow points to, not those
        // that holds borrows of.
        let mut through = before[into].clone();
        if !merged && permits.outer(into) {
            let inner = facts.permitted(Flow::Held, true, &through, h);
            through.retain(|l| !inner.contains(l));
        }
        // A task may borrow the scope it is in: a sibling it joins.
        if is_spawn(facts.items, self.callee.func()) {
            given[0].retain(|g| !through.contains(g));
        }
        (through, given)
    }

    /// What the call's result and its error, put in `places`, hold of each argument, which hold the
    /// loans `after`: what the signature permits, where their types, as the body has them, can
    /// hold a borrow. A task's result is what its closure gave: it holds what the closure held,
    /// and not the scope the task borrows (`task.scope.2`).
    pub(super) fn given_back(
        &self,
        facts: &Facts<'_>,
        places: [Option<&Place>; 2],
        after: &[BTreeSet<usize>],
        h: &Holders,
    ) -> [BTreeSet<usize>; 2] {
        let joins = is_join(facts.items, self.callee.func());
        let mut out = [BTreeSet::new(), BTreeSet::new()];
        for (k, place) in places.into_iter().enumerate() {
            let Some(place) = place else { continue };
            let ty = facts.body.place_ty(facts.items, place);
            if !facts.may_borrow(&ty) {
                continue;
            }
            // What a closure fails with where its bound names no error: nothing.
            if k == 1
                && matches!(&ty, Ty::Assoc(a)
                    if facts.items.lang(LangTrait::FnOnce) == Some(a.trait_ref.trait_)
                        && &*a.name == "Fails")
            {
                continue;
            }
            for (i, f) in after.iter().enumerate() {
                let flow = match k {
                    0 => self.permits.result(i),
                    _ => self.permits.error(i),
                };
                for li in self.carried(facts, i, flow, f, h) {
                    if (self.unknown[i] || facts.may_hold(&ty, li))
                        && facts.may_carry(&ty, li)
                        && !(joins && facts.of_scope(li))
                    {
                        out[k].insert(li);
                    }
                }
            }
        }
        out
    }

    /// The places the call is given as its arguments `args`, and which of them it takes
    /// as a plain borrow, as it is declared.
    pub(super) fn places_given<'o>(
        &self,
        facts: &Facts<'_>,
        args: &'o [Operand],
    ) -> (Vec<&'o Place>, Vec<bool>) {
        let func = self.callee.func();
        let sig = &facts.items.fns[func];
        let closure_call = closure_trait(facts.items, func).is_some();
        (args.iter().enumerate())
            .filter_map(|(i, a)| match a {
                Operand::Copy(p) | Operand::Move(p) => Some((
                    p,
                    match (closure_call, facts.body.place_ty(facts.items, p)) {
                        // A closure's arguments are of the types its body declares,
                        // passed as one tuple.
                        (true, _) if i == 0 => false,
                        (true, Ty::Tuple(ts)) => ts.iter().all(|t| {
                            matches!(t, Ty::Ref(..))
                                || !(facts.items.gives_heap(t) || facts.may_allocate(t))
                        }),
                        (true, _) => false,
                        (false, _) => {
                            matches!(sig.params.get(i).map(|p| &p.ty), Some(Ty::Ref(..)))
                        }
                    },
                )),
                Operand::Const(_) => None,
            })
            .unzip()
    }

    /// The loans of argument `from` of a call that its signature permits to be somewhere, by
    /// `flow` ([`Facts::permitted`]), where the argument's type here can hold a borrow.
    fn carried(
        &self,
        facts: &Facts<'_>,
        from: usize,
        flow: Flow,
        f: &BTreeSet<usize>,
        h: &Holders,
    ) -> BTreeSet<usize> {
        let permits = &self.permits;
        let by_ref = permits.by_ref(from) && (from == 0 || !self.merged);
        facts.permitted(flow, by_ref, f, h)
    }
}

/// The closure trait `func` is the method of, if it is one's.
fn closure_trait(items: &ItemTree, func: FnId) -> Option<LangTrait> {
    let of = items.trait_of(func)?;
    [LangTrait::Fn, LangTrait::FnMut, LangTrait::FnOnce]
        .into_iter()
        .find(|&l| items.lang(l) == Some(of))
}

/// For a closure's call in block `b`: the closure, then each of its arguments, which the
/// call passes as one tuple the block builds.
fn closure_args(
    body: &Body,
    items: &ItemTree,
    b: usize,
    callee: &Callee,
    args: &[Operand],
) -> Option<Vec<Operand>> {
    closure_trait(items, callee.func())?;
    let [this, tuple] = args else {
        return None;
    };
    // No arguments: the empty tuple.
    let (Operand::Move(tuple) | Operand::Copy(tuple)) = tuple else {
        return Some(vec![this.clone()]);
    };
    if !tuple.projection.is_empty() {
        return None;
    }
    let parts = (body.blocks[b].statements.iter().rev()).find_map(|st| match st {
        Statement::Assign(p, Rvalue::Aggregate(_, ops)) if p == tuple => Some(ops),
        _ => None,
    })?;
    let mut out = vec![this.clone()];
    out.extend(parts.iter().cloned());
    Some(out)
}

/// For each argument of a call of `callee`: whether the callee does not know its type,
/// which is or holds a type parameter, an associated type or a `dyn` or `impl Trait`
/// value as the callee declares it. What the types the call is made with say a borrow
/// can be of ([`ItemTree::may_borrow_of`]) says nothing of such an argument: the callee
/// is written for every type, and may give the bytes of any (`core::gpu::bytes`, a
/// `&[u8]` of a `&T`).
fn unknown_to(items: &ItemTree, callee: &Callee, count: usize, merged: bool) -> Vec<bool> {
    let sig = &items.fns[callee.func()];
    (0..count)
        .map(|i| {
            !merged
                && sig.params.get(i).is_some_and(|p| {
                    items.holds_where(&p.ty, &|t| {
                        matches!(
                            t,
                            Ty::Param(..) | Ty::Assoc(_) | Ty::Opaque(_) | Ty::Dyn(..)
                        )
                    })
                })
        })
        .collect()
}

/// Whether `func` is the prelude's `Task::join`.
fn is_join(items: &ItemTree, func: FnId) -> bool {
    let sig = &items.fns[func];
    sig.name == "join"
        && matches!(sig.container, Container::Impl(k) if {
            let i = &items.impls[k];
            i.src == Src::Prelude
                && i.trait_ref.is_none()
                && i.self_ty.adt().is_some_and(|a| items.adts[a].name == "Task")
        })
}

/// Whether `func` is the prelude's `Scope::spawn` (`task.spawn.1`).
fn is_spawn(items: &ItemTree, func: FnId) -> bool {
    let sig = &items.fns[func];
    sig.name == "spawn"
        && matches!(sig.container, Container::Impl(k) if {
            let i = &items.impls[k];
            i.src == Src::Prelude
                && i.trait_ref.is_none()
                && i.self_ty.adt().is_some_and(|a| items.lang(LangType::Scope) == Some(a))
        })
}

/// Whether `func` is the prelude's `str::between`, which `&s[a..b]` calls (`text.pos.1`).
fn is_text_between(items: &ItemTree, func: FnId) -> bool {
    let sig = &items.fns[func];
    sig.name == "between"
        && matches!(sig.container, Container::Impl(k) if {
            let i = &items.impls[k];
            i.src == Src::Prelude && i.trait_ref.is_none() && i.self_ty == Ty::Str
        })
}
