//! Traits: unifying types, deciding whether a type implements a trait (and with which impl),
//! normalising associated types, and finding methods.
//!
//! The same [`Solver`] serves the type checker, which has inference variables, and later phases
//! (MIR building, the interpreter's witness tables), which ask about types with type parameters
//! or concrete types only.

use crate::items::LangTrait;
use crate::{AdtId, FnId, ImplId, TraitId, Ty};
use moddil_cast::Fit;
use std::sync::Arc;

use crate::items::{COPY_CAP, Container, ItemTree, Pred, SelfKind};
use crate::ty::{AssocTy, TraitRef};
use crate::units::{Ratio, UnitAtom, UnitTy};

/// The prelude's traits a quantity has whenever its base does (`unit.trait.1`): those that keep
/// a value's unit.
const UNIT_TRANSPARENT: &[LangTrait] = &[
    LangTrait::Copy,
    LangTrait::Clone,
    LangTrait::PartialEq,
    LangTrait::Eq,
    LangTrait::PartialOrd,
    LangTrait::Ord,
    LangTrait::Hash,
    LangTrait::Debug,
    LangTrait::Display,
    LangTrait::Default,
];

/// Inference variables and what they are bound to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Table {
    vars: Vec<Option<Ty>>,
    /// For each variable: whether it is a literal's (`num.lit.1`), which only a number type binds.
    kinds: Vec<Lit>,
}

/// What a variable may stand for: anything, or the type of a number literal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Lit {
    /// Any type.
    #[default]
    Any,
    /// An integer literal's: any number type; `int` if nothing says which.
    Int,
    /// A fractional literal's: a float type; `f64` if nothing says which.
    Float,
}

impl Table {
    /// A new variable.
    pub fn fresh(&mut self) -> Ty {
        self.vars.push(None);
        self.kinds.push(Lit::Any);
        Ty::Infer(self.vars.len().fit::<u32>() - 1)
    }

    /// A new variable for a number literal of kind `kind`.
    pub fn fresh_lit(&mut self, kind: Lit) -> Ty {
        let t = self.fresh();
        *self.kinds.last_mut().expect("a variable") = kind;
        t
    }

    /// What kind of literal unbound variable `t` is for, if it is one.
    pub fn lit_kind(&self, t: &Ty) -> Option<Lit> {
        match self.shallow(t) {
            Ty::Infer(v) => match self.kinds.get(v as usize) {
                Some(Lit::Any) | None => None,
                Some(k) => Some(*k),
            },
            _ => None,
        }
    }

    /// Gives each literal variable still unbound its default type: `int` or `f64`.
    pub fn default_literals(&mut self) {
        for v in 0..self.vars.len() {
            if self.vars[v].is_none() {
                match self.kinds[v] {
                    Lit::Int => self.vars[v] = Some(Ty::Int),
                    Lit::Float => self.vars[v] = Some(Ty::Num(crate::ty::Num::F64)),
                    Lit::Any => {}
                }
            }
        }
    }

    /// Gives literal variable `t`, if it is one, its default type now.
    pub fn default_literal(&mut self, t: &Ty) {
        if let Ty::Infer(v) = self.shallow(t) {
            match self.kinds.get(v as usize) {
                Some(Lit::Int) => self.vars[v as usize] = Some(Ty::Int),
                Some(Lit::Float) => {
                    self.vars[v as usize] = Some(Ty::Num(crate::ty::Num::F64));
                }
                _ => {}
            }
        }
    }

    /// `t`, with the variable at its top replaced by what it is bound to, repeatedly.
    fn shallow(&self, t: &Ty) -> Ty {
        let mut t = t.clone();
        while let Ty::Infer(v) = t {
            match self.vars.get(v as usize).and_then(Option::as_ref) {
                Some(b) => t = b.clone(),
                None => break,
            }
        }
        t
    }

    /// `t` with every bound variable inside it replaced.
    pub fn resolve(&self, t: &Ty) -> Ty {
        match self.shallow(t) {
            Ty::Infer(v) => Ty::Infer(v),
            t => t.map(&mut |x| self.resolve(x)),
        }
    }

    /// Binds variable `v` to `t` as it is: a unit, which no literal's kind constrains.
    pub(crate) fn set(&mut self, v: u32, t: Ty) {
        self.vars[v as usize] = Some(t);
    }

    fn occurs(&self, v: u32, t: &Ty) -> bool {
        self.resolve(t).any(&|x| *x == Ty::Infer(v))
    }

    fn bind(&mut self, v: u32, t: Ty) -> bool {
        if t == Ty::Infer(v) {
            return true;
        }
        if self.occurs(v, &t) {
            return false;
        }
        // A literal's variable takes only a number type of its kind; bound to another variable,
        // it passes its kind on (a fractional literal's being the narrower).
        let kind = self.kinds[v as usize];
        match (kind, &t) {
            (Lit::Any, _) | (_, Ty::Error | Ty::Never) | (Lit::Int, Ty::Int | Ty::Num(_)) => {}
            (_, Ty::Infer(w)) => {
                let w = *w as usize;
                self.kinds[w] = match (kind, self.kinds[w]) {
                    (Lit::Float, _) | (_, Lit::Float) => Lit::Float,
                    _ => Lit::Int,
                };
            }
            (Lit::Float, Ty::Num(n)) if n.is_float() => {}
            _ => return false,
        }
        self.vars[v as usize] = Some(t);
        true
    }
}

/// How a trait is implemented for a type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// By an impl, with the impl's type arguments.
    Impl(ImplId, Vec<Ty>),
    /// By a bound in scope (`T: Clone`), by its index in the solver's environment.
    Bound(usize),
    /// By the language: `Copy` and `Clone` for tuples, shared borrows and `!`.
    Builtin,
}

/// Whether a type implements a trait.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Yes, this way.
    Yes(Source),
    /// No.
    No,
    /// Not known until more is inferred.
    Maybe,
}

/// How a method call's receiver is adjusted to the method's `self`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Adjust {
    /// The receiver is a borrow, and the method takes what it points to (`*r`).
    pub deref: bool,
    /// The method borrows the receiver: `Some(true)` for `&mut`.
    pub autoref: Option<bool>,
}

/// The method a call resolves to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pick {
    /// The method's declaration: in an inherent impl, or in a trait.
    pub func: FnId,
    /// The type arguments for the method's parent (the impl's, or `Self` and the trait's).
    pub parent_args: Vec<Ty>,
    /// For a trait's method: the trait.
    pub trait_ref: Option<TraitRef>,
    /// How the receiver is adjusted.
    pub adjust: Adjust,
}

/// A solver: an item tree, the bounds in scope and inference variables.
pub struct Solver<'a> {
    /// The items.
    pub tree: &'a ItemTree,
    /// The bounds in scope, with the bounds they imply through supertraits.
    pub env: Vec<Pred>,
    /// The inference variables.
    pub table: Table,
    depth: u32,
    /// The associated types being normalised through what their impls say they are, each
    /// inside the one before it; and whether one was itself inside.
    chain: Vec<AssocTy>,
    cyclic: bool,
    /// What is being asked of types that have a trait by another's impls, each inside the one
    /// before it ([`Solver::unmet`]), and whether one was asked inside itself, so that what
    /// was found since holds only if it does.
    implied: Vec<(Ty, TraitRef)>,
    assumed: bool,
    /// What was found of a type with no inference variable in it: whether it implements a
    /// trait, and what an associated type of it is. Neither changes with what is inferred,
    /// and an adaptor over an adaptor (`it.map(f).map(g)`) asks each of the one inside many
    /// times over.
    /// How deep the bound being worked out may ask for others.
    limit: u32,
    known: std::collections::HashMap<(Ty, TraitRef), Answer>,
    assoc: std::collections::HashMap<AssocTy, Ty>,
}

/// How deep the types in `t` nest, as far as `cap`.
fn nesting(t: &Ty, cap: u32) -> u32 {
    if cap == 0 {
        return 0;
    }
    let mut deepest = 0;
    let _ = t.map(&mut |x| {
        deepest = deepest.max(1 + nesting(x, cap - 1));
        x.clone()
    });
    deepest
}

/// Whether `t` has an inference variable in it.
fn open(t: &Ty) -> bool {
    t.any(&|x| matches!(x, Ty::Infer(_)))
}

