//! What a refinement has from its base (`refine.base.1`), and why it has not a trait of it.
//!
//! A trait the base has is the refinement's too where every value of the refinement that a
//! function of the trait makes or changes is asked the predicate (`refine.base.2`), once: when
//! the function returns. So nothing may change the value afterwards, and no value may be where
//! the check does not go. Of the second the trait's declaration says all
//! ([`crate::ItemTree`]'s `unasked`); the first is what the signature permits
//! ([`Permits`]): a borrow of the value the function was lent outlives the call only in the
//! result, the error or another argument the signature lets keep it, which is what the borrow
//! checker holds each impl's body to, and tells each caller.

use super::{Answer, Solver, Source, elaborate};
use crate::items::{LangTrait, NotInherited, Pred, Unasked, names_self};
use crate::permits::{Flow, Permits};
use crate::{FnId, ParamId, TraitRef, Ty};

impl Solver<'_> {
    /// Why `ty`, a refinement, does not have the trait `t` its base has, said for a message:
    /// "`Pos` does not inherit `Slot` from `int`: its `slot` gives …". `None` if `ty` is no
    /// refinement, its base does not have the trait either, or it has it.
    pub fn why_not_inherited(&mut self, ty: &Ty, trait_ref: &TraitRef) -> Option<String> {
        let ty = self.norm(ty);
        let Ty::Refined(..) = ty else { return None };
        // What a conversion is asked to give (`num.convert.1`).
        if self.tree.lang(LangTrait::Number) == Some(trait_ref.trait_) {
            let base = self.tree.plain(&ty);
            if !matches!(base, Ty::Int | Ty::Num(_)) {
                return None;
            }
            return Some(format!(
                "only a number type does, and a conversion to one asks no predicate: \
                 `{ty}::new(x.to::<{base}>()?)` converts to `{base}` and makes the `{ty}` of it"
            ));
        }
        let base = self.tree.base(&ty);
        let saved = self.table.clone();
        let has = self.implements(&base, trait_ref) != Answer::No;
        self.table = saved;
        if !has {
            return None;
        }
        let Some(no) = self.not_inherited(&ty, trait_ref) else {
            let unmet = self.unmet(&ty, trait_ref)?;
            return Some(format!(
                "`{ty}` does not inherit `{}` from `{base}`: `{}` asks for `{unmet}`, which \
                 does not hold",
                trait_ref.name, trait_ref.name
            ));
        };
        let of = &self.tree.traits[no.trait_].name;
        let func = &self.tree.fns[no.func].name;
        let through = if no.trait_ == trait_ref.trait_ {
            String::new()
        } else {
            format!(", through `{of}`")
        };
        let why = match no.why {
            Unasked::Inside => {
                "takes a `&mut` borrow inside a value, so what it changes could not be checked"
            }
            Unasked::View => "gives a view that could change the value after it is checked",
            Unasked::Kept => {
                "may keep a borrow of the value in another argument, which could change it after \
                 it is checked"
            }
            Unasked::Unreached => "makes or changes a value where the check does not reach it",
            Unasked::Given => {
                "is given what it could put a value in, or hand one to, where the check does \
                 not reach it"
            }
            Unasked::Bound => {
                "has a bound that names `Self`, which the base's function would not run with"
            }
            Unasked::Const => "is a const that holds a value, which is not checked",
            Unasked::Apart => {
                "is declared with an associated type that is another for the refinement, and the \
                 base's function takes or makes the base's"
            }
            Unasked::Invariant => {
                "is declared with a struct whose invariants may ask what `Self` has, and the \
                 base's function asks them of the base"
            }
        };
        Some(format!(
            "`{ty}` does not inherit `{}` from `{base}`{through}: its `{func}` {why}",
            trait_ref.name
        ))
    }

    /// Whether the refinement `ty` has `trait_ref` from its base (`refine.base.1`), and not by
    /// an impl of its own: what a function of the trait then makes of a `Self` is the base's
    /// to make, and is checked (`refine.base.2`).
    pub fn inherits(&mut self, ty: &Ty, trait_ref: &TraitRef) -> bool {
        let ty = self.norm(ty);
        matches!(ty, Ty::Refined(..))
            && !self.is_lang(trait_ref.trait_, LangTrait::Refined)
            && self.own_impl(&ty, trait_ref).is_none()
    }

    /// Whether the refinement `ty`, which has no impl of its own of `trait_ref`, may have one
    /// once its type parameters are known (`impl Tr for Head<int>`, asked of a `Head<T>`): an
    /// associated type is then not its base's for every `T`, and stays as it is written.
    pub(super) fn own_for_some(&mut self, ty: &Ty, trait_ref: &TraitRef) -> bool {
        let Ty::Refined(k, ..) = ty else { return false };
        let param = |t: &Ty| t.any(&|t| matches!(t, Ty::Param(..) | Ty::Assoc(_)));
        if !param(ty) && !trait_ref.args.iter().any(param) {
            return false;
        }
        let refined = self.tree.lang(LangTrait::Refined);
        let saved = self.table.clone();
        let mut seen: Vec<(Ty, Ty)> = Vec::new();
        let asked = self.opened(ty, &mut seen);
        let asked_args: Vec<Ty> = (trait_ref.args.iter())
            .map(|t| self.opened(t, &mut seen))
            .collect();
        let tree = self.tree;
        let may = tree.impls.of_trait(trait_ref.trait_).iter().any(|&i| {
            let imp = &tree.impls[i];
            let Some(itr) = &imp.trait_ref else {
                return false;
            };
            let every = matches!(&imp.self_ty, Ty::Param(..))
                && (imp.generics.preds.iter())
                    .any(|p| p.ty == imp.self_ty && Some(p.trait_ref.trait_) == refined);
            if !every && !matches!(&imp.self_ty, Ty::Refined(j, ..) if j == k) {
                return false;
            }
            let args = self.fresh_n(imp.generics.params.len());
            let before = self.table.clone();
            let fits = self.unify(&imp.self_ty.subst(&args), &asked)
                && (itr.args.iter().zip(&asked_args)).all(|(x, y)| self.unify(&x.subst(&args), y));
            self.table = before;
            fits
        });
        self.table = saved;
        may && self.own_impl_kept(ty, trait_ref).is_none()
    }

    /// [`Solver::own_impl`], deciding nothing that is still open.
    fn own_impl_kept(&mut self, ty: &Ty, trait_ref: &TraitRef) -> Option<Answer> {
        let saved = self.table.clone();
        let own = self.own_impl(ty, trait_ref);
        self.table = saved;
        own
    }

    /// `t` with a variable for each type parameter and associated type in it, the same for
    /// each time it is there (`seen`).
    fn opened(&mut self, t: &Ty, seen: &mut Vec<(Ty, Ty)>) -> Ty {
        if !matches!(t, Ty::Param(..) | Ty::Assoc(_)) {
            return t.map(&mut |x| self.opened(x, seen));
        }
        if let Some((_, v)) = seen.iter().find(|(of, _)| of == t) {
            return v.clone();
        }
        let v = self.table.fresh();
        seen.push((t.clone(), v.clone()));
        v
    }

    /// An impl of `trait_ref` written for the refinement `ty` itself (`refine.own.1`), or for
    /// every refinement (`impl<T: Refined> Tr for T`), which comes before its base's.
    fn own_impl(&mut self, ty: &Ty, trait_ref: &TraitRef) -> Option<Answer> {
        let Ty::Refined(k, ..) = ty else { return None };
        let refined = self.tree.lang(LangTrait::Refined);
        for &i in self.tree.impls.of_trait(trait_ref.trait_) {
            let imp = &self.tree.impls[i];
            let Some(itr) = &imp.trait_ref else { continue };
            let every = matches!(&imp.self_ty, Ty::Param(..))
                && (imp.generics.preds.iter())
                    .any(|p| p.ty == imp.self_ty && Some(p.trait_ref.trait_) == refined);
            if !every && !matches!(&imp.self_ty, Ty::Refined(j, ..) if j == k) {
                continue;
            }
            let saved = self.table.clone();
            let args = self.fresh_n(imp.generics.params.len());
            let self_ty = imp.self_ty.subst(&args);
            let itr = itr.subst(&args);
            let preds = imp.generics.preds.clone();
            let mut ok = self.unify(&self_ty, ty)
                && itr
                    .args
                    .iter()
                    .zip(trait_ref.args.iter())
                    .all(|(x, y)| self.unify(x, y));
            for p in &preds {
                if !ok {
                    break;
                }
                let pty = self.deep(&p.ty.subst(&args));
                let ptr = p.trait_ref.subst(&args).map(&mut |t| self.deep(t));
                ok = self.implements(&pty, &ptr) != Answer::No;
            }
            if ok {
                let args: Vec<Ty> = args.iter().map(|a| self.table.resolve(a)).collect();
                return Some(Answer::Yes(Source::Impl(i, args)));
            }
            self.table = saved;
        }
        None
    }

    /// A refined type has the impls of its own (`refine.own.1`), and else its base's traits
    /// (`refine.base.1`).
    pub(super) fn by_refinement(&mut self, ty: &Ty, trait_ref: &TraitRef) -> Option<Answer> {
        if let Some(own) = self.own_impl(ty, trait_ref) {
            return Some(own);
        }
        // But a number type, which a conversion gives (`num.convert.1`), it is not: a
        // conversion's result is its base, of which the refinement is then made
        // (`refine.base.1`).
        if self.is_lang(trait_ref.trait_, LangTrait::Number) {
            return Some(Answer::No);
        }
        let base = self.tree.base(ty);
        // First, since it settles the trait's arguments.
        let has = self.implements(&base, trait_ref);
        // But a trait with a function whose values of the refinement could not all be asked the
        // predicate.
        if let Some(no) = self.not_inherited(ty, trait_ref) {
            // What may hold a borrow of one may be known once the trait's arguments are.
            let open = trait_ref.args.iter().any(|t| self.deep(t).has_infer());
            return Some(match no.why {
                Unasked::View | Unasked::Kept | Unasked::Apart | Unasked::Bound
                    if open && has != Answer::No =>
                {
                    Answer::Maybe
                }
                _ => Answer::No,
            });
        }
        match has {
            Answer::No => None,
            // But a trait that asks of its types what the refinement does not have: one whose
            // supertrait is `Make<Self>`, for a base that is `Make` of the base.
            _ if self.unmet(ty, trait_ref).is_some() => Some(Answer::No),
            a => Some(a),
        }
    }

    /// Why the refinement `ty` does not have `trait_ref` from its base, if it does not: the
    /// first function of the trait, or of one of its supertraits, whose values of the
    /// refinement could not all be asked its predicate.
    fn not_inherited(&mut self, ty: &Ty, trait_ref: &TraitRef) -> Option<NotInherited> {
        self.assuming(ty, trait_ref, |s| s.not_inherited_inside(ty, trait_ref))
    }

    fn not_inherited_inside(&mut self, ty: &Ty, trait_ref: &TraitRef) -> Option<NotInherited> {
        let tree = self.tree;
        let of = Pred {
            ty: ty.clone(),
            trait_ref: trait_ref.clone(),
            assoc: Vec::new(),
            control: 0,
            from: Vec::new(),
            range: moddil_syntax::TextRange::default(),
        };
        for p in elaborate(tree, &[of]) {
            let tr = p.trait_ref;
            // The prelude's `ToRc` every type has by the prelude's one impl, whose `Rc` holds
            // the value it was given: an `Rc<X>` of an `X`.
            if p.ty != *ty || self.is_lang(tr.trait_, LangTrait::ToRc) {
                continue;
            }
            // One the refinement has an impl of its own of runs that.
            if self.own_impl_kept(ty, &tr).is_some() {
                continue;
            }
            for &func in &tree.traits[tr.trait_].methods {
                let why = (tree.unasked(tr.trait_, func))
                    .or_else(|| self.unmet_by_base(ty, &tr, func))
                    .or_else(|| self.kept_after(ty, &tr, func))
                    .or_else(|| self.apart(ty, &tr, func));
                if let Some(why) = why {
                    return Some(NotInherited {
                        trait_: tr.trait_,
                        func,
                        why,
                    });
                }
            }
        }
        None
    }

    /// Whether function `func` of trait `tr` has a bound of its own that names `Self` and no type
    /// parameter of the function's (`where Self: Default`), which the base of the refinement `ty`
    /// does not meet, so that the base's function could not be run where the refinement meets it.
    /// Where the base does, its function is run as for a value of the base's.
    fn unmet_by_base(&mut self, ty: &Ty, tr: &TraitRef, func: FnId) -> Option<Unasked> {
        let tree = self.tree;
        let of = |me: Ty| -> Vec<Ty> {
            let mut args = vec![me];
            args.extend(tr.args.iter().cloned());
            args
        };
        let (here, there) = (of(ty.clone()), of(tree.base(ty)));
        let saved = self.table.clone();
        let mut unmet = false;
        for p in tree.own_bounds(tr.trait_, func) {
            let named = names_self(&p.ty)
                || p.trait_ref.args.iter().any(names_self)
                || p.assoc.iter().any(|(_, t)| names_self(t));
            if !named {
                continue;
            }
            let (bty, btr) = (p.ty.subst(&there), p.trait_ref.subst(&there));
            let met = matches!(self.implements(&bty, &btr), Answer::Yes(_))
                && self.unmet_bound(&there, &bty, p).is_none();
            if !met {
                // Nothing calls the function where the refinement does not meet it either.
                let (hty, htr) = (p.ty.subst(&here), p.trait_ref.subst(&here));
                let open = |t: &Ty| t.has_infer() || t.any(&|t| matches!(t, Ty::Param(..)));
                let closed = !open(&hty) && !htr.args.iter().any(open);
                unmet |= !(closed && self.implements(&hty, &htr) == Answer::No);
            }
        }
        self.table = saved;
        unmet.then_some(Unasked::Bound)
    }

    /// Whether function `func` of trait `tr` is declared with a type that is not the same for
    /// the refinement `ty` as for its base, other than that a `Self` is the refinement: the
    /// function is the base's, and would be handed, or give back, one type as another.
    fn apart(&mut self, ty: &Ty, tr: &TraitRef, func: FnId) -> Option<Unasked> {
        let tree = self.tree;
        let sig = &tree.fns[func];
        let declared = || {
            sig.params
                .iter()
                .map(|p| &p.ty)
                .chain([&sig.ret, &sig.fails])
        };
        let mut named = Vec::new();
        let mut asks = false;
        for t in declared() {
            asks |= projections(tree, t, &mut Vec::new(), &mut named);
        }
        if asks {
            return Some(Unasked::Invariant);
        }
        let of = |me: Ty| -> Vec<Ty> {
            let mut args = vec![me];
            args.extend(tr.args.iter().cloned());
            args
        };
        let (here, there) = (of(ty.clone()), of(tree.base(ty)));
        for t in named {
            // One of the trait itself is the base's, as the trait is.
            if let Ty::Assoc(a) = &t
                && matches!(a.self_ty, Ty::Param(ParamId::SELF, _))
                && a.trait_ref.subst(&here) == *tr
            {
                continue;
            }
            let (a, b) = (self.deep(&t.subst(&here)), self.deep(&t.subst(&there)));
            if a != b && !a.has_error() && !b.has_error() {
                return Some(Unasked::Apart);
            }
        }
        None
    }

    /// Where a borrow of the refined value `ty` that function `func` of its trait `tr` is lent
    /// to change may still be once the function returns, so that a write through it would come
    /// after the check: where the signature permits it ([`Permits`]), if what is there, of the
    /// types it has for `ty`, can hold a `&mut` borrow.
    fn kept_after(&mut self, ty: &Ty, tr: &TraitRef, func: FnId) -> Option<Unasked> {
        let sig = &self.tree.fns[func];
        let holds = |t: &Ty| t.any(&|t| matches!(t, Ty::Param(ParamId::SELF, _)));
        let lent: Vec<usize> = (sig.params.iter().enumerate())
            .filter(|(_, p)| matches!(&p.ty, Ty::Ref(true, to) if holds(to)))
            .map(|(i, _)| i)
            .collect();
        if lent.is_empty() || sig.is_const_item() {
            return None;
        }
        let permits = Permits::of_fn(self.tree, func);
        // Its associated types are its base's.
        let mut args = vec![self.tree.base(ty)];
        args.extend(tr.args.iter().cloned());
        let given = |to: &dyn Fn(usize) -> Flow| lent.iter().any(|&i| to(i) == Flow::Passed);
        if (given(&|i| permits.result(i)) && self.may_hold_mut(&sig.ret, &args))
            || (given(&|i| permits.error(i)) && self.may_hold_mut(&sig.fails, &args))
        {
            return Some(Unasked::View);
        }
        for (j, p) in sig.params.iter().enumerate() {
            let place = match &p.ty {
                Ty::Ref(_, to) => to,
                whole => whole,
            };
            let kept = |i: usize| match i == j {
                true => Flow::No,
                false => permits.keeps(i, j),
            };
            if given(&kept) && self.may_hold_mut(place, &args) {
                return Some(Unasked::Kept);
            }
        }
        None
    }

    /// Whether a value of type `declared`, as a trait's function declares it, may hold a `&mut`
    /// borrow, `args` being `Self` and the trait's arguments: it shows one, or a type that may
    /// hide one (a closure, a `dyn` value, an `impl Trait`, a type parameter of the function);
    /// or `Self`, a type parameter of the trait or an associated type is one that may here.
    fn may_hold_mut(&mut self, declared: &Ty, args: &[Ty]) -> bool {
        let held = self.tree.held(declared);
        if held.open {
            return true;
        }
        for p in held.parts() {
            let known = match &p.ty {
                Ty::Param(i, _) => match args.get(i.index()) {
                    Some(t) => t.clone(),
                    None => return true,
                },
                Ty::Assoc(_) => p.ty.subst(args),
                Ty::Ref(true, _)
                | Ty::Closure(_)
                | Ty::Anon(_)
                | Ty::Dyn(..)
                | Ty::Opaque(_)
                | Ty::Infer(_) => return true,
                _ => continue,
            };
            let known = self.deep(&known);
            let number = self.table.lit_kind(&known).is_some();
            if !number
                && !matches!(self.owned(&known), Answer::Yes(_))
                && (known.has_infer() || self.tree.may_change(&known))
            {
                return true;
            }
        }
        false
    }
}

