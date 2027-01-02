//! Calls: what a callee names, its signature instantiated, and its arguments checked.

use crate::items::{LangTrait, LangType};
use moddil_cast::Fit;
use moddil_syntax::TextRange;

use crate::hir::{ExprId, ExprKind};
use crate::items::{Container, Def, FnSig, Placement, Vis};
use crate::modules::Member;
use crate::traits::Answer;
use crate::ty::TraitRef;
use crate::{AdtId, Callee, Code, Diagnostic, FnId, Item, ModuleId, TraitId, Ty};

use super::{Checker, index};

impl Checker<'_> {
    /// A component's code calls another component's functions only through its client
    /// (`dist.client.1`): E0708 for a direct call.
    fn across_components(&mut self, func: FnId, range: TextRange) {
        use super::placement::component_of;
        let here = match self.owner.owner() {
            Item::Fn(f) => self.items.fns[f].module,
            Item::Test(t) => self.items.tests[t].module,
            _ => return,
        };
        let callee = &self.items.fns[func];
        if callee.component_code {
            if let Some(operation) = self.operation_of(func) {
                self.secret_to_client(here, operation, range);
                self.untrusted_from_caller(here, operation, range);
            }
            return;
        }
        if !callee.src.is_file() {
            return;
        }
        let (Some((mine, _)), Some((theirs, _))) = (
            component_of(self.items, here),
            component_of(self.items, callee.module),
        ) else {
            return;
        };
        if mine == theirs {
            return;
        }
        let path = self.items.modules[theirs].path.join("::");
        let name = callee.name.clone();
        self.report(
            Code::E0708,
            range,
            format!(
                "`{name}` is another component's: call it through its client, \
                 `{path}::client().{name}(…)`"
            ),
        );
    }

    /// The operation a call of `func`, a function of a component's generated code, sends to
    /// (`dist.remote.1`): the component's `pub fn` a method of its client is named after. The
    /// rest of the code is for no operation: `client()`, and the client's `within` and
    /// `retries`, which set how its calls are made (`dist.deadline.1`, `dist.retry.1`).
    fn operation_of(&self, func: FnId) -> Option<FnId> {
        let method = &self.items.fns[func];
        if !matches!(method.container, Container::Impl(_)) {
            return None;
        }
        let entry = self.items.modules[method.module].items.get(&method.name)?;
        match entry.def {
            Def::Fn(f) if entry.vis == Vis::Pub && self.items.fns[f].src.is_file() => Some(f),
            _ => None,
        }
    }

    /// `remote::Untrusted` (`dist.trust.1`) as the mod of module `m` names it: the struct of
    /// the mod it depends on as `remote`, as a component's generated code names that mod.
    fn untrusted(&self, m: ModuleId) -> Option<AdtId> {
        let remote = self.items.dependency(m, moddil_syntax::REMOTE)?;
        match self.items.member(remote, "Untrusted", m) {
            Member::Found(Def::Adt(a)) => Some(a),
            _ => None,
        }
    }

    /// A `client` component's call through another component's client to `operation`, whose
    /// result or errors carry a `Secret` (`dist.trust.2`): E0710.
    fn secret_to_client(&mut self, here: ModuleId, operation: FnId, range: TextRange) {
        use super::placement::component_of;
        let callee = &self.items.fns[operation];
        let (Some((mine, Placement::Client)), Some((theirs, _))) = (
            component_of(self.items, here),
            component_of(self.items, callee.module),
        ) else {
            return;
        };
        if mine == theirs {
            return;
        }
        let mut seen = Vec::new();
        let carries = std::iter::once(&callee.ret)
            .chain(callee.fails.members().iter())
            .any(|t| secret_in(self.items, t, &mut seen));
        if !carries {
            return;
        }
        let name = callee.name.clone();
        let client = self.items.modules[mine].path.join("::");
        self.report(
            Code::E0710,
            range,
            format!(
                "`{name}` gives a `Secret`, which never crosses to a `client` component, and \
                 `{client}` is one"
            ),
        );
    }

    /// A `client` or `peer` component's call through another component's client to
    /// `operation`, which takes an argument other than as `remote::Untrusted<T>` or a refined
    /// type, which decoding checks (`dist.trust.1`): E0711, for the first such parameter.
    fn untrusted_from_caller(&mut self, here: ModuleId, operation: FnId, range: TextRange) {
        use super::placement::component_of;
        let callee = &self.items.fns[operation];
        let (Some((mine, placement)), Some((theirs, _))) = (
            component_of(self.items, here),
            component_of(self.items, callee.module),
        ) else {
            return;
        };
        if mine == theirs || !matches!(placement, Placement::Client | Placement::Peer) {
            return;
        }
        let untrusted = self.untrusted(callee.module);
        let trusted = |t: &Ty| match t {
            Ty::Refined(..) => true,
            Ty::Adt(a, ..) => Some(*a) == untrusted,
            _ => false,
        };
        let Some(p) = callee.params.iter().find(|p| !trusted(&p.ty)) else {
            return;
        };
        let (name, param, ty) = (
            callee.name.clone(),
            p.name.clone().unwrap_or_default(),
            p.ty.clone(),
        );
        let caller = self.items.modules[mine].path.join("::");
        let shown = self.show(&ty);
        self.report(
            Code::E0711,
            range,
            format!(
                "`{caller}` is a `{}` component, which the others do not trust, and `{name}` \
                 takes `{param}` as `{shown}`: take it as `remote::Untrusted<{shown}>`, or as a \
                 refined type, which decoding checks",
                placement.name()
            ),
        );
    }

    /// The parameter types and return type of `sig` with type arguments `args`, after bounds on
    /// the arguments are recorded for checking.
    pub(super) fn instantiate_sig(
        &mut self,
        func: FnId,
        args: &[Ty],
        range: TextRange,
    ) -> (Vec<Ty>, Ty) {
        self.across_components(func, range);
        let sig: &FnSig = &self.items.fns[func];
        let params: Vec<Ty> = sig.params.iter().map(|p| p.ty.subst(args)).collect();
        let mut ret = sig.ret.subst(args);
        // A function returning `impl Trait` that calls itself, with its own type parameters,
        // gets the type its body gives (`type.impl.ret.4`).
        if let Some((f, h)) = self.self_opaque.clone()
            && f == func
            && matches!(&sig.ret, Ty::Opaque(o) if o.func == f)
        {
            let identity = sig.generics.identity();
            if args
                .iter()
                .zip(&identity)
                .all(|(a, p)| self.solver.unify(a, p))
            {
                ret = h;
            }
        }
        // A unit parameter bounded by a dimension takes a unit of it (`unit.param.3`).
        for (p, a) in sig.generics.params.iter().zip(args) {
            if let Some(d) = &p.dim {
                self.dim_reqs.push((a.clone(), d.clone(), range));
            }
        }
        for p in sig.generics.preds.clone() {
            let (ty, tr) = (p.ty.subst(args), p.trait_ref.subst(args));
            // A closure bound that lists control effects takes them (`expr.closure.control.1`).
            if p.control != 0 {
                self.bounds.lists(ty.clone(), p.control);
            }
            // What a closure bound declares of the closure's parameters and result, as the
            // function wrote it (`view.borrow.2`).
            if self.closure_trait(tr.trait_).is_some() {
                let seen = match p.trait_ref.args.first() {
                    Some(Ty::Tuple(ts)) => p.seen(self.items, ts),
                    _ => Vec::new(),
                };
                // Whether the bound is `FnOnce`: one that is `Fn` or `FnMut` too may call
                // the closure again (`view.borrow.7`).
                let once = self.items.lang(LangTrait::FnOnce) == Some(tr.trait_);
                self.bounds.declares(ty.clone(), seen, once);
            }
            for (i, fixed) in &p.assoc {
                let name = self.items.traits[tr.trait_].assoc[*i as usize].0.clone();
                let a = Ty::Assoc(std::sync::Arc::new(crate::ty::AssocTy {
                    self_ty: ty.clone(),
                    trait_ref: tr.clone(),
                    index: *i,
                    name: name.as_str().into(),
                }));
                self.assoc_eqs.push((a, fixed.subst(args), range));
            }
            self.require_bound(&p, args, range);
        }
        (params, ret)
    }

    /// Type arguments for a function's own parameters: those written (`want` of them), or new
    /// variables.
    pub(super) fn own_args(
        &mut self,
        given: Option<&[Ty]>,
        want: usize,
        range: TextRange,
        name: &str,
    ) -> Vec<Ty> {
        match given {
            Some(g) => {
                let mut ds = Vec::new();
                let ok = crate::resolve::arity(&format!("`{name}`"), want, g.len(), range, &mut ds);
                self.out.diagnostics.extend(ds);
                if ok {
                    g.iter().map(|t| self.instantiate(t)).collect()
                } else {
                    vec![Ty::Error; want]
                }
            }
            None => self.solver.fresh_n(want),
        }
    }

    /// Reports E0412 if `func` is a destructor, which is run by dropping, not by calling.
    fn not_drop(&mut self, func: FnId, range: TextRange) {
        let drop = self.items.lang(LangTrait::Drop);
        if drop.is_some() && self.items.trait_of(func) == drop {
            self.report(
                Code::E0412,
                range,
                "a destructor runs when its value is dropped, and cannot be called: to end a \
                 value early, write `drop(x)`",
            );
        }
    }

    /// What a callee expression calls: its function and type arguments.
    pub(super) fn callee(&mut self, callee: ExprId) -> Option<Callee> {
        let range = self.range(callee);
        match self.body.exprs[callee].kind.clone() {
            ExprKind::Fn { func, args } => {
                let args: Vec<Ty> = args.iter().map(|a| self.instantiate(a)).collect();
                Some(Callee::Fn { func, args })
            }
            ExprKind::TraitFn {
                func,
                trait_args,
                args,
                ..
            } => {
                let sig = &self.items.fns[func];
                let own = sig.generics.params.len() - sig.generics.parent as usize;
                let name = sig.name.clone();
                let mut all = vec![self.fresh()];
                all.extend(trait_args.iter().map(|a| self.instantiate(a)));
                all.extend(self.own_args(args.as_deref(), own, range, &name));
                Some(Callee::Trait { func, args: all })
            }
            ExprKind::AssocFn {
                ty,
                name,
                name_range,
                args,
            } => {
                let ty = self.instantiate(&ty);
                self.assoc_fn(&ty, &name, name_range, args.as_deref())
            }
            _ => None,
        }
    }

    /// `Type::name`: a function of an inherent impl of `ty`, or else a method of a trait `ty`
    /// implements.
    fn assoc_fn(
        &mut self,
        ty: &Ty,
        name: &str,
        range: TextRange,
        given: Option<&[Ty]>,
    ) -> Option<Callee> {
        let items = self.items;
        for imp in &items.impls {
            if imp.trait_ref.is_some() {
                continue;
            }
            // The function without `self`, rather than a method of the same name
            // (`item.impl.same-name.1`).
            let named = |f: &&FnId| items.fns[**f].name == name;
            let Some(&f) = imp
                .methods
                .iter()
                .filter(named)
                .find(|&&f| items.fns[f].self_kind.is_none())
                .or_else(|| imp.methods.iter().find(named))
            else {
                continue;
            };
            let saved = self.solver.table.clone();
            let mut args = self.solver.fresh_n(imp.generics.params.len());
            if self.solver.unify(&imp.self_ty.subst(&args), ty) {
                let sig = &items.fns[f];
                let own = sig.generics.params.len() - sig.generics.parent as usize;
                args.extend(self.own_args(given, own, range, name));
                self.method_visible(f, range);
                return Some(Callee::Fn { func: f, args });
            }
            self.solver.table = saved;
        }
        let mut found: Vec<(FnId, Vec<Ty>)> = Vec::new();
        // Why a refinement does not have the function from its base's trait, if that is why.
        let mut refused = None;
        for (t, def) in items.traits.entries() {
            let Some(&f) = def.methods.iter().find(|&&f| items.fns[f].name == name) else {
                continue;
            };
            let trait_args = self.solver.fresh_n(def.generics.params.len() - 1);
            let trait_ref = TraitRef {
                trait_: t,
                name: def.name.as_str().into(),
                args: trait_args.clone().into(),
            };
            let saved = self.solver.table.clone();
            let answer = self.solver.implements(ty, &trait_ref);
            self.solver.table = saved;
            if answer != Answer::No {
                let mut args = vec![ty.clone()];
                args.extend(trait_args);
                found.push((f, args));
            } else if refused.is_none() {
                refused = self.solver.why_not_inherited(ty, &trait_ref);
            }
        }
        match found.len() {
            0 => {
                let t = self.show(ty);
                let (code, what) = match &t {
                    Ty::Adt(a, ..) if items.adts[*a].is_enum => {
                        (Code::E0101, "variant or function")
                    }
                    _ => (Code::E0403, "function"),
                };
                let why = match refused {
                    Some(why) => format!(" ({why})"),
                    None => String::new(),
                };
                self.report(
                    code,
                    range,
                    format!("`{t}` has no {what} called `{name}`{why}"),
                );
                None
            }
            1 => {
                let (f, mut args) = found.pop().expect("one");
                let sig = &items.fns[f];
                let own = sig.generics.params.len() - sig.generics.parent as usize;
                args.extend(self.own_args(given, own, range, name));
                Some(Callee::Trait { func: f, args })
            }
            _ => {
                let names: Vec<String> = found
                    .iter()
                    .filter_map(|(f, _)| items.trait_of(*f))
                    .map(|t| format!("`{}::{name}`", items.traits[t].name))
                    .collect();
                let t = self.show(ty);
                self.report(
                    Code::E0410,
                    range,
                    format!(
                        "more than one trait gives `{t}` a function `{name}`: write {}",
                        names.join(" or ")
                    ),
                );
                None
            }
        }
    }

    /// Checks the arguments of a call of variadic C function `func` (`ffi.variadic.1`): one for
    /// each of `params`, in their order, and after them any number of C's scalars.
    fn variadic_args(&mut self, range: TextRange, func: FnId, params: &[Ty], args: &[ExprId]) {
        let sig = &self.items.fns[func];
        if args.len() < params.len() {
            let d = Diagnostic::error(
                Code::E0202,
                range,
                format!(
                    "`{}` takes at least {} argument{}, but {} {} given",
                    sig.name,
                    params.len(),
                    if params.len() == 1 { "" } else { "s" },
                    args.len(),
                    if args.len() == 1 { "was" } else { "were" },
                ),
            )
            .with_label(sig.name_range, "defined here");
            self.out.diagnostics.push(d);
        }
        for (i, &a) in args.iter().enumerate() {
            if let Some((name, at)) = self.body.labels.get(&a).cloned() {
                self.report(
                    Code::E0215,
                    at,
                    format!("a variadic C function's arguments are by position, not `{name}:`"),
                );
            }
            match params.get(i) {
                Some(t) => {
                    self.check_arg(a, t);
                }
                None => {
                    self.infer(a);
                    self.deferred.push(super::finish::Deferred::Variadic(a));
                }
            }
        }
    }

    /// Checks the arguments of a call of `func` with parameter types `params`.
    pub(super) fn args(
        &mut self,
        e: ExprId,
        range: TextRange,
        func: FnId,
        params: &[Ty],
        args: &[ExprId],
    ) {
        let sig = &self.items.fns[func];
        let offset = sig.params.len().saturating_sub(params.len());
        if sig.is_variadic() {
            self.variadic_args(range, func, params, args);
            return;
        }
        let named = args.iter().any(|a| self.body.labels.contains_key(a));
        let defaults = (offset..sig.params.len()).any(|k| self.items.default_of(func, k).is_some());
        if named || defaults || sig.rest.is_some() {
            self.arranged_args(e, range, func, params, args, offset);
            return;
        }
        if args.len() != params.len() {
            let d = Diagnostic::error(
                Code::E0202,
                range,
                format!(
                    "`{}` takes {} argument{}, but {} {} given",
                    sig.name,
                    params.len(),
                    if params.len() == 1 { "" } else { "s" },
                    args.len(),
                    if args.len() == 1 { "was" } else { "were" },
                ),
            )
            .with_label(sig.name_range, "defined here");
            self.out.diagnostics.push(d);
        }
        let met = self.met_as_one(params, args);
        let mut later = Vec::new();
        for (i, &a) in args.iter().enumerate() {
            match params.get(i) {
                Some(_) if met.contains(&i) => {}
                Some(t) if self.awaits_others(a, t) => later.push((a, t)),
                Some(t) => {
                    self.check_arg(a, t);
                }
                None => {
                    self.infer(a);
                }
            }
        }
        for (a, t) in later {
            self.check_arg(a, t);
        }
    }

    /// Whether argument `a`, given for a parameter of type `t`, is a closure one of whose
    /// parameters is written with no type, and the bound it is given for does not say it yet:
    /// it is checked after the other arguments, which may (`expr.closure.param.1`).
    fn awaits_others(&mut self, a: ExprId, t: &Ty) -> bool {
        let ExprKind::Closure { params, .. } = &self.body.exprs[a].kind else {
            return false;
        };
        let untyped: Vec<bool> = params.iter().map(|(_, t)| t.is_none()).collect();
        if !untyped.contains(&true) {
            return false;
        }
        let (hints, _) = self.closure_hint(Some(t), untyped.len());
        hints.iter().zip(untyped).any(|(h, untyped)| {
            let table = &self.solver.table;
            let unknown = |t: &Ty| matches!(t, Ty::Infer(_)) && table.lit_kind(t).is_none();
            untyped && table.resolve(h).any(&unknown)
        })
    }

    /// The arguments checked here, before the others, by index: borrows given for parameters
    /// that borrow one type parameter (`swap`'s two `&mut T`), one of them of a refined value
    /// and another of its base. The type parameter is then the base, whichever is written
    /// first, and the refined value is lent as it (`refine.base.1`): the call asks its
    /// predicate when it returns, as of any it is lent so (`refine.base.3`).
    fn met_as_one(&mut self, params: &[Ty], args: &[ExprId]) -> Vec<usize> {
        let mut of: Vec<(usize, u32)> = Vec::new();
        for (i, (t, &a)) in params.iter().zip(args).enumerate() {
            let borrows = matches!(
                self.body.exprs[a].kind,
                ExprKind::Ref { .. } | ExprKind::Local(_)
            );
            if borrows
                && let Ty::Ref(_, to) = self.norm(t)
                && let Ty::Infer(v) = self.norm(&to)
            {
                of.push((i, v));
            }
        }
        of.retain({
            let all = of.clone();
            move |&(i, v)| all.iter().any(|&(j, w)| i != j && v == w)
        });
        let mut met: Vec<(usize, usize, Ty)> = Vec::new();
        for (i, _) in of {
            let t = self.infer(args[i]);
            met.push((self.refined_times(&t), i, t));
        }
        met.sort_by_key(|&(times, i, _)| (times, i));
        for (_, i, t) in &met {
            self.meets(args[*i], t, &params[*i], true);
        }
        met.into_iter().map(|(_, i, _)| i).collect()
    }

    /// How many refinements deep what the borrow `t` points to is: 0 for a type that is none,
    /// and the most for one not known yet.
    fn refined_times(&mut self, t: &Ty) -> usize {
        let Ty::Ref(_, to) = self.norm(t) else {
            return 0;
        };
        let mut to = self.norm(&to);
        let mut times = 0;
        while matches!(to, Ty::Refined(..)) {
            to = self.norm(&self.items.base(&to));
            times += 1;
        }
        match to {
            Ty::Infer(_) if self.solver.table.lit_kind(&to).is_none() => usize::MAX,
            _ => times,
        }
    }

    /// The trait's method `name` of lang trait `l`.
    fn lang_method(&self, l: LangTrait, name: &str) -> Option<(TraitId, FnId)> {
        let t = self.items.lang(l)?;
        let f = self.items.traits[t]
            .methods
            .iter()
            .copied()
            .find(|&f| self.items.fns[f].name == name)?;
        Some((t, f))
    }

    /// Whether a `for` over a value of type `ty` lends its items (`expr.for.lend.1`): `ty` is
    /// a `Lender`, and nothing `IntoIterator` makes an iterator of.
    fn lends(&mut self, ty: &Ty) -> bool {
        let items = self.items;
        let (Some(lender), Some(into)) = (
            items.lang(LangTrait::Lender),
            items.lang(LangTrait::IntoIterator),
        ) else {
            return false;
        };
        let of = |t: TraitId| TraitRef {
            trait_: t,
            name: items.traits[t].name.as_str().into(),
            args: Vec::new().into(),
        };
        let saved = self.solver.table.clone();
        let is = matches!(self.solver.implements(ty, &of(lender)), Answer::Yes(_));
        self.solver.table = saved.clone();
        let iterates = !matches!(self.solver.implements(ty, &of(into)), Answer::No);
        self.solver.table = saved;
        is && !iterates
    }

    /// Whether `IntoIterator` may make an iterator of a value of type `ty`.
    fn iterates(&mut self, ty: &Ty) -> bool {
        let Some(into) = self.items.lang(LangTrait::IntoIterator) else {
            return false;
        };
        let of = TraitRef {
            trait_: into,
            name: self.items.traits[into].name.as_str().into(),
            args: Vec::new().into(),
        };
        let saved = self.solver.table.clone();
        let iterates = !matches!(self.solver.implements(ty, &of), Answer::No);
        self.solver.table = saved;
        iterates
    }

    /// What a `for` over a value of type `t` takes it as: a borrow of a refined value as one of
    /// its base, where the base's is what is iterated (`refine.base.1`). Over a `&` it gives
    /// shared borrows. Over a `&mut` the iterator could change the value after the call that
    /// makes it was checked, which `lent.rs` reports as of any such call (E0322).
    fn iterated(&mut self, t: Ty) -> Ty {
        let Ty::Ref(m, of) = &t else { return t };
        let mut of = self.norm(of);
        if !matches!(of, Ty::Refined(..)) || self.iterates(&t) {
            return t;
        }
        while matches!(of, Ty::Refined(..)) {
            of = self.norm(&self.items.base(&of));
            let base = Ty::reference(*m, of.clone());
            if self.iterates(&base) {
                return base;
            }
        }
        t
    }

    /// The call that makes a `for` loop's iterator, of `arg`: `IntoIterator::into_iter`, or
    /// of a lender the lender itself, whose `Lender::next` call `next` is then
    /// (`expr.for.lend.1`). Which it is depends on `arg`'s type, so that is inferred first.
    fn for_init(&mut self, e: ExprId, callee: ExprId, arg: ExprId, next: ExprId) -> Ty {
        let range = self.range(e);
        let t = self.infer(arg);
        let t = self.norm(&t);
        let t = self.iterated(t);
        let lend = self.items.prelude_fn("__lend");
        // A `&mut` borrow of a lender lends its items too, and leaves the lender to its
        // owner: the loop's `next` is then of what the borrow points to.
        let through = match (&t, self.items.prelude_fn("__lend_mut")) {
            (Ty::Ref(true, inner), Some(func)) if !self.lends(&t) && self.lends(inner) => {
                let iterates = self.iterates(&t);
                (!iterates).then(|| (func, (**inner).clone()))
            }
            _ => None,
        };
        let target = match lend {
            _ if through.is_some() => {
                let (func, lender) = through.expect("a borrowed lender");
                self.lending.insert(next);
                if let ExprKind::Call { args, .. } = &self.body.exprs[next].kind
                    && let Some(&borrow) = args.first()
                {
                    self.out.field_derefs.insert(borrow);
                }
                Callee::Fn {
                    func,
                    args: vec![lender],
                }
            }
            Some(func) if self.lends(&t) => {
                self.lending.insert(next);
                Callee::Fn {
                    func,
                    args: vec![t.clone()],
                }
            }
            _ => match self.callee(callee) {
                Some(c) => c,
                None => return Ty::Error,
            },
        };
        self.out.expr_types[index(callee)] = Ty::Unit;
        let func = target.func();
        let (params, ret) = self.instantiate_sig(func, target.args(), range);
        self.needs_of_call(e, func, target.args(), range);
        let targs = target.args().to_vec();
        self.out.calls.insert(e, target);
        // The parameter is `Self`, which is the argument's type.
        if let Some(p) = params.first() {
            self.solver.unify(p, &t);
        }
        self.settle_assoc_eqs();
        self.fallible_call(e, func, &targs, range);
        self.norm(&ret)
    }

    pub(super) fn call(&mut self, e: ExprId, callee: ExprId, args: &[ExprId]) -> Ty {
        let range = self.range(e);
        if let (Some(&next), [arg]) = (self.body.for_inits.get(&e), args) {
            return self.for_init(e, callee, *arg, next);
        }
        // A lender's `next`, in a `for` over one.
        let lent = match self.lang_method(LangTrait::Lender, "next") {
            Some((_, func)) if self.lending.contains(&e) => Some(Callee::Trait {
                func,
                args: vec![self.fresh()],
            }),
            _ => None,
        };
        let Some(target) = lent.or_else(|| self.callee(callee)) else {
            if !matches!(
                self.body.exprs[callee].kind,
                ExprKind::AssocFn { .. } | ExprKind::Missing
            ) && let Some(t) = self.closure_call(e, callee, args)
            {
                return t;
            }
            if !matches!(
                self.body.exprs[callee].kind,
                ExprKind::AssocFn { .. } | ExprKind::Missing
            ) {
                let t = self.infer(callee);
                let t = self.show(&t);
                if t != Ty::Error {
                    self.report(
                        Code::E0203,
                        self.range(callee),
                        format!("this is a `{t}`, not a function"),
                    );
                }
            }
            for &a in args {
                self.infer(a);
            }
            return Ty::Error;
        };
        self.out.expr_types[index(callee)] = Ty::Unit;
        let func = target.func();
        // A path to a type's item, not called, is a const's value (`item.const.assoc.1`).
        if self.body.const_paths.contains(&e) && !self.items.fns[func].is_const_item() {
            self.out
                .diagnostics
                .push(Diagnostic::unsupported(range, "a function used as a value"));
            return Ty::Error;
        }
        self.not_drop(func, range);
        // A C function is called only in an `unsafe` block (`ffi.extern.1`).
        if self.items.fns[func].is_c() && !self.body.in_unsafe.contains(&e) {
            self.report(
                Code::E0218,
                range,
                "a C function is called only in an `unsafe(\"why\") { … }` block: nothing checks \
                 what it does",
            );
        }
        // And one marked `#[unsafe]` (`attr.unsafe.1`): it relies on what its caller gives it.
        if self.items.fns[func].unsafe_call && !self.body.in_unsafe.contains(&e) {
            let name = &self.items.fns[func].name;
            self.report(
                Code::E0218,
                range,
                format!(
                    "`{name}` is called only in an `unsafe(\"why\") {{ … }}` block: nothing checks \
                     that what it is given is what it needs"
                ),
            );
        }
        // What says whose a block of memory is, is trusted by every free (`alloc.claim.1`).
        let sig = &self.items.fns[func];
        if sig.src == crate::Src::Prelude
            && matches!(sig.container, Container::Free)
            && matches!(sig.name.as_str(), "claim_memory" | "release_memory")
            && !self.body.in_unsafe.contains(&e)
        {
            let name = sig.name.clone();
            self.report(
                Code::E0218,
                range,
                format!(
                    "`{name}` is called only in an `unsafe(\"why\") {{ … }}` block: nothing \
                     checks that the memory is the allocator's"
                ),
            );
        }
        let (params, ret) = self.instantiate_sig(func, target.args(), range);
        // `Box::new(3)` where a `Box<Pos>` is expected is given a `Pos` (`refine.lit.1`).
        if let Some(x) = self.hints.built.take(e)
            && matches!(ret, Ty::Adt(..))
            && self.solver.can_unify(&ret, &x)
        {
            self.solver.unify(&ret, &x);
        }
        self.needs_of_call(e, func, target.args(), range);
        let targs = target.args().to_vec();
        self.out.calls.insert(e, target);
        self.args(e, range, func, &params, args);
        self.settle_assoc_eqs();
        // After the arguments, since a closure argument's errors are the call's.
        self.fallible_call(e, func, &targs, range);
        self.norm(&ret)
    }

    pub(super) fn method_call(
        &mut self,
        e: ExprId,
        receiver: ExprId,
        name: &str,
        name_range: TextRange,
        given: Option<&[Ty]>,
        args: &[ExprId],
    ) -> Ty {
        let range = self.range(e);
        let rt = self.infer(receiver);
        // A quantity's methods (`unit.method.1`), and text read as one (`unit.parse.1`).
        if name == "parse_quantity"
            && let Some(t) = self.parse_quantity(e, &rt, name_range, given, args)
        {
            return t;
        }
        let call = super::units::MethodCall {
            e,
            receiver,
            name,
            name_range,
            given,
            args,
        };
        if let Some(t) = self.quantity_method(call, &rt) {
            return t;
        }
        // A literal whose type nothing else gives yet has its default here (`num.lit.1`).
        self.solver.table.default_literal(&rt);
        // What a borrow points to is looked through too: a closure's parameter, a `&mut Head`
        // by the bound it is given for, whose `Head` is known only once the call's other
        // arguments are (`refine.base.1`).
        let r = match self.norm(&rt) {
            Ty::Ref(m, to) => Ty::Ref(m, std::sync::Arc::new(self.norm(&to))),
            r => r,
        };
        match r {
            Ty::Error | Ty::Never => {
                for &a in args {
                    self.infer(a);
                }
                return Ty::Error;
            }
            Ty::Infer(_) => {
                for &a in args {
                    self.infer(a);
                }
                return self.unknown(self.range(receiver), "to call a method on it");
            }
            _ => {}
        }
        // A method of what the receiver dereferences to, through `Deref`, if it has none of its
        // own (`expr.method.deref.1`): a `Box`'s value, a lock's guard's.
        let mut lookup = self.solver.lookup_method(&r, name);
        let mut through = None;
        if matches!(lookup, Ok(None))
            && let Some((base, target)) = self.deref_target(&r)
            && let Ok(Some(p)) = self.solver.lookup_method(&target, name)
        {
            lookup = Ok(Some(p));
            through = Some((base, target));
        }
        let r = match &through {
            Some((_, target)) => target.clone(),
            None => r,
        };
        let pick = match lookup {
            Ok(Some(p)) => p,
            Ok(None) if self.show(&r).has_infer() => {
                for &a in args {
                    self.infer(a);
                }
                return self.unknown(self.range(receiver), "to call a method on it");
            }
            Ok(None) => {
                for &a in args {
                    self.infer(a);
                }
                let t = self.show(&r);
                let hint = match r.strip_ref() {
                    Ty::Adt(a, ..)
                        if !self.items.adts[*a].is_enum
                            && self.items.variant(*a, 0).field(name).is_some() =>
                    {
                        format!(": `{name}` is a field; to call it, write `({name})`")
                    }
                    _ => String::new(),
                };
                self.report(
                    Code::E0403,
                    name_range,
                    format!("`{t}` has no method called `{name}`{hint}"),
                );
                return Ty::Error;
            }
            Err(traits) => {
                for &a in args {
                    self.infer(a);
                }
                let t = self.show(&r);
                self.report(
                    Code::E0410,
                    name_range,
                    format!(
                        "more than one trait gives `{t}` a method `{name}` ({}): call it as \
                         `Trait::{name}(x)`",
                        traits.join(", ")
                    ),
                );
                return Ty::Error;
            }
        };
        let sig = &self.items.fns[pick.func];
        let own = sig.generics.params.len() - sig.generics.parent as usize;
        let mut targs = pick.parent_args.clone();
        targs.extend(self.own_args(given, own, name_range, name));
        let target = match &pick.trait_ref {
            Some(_) => Callee::Trait {
                func: pick.func,
                args: targs,
            },
            None => Callee::Fn {
                func: pick.func,
                args: targs,
            },
        };
        self.not_drop(pick.func, name_range);
        self.method_visible(pick.func, name_range);
        // An `Rc` is shared, not cloned (`rc.clone.1`): its `Clone` is for generic code, and
        // for derived and template code, which no one reads as written.
        let written = match self.owner.owner() {
            Item::Fn(i) => {
                let sig = &self.items.fns[i];
                sig.src.is_file() && sig.origin.is_none() && sig.template.is_none()
            }
            _ => true,
        };
        if written
            && name == "clone"
            && pick
                .trait_ref
                .as_ref()
                .is_some_and(|t| self.items.lang(LangTrait::Clone) == Some(t.trait_))
            && let Some(a) = self.norm(r.strip_ref()).adt()
            && [
                self.items.lang(LangType::Rc),
                self.items.lang(LangType::Weak),
            ]
            .contains(&Some(a))
        {
            let ty = self.items.adts[a].name.clone();
            self.report(
                Code::E0417,
                name_range,
                format!(
                    "`{ty}` is shared, not cloned: write `.share()`, which gives another handle \
                     to the same value"
                ),
            );
        }
        let (params, ret) = self.instantiate_sig(pick.func, target.args(), range);
        // The receiver, adjusted to the method's `self`.
        let base = match (&r, pick.adjust.deref) {
            (Ty::Ref(_, inner), true) => (**inner).clone(),
            _ => r.clone(),
        };
        let adjusted = match pick.adjust.autoref {
            None => base,
            Some(m) => Ty::reference(m, base),
        };
        if let Some(p0) = params.first() {
            self.solver.unify(&adjusted, p0);
        }
        let direct = through.is_none();
        if let Some((base, _)) = through {
            let mutable = pick.adjust.autoref == Some(true);
            let (tr, method) = if mutable {
                (LangTrait::DerefMut, "deref_mut")
            } else {
                (LangTrait::Deref, "deref")
            };
            if let Some((trait_ref, func)) = self.op_trait(tr, method) {
                if mutable && self.solver.implements(&base, &trait_ref) == Answer::No {
                    let s = self.show(&base);
                    self.report(
                        Code::E0205,
                        self.range(receiver),
                        format!(
                            "`{name}` takes `&mut self`, and `{s}` does not implement `DerefMut`"
                        ),
                    );
                }
                self.require(base.clone(), trait_ref, range);
                self.out.method_derefs.insert(
                    e,
                    Callee::Trait {
                        func,
                        args: vec![base],
                    },
                );
            }
            if mutable && let Ty::Ref(false, _) = self.norm(&self.out.expr(receiver)) {
                self.report(
                    Code::E0302,
                    self.range(receiver),
                    format!("`{name}` takes `&mut self`, but this is behind a shared borrow (`&`)"),
                );
            } else if mutable && !matches!(self.norm(&self.out.expr(receiver)), Ty::Ref(..)) {
                self.check_mutable(receiver, "borrowed as `&mut`");
            }
        } else if pick.adjust.autoref == Some(true) {
            if pick.adjust.deref {
                if let Ty::Ref(false, _) = r {
                    self.report(
                        Code::E0302,
                        self.range(receiver),
                        format!(
                            "`{name}` takes `&mut self`, but this is behind a shared borrow (`&`)"
                        ),
                    );
                }
            } else {
                self.check_mutable(receiver, "borrowed as `&mut`");
            }
        }
        // A `&mut` borrow lent on to a `&mut self` method is borrowed again where it is.
        if direct
            && let Some(Ty::Ref(true, _)) = params.first().map(|p| self.norm(p))
            && let Ty::Ref(true, _) = self.norm(&self.out.expr(receiver))
        {
            self.check_unique(receiver);
        }
        self.out.adjusts.insert(e, pick.adjust);
        // A task's closure, whose handlers are checked against its scope (`task.with.1`).
        if self.items.fns[pick.func].name == "spawn"
            && let Container::Impl(k) = self.items.fns[pick.func].container
            && let Some(a) = self.items.impls[k].self_ty.adt()
            && self.items.lang(LangType::Scope) == Some(a)
            && let Some(&f) = args.first()
        {
            self.spawns.push((e, receiver, f));
        }
        self.needs_of_call(e, pick.func, target.args(), range);
        let targs = target.args().to_vec();
        self.out.calls.insert(e, target);
        let func = pick.func;
        self.args(e, range, func, params.get(1..).unwrap_or(&[]), args);
        self.settle_assoc_eqs();
        self.fallible_call(e, func, &targs, range);
        self.norm(&ret)
    }
}