/// `preds` with the supertrait bounds they imply, transitively.
pub fn elaborate(tree: &ItemTree, preds: &[Pred]) -> Vec<Pred> {
    let mut out: Vec<Pred> = Vec::new();
    let mut work: Vec<Pred> = preds.to_vec();
    while let Some(p) = work.pop() {
        // The same bound again may fix more of its associated types.
        if let Some(q) = out
            .iter_mut()
            .find(|q| q.ty == p.ty && q.trait_ref == p.trait_ref)
        {
            for (k, t) in p.assoc {
                if q.assoc.iter().all(|(x, _)| *x != k) {
                    q.assoc.push((k, t));
                }
            }
            continue;
        }
        let def = &tree.traits[p.trait_ref.trait_];
        let mut args = vec![p.ty.clone()];
        args.extend(p.trait_ref.args.iter().cloned());
        for s in &def.supertraits {
            // What a `FnMut` closure is called with, it is as a `FnOnce`.
            let closure = [LangTrait::Fn, LangTrait::FnMut, LangTrait::FnOnce]
                .into_iter()
                .any(|l| tree.lang(l) == Some(p.trait_ref.trait_));
            work.push(Pred {
                from: if closure { p.from.clone() } else { Vec::new() },
                ty: p.ty.clone(),
                trait_ref: s.trait_ref.subst(&args),
                assoc: s.assoc.iter().map(|(k, t)| (*k, t.subst(&args))).collect(),
                control: 0,
                range: p.range,
            });
        }
        // Its associated types' bounds (`item.trait.assoc.bound.1`): `T: Variant` gives
        // `T::Bits: BitWord`, or the type a bound fixes it to. Not past a few levels, as
        // `type Next: Tr` in `Tr` would go on for ever.
        if assoc_depth(&p.ty) < 4 {
            for (k, bs) in def.assoc_bounds.iter().enumerate() {
                let fixed = p.assoc.iter().find(|(x, _)| *x == k.fit::<u32>());
                for b in bs {
                    let ty = match fixed {
                        Some((_, t)) => t.clone(),
                        None => b.ty.subst(&args),
                    };
                    work.push(Pred {
                        ty,
                        trait_ref: b.trait_ref.subst(&args),
                        assoc: b.assoc.iter().map(|(x, t)| (*x, t.subst(&args))).collect(),
                        control: 0,
                        from: Vec::new(),
                        range: p.range,
                    });
                }
            }
        }
        out.push(p);
    }
    out.reverse();
    out
}

/// How many associated types `ty` is inside of: 2 for `T::A::B`.
fn assoc_depth(ty: &Ty) -> u32 {
    match ty {
        Ty::Assoc(a) => 1 + assoc_depth(&a.self_ty),
        _ => 0,
    }
}

/// Trait `tr` for `ty`, and its supertraits, theirs, and so on, each once: what an anonymous
/// impl of `tr` implements (`expr.anon-impl.1`).
pub(crate) fn with_supertraits(tree: &ItemTree, ty: &Ty, tr: &TraitRef) -> Vec<TraitRef> {
    let p = Pred {
        ty: ty.clone(),
        trait_ref: tr.clone(),
        assoc: Vec::new(),
        control: 0,
        from: Vec::new(),
        range: moddil_syntax::TextRange::default(),
    };
    elaborate(tree, &[p])
        .into_iter()
        .map(|p| p.trait_ref)
        .collect()
}

impl<'a> Solver<'a> {
    /// A solver with the bounds `preds` in scope.
    pub fn new(tree: &'a ItemTree, preds: &[Pred]) -> Self {
        Solver {
            tree,
            env: elaborate(tree, preds),
            table: Table::default(),
            depth: 0,
            limit: 32,
            known: std::collections::HashMap::new(),
            assoc: std::collections::HashMap::new(),
            chain: Vec::new(),
            cyclic: false,
            implied: Vec::new(),
            assumed: false,
        }
    }

    /// Whether an associated type it normalised is its impl's in terms of itself
    /// (`trait.assoc.cycle.1`): one that names no type, taken as an error.
    pub fn found_cycle(&self) -> bool {
        self.cyclic
    }

    /// The bounds of the structs and enums named in `ty` that their arguments do not meet
    /// (`generic.bound.2`): each as `S<X>` and `X: Tr`, written out. A bound whose type is not
    /// known yet, or is an error, is taken as met.
    pub fn unmet_type_bounds(&mut self, ty: &Ty) -> Vec<(String, String)> {
        let named = std::cell::RefCell::new(Vec::new());
        ty.any(&|t| {
            if let Ty::Adt(a, _, _) = t
                && !self.tree.adts[*a].generics.preds.is_empty()
            {
                named.borrow_mut().push(t.clone());
            }
            false
        });
        let named = named.into_inner();
        let mut out: Vec<(String, String)> = Vec::new();
        for t in named {
            let Ty::Adt(a, _, args) = &t else { continue };
            for p in self.tree.adts[*a].generics.preds.clone() {
                let bty = self.deep(&p.ty.subst(args));
                let tr = p.trait_ref.subst(args).map(&mut |x| self.deep(x));
                if bty.has_infer() || bty.has_error() || tr.args.iter().any(|x| x.has_infer()) {
                    continue;
                }
                if self.implements(&bty, &tr) == Answer::No {
                    let found = (format!("{t}"), format!("{bty}: {tr}"));
                    if !out.contains(&found) {
                        out.push(found);
                    }
                }
            }
        }
        out
    }

    /// `t` resolved at its top, with an associated type at its top normalised if it can be.
    pub fn norm(&mut self, t: &Ty) -> Ty {
        match self.table.shallow(t) {
            Ty::Assoc(a) => self.normalize_assoc(&a),
            t => t,
        }
    }

    /// `t` resolved, with every associated type inside it normalised where it can be.
    pub fn deep(&mut self, t: &Ty) -> Ty {
        let t = self.norm(t);
        t.map(&mut |x| self.deep(x))
    }

    fn normalize_assoc(&mut self, a: &AssocTy) -> Ty {
        // As what is inferred so far makes it.
        let key = AssocTy {
            self_ty: self.table.resolve(&a.self_ty),
            trait_ref: a.trait_ref.map(&mut |t| self.table.resolve(t)),
            index: a.index,
            name: a.name.clone(),
        };
        let closed = !open(&key.self_ty) && !key.trait_ref.args.iter().any(open);
        if closed && let Some(t) = self.assoc.get(&key) {
            return t.clone();
        }
        let t = self.normalize_assoc_inner(a);
        // One left as it was may be so only for the depth it was asked at.
        if closed && !open(&t) && (self.depth == 0 || !matches!(t, Ty::Assoc(_))) {
            self.assoc.insert(key, t.clone());
        }
        t
    }

    fn normalize_assoc_inner(&mut self, a: &AssocTy) -> Ty {
        let self_ty = self.deep(&a.self_ty);
        let trait_ref = a.trait_ref.map(&mut |x| self.deep(x));
        let unchanged = || {
            Ty::Assoc(Arc::new(AssocTy {
                self_ty: self_ty.clone(),
                trait_ref: trait_ref.clone(),
                index: a.index,
                name: a.name.clone(),
            }))
        };
        if matches!(self_ty, Ty::Infer(_)) {
            return unchanged();
        }
        if self_ty == Ty::Error {
            return Ty::Error;
        }
        // A refinement's `Base` is its base (`refine.trait.1`).
        if let Ty::Refined(..) = &self_ty
            && self.tree.lang(LangTrait::Refined) == Some(trait_ref.trait_)
        {
            return self.tree.base(&self_ty);
        }
        // A closure's `Output` and `Fails` are its result and errors.
        if let Ty::Closure(c) = &self_ty
            && self.tree.lang(LangTrait::FnOnce) == Some(trait_ref.trait_)
        {
            return match a.name.as_ref() {
                "Output" => self.norm(&c.ret),
                _ => self.norm(&c.fails),
            };
        }
        // A stored closure's are what its type fixes (`type.box.dyn.1`).
        if let Ty::Dyn(_, fixed) = &self_ty
            && self.tree.lang(LangTrait::FnOnce) == Some(trait_ref.trait_)
            && let Some((_, t)) = fixed.iter().find(|(k, _)| *k == a.index)
        {
            let t = t.clone();
            return self.norm(&t);
        }
        // A bound that fixes it: `T: Add<Output = int>`.
        for i in 0..self.env.len() {
            let p = &self.env[i];
            if p.ty == self_ty
                && p.trait_ref == trait_ref
                && let Some((_, t)) = p.assoc.iter().find(|(k, _)| *k == a.index)
            {
                let t = t.clone();
                return self.norm(&t);
            }
        }
        // An opaque type's bound that fixes it: `impl Iterator<Item = int>`.
        for p in self.opaque_preds(&self_ty) {
            if p.trait_ref.trait_ == trait_ref.trait_
                && let Some((_, t)) = p.assoc.iter().find(|(k, _)| *k == a.index)
            {
                return self.norm(t);
            }
        }
        let chosen = match self.implements(&self_ty, &trait_ref) {
            Answer::Yes(Source::Impl(i, args)) => Some((i, args)),
            // Its impl's bounds are not decided yet (`Wrapping<{integer}>: Add` while the
            // literal's type is open), but only one impl can be the one.
            Answer::Maybe => self.only_impl(&self_ty, &trait_ref),
            _ => None,
        };
        match chosen {
            Some((i, args)) => match self.tree.impls[i].assoc.get(a.index as usize) {
                Some(Some(t)) => {
                    let t = t.subst(&args);
                    let me = AssocTy {
                        self_ty,
                        trait_ref,
                        index: a.index,
                        name: a.name.clone(),
                    };
                    // Its impl says it is itself: no type.
                    if self.chain.contains(&me) {
                        self.cyclic = true;
                        return Ty::Error;
                    }
                    self.chain.push(me);
                    let t = self.deep(&t);
                    self.chain.pop();
                    t
                }
                _ => Ty::Error,
            },
            None => unchanged(),
        }
    }