/// Puts in `out` the associated types in `ty`, as a trait declares it, that are of a type with
/// `Self` in it: those it is written with, and those the fields of a struct or an enum made of
/// `Self` have. Whether one of those structs has invariants that may ask what traits `Self` has,
/// by a bound of the struct's.
fn projections(tree: &crate::ItemTree, ty: &Ty, within: &mut Vec<Ty>, out: &mut Vec<Ty>) -> bool {
    if !ty.any(&|t| matches!(t, Ty::Param(ParamId::SELF, _))) || within.contains(ty) {
        return false;
    }
    if matches!(ty, Ty::Assoc(_)) {
        if !out.contains(ty) {
            out.push(ty.clone());
        }
        return false;
    }
    within.push(ty.clone());
    let mut asks = false;
    match ty {
        Ty::Adt(a, _, args) => {
            let def = &tree.adts[*a];
            asks |= tree.has_invariants(*a) && !def.generics.preds.is_empty();
            for field in def.variants.iter().flat_map(|v| &v.fields) {
                asks |= projections(tree, &field.ty.subst(args), within, out);
            }
        }
        Ty::Refined(..) => asks |= projections(tree, &tree.base(ty), within, out),
        _ => {}
    }
    let _ = ty.map(&mut |t| {
        asks |= projections(tree, t, within, out);
        t.clone()
    });
    within.pop();
    asks
}