impl Checker<'_> {
    /// For a receiver of type `r` (or a borrow of one) that implements `Deref`: that type, and
    /// what it dereferences to.
    pub(super) fn deref_target(&mut self, r: &Ty) -> Option<(Ty, Ty)> {
        let base = self.norm(r.strip_ref());
        if !matches!(base, Ty::Adt(..)) {
            return None;
        }
        let (trait_ref, _) = self.op_trait(LangTrait::Deref, "deref")?;
        if self.solver.implements(&base, &trait_ref) == Answer::No {
            return None;
        }
        let def = &self.items.traits[trait_ref.trait_];
        let i = def.assoc.iter().position(|(n, _)| n == "Output")?;
        let out = Ty::Assoc(std::sync::Arc::new(crate::ty::AssocTy {
            self_ty: base.clone(),
            trait_ref,
            index: i.fit::<u32>(),
            name: "Output".into(),
        }));
        let target = self.norm(&out);
        Some((base, target))
    }

    /// The named arguments `named` (each its name and its position in `args`) given to a
    /// `#[rest]` parameter of type `ty`, a `Vec<(&str, T)>` (`expr.call.rest.1`): each is a
    /// `T`, or a value of a type that is `Into<T>`, which the call converts.
    fn rest_given(
        &mut self,
        ty: &Ty,
        named: &[(String, usize)],
        args: &[ExprId],
    ) -> super::RestArgs {
        let ty = self.norm(ty);
        let elem = crate::items::rest_elem(&ty).map_or(Ty::Error, |t| self.norm(&t));
        let into = self.op_trait(LangTrait::Into, "into");
        let mut given = Vec::new();
        for (name, i) in named {
            let a = args[*i];
            let found = self.infer(a);
            let mut found = self.norm(&found);
            // A number literal that is not to be a `T` is an `int` or an `f64`, as one is
            // where nothing says its type.
            if !matches!(elem, Ty::Int | Ty::Num(_))
                && let Some(kind) = self.solver.table.lit_kind(&found)
            {
                let default = match kind {
                    crate::Lit::Float => Ty::Num(crate::ty::Num::F64),
                    _ => Ty::Int,
                };
                if self.coerce(&found, &default) {
                    found = default;
                }
            }
            let convert = into.as_ref().and_then(|(tr, m)| {
                let tr = TraitRef {
                    trait_: tr.trait_,
                    name: tr.name.clone(),
                    args: std::sync::Arc::from(vec![elem.clone()]),
                };
                (found != elem && matches!(self.solver.implements(&found, &tr), Answer::Yes(_)))
                    .then(|| Callee::Trait {
                        func: *m,
                        args: vec![found.clone(), elem.clone()],
                    })
            });
            if convert.is_none() && !self.coerce(&found, &elem) {
                self.mismatch(a, &elem, &found);
            }
            given.push((name.clone(), *i, convert));
        }
        super::RestArgs {
            ty,
            elem,
            args: given,
        }
    }

    /// The arguments of a call of `func` that names some, or leaves some out for their
    /// defaults (`expr.call.named.1`, `expr.call.default.1`): positional ones first, then named
    /// ones in any order, each matched with its parameter; `offset` parameters (a receiver) are
    /// passed otherwise.
    fn arranged_args(
        &mut self,
        e: ExprId,
        range: TextRange,
        func: FnId,
        params: &[Ty],
        args: &[ExprId],
        offset: usize,
    ) {
        let sig = &self.items.fns[func];
        let names: Vec<Option<String>> = sig.params[offset..]
            .iter()
            .map(|p| p.name.clone())
            .collect();
        let fname = sig.name.clone();
        let mut slots: Vec<Option<usize>> = vec![None; params.len()];
        let mut seen_named = false;
        let mut next = 0;
        let mut extra = Vec::new();
        let mut misplaced = false;
        // The `#[rest]` parameter, if it has one, and the named arguments it takes.
        let rest = sig
            .rest
            .and_then(|k| (k as usize).checked_sub(offset))
            .filter(|&k| k < params.len());
        let mut rest_named: Vec<(String, usize)> = Vec::new();
        for (i, &a) in args.iter().enumerate() {
            match self.body.labels.get(&a).cloned() {
                None => {
                    if seen_named {
                        misplaced = true;
                        self.report(
                            Code::E0215,
                            self.range(a),
                            "positional arguments come before named ones",
                        );
                        extra.push(a);
                        continue;
                    }
                    if next < slots.len() {
                        slots[next] = Some(i);
                        next += 1;
                    } else {
                        extra.push(a);
                    }
                }
                Some((name, at)) => {
                    seen_named = true;
                    match names
                        .iter()
                        .position(|n| n.as_deref() == Some(name.as_str()))
                    {
                        Some(k) if slots[k].is_none() => slots[k] = Some(i),
                        Some(_) => {
                            self.report(
                                Code::E0215,
                                at,
                                format!("`{name}` is given more than once"),
                            );
                            extra.push(a);
                        }
                        None if rest.is_some_and(|k| slots[k].is_none()) => {
                            if rest_named.iter().any(|(n, _)| *n == name) {
                                self.report(
                                    Code::E0215,
                                    at,
                                    format!("`{name}` is given more than once"),
                                );
                            }
                            rest_named.push((name.clone(), i));
                        }
                        None => {
                            self.report(
                                Code::E0215,
                                at,
                                format!("`{fname}` has no parameter called `{name}`"),
                            );
                            extra.push(a);
                        }
                    }
                }
            }
        }
        // The rest parameter given by its own name, after arguments it was to collect: those
        // have nowhere to go (`expr.call.rest.1`). They are checked as the other extras are.
        if rest.is_some_and(|k| slots[k].is_some()) {
            for (name, i) in rest_named.drain(..) {
                let at = self.body.labels.get(&args[i]).map_or(range, |l| l.1);
                self.report(
                    Code::E0215,
                    at,
                    format!("`{fname}` has no parameter called `{name}`"),
                );
                extra.push(args[i]);
            }
        }
        if !misplaced
            && !extra.is_empty()
            && extra.iter().all(|a| !self.body.labels.contains_key(a))
        {
            self.report(
                Code::E0202,
                range,
                format!(
                    "`{fname}` takes at most {} argument{}, but {} were given",
                    params.len(),
                    if params.len() == 1 { "" } else { "s" },
                    args.len()
                ),
            );
        }
        let mut order = Vec::new();
        let mut missing = Vec::new();
        let mut later = Vec::new();
        let (of, given): (Vec<Ty>, Vec<ExprId>) = (slots.iter().enumerate())
            .filter_map(|(k, s)| s.map(|i| (params[k].clone(), args[i])))
            .unzip();
        let met: Vec<ExprId> = (self.met_as_one(&of, &given).into_iter())
            .map(|i| given[i])
            .collect();
        for (k, slot) in slots.iter().enumerate() {
            match slot {
                Some(i) => {
                    if met.contains(&args[*i]) {
                        // Checked already.
                    } else if self.awaits_others(args[*i], &params[k]) {
                        later.push((args[*i], &params[k]));
                    } else {
                        self.check_arg(args[*i], &params[k]);
                    }
                    order.push(super::ArgSlot::Arg(*i));
                }
                None if rest == Some(k)
                    && (!rest_named.is_empty()
                        || self.items.default_of(func, k + offset).is_none()) =>
                {
                    let given = self.rest_given(&params[k], &rest_named, args);
                    self.out.rest_args.insert(e, given);
                    order.push(super::ArgSlot::Rest);
                }
                None => match self.items.default_of(func, k + offset) {
                    Some(d) => order.push(super::ArgSlot::Default(d)),
                    None => {
                        missing.push(names[k].clone().unwrap_or_else(|| format!("#{k}")));
                        order.push(super::ArgSlot::Arg(usize::MAX));
                    }
                },
            }
        }
        for (a, t) in later {
            self.check_arg(a, t);
        }
        for a in extra {
            self.infer(a);
        }
        if !missing.is_empty() && !misplaced {
            let shown: Vec<String> = missing.iter().map(|m| format!("`{m}`")).collect();
            self.report(
                Code::E0202,
                range,
                format!("this call of `{fname}` does not pass {}", shown.join(", ")),
            );
        }
        self.out.arg_order.insert(e, order);
    }
}