    /// The impl of `trait_ref` for `ty` and its arguments, if it is the only impl whose header
    /// could fit `ty`, and fits it without deciding anything still open in `ty`: an associated
    /// type is that impl's whatever its bounds come to, as they are required where the trait is
    /// used. Not where a bound in scope could be the one.
    fn only_impl(&mut self, ty: &Ty, trait_ref: &TraitRef) -> Option<(ImplId, Vec<Ty>)> {
        let tr = trait_ref.trait_;
        if self.env.iter().any(|p| p.trait_ref.trait_ == tr) {
            return None;
        }
        let before = self.deep(ty);
        let open = std::cell::RefCell::new(Vec::new());
        before.any(&|t| {
            if let Ty::Infer(v) = t {
                open.borrow_mut().push(*v);
            }
            false
        });
        let open = open.into_inner();
        let mut found = None;
        for &i in self.tree.impls.of_trait(tr) {
            let imp = &self.tree.impls[i];
            let Some(itr) = &imp.trait_ref else { continue };
            let saved = self.table.clone();
            let args = self.fresh_n(imp.generics.params.len());
            let self_ty = imp.self_ty.subst(&args);
            let itr = itr.subst(&args);
            let ok = self.unify(&self_ty, ty)
                && itr
                    .args
                    .iter()
                    .zip(trait_ref.args.iter())
                    .all(|(x, y)| self.unify(x, y));
            if ok {
                if found.is_some() {
                    self.table = saved;
                    return None;
                }
                let args: Vec<Ty> = args.iter().map(|a| self.deep(a)).collect();
                // Nothing of `ty` decided, and every argument named by what `ty` holds.
                let kept = self.deep(ty) == before
                    && !args
                        .iter()
                        .any(|a| a.any(&|t| matches!(t, Ty::Infer(v) if !open.contains(v))));
                found = Some((i, args, kept));
            }
            self.table = saved;
        }
        match found {
            Some((i, args, true)) => Some((i, args)),
            _ => None,
        }
    }

    /// Makes `a` and `b` the same type, binding variables as needed. `Error` is the same as
    /// anything.
    pub fn unify(&mut self, a: &Ty, b: &Ty) -> bool {
        let a = self.norm(a);
        let b = self.norm(b);
        match (&a, &b) {
            // A variable met with what could not be found is that, so that nothing asks for it
            // to be inferred: a `Simd` of a wrong lane type has its methods all the same.
            (Ty::Error, Ty::Infer(x)) | (Ty::Infer(x), Ty::Error) => {
                self.table.bind(*x, Ty::Error);
                true
            }
            (Ty::Error, _) | (_, Ty::Error) => true,
            (Ty::Infer(x), Ty::Infer(y)) if x == y => true,
            // A number literal where a quantity whose unit is only being inferred is wanted
            // (`sqr(3.0)` for `sqr<U>(x: f64[U])`): its unit is one (`unit.param.2`).
            (Ty::Infer(x), Ty::Quantity(b, u)) | (Ty::Quantity(b, u), Ty::Infer(x))
                if self.table.lit_kind(&Ty::Infer(*x)).is_some()
                    && self.unit_has_infer(u)
                    && !u.has_named() =>
            {
                let (b, u) = (b.clone(), u.clone());
                self.unify(&Ty::Infer(*x), &b) && self.unify_units(&u, &UnitTy::one())
            }
            (Ty::Infer(x), t) | (t, Ty::Infer(x)) => self.table.bind(*x, t.clone()),
            // Lengths that are arithmetic on const parameters (`generic.const.3`).
            (Ty::LenSum(_) | Ty::LenOp(_), _) | (_, Ty::LenSum(_) | Ty::LenOp(_)) => {
                let (a, b) = (a.clone(), b.clone());
                self.unify_lens(&a, &b)
            }
            // Quantities: the same base, and the same unit (`unit.type.3`).
            (Ty::Quantity(x, u), Ty::Quantity(y, v)) => {
                let (x, y, u, v) = (x.clone(), y.clone(), u.clone(), v.clone());
                self.unify(&x, &y) && self.unify_units(&u, &v)
            }
            (Ty::Units(u), Ty::Units(v)) => {
                let (u, v) = (u.clone(), v.clone());
                self.unify_units(&u, &v)
            }
            // A plain number where a quantity whose unit is still open is wanted: its unit is
            // one.
            (Ty::Quantity(x, u), t) | (t, Ty::Quantity(x, u)) if self.unit_has_infer(u) => {
                let (x, u, t) = (x.clone(), u.clone(), t.clone());
                self.unify(&x, &t) && self.unify_units(&u, &UnitTy::one())
            }
            (Ty::Tuple(xs), Ty::Tuple(ys)) => {
                xs.len() == ys.len() && xs.iter().zip(ys.iter()).all(|(x, y)| self.unify(x, y))
            }
            (Ty::Adt(i, _, xs), Ty::Adt(j, _, ys)) => {
                i == j && xs.iter().zip(ys.iter()).all(|(x, y)| self.unify(x, y))
            }
            (Ty::Refined(i, _, xs), Ty::Refined(j, _, ys)) => {
                i == j && xs.iter().zip(ys.iter()).all(|(x, y)| self.unify(x, y))
            }
            (Ty::Ref(m, x), Ty::Ref(n, y)) | (Ty::Ptr(m, x), Ty::Ptr(n, y)) => {
                m == n && self.unify(x, y)
            }
            (Ty::Array(x, n), Ty::Array(y, k)) => self.unify(x, y) && self.unify(n, k),
            (Ty::FnPtr(xs, r), Ty::FnPtr(ys, s)) => {
                xs.len() == ys.len()
                    && xs.iter().zip(ys.iter()).all(|(x, y)| self.unify(x, y))
                    && self.unify(r, s)
            }
            (Ty::Slice(x), Ty::Slice(y)) | (Ty::Buf(x), Ty::Buf(y)) => self.unify(x, y),
            (Ty::Anon(x), Ty::Anon(y)) => x.owner == y.owner && x.expr == y.expr,
            (Ty::Opaque(x), Ty::Opaque(y)) => {
                x.func == y.func
                    && x.args.len() == y.args.len()
                    && x.args
                        .iter()
                        .zip(y.args.iter())
                        .all(|(a, b)| self.unify(a, b))
            }
            (Ty::Closure(x), Ty::Closure(y)) => {
                x.owner == y.owner
                    && x.expr == y.expr
                    && x.params.len() == y.params.len()
                    && x.params
                        .iter()
                        .zip(y.params.iter())
                        .all(|(p, q)| self.unify(p, q))
                    && self.unify(&x.ret, &y.ret)
            }
            (Ty::Dyn(x, xf), Ty::Dyn(y, yf)) => {
                x.trait_ == y.trait_
                    && xf.len() == yf.len()
                    && x.args
                        .iter()
                        .zip(y.args.iter())
                        .all(|(p, q)| self.unify(p, q))
                    && xf
                        .iter()
                        .zip(yf.iter())
                        .all(|((i, p), (j, q))| i == j && self.unify(p, q))
            }
            (Ty::Errors(xs), Ty::Errors(ys)) => {
                xs.len() == ys.len() && xs.iter().zip(ys.iter()).all(|(x, y)| self.unify(x, y))
            }
            (Ty::Assoc(x), Ty::Assoc(y)) => {
                x.index == y.index
                    && x.trait_ref.trait_ == y.trait_ref.trait_
                    && self.unify(&x.self_ty, &y.self_ty)
                    && x.trait_ref
                        .args
                        .iter()
                        .zip(y.trait_ref.args.iter())
                        .all(|(p, q)| self.unify(p, q))
            }
            (x, y) => x == y,
        }
    }

    /// Unit `u` with each bound variable in it replaced.
    pub fn resolve_units(&self, u: &UnitTy) -> UnitTy {
        match self.table.resolve(&Ty::Units(u.clone())) {
            Ty::Units(w) => w,
            _ => u.clone(),
        }
    }

    fn unit_has_infer(&self, u: &UnitTy) -> bool {
        self.resolve_units(u).has_infer()
    }

    /// Unifies two lengths, one of them a sum on const parameters (`generic.const.3`): they
    /// are equal if their difference is zero; a difference with one length being inferred,
    /// times one or minus one, gives it its value (`{N + 1}` against `5` gives `N = 4`).
    fn unify_lens(&mut self, a: &Ty, b: &Ty) -> bool {
        let (a, b) = (self.deep(a), self.deep(b));
        match Ty::len_sum(0, [(a, 1), (b, -1)]) {
            Ty::Len(0) => true,
            Ty::Infer(v) => self.table.bind(v, Ty::Len(0)),
            Ty::LenSum(s) => {
                let vars: Vec<(u32, i64)> = s
                    .terms
                    .iter()
                    .filter_map(|(t, c)| match t {
                        Ty::Infer(v) => Some((*v, *c)),
                        _ => None,
                    })
                    .collect();
                let [(v, c)] = vars.as_slice() else {
                    return false;
                };
                if c.abs() != 1 {
                    return false;
                }
                let rest = Ty::len_sum(
                    s.k,
                    s.terms
                        .iter()
                        .filter(|(t, _)| !matches!(t, Ty::Infer(_)))
                        .cloned(),
                );
                // `c * v + rest = 0`, so `v = -c * rest`.
                self.table.bind(*v, Ty::len_sum(0, [(rest, -c)]))
            }
            _ => false,
        }
    }

    /// Makes units `a` and `b` the same (`unit.param.2`): their quotient one. Units form a vector
    /// space over the rationals, so solving it for one variable (the lowest, for a stable
    /// answer) is the most general way to.
    pub fn unify_units(&mut self, a: &UnitTy, b: &UnitTy) -> bool {
        let d = self.resolve_units(a).div(&self.resolve_units(b));
        if d.is_one() {
            return true;
        }
        let Some((v, k)) = d.parts().iter().find_map(|(atom, k)| match atom {
            UnitAtom::Infer(v) => Some((*v, *k)),
            _ => None,
        }) else {
            return false;
        };
        let (rest, _) = d.without(&UnitAtom::Infer(v));
        let Some(inv) = Ratio::ONE.div(k).and_then(|r| r.mul(Ratio::int(-1))) else {
            return false;
        };
        self.table.set(v, Ty::Units(rest.pow(inv)));
        true
    }

    /// Whether `a` and `b` can be unified, without binding anything.
    pub fn can_unify(&mut self, a: &Ty, b: &Ty) -> bool {
        let saved = self.table.clone();
        let ok = self.unify(a, b);
        self.table = saved;
        ok
    }

    /// `n` fresh variables.
    pub fn fresh_n(&mut self, n: usize) -> Vec<Ty> {
        (0..n).map(|_| self.table.fresh()).collect()
    }

    fn is_lang(&self, trait_: TraitId, key: LangTrait) -> bool {
        self.tree.lang(key) == Some(trait_)
    }