/// Whether `t` carries a `Secret` (the prelude's, `secret.1`): it is one, or names one through its
/// type arguments or its fields. `seen` holds the ADTs already looked into.
fn secret_in(items: &crate::items::ItemTree, t: &Ty, seen: &mut Vec<AdtId>) -> bool {
    match t {
        Ty::Adt(a, _, args) => {
            let adt = &items.adts[*a];
            if items.lang(LangType::Secret) == Some(*a) {
                return true;
            }
            if args.iter().any(|x| secret_in(items, x, seen)) {
                return true;
            }
            if seen.contains(a) {
                return false;
            }
            seen.push(*a);
            adt.variants
                .iter()
                .flat_map(|v| v.fields.iter())
                .any(|f| secret_in(items, &f.ty, seen))
        }
        Ty::Tuple(ts) | Ty::Errors(ts) => ts.iter().any(|x| secret_in(items, x, seen)),
        Ty::Array(x, _)
        | Ty::Slice(x)
        | Ty::Buf(x)
        | Ty::Quantity(x, _)
        | Ty::Ptr(_, x)
        | Ty::Ref(_, x) => secret_in(items, x, seen),
        // A refinement of a secret is one.
        Ty::Refined(..) => secret_in(items, &items.base(t), seen),
        _ => false,
    }
}