    /// Whether `ty` implements `trait_ref`, and how. If exactly one impl applies, the variables
    /// it fixes stay bound.
    pub fn implements(&mut self, ty: &Ty, trait_ref: &TraitRef) -> Answer {
        // A bound of a type nested `n` deep is worked out through its parts, `n` bounds one
        // in another (an adaptor over an adaptor): 32 more than that is a bound that asks
        // for itself without end.
        if self.depth == 0 {
            self.limit = 32 + nesting(ty, 4096);
        }
        if self.depth > self.limit {
            return Answer::Maybe;
        }
        // As what is inferred so far makes them.
        let key = (
            self.table.resolve(ty),
            trait_ref.map(&mut |t| self.table.resolve(t)),
        );
        let closed = !open(&key.0) && !key.1.args.iter().any(open);
        if closed && let Some(a) = self.known.get(&key) {
            return a.clone();
        }
        self.depth += 1;
        let a = self.implements_inner(ty, trait_ref);
        self.depth -= 1;
        // Not an answer the depth above cut short, nor one with a variable made on the way.
        let settled = match &a {
            Answer::Yes(Source::Impl(_, args)) => !args.iter().any(open),
            Answer::Maybe => false,
            _ => true,
        };
        if closed && settled && !self.assumed {
            self.known.insert(key, a.clone());
        }
        a
    }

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
        let Some(no) = self.tree.not_inherited(trait_ref.trait_) else {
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
            crate::items::Unasked::Inside => {
                "takes a `&mut` borrow inside a value, so what it changes could not be checked"
            }
            crate::items::Unasked::View => {
                "gives a view that could change the value after it is checked"
            }
            crate::items::Unasked::Unreached => {
                "makes or changes a value where the check does not reach it"
            }
            crate::items::Unasked::Given => {
                "is given what it could put a value in, or hand one to, where the check does \
                 not reach it"
            }
            crate::items::Unasked::Bound => {
                "has a bound that names `Self`, which the base's function would not run with"
            }
            crate::items::Unasked::Const => "is a const that holds a value, which is not checked",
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

    fn implements_inner(&mut self, ty: &Ty, trait_ref: &TraitRef) -> Answer {
        let ty = &self.norm(ty);
        // Each says nothing of a type or a trait that is not its to answer for.
        let rules = [
            Self::by_kind,
            Self::by_signature,
            Self::by_own_traits,
            Self::by_parts,
            Self::by_bounds,
        ];
        for rule in rules {
            if let Some(answer) = rule(self, ty, trait_ref) {
                return answer;
            }
        }
        self.by_impls(ty, trait_ref)
    }

    /// Whether the arguments of the trait references `a` and `b` unify.
    fn unify_args(&mut self, a: &TraitRef, b: &TraitRef) -> bool {
        a.args
            .iter()
            .zip(b.args.iter())
            .all(|(x, y)| self.unify(x, y))
    }

    /// What the kind of type `ty` is says at once: one not known yet, one with no values, a
    /// refinement or a quantity.
    fn by_kind(&mut self, ty: &Ty, trait_ref: &TraitRef) -> Option<Answer> {
        let tr = trait_ref.trait_;
        match ty {
            // A number literal's type, not yet known (`num.lit.1`), is some number type, and
            // every one is `Copy` and `Clone`: so `impl<T: Copy> … for S<T>` applies to an
            // `S { v: 3 }` before the literal's type is settled.
            Ty::Infer(_)
                if self.table.lit_kind(ty).is_some()
                    && (self.is_lang(tr, LangTrait::Copy)
                        || self.is_lang(tr, LangTrait::Clone)) =>
            {
                Some(Answer::Yes(Source::Builtin))
            }
            Ty::Infer(_) => Some(Answer::Maybe),
            Ty::Error => Some(Answer::Yes(Source::Builtin)),
            // No value of `!` is there to call a method on; what a trait has without one
            // (`T::make()`, `T::N`) would run nothing.
            Ty::Never => Some(match self.tree.called_by_value(tr) {
                true => Answer::Yes(Source::Builtin),
                false => Answer::No,
            }),
            // Refinements implement `Refined`, and nothing else does (`refine.trait.1`).
            // (A type parameter does if a bound says so, as below.)
            _ if self.is_lang(tr, LangTrait::Refined)
                && !matches!(ty, Ty::Param(..) | Ty::Assoc(_) | Ty::Opaque(_)) =>
            {
                Some(if matches!(ty, Ty::Refined(..)) {
                    Answer::Yes(Source::Builtin)
                } else {
                    Answer::No
                })
            }
            // A quantity has the traits of its base that do not change a value's unit
            // (`unit.trait.1`): copied, compared, hashed and shown as its base is.
            // Other traits come from impls on quantity types (`unit.impl.1`), as any type's.
            Ty::Quantity(b, u) if UNIT_TRANSPARENT.iter().any(|&key| self.is_lang(tr, key)) => {
                let stripped = self.without_unit(trait_ref, u);
                Some(stripped.map_or(Answer::No, |t| self.implements(b, &t)))
            }
            Ty::Refined(..) => self.by_refinement(ty, trait_ref),
            _ => None,
        }
    }

    /// `trait_ref` of the bases of its arguments of unit `u`; `None` if one has another unit.
    fn without_unit(&mut self, trait_ref: &TraitRef, u: &UnitTy) -> Option<TraitRef> {
        let mut args = Vec::new();
        for a in trait_ref.args.iter() {
            match self.norm(a) {
                Ty::Quantity(x, v) if v == *u => args.push((*x).clone()),
                Ty::Quantity(..) => return None,
                a => args.push(a),
            }
        }
        Some(TraitRef {
            trait_: trait_ref.trait_,
            name: trait_ref.name.clone(),
            args: args.into(),
        })
    }

    /// A refined type has the impls of its own (`refine.own.1`), and else its base's traits
    /// (`refine.base.1`).
    fn by_refinement(&mut self, ty: &Ty, trait_ref: &TraitRef) -> Option<Answer> {
        if let Some(own) = self.own_impl(ty, trait_ref) {
            return Some(own);
        }
        // But a trait with a function whose values of the refinement could not all be asked the
        // predicate.
        if self.tree.not_inherited(trait_ref.trait_).is_some() {
            return Some(Answer::No);
        }
        // But a number type, which a conversion gives (`num.convert.1`), it is not: a
        // conversion's result is its base, of which the refinement is then made
        // (`refine.base.1`).
        if self.is_lang(trait_ref.trait_, LangTrait::Number) {
            return Some(Answer::No);
        }
        let base = self.tree.base(ty);
        match self.implements(&base, trait_ref) {
            Answer::No => None,
            // But a trait that asks of its types what the refinement does not have: one whose
            // supertrait is `Make<Self>`, for a base that is `Make` of the base.
            _ if self.unmet(ty, trait_ref).is_some() => Some(Answer::No),
            a => Some(a),
        }
    }

    /// What a bound `ty: trait_ref` gives generic code besides itself that does not hold, as
    /// shown, for a `ty` that has the trait by the impls of other types (a refinement's base,
    /// an error set's members): those were asked it with `Self` their own. It is the trait's
    /// supertraits, its associated types' bounds and what those fix, in any depth
    /// ([`elaborate`]), and each of these traits' own bounds, which the bodies it gives its
    /// functions rely on. Every conclusion of that kind asks this, so no instance is made of
    /// generic code that calls a method no impl has.
    fn unmet(&mut self, ty: &Ty, trait_ref: &TraitRef) -> Option<String> {
        let asked = (
            self.table.resolve(ty),
            trait_ref.map(&mut |t| self.table.resolve(t)),
        );
        // Asked inside itself (`type Next: Tr`, of a `Next` that is the type): it holds if
        // the rest does.
        if self.implied.contains(&asked) {
            self.assumed = true;
            return None;
        }
        let of = Pred {
            ty: ty.clone(),
            trait_ref: trait_ref.clone(),
            assoc: Vec::new(),
            control: 0,
            from: Vec::new(),
            range: moddil_syntax::TextRange::default(),
        };
        let mut preds = elaborate(self.tree, std::slice::from_ref(&of));
        for p in preds.clone() {
            let mut args = vec![p.ty.clone()];
            args.extend(p.trait_ref.args.iter().cloned());
            for b in &self.tree.traits[p.trait_ref.trait_].generics.preds {
                preds.push(Pred {
                    ty: b.ty.subst(&args),
                    trait_ref: b.trait_ref.subst(&args),
                    assoc: (b.assoc.iter())
                        .map(|(k, t)| (*k, t.subst(&args)))
                        .collect(),
                    ..of.clone()
                });
            }
        }
        preds.retain(|p| p.ty != of.ty || p.trait_ref != of.trait_ref);
        if preds.is_empty() {
            return None;
        }
        self.implied.push(asked);
        let saved = self.table.clone();
        let unmet = preds.iter().find_map(|p| self.unheld(p));
        self.table = saved;
        self.implied.pop();
        if self.implied.is_empty() {
            self.assumed = false;
        }
        unmet
    }

    /// `p` as shown, if it does not hold: its type does not implement the trait, or has
    /// another associated type than it fixes.
    pub(crate) fn unheld(&mut self, p: &Pred) -> Option<String> {
        let ty = self.deep(&p.ty);
        let trait_ref = p.trait_ref.map(&mut |t| self.deep(t));
        if ty.has_error() || trait_ref.args.iter().any(Ty::has_error) {
            return None;
        }
        if self.implements(&ty, &trait_ref) == Answer::No {
            return Some(format!("{ty}: {trait_ref}"));
        }
        p.assoc.iter().find_map(|(k, fixed)| {
            let name = self.tree.traits[trait_ref.trait_].assoc[*k as usize]
                .0
                .clone();
            let got = self.norm(&Ty::Assoc(Arc::new(AssocTy {
                self_ty: ty.clone(),
                trait_ref: trait_ref.clone(),
                index: *k,
                name: name.as_str().into(),
            })));
            let fixed = self.deep(fixed);
            let same = matches!(got, Ty::Assoc(_)) || self.can_unify(&got, &fixed);
            (!same).then(|| format!("{ty}: {}<{name} = {fixed}>", trait_ref.name))
        })
    }

    /// Whether an associated type of trait `trait_ref` for `ty`, whose bound is `bound` (its
    /// `Self` the trait's), is one the bound holds of: what is unmet of it, as shown.
    pub(crate) fn unmet_bound(&mut self, args: &[Ty], ty: &Ty, bound: &Pred) -> Option<String> {
        self.unheld(&Pred {
            ty: ty.clone(),
            trait_ref: bound.trait_ref.subst(args),
            assoc: (bound.assoc.iter())
                .map(|(k, t)| (*k, t.subst(args)))
                .collect(),
            ..bound.clone()
        })
    }

    /// A closure implements the closure traits for its parameters' types; whether it may be
    /// called through `FnMut` or `Fn` is checked once its captures are known.
    fn by_signature(&mut self, ty: &Ty, trait_ref: &TraitRef) -> Option<Answer> {
        let Ty::Closure(c) = ty else { return None };
        if ![LangTrait::FnOnce, LangTrait::FnMut, LangTrait::Fn]
            .iter()
            .any(|&l| self.is_lang(trait_ref.trait_, l))
        {
            return None;
        }
        let args = Ty::tuple(c.params.to_vec());
        Some(match trait_ref.args.first() {
            Some(a) if !self.unify(a, &args) => Answer::No,
            _ => Answer::Yes(Source::Builtin),
        })
    }

    /// The traits an anonymous impl and a `dyn Trait` are written with, and their supertraits.
    fn by_own_traits(&mut self, ty: &Ty, trait_ref: &TraitRef) -> Option<Answer> {
        let tr = trait_ref.trait_;
        // What a type has by what it holds (`Owned`, `Copy`, `Clone`) an anonymous impl has by
        // what it captures ([`Solver::by_parts`]): the trait's naming one as a supertrait asks
        // it of the impl, and does not grant it.
        let held = [LangTrait::Owned, LangTrait::Copy, LangTrait::Clone]
            .into_iter()
            .any(|l| self.is_lang(tr, l));
        if !held
            && let Ty::Anon(a) = ty
            && let Some(own) = with_supertraits(self.tree, ty, &a.trait_ref)
                .into_iter()
                .find(|t| t.trait_ == tr)
        {
            return Some(match self.unify_args(&own, trait_ref) {
                true => Answer::Yes(Source::Builtin),
                false => Answer::No,
            });
        }
        if let Ty::Dyn(d, _) = ty {
            let pred = Pred {
                ty: ty.clone(),
                trait_ref: d.clone(),
                assoc: Vec::new(),
                control: 0,
                from: Vec::new(),
                range: moddil_syntax::TextRange::new(0, 0),
            };
            return self.by_one_of(&elaborate(self.tree, &[pred]), trait_ref);
        }
        None
    }

    /// Yes if one of `preds`, which hold of the type asked about, is of the trait `trait_ref`
    /// and its arguments.
    fn by_one_of(&mut self, preds: &[Pred], trait_ref: &TraitRef) -> Option<Answer> {
        for p in preds {
            if p.trait_ref.trait_ != trait_ref.trait_ {
                continue;
            }
            let saved = self.table.clone();
            if self.unify_args(&p.trait_ref, trait_ref) {
                return Some(Answer::Yes(Source::Builtin));
            }
            self.table = saved;
        }
        None
    }

    /// What a type implements by what it is made of: a borrow compares as what it points to,
    /// a value is `Owned`, `Copy` or `Clone` by what it holds, and an error set is what each of
    /// its members is.
    fn by_parts(&mut self, ty: &Ty, trait_ref: &TraitRef) -> Option<Answer> {
        let tr = trait_ref.trait_;
        // `Some(&1) == Some(&1)` (`trait.borrow.eq.1`). Comparing two borrows themselves is
        // refused where it is written (`*a == *b`).
        if [
            LangTrait::PartialEq,
            LangTrait::Eq,
            LangTrait::PartialOrd,
            LangTrait::Ord,
        ]
        .iter()
        .any(|&n| self.is_lang(tr, n))
            && let Ty::Ref(_, inner) = ty
        {
            return Some(match self.implements(inner, trait_ref) {
                Answer::Yes(_) => Answer::Yes(Source::Builtin),
                a => a,
            });
        }
        // A type holds no borrow if none is anywhere in it (`alloc.owned.1`): a type parameter
        // does only if a bound says so.
        if self.is_lang(tr, LangTrait::Owned)
            && !matches!(ty, Ty::Param(..) | Ty::Assoc(_) | Ty::Opaque(_))
        {
            return Some(self.owned(ty));
        }
        if (self.is_lang(tr, LangTrait::Copy) || self.is_lang(tr, LangTrait::Clone))
            && let Some(answer) = self.copied(ty, self.is_lang(tr, LangTrait::Copy))
        {
            return Some(answer);
        }
        // An error set meets a bound when each of its members does (`expr.closure.fails.2`).
        match ty {
            Ty::Errors(ms) => Some(match self.all_implement(ms, trait_ref) {
                Answer::No => Answer::No,
                // What runs is chosen by the error the method is called on, which is all the
                // method may be told of `Self`.
                _ if !self.tree.chosen_by_self(tr) => Answer::No,
                _ if self.unmet(ty, trait_ref).is_some() => Answer::No,
                a => a,
            }),
            _ => None,
        }
    }

    /// Whether each of `tys` implements `trait_ref`.
    fn all_implement(&mut self, tys: &[Ty], trait_ref: &TraitRef) -> Answer {
        let mut all = Answer::Yes(Source::Builtin);
        for t in tys {
            match self.implements(t, trait_ref) {
                Answer::Yes(_) => {}
                Answer::No => return Answer::No,
                Answer::Maybe => all = Answer::Maybe,
            }
        }
        all
    }

    /// Whether a value of `ty` is copied, for a built-in type: then it is `Copy`, and `Clone` by
    /// copying it. `None` where the impls say: of a struct or an enum, and whether a tuple or an
    /// array that is not `Copy` is `Clone`, which is asked where `copy` is false.
    fn copied(&mut self, ty: &Ty, copy: bool) -> Option<Answer> {
        match ty {
            Ty::Ref(false, _) | Ty::Ptr(..) | Ty::FnPtr(..) => Some(Answer::Yes(Source::Builtin)),
            Ty::Ref(true, _) => Some(Answer::No),
            // A tuple is `Copy` if its elements are. Otherwise it is `Clone` by the prelude's
            // impls, if its elements are `Clone` (`type.tuple.traits.1`).
            Ty::Tuple(ts) => {
                let Some(of) = self.tree.lang_ref(LangTrait::Copy) else {
                    return Some(Answer::No);
                };
                let all = self.all_implement(ts, &of);
                (all != Answer::No || copy).then_some(all)
            }
            // So is an array of `Copy` elements, within the size cap. Otherwise it is `Clone` by
            // the prelude's impl, if its elements are (`type.array.1`).
            Ty::Array(t, _) => {
                let Some(of) = self.tree.lang_ref(LangTrait::Copy) else {
                    return Some(Answer::No);
                };
                match self.implements(t, &of) {
                    Answer::Yes(_)
                        if ty.has_infer()
                            || ty.has_param()
                            || self.tree.size_of(ty).0 <= COPY_CAP =>
                    {
                        Some(Answer::Yes(Source::Builtin))
                    }
                    Answer::Maybe => Some(Answer::Maybe),
                    _ => copy.then_some(Answer::No),
                }
            }
            // A closure that changes nothing it holds, and holds only `Copy` values, is `Copy`
            // and `Clone`, within the size cap (`expr.closure.copy.1`). While its body is
            // checked its captures are not known yet, and none are listed: what it is asked then
            // is asked again once they are.
            Ty::Closure(c) => {
                let of = self.tree.lang_ref(LangTrait::Copy);
                let Some(of) = of.filter(|_| c.kind == crate::ty::ClosureKind::Fn) else {
                    return Some(Answer::No);
                };
                let all = self.all_implement(&c.captures, &of);
                if all != Answer::No && self.tree.size_of(ty).0 > COPY_CAP {
                    return Some(Answer::No);
                }
                Some(all)
            }
            _ => None,
        }
    }

    /// An opaque type's bounds (`type.impl.ret.1`), and the bounds in scope.
    fn by_bounds(&mut self, ty: &Ty, trait_ref: &TraitRef) -> Option<Answer> {
        let opaque = self.opaque_preds(ty);
        if let Some(answer) = self.by_one_of(&opaque, trait_ref) {
            return Some(answer);
        }
        for i in 0..self.env.len() {
            let p = self.env[i].clone();
            if p.trait_ref.trait_ == trait_ref.trait_ && self.can_unify(&p.ty, ty) {
                let saved = self.table.clone();
                if self.unify(&p.ty, ty) && self.unify_args(&p.trait_ref, trait_ref) {
                    return Some(Answer::Yes(Source::Bound(i)));
                }
                self.table = saved;
            }
        }
        None
    }

    /// The impls: tries each, and keeps the one that applies.
    fn by_impls(&mut self, ty: &Ty, trait_ref: &TraitRef) -> Answer {
        let mut found: Option<(ImplId, Table, Vec<Ty>)> = None;
        let mut maybe = false;
        for &i in self.tree.impls.of_trait(trait_ref.trait_) {
            let saved = self.table.clone();
            match self.impl_applies(i, ty, trait_ref) {
                Some((args, true)) => {
                    let args: Vec<Ty> = args.iter().map(|a| self.table.resolve(a)).collect();
                    maybe |= found.is_some();
                    found = Some((i, self.table.clone(), args));
                }
                Some((_, false)) => maybe = true,
                None => {}
            }
            self.table = saved;
        }
        match found {
            Some((i, table, args)) if !maybe => {
                self.table = table;
                Answer::Yes(Source::Impl(i, args))
            }
            // No impl's type unifies with `ty`, even where it is still being inferred.
            _ if maybe => Answer::Maybe,
            _ => Answer::No,
        }
    }

    /// Whether impl `i` applies to `ty` and `trait_ref`: with what arguments, and whether its
    /// bounds are all known to hold. What it unifies stays in the table.
    fn impl_applies(
        &mut self,
        i: ImplId,
        ty: &Ty,
        trait_ref: &TraitRef,
    ) -> Option<(Vec<Ty>, bool)> {
        let imp = &self.tree.impls[i];
        let itr = imp.trait_ref.as_ref()?;
        let args = self.fresh_n(imp.generics.params.len());
        if !self.unify(&imp.self_ty.subst(&args), ty)
            || !self.unify_args(&itr.subst(&args), trait_ref)
        {
            return None;
        }
        let mut known = true;
        for p in &imp.generics.preds {
            let pty = self.deep(&p.ty.subst(&args));
            let ptr = p.trait_ref.subst(&args).map(&mut |t| self.deep(t));
            match self.implements(&pty, &ptr) {
                Answer::Yes(_) => {}
                Answer::No => return None,
                Answer::Maybe => known = false,
            }
            // What the bound fixes binds the impl's parameters: `F: FnMut(A) -> B` makes `B` the
            // closure's result.
            for (k, fixed) in &p.assoc {
                let name = &self.tree.traits[ptr.trait_].assoc[*k as usize].0;
                let a = Ty::Assoc(Arc::new(AssocTy {
                    self_ty: pty.clone(),
                    trait_ref: ptr.clone(),
                    index: *k,
                    name: name.as_str().into(),
                }));
                let got = self.norm(&a);
                if !matches!(got, Ty::Assoc(_)) && !self.unify(&got, &fixed.subst(&args)) {
                    return None;
                }
            }
        }
        // A generic type is `Copy` only for arguments that keep it within the cap.
        if self.is_lang(trait_ref.trait_, LangTrait::Copy)
            && !ty.has_infer()
            && !ty.has_param()
            && self.tree.size_of(ty).0 > COPY_CAP
        {
            return None;
        }
        Some((args, known))
    }

    /// Whether `ty` holds no borrow anywhere (`alloc.owned.1`): no `&` or `&mut`, no view, and no
    /// `dyn` value or type not known here that may hold one, in anything a value of it holds
    /// by value or behind a borrow ([`ItemTree::held`]). A raw pointer holds none (nothing
    /// checks what it points to), and a `dyn Trait` only if `Owned` is among its trait's
    /// supertraits. A closure holds what it captures: its captures are not known while its
    /// body is checked, and none are listed; what it is asked then is asked again once they
    /// are (`Checker::finish_closures`). A type whose walk is cut short is not `Owned`.
    fn owned(&mut self, ty: &Ty) -> Answer {
        let Some(owned) = self.tree.lang_ref(LangTrait::Owned) else {
            return Answer::No;
        };
        let held = self.tree.held(ty);
        if held.open {
            return Answer::No;
        }
        let mut out = Answer::Yes(Source::Builtin);
        for p in held.parts() {
            if matches!(
                p.via,
                crate::held::Via::Raw | crate::held::Via::Named | crate::held::Via::Lent
            ) {
                continue;
            }
            let a = match &p.ty {
                Ty::Ref(..) => Answer::No,
                Ty::Adt(a, ..) if self.tree.adts[*a].is_view => Answer::No,
                Ty::Dyn(..) if !self.tree.owned_dyn(&p.ty) => Answer::No,
                Ty::Param(..) | Ty::Assoc(_) | Ty::Opaque(_) | Ty::Infer(_) => {
                    // With the bounds in scope it may be a type that is known.
                    let t = self.norm(&p.ty);
                    if t == p.ty || matches!(t, Ty::Param(..) | Ty::Assoc(_) | Ty::Opaque(_)) {
                        self.implements(&t, &owned)
                    } else {
                        self.owned(&t)
                    }
                }
                _ => Answer::Yes(Source::Builtin),
            };
            match a {
                Answer::No => return Answer::No,
                Answer::Maybe => out = Answer::Maybe,
                Answer::Yes(_) => {}
            }
        }
        out
    }

    /// Whether values of `ty` are copied rather than moved.
    pub fn is_copy(&mut self, ty: &Ty) -> bool {
        let Some(copy) = self.tree.lang_ref(LangTrait::Copy) else {
            return false;
        };
        matches!(self.implements(ty, &copy), Answer::Yes(_))
    }

    /// Whether `ty` is linear (`lin.1`): a `linear struct`, or a type holding a value of one (a
    /// field, an element, a type argument it holds, a closure's capture). A type parameter is not:
    /// what generic code may do with one is found from its body.
    pub fn is_linear(&mut self, ty: &Ty) -> bool {
        let ty = self.deep(ty);
        self.is_linear_inner(&ty, &mut Vec::new())
    }

    /// `within` is the types being asked, outermost first: a type met again holds a linear
    /// value only if what is asked of it already finds one, and one nested past any type
    /// written is taken to.
    fn is_linear_inner(&mut self, ty: &Ty, within: &mut Vec<Ty>) -> bool {
        if within.len() > 64 {
            return true;
        }
        match ty {
            Ty::Array(t, _) | Ty::Quantity(t, _) => self.is_linear_inner(t, within),
            Ty::Refined(..) => {
                let base = self.tree.base(ty);
                self.is_linear_inner(&base, within)
            }
            Ty::Errors(ts) | Ty::Tuple(ts) => ts.iter().any(|t| self.is_linear_inner(t, within)),
            Ty::Closure(c) => (c.captures.iter()).any(|t| self.is_linear_inner(t, within)),
            Ty::Anon(a) => (a.captures().iter()).any(|t| self.is_linear_inner(t, within)),
            Ty::Adt(a, _, args) => {
                let def = &self.tree.adts[*a];
                if def.linear {
                    return true;
                }
                if within.contains(ty) {
                    return false;
                }
                let fields: Vec<Ty> = def
                    .variants
                    .iter()
                    .flat_map(|v| &v.fields)
                    .map(|f| f.ty.subst(args))
                    .collect();
                within.push(ty.clone());
                let found = fields.iter().any(|t| self.is_linear_inner(t, within));
                within.pop();
                found
            }
            _ => false,
        }
    }

    /// Whether dropping a value of `ty` may run code: it has a destructor, or contains a value
    /// that has one, or its type is not known here (a type parameter).
    pub fn needs_drop(&mut self, ty: &Ty) -> bool {
        let ty = self.deep(ty);
        self.needs_drop_inner(&ty, 0)
    }

    fn needs_drop_inner(&mut self, ty: &Ty, depth: u32) -> bool {
        if depth > 16 {
            return true;
        }
        match ty {
            Ty::Int
            | Ty::Num(_)
            | Ty::Bool
            | Ty::Unit
            | Ty::Never
            | Ty::Error
            | Ty::Ref(..)
            | Ty::Ptr(..)
            | Ty::FnPtr(..)
            | Ty::Char
            | Ty::Str
            | Ty::Units(_)
            | Ty::Len(_)
            | Ty::LenSum(_)
            | Ty::LenOp(_)
            | Ty::Value(_) => false,
            // An empty array holds nothing to drop: a `&[]` may be a const's value, whatever
            // its elements are.
            Ty::Array(_, n) if matches!(**n, Ty::Len(0)) => false,
            Ty::Array(t, _) | Ty::Slice(t) | Ty::Quantity(t, _) => {
                self.needs_drop_inner(t, depth + 1)
            }
            Ty::Refined(..) => {
                let base = self.tree.base(ty);
                self.needs_drop_inner(&base, depth + 1)
            }
            // A `dyn` value is owned only by a `Box`, and may be of any type (`type.box.dyn.1`).
            // A `Buf` owns its memory, which native code frees when it is dropped.
            Ty::Param(..)
            | Ty::Opaque(_)
            | Ty::Assoc(_)
            | Ty::Infer(_)
            | Ty::Dyn(..)
            | Ty::Buf(_) => true,
            Ty::Errors(ts) => ts.iter().any(|t| self.needs_drop_inner(t, depth + 1)),
            Ty::Closure(c) => c
                .captures
                .iter()
                .any(|t| self.needs_drop_inner(t, depth + 1)),
            Ty::Anon(a) => a
                .methods
                .iter()
                .any(|(_, t)| self.needs_drop_inner(t, depth + 1)),
            Ty::Tuple(ts) => ts.iter().any(|t| self.needs_drop_inner(t, depth + 1)),
            Ty::Adt(a, _, args) => {
                // A linear value is never dropped, but where one would be is where the checker
                // looks (`lin.consume.1`).
                if self.tree.has_drop_impl(*a) || self.tree.adts[*a].linear {
                    return true;
                }
                let def = &self.tree.adts[*a];
                let fields: Vec<Ty> = def
                    .variants
                    .iter()
                    .flat_map(|v| &v.fields)
                    .map(|f| f.ty.subst(args))
                    .collect();
                fields.iter().any(|t| self.needs_drop_inner(t, depth + 1))
            }
        }
    }

    /// The bounds of opaque type `t`, with those they imply, for its type arguments; none if `t`
    /// is not one.
    fn opaque_preds(&self, t: &Ty) -> Vec<Pred> {
        let Ty::Opaque(o) = t else {
            return Vec::new();
        };
        let Some(sig) = self.tree.fns.get(o.func) else {
            return Vec::new();
        };
        elaborate(self.tree, &sig.opaque)
            .into_iter()
            .map(|p| Pred {
                ty: t.clone(),
                trait_ref: p.trait_ref.subst(&o.args),
                assoc: p
                    .assoc
                    .iter()
                    .map(|(k, x)| (*k, x.subst(&o.args)))
                    .collect(),
                control: p.control,
                from: Vec::new(),
                range: p.range,
            })
            .collect()
    }

    /// The method called `name` for a receiver of type `receiver`, trying the receiver itself,
    /// then a borrow of it, then a `&mut` borrow, and then the same for what it points to if it
    /// is a borrow. Methods of inherent impls come before trait methods. `Err(names)` when
    /// several traits' methods apply.
    pub fn lookup_method(
        &mut self,
        receiver: &Ty,
        name: &str,
    ) -> Result<Option<Pick>, Vec<String>> {
        let r = self.norm(receiver);
        let mut steps = vec![(r.clone(), false)];
        if let Ty::Ref(_, inner) = &r {
            steps.push(((**inner).clone(), true));
        }
        // A refined value has its base's methods (`refine.base.1`).
        // (and its base's base's, for a refinement of a refinement).
        while let Some((t @ Ty::Refined(..), deref)) = steps.last().cloned() {
            steps.push((self.tree.base(&t), deref));
        }
        for (u, deref) in steps {
            for autoref in [None, Some(false), Some(true)] {
                let x = match autoref {
                    None => u.clone(),
                    Some(m) => Ty::reference(m, u.clone()),
                };
                let adjust = Adjust { deref, autoref };
                if let Some(p) = self.inherent(&x, name, adjust) {
                    return Ok(Some(p));
                }
                let picks = self.trait_methods(&x, name, adjust);
                match picks.len() {
                    0 => {}
                    1 => return Ok(picks.into_iter().next()),
                    _ => {
                        return Err(picks
                            .iter()
                            .filter_map(|p| p.trait_ref.as_ref().map(|t| t.to_string()))
                            .collect());
                    }
                }
            }
        }
        Ok(None)
    }

    /// The `Self` type a method with `self` of kind `kind` has when called with a receiver of
    /// type `x`.
    fn self_for(&mut self, kind: SelfKind, x: &Ty) -> Option<Ty> {
        match (kind, self.norm(x)) {
            (SelfKind::Value, t) => Some(t),
            (SelfKind::Ref, Ty::Ref(false, t)) | (SelfKind::RefMut, Ty::Ref(true, t)) => {
                Some((*t).clone())
            }
            _ => None,
        }
    }

    fn inherent(&mut self, x: &Ty, name: &str, adjust: Adjust) -> Option<Pick> {
        for &i in self.tree.impls.inherent() {
            let imp = &self.tree.impls[i];
            // A method, rather than a function of the same name (`item.impl.same-name.1`).
            let named = |f: &&FnId| self.tree.fns[**f].name == name;
            let Some(&f) = imp
                .methods
                .iter()
                .filter(named)
                .find(|&&f| self.tree.fns[f].self_kind.is_some())
                .or_else(|| imp.methods.iter().find(named))
            else {
                continue;
            };
            let Some(kind) = self.tree.fns[f].self_kind else {
                continue;
            };
            let Some(self_ty) = self.self_for(kind, x) else {
                continue;
            };
            let saved = self.table.clone();
            let args = self.fresh_n(imp.generics.params.len());
            let imp_self = imp.self_ty.subst(&args);
            if self.unify(&imp_self, &self_ty) {
                return Some(Pick {
                    func: f,
                    parent_args: args,
                    trait_ref: None,
                    adjust,
                });
            }
            self.table = saved;
        }
        None
    }

    fn trait_methods(&mut self, x: &Ty, name: &str, adjust: Adjust) -> Vec<Pick> {
        let mut out = Vec::new();
        for t in self.tree.traits.ids() {
            let def = &self.tree.traits[t];
            let Some(&f) = def.methods.iter().find(|&&f| self.tree.fns[f].name == name) else {
                continue;
            };
            let Some(kind) = self.tree.fns[f].self_kind else {
                continue;
            };
            let Some(self_ty) = self.self_for(kind, x) else {
                continue;
            };
            let saved = self.table.clone();
            let args = self.fresh_n(def.generics.params.len() - 1);
            let trait_ref = TraitRef {
                trait_: t,
                name: def.name.as_str().into(),
                args: args.into(),
            };
            match self.implements(&self_ty, &trait_ref) {
                Answer::No => self.table = saved,
                _ => {
                    let mut parent_args = vec![self_ty];
                    parent_args.extend(trait_ref.args.iter().cloned());
                    out.push(Pick {
                        func: f,
                        parent_args,
                        trait_ref: Some(trait_ref),
                        adjust,
                    });
                    if out.len() > 1 {
                        self.table = saved;
                    }
                }
            }
        }
        out
    }

    /// The function an impl uses for trait method `func` (a method declared in a trait), and
    /// the type arguments for that function's parent: the impl's method and arguments, or, if
    /// the impl does not define it, the trait's default with `Self` and the trait's arguments.
    pub fn impl_method(
        &mut self,
        func: FnId,
        self_ty: &Ty,
        trait_ref: &TraitRef,
    ) -> Option<(FnId, Vec<Ty>)> {
        let name = self.tree.fns[func].name.clone();
        // A refinement's `refine` is its `new` (`refine.trait.1`), and its `__keeps` its
        // predicate of what a borrow points to.
        if let Ty::Refined(k, _, args) = self.deep(self_ty)
            && self.is_lang(trait_ref.trait_, LangTrait::Refined)
        {
            return self.tree.types[k].refinement.as_ref().map(|r| {
                (
                    if name == "__keeps" { r.check } else { r.new },
                    args.to_vec(),
                )
            });
        }
        match self.implements(self_ty, trait_ref) {
            Answer::Yes(Source::Impl(i, args)) => {
                let imp = &self.tree.impls[i];
                match imp.methods.iter().find(|&&f| self.tree.fns[f].name == name) {
                    Some(&f) => Some((f, args)),
                    None => {
                        let mut parent = vec![self.deep(self_ty)];
                        parent.extend(trait_ref.args.iter().map(|t| self.deep(t)));
                        Some((func, parent))
                    }
                }
            }
            _ => None,
        }
    }
}

impl ItemTree {
    /// Whether struct or enum `adt` has a hand-written destructor.
    pub fn has_drop_impl(&self, adt: AdtId) -> bool {
        let Some(drop) = self.lang(LangTrait::Drop) else {
            return false;
        };
        self.impls
            .of_trait(drop)
            .iter()
            .any(|&i| self.impls[i].self_ty.adt() == Some(adt))
    }

    /// The trait whose method dropping a value of struct or enum `adt` runs, if it has one: its
    /// `Drop`, or a linear struct's `Abandon`, which only a trap's cleanup drops it with
    /// (`lin.abandon.1`).
    pub fn destructor_trait(&self, adt: AdtId) -> Option<TraitRef> {
        if self.has_drop_impl(adt) {
            return self.lang_ref(LangTrait::Drop);
        }
        let abandon = self.lang(LangTrait::Abandon)?;
        let linear = self.adts.get(adt).is_some_and(|a| a.linear);
        let has = self
            .impls
            .of_trait(abandon)
            .iter()
            .any(|&i| self.impls[i].self_ty.adt() == Some(adt));
        (linear && has)
            .then(|| self.lang_ref(LangTrait::Abandon))
            .flatten()
    }

    /// The trait a call of its method `func` is of, with the trait's arguments as the call's
    /// type arguments `args` give them (`Self`, the trait's, then the method's own).
    pub fn trait_ref_of(&self, func: FnId, args: &[Ty]) -> Option<TraitRef> {
        let t = self.trait_of(func)?;
        let def = &self.traits[t];
        Some(TraitRef {
            trait_: t,
            name: def.name.as_str().into(),
            args: args.get(1..def.generics.params.len())?.to_vec().into(),
        })
    }

    /// The function a call runs and its type arguments: a trait's method resolved to its
    /// impl's, where the receiver's type is known. `None` through a type parameter or a `dyn`,
    /// whose impl is not known where the call is written.
    pub fn call_target(&self, callee: &crate::Callee) -> Option<(FnId, Vec<Ty>)> {
        match callee {
            crate::Callee::Fn { func, args } => Some((*func, args.clone())),
            crate::Callee::Trait { func, args } => {
                if matches!(args.first(), Some(Ty::Dyn(..) | Ty::Param(..)) | None) {
                    return None;
                }
                self.impl_call(*func, &args[0], args)
            }
        }
    }

    /// The function a call of trait method `func` runs when `Self` is `self_ty`, and its type
    /// arguments: the method of the impl for `self_ty` (or the trait's default) with its
    /// parent's arguments, then the method's own, which the call's `args` (`Self`, the trait's,
    /// then the method's own) end with. `None` if no impl is found for `self_ty`.
    pub fn impl_call(&self, func: FnId, self_ty: &Ty, args: &[Ty]) -> Option<(FnId, Vec<Ty>)> {
        let trait_ref = self.trait_ref_of(func, args)?;
        let (f, mut all) = Solver::new(self, &[]).impl_method(func, self_ty, &trait_ref)?;
        let own = self.fns[func].generics.parent as usize;
        all.extend(args.get(own..)?.iter().cloned());
        Some((f, all))
    }

    /// Whether `func` is a method of a trait, or of an impl of one: the trait.
    pub fn trait_of(&self, func: FnId) -> Option<TraitId> {
        match self.fns[func].container {
            Container::Trait(t) => Some(t),
            Container::Impl(i) => self.impls[i].trait_ref.as_ref().map(|t| t.trait_),
            Container::Free => None,
        }
    }
}
