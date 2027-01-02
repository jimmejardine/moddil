//! Checks on the impls: each against its trait, and impls that could apply to the same type.

use crate::items::LangTrait;
use moddil_project::Capability;
use std::collections::HashMap;

use moddil_syntax::TextRange;

use super::Found;
use crate::items::{Counts, FnSig, ImplDef, ItemTree, Src};
use crate::traits::{Answer, Solver, Table};
use crate::ty::Num;
use crate::ty::TraitRef;
use crate::{AdtId, Code, Diagnostic, ImplId, ParamId, TraitId, Ty, TypeId};

/// Checks each impl of a trait against the trait: it defines every required method and
/// associated type and nothing else, its methods have the trait's signatures, and the type
/// implements the trait's supertraits. Destructors may only be written for the impl's own
/// struct or enum, for all its type arguments.
pub(crate) fn check_impls(tree: &ItemTree, from: &Counts) -> Vec<Found> {
    let mut found: Vec<Found> = Vec::new();
    for imp in tree.impls.since(from.impls) {
        let mut check = ImplCheck {
            tree,
            imp,
            found: &mut found,
        };
        check.run();
    }
    found
}

/// The checks of one impl.
struct ImplCheck<'a, 'f> {
    tree: &'a ItemTree,
    imp: &'a ImplDef,
    found: &'f mut Vec<Found>,
}

impl ImplCheck<'_, '_> {
    fn run(&mut self) {
        let (tree, imp) = (self.tree, self.imp);
        self.assoc_cycles();
        if !self.of_refinement() {
            return;
        }
        let Some(tr) = &imp.trait_ref else {
            self.inherent();
            return;
        };
        if tree.lang(LangTrait::Refined) == Some(tr.trait_) && imp.src != Src::Prelude {
            self.report(Diagnostic::error(
                Code::E0406,
                imp.range,
                "every refinement implements `Refined`, built in, and nothing else may",
            ));
            return;
        }
        if let Some(why) = self.closed(tr) {
            self.report(Diagnostic::error(Code::E0406, imp.range, why));
            return;
        }
        self.unsafe_traits(tr);
        let mut args = vec![imp.self_ty.clone()];
        args.extend(tr.args.iter().cloned());
        self.assoc_types(tr, &args);
        self.methods(tr, &args);
        self.supertraits(tr, &args);
        // Destructors, and a linear struct's `abandon` (`lin.abandon.1`), which is one.
        if [LangTrait::Drop, LangTrait::Abandon]
            .into_iter()
            .any(|l| tree.lang(l) == Some(tr.trait_))
        {
            self.destructor();
        }
    }

    /// Reports `d`, where the impl is.
    fn report(&mut self, d: Diagnostic) {
        self.found.push((self.imp.src, self.imp.origin, d));
    }

    /// An associated type that is itself names no type (`trait.assoc.cycle.1`).
    fn assoc_cycles(&mut self) {
        let (tree, imp) = (self.tree, self.imp);
        if let Some(tr) = &imp.trait_ref {
            let names = &tree.traits[tr.trait_].assoc;
            for (k, t) in imp.assoc.iter().enumerate() {
                let Some(t) = t else { continue };
                let mut solver = Solver::new(tree, &imp.generics.preds);
                let _ = solver.deep(t);
                if solver.found_cycle() {
                    let name = names.get(k).map_or("", |a| a.0.as_str());
                    self.report(Diagnostic::error(
                        Code::E0211,
                        imp.range,
                        format!(
                            "the associated type `{name}` of this impl is defined in terms \
                                 of itself, so it names no type"
                        ),
                    ));
                }
            }
        }
    }

    /// A refinement's own methods and impls are written beside it (`refine.own.1`): in the
    /// source that declares it. Its own `new` would hide the built-in one. Whether the impl is
    /// to be checked further.
    fn of_refinement(&mut self) -> bool {
        let (tree, imp) = (self.tree, self.imp);
        if let Ty::Refined(t, name, _) = &imp.self_ty {
            let def = &tree.types[*t];
            let why = if def.src != imp.src {
                Some(format!(
                    "methods and impls of `{name}` are written where it is declared; define a \
                     trait for them instead"
                ))
            } else if imp.trait_ref.is_none()
                && imp.methods.iter().any(|&f| tree.fns[f].name == "new")
            {
                Some(format!(
                    "`{name}::new` is the refinement's own (`refine.new.1`): name this \
                     function otherwise"
                ))
            } else {
                None
            };
            if let Some(why) = why {
                self.report(Diagnostic::error(Code::E0414, imp.range, why));
                return false;
            }
        }
        true
    }

    /// Why no program implements the trait `tr`, if none may: the compiler does with a value of
    /// any type that has it what it can do with those the prelude gives it alone.
    fn closed(&self, tr: &TraitRef) -> Option<String> {
        if self.imp.written_in() == Src::Prelude {
            return None;
        }
        let is = |l: LangTrait| self.tree.lang(l) == Some(tr.trait_);
        if is(LangTrait::SimdLane) {
            return Some(
                "the prelude's numbers of at most 64 bits implement `SimdLane`, and nothing else \
                 may: a `Simd`'s lanes are numbers the compiler has instructions for"
                    .to_string(),
            );
        }
        None
    }

    /// A trait whose impls the compiler takes at their word is implemented in unsafe code only:
    /// a handler's promise to keep nothing past a call is not checked (`alloc.handler.2`), and
    /// an allocator gives memory compiled code writes to (`alloc.trait.1`).
    fn unsafe_traits(&mut self, tr: &TraitRef) {
        let (tree, imp) = (self.tree, self.imp);
        let is = |l: LangTrait| tree.lang(l) == Some(tr.trait_);
        let why = if is(LangTrait::KeepsNothing) {
            "`KeepsNothing` promises, unchecked, that a handler keeps nothing it is given \
             or allocates past a call, so it is implemented only in a mod whose manifest \
             lists the `unsafe` capability"
        } else if is(LangTrait::Alloc) {
            "an allocator gives memory the program writes to, so `Alloc` is implemented \
             only in a mod whose manifest lists the `unsafe` capability"
        } else {
            return;
        };
        let caps = tree.capabilities(imp.module);
        if imp.src != Src::Prelude && !caps.has(Capability::Unsafe) {
            let why = format!("{why}: {}", caps.declaring(&[Capability::Unsafe]));
            self.report(Diagnostic::error(Code::E0219, imp.range, why));
        }
    }

    /// An inherent impl is only for the file's own structs and enums.
    fn inherent(&mut self) {
        let imp = self.imp;
        // One a `#[derive_for]` makes is written where its attribute is
        // (`comptime.derive.for.2`).
        let src = imp.written_in();
        match imp.self_ty.adt() {
            Some(a) if [imp.src, src].contains(&self.tree.adts[a].src) => {}
            // A refinement's, checked above.
            None if matches!(imp.self_ty, Ty::Refined(..)) => {}
            Some(_) | None if imp.self_ty == Ty::Error => {}
            // The prelude gives the built-in types their methods.
            None if src == Src::Prelude
                && matches!(
                    imp.self_ty,
                    Ty::Int
                        | Ty::Num(_)
                        | Ty::Bool
                        | Ty::Char
                        | Ty::Str
                        | Ty::Array(..)
                        | Ty::Slice(_)
                        | Ty::Buf(_)
                ) => {}
            _ => self.report(Diagnostic::error(
                Code::E0414,
                imp.range,
                format!(
                    "methods can be added only to a struct or enum defined here, not \
                         to `{}`; define a trait for them instead",
                    imp.self_ty
                ),
            )),
        }
    }

    /// The impl defines each associated type of its trait, which has the trait's bounds
    /// (`item.trait.assoc.bound.1`). `args` is the trait's arguments, its `Self` first.
    fn assoc_types(&mut self, tr: &TraitRef, args: &[Ty]) {
        let (tree, imp) = (self.tree, self.imp);
        let tdef = &tree.traits[tr.trait_];
        for (k, (n, _)) in tdef.assoc.iter().enumerate() {
            if imp.assoc.get(k).is_none_or(Option::is_none) {
                self.report(Diagnostic::error(
                    Code::E0407,
                    imp.range,
                    format!("the impl of `{tr}` must define the associated type `{n}`"),
                ));
            }
        }
        let mut solver = Solver::new(tree, &imp.generics.preds);
        for (k, bs) in tdef.assoc_bounds.iter().enumerate() {
            let Some(Some(t)) = imp.assoc.get(k) else {
                continue;
            };
            let t = solver.deep(t);
            for b in bs {
                let btr = b.trait_ref.subst(args).map(&mut |x| solver.deep(x));
                if !t.has_error() && solver.implements(&t, &btr) == Answer::No {
                    self.report(Diagnostic::error(
                        Code::E0402,
                        imp.range,
                        format!(
                            "`{tr}` bounds its `{}` by `{btr}`, and `{t}` does not implement it",
                            tdef.assoc[k].0
                        ),
                    ));
                } else if let Some(unmet) = solver.unmet_bound(args, &t, b) {
                    // What the bound fixes of it (`type B: Make<Out = int>`).
                    self.report(Diagnostic::error(
                        Code::E0402,
                        imp.range,
                        format!(
                            "`{tr}` asks of its `{}` that `{unmet}`, which does not hold",
                            tdef.assoc[k].0
                        ),
                    ));
                }
            }
        }
    }

    /// The impl defines each method its trait requires, as the trait declares it, and no other.
    fn methods(&mut self, tr: &TraitRef, args: &[Ty]) {
        let (tree, imp) = (self.tree, self.imp);
        let tdef = &tree.traits[tr.trait_];
        for &tm in &tdef.methods {
            let tsig = &tree.fns[tm];
            let Some(&im) = imp.methods.iter().find(|&&m| tree.fns[m].name == tsig.name) else {
                if !tsig.has_body && !tsig.is_intrinsic() {
                    self.report(Diagnostic::error(
                        Code::E0407,
                        imp.range,
                        format!("the impl of `{tr}` must define the method `{}`", tsig.name),
                    ));
                }
                continue;
            };
            let isig = &tree.fns[im];
            if let Some(d) = signature_mismatch(tree, &imp.generics.preds, args, tsig, isig) {
                self.found.push((isig.src, isig.origin, d));
            }
        }
        for &im in &imp.methods {
            let isig = &tree.fns[im];
            if !tdef.methods.iter().any(|&m| tree.fns[m].name == isig.name) {
                self.found.push((
                    isig.src,
                    isig.origin,
                    Diagnostic::error(
                        Code::E0408,
                        isig.name_range,
                        format!("`{tr}` has no method `{}`", isig.name),
                    ),
                ));
            }
        }
    }

    /// The impl's type implements the trait's supertraits.
    fn supertraits(&mut self, tr: &TraitRef, args: &[Ty]) {
        let (tree, imp) = (self.tree, self.imp);
        let tdef = &tree.traits[tr.trait_];
        let mut solver = Solver::new(tree, &imp.generics.preds);
        for s in &tdef.supertraits {
            let s = s.subst(args);
            if solver.implements(&imp.self_ty, &s) == Answer::No {
                self.report(Diagnostic::error(
                    Code::E0402,
                    imp.range,
                    format!(
                        "`{}` must implement `{s}` to implement `{tr}`, and it does not",
                        imp.self_ty
                    ),
                ));
            }
        }
    }

    /// A destructor is its type's for all its type arguments.
    fn destructor(&mut self) {
        let (tree, imp) = (self.tree, self.imp);
        let own = imp.self_ty.adt().is_some_and(|a| {
            let def = &tree.adts[a];
            def.src == imp.src && imp.self_ty.args() == imp.generics.identity().as_slice()
        });
        if !own && imp.self_ty != Ty::Error {
            self.report(Diagnostic::error(
                Code::E0411,
                imp.range,
                "a destructor is written for a struct or enum defined here, for all \
                     its type arguments: `impl<T> Drop for Name<T>`",
            ));
        } else if !own_bounds(tree, imp) {
            self.report(Diagnostic::error(
                    Code::E0411,
                    imp.range,
                    "a destructor has no bounds but its type's own: it runs for every value of the type",
                ),
            );
        }
    }
}

/// Whether destructor `imp`'s bounds are only its type's own (`generic.bound.2`), so it runs
/// for every value of the type.
fn own_bounds(tree: &ItemTree, imp: &ImplDef) -> bool {
    let Some(a) = imp.self_ty.adt() else {
        return imp.generics.preds.is_empty();
    };
    let args = imp.self_ty.args();
    let own = &tree.adts[a].generics.preds;
    imp.generics.preds.iter().all(|p| {
        own.iter()
            .any(|q| q.ty.subst(args) == p.ty && q.trait_ref.subst(args) == p.trait_ref)
    })
}

/// Two impls of the same trait that could apply to the same type (E0406), and inherent
/// methods defined twice for the same type (E0103).
pub(crate) fn overlap(tree: &ItemTree, from: &Counts) -> Vec<Found> {
    let mut found = Vec::new();
    let mut seen = Seen::default();
    let mut s = Solver::new(tree, &[]);
    for (j, later) in tree.impls.entries() {
        if later.self_ty == Ty::Error {
            continue;
        }
        let earlier = if j.index() < from.impls {
            Vec::new()
        } else {
            seen.may_overlap(later)
        };
        seen.add(j, later);
        for earlier in earlier.into_iter().map(|i| &tree.impls[i]) {
            let (a, b) = reported_last(earlier, later);
            if a.src == Src::Prelude && b.src == Src::Prelude {
                continue;
            }
            s.table = Table::default();
            let xa = s.fresh_n(a.generics.params.len());
            let xb = s.fresh_n(b.generics.params.len());
            // Units are erased (`unit.erase.1`), so impls on quantity types of one base overlap
            // whatever their units (`unit.impl.1`).
            let (ea, eb) = (a.self_ty.erase_units(), b.self_ty.erase_units());
            let units = ea != a.self_ty || eb != b.self_ty;
            let mut overlaps = s.unify(&ea.subst(&xa), &eb.subst(&xb));
            if let (Some(x), Some(y)) = (&a.trait_ref, &b.trait_ref) {
                overlaps &= x
                    .subst(&xa)
                    .args
                    .iter()
                    .zip(y.subst(&xb).args.iter())
                    .all(|(p, q)| s.unify(&p.erase_units(), &q.erase_units()));
            }
            // Bounds rule a type out: `impl<I: Iterator> IntoIterator for I` does not apply to
            // `&Deque<T>`, which no impl makes an `Iterator`. A bound that may hold keeps the
            // overlap.
            if overlaps {
                let bounds: Vec<(Ty, TraitRef)> = a
                    .generics
                    .preds
                    .iter()
                    .map(|p| (p, &xa))
                    .chain(b.generics.preds.iter().map(|p| (p, &xb)))
                    .map(|(p, args)| {
                        let ty = s.deep(&p.ty.subst(args));
                        let tr = p.trait_ref.subst(args).map(&mut |t| s.deep(t));
                        (ty, tr)
                    })
                    .collect();
                for (ty, tr) in &bounds {
                    if let Answer::No = s.implements(ty, tr) {
                        overlaps = false;
                        break;
                    }
                }
                // Bounds that each may hold can still not hold together: no type is both
                // `Wet` and `Dry`.
                if overlaps && unmet(&mut s, &bounds) {
                    overlaps = false;
                }
            }
            if !overlaps {
                continue;
            }
            // The other impl is shown where it is in the reported one's source: one of the
            // prelude's, or of another file, has no place there.
            let shown = |d: Diagnostic, other: TextRange, what: &str| {
                if a.src == b.src {
                    d.with_label(other, what)
                } else {
                    d
                }
            };
            match &b.trait_ref {
                Some(t) => found.push((
                    b.src,
                    b.origin,
                    shown(
                        Diagnostic::error(
                            Code::E0406,
                            b.range,
                            if units {
                                format!(
                                    "`{t}` is already implemented for `{}`: units are erased, \
                                     so a quantity type shares its impls with its number \
                                     type's, whatever the unit",
                                    a.self_ty
                                )
                            } else {
                                format!(
                                    "`{t}` is already implemented for `{}`: a type has at most \
                                     one impl of a trait",
                                    b.self_ty
                                )
                            },
                        ),
                        a.range,
                        "the other impl",
                    ),
                )),
                None => {
                    for &m in &b.methods {
                        let name = &tree.fns[m].name;
                        if let Some(&first) = a.methods.iter().find(|&&x| tree.fns[x].name == *name)
                        {
                            found.push((
                                b.src,
                                b.origin,
                                shown(
                                    Diagnostic::error(
                                        Code::E0103,
                                        tree.fns[m].name_range,
                                        format!(
                                            "`{}` already has a method called `{name}`",
                                            b.self_ty
                                        ),
                                    ),
                                    tree.fns[first].name_range,
                                    "first defined here",
                                ),
                            ));
                        }
                    }
                }
            }
        }
    }
    found
}

/// The impls seen so far, by what they are of and for, so that an impl is tried only against
/// those that could be for a type it is for: most pairs are of different traits, or for types
/// that are never one (two structs, a struct and a number), told apart before anything is
/// solved.
#[derive(Default)]
struct Seen {
    /// By trait, `None` for the inherent impls.
    by_trait: HashMap<Option<TraitId>, OfTrait>,
}

/// The impls of one trait, in the tree's order.
#[derive(Default)]
struct OfTrait {
    all: Vec<ImplId>,
    /// Those for types of each outermost form.
    by_head: HashMap<Head, Vec<ImplId>>,
    /// Those for a type that may be of any form.
    open: Vec<ImplId>,
}

impl Seen {
    fn add(&mut self, index: ImplId, imp: &ImplDef) {
        let of_trait = self.by_trait.entry(trait_of(imp)).or_default();
        of_trait.all.push(index);
        match Head::of(&imp.self_ty) {
            Some(head) => of_trait.by_head.entry(head).or_default().push(index),
            None => of_trait.open.push(index),
        }
    }

    /// The impls seen that `imp` could overlap, in the tree's order.
    fn may_overlap(&self, imp: &ImplDef) -> Vec<ImplId> {
        let Some(of_trait) = self.by_trait.get(&trait_of(imp)) else {
            return Vec::new();
        };
        let Some(head) = Head::of(&imp.self_ty) else {
            return of_trait.all.clone();
        };
        let mut out = of_trait.open.clone();
        out.extend(of_trait.by_head.get(&head).into_iter().flatten());
        out.sort_unstable();
        out
    }
}

/// The trait `imp` is of, if it is of one.
fn trait_of(imp: &ImplDef) -> Option<TraitId> {
    imp.trait_ref.as_ref().map(|t| t.trait_)
}

/// The outermost form of a type with its units erased, where types of two forms are never one
/// type.
#[derive(PartialEq, Eq, Hash)]
enum Head {
    Int,
    Num(Num),
    Bool,
    Char,
    Str,
    Unit,
    Tuple(usize),
    Array,
    Slice,
    Buf,
    Adt(AdtId),
    Refined(TypeId),
    Ref(bool),
    Ptr(bool),
    FnPtr(usize),
}

impl Head {
    /// The form of `ty`, or `None` for a type that may turn out to be of any: a type
    /// parameter, an associated type, and the kinds of type impls are seldom for.
    fn of(ty: &Ty) -> Option<Head> {
        Some(match ty {
            Ty::Int => Head::Int,
            Ty::Num(n) => Head::Num(*n),
            Ty::Bool => Head::Bool,
            Ty::Char => Head::Char,
            Ty::Str => Head::Str,
            Ty::Unit | Ty::Units(_) => Head::Unit,
            Ty::Tuple(ts) => Head::Tuple(ts.len()),
            Ty::Array(..) => Head::Array,
            Ty::Slice(_) => Head::Slice,
            Ty::Buf(_) => Head::Buf,
            Ty::Adt(a, ..) => Head::Adt(*a),
            Ty::Refined(t, ..) => Head::Refined(*t),
            Ty::Ref(m, _) => Head::Ref(*m),
            Ty::Ptr(m, _) => Head::Ptr(*m),
            Ty::FnPtr(ps, _) => Head::FnPtr(ps.len()),
            Ty::Quantity(base, _) => return Head::of(base),
            _ => return None,
        })
    }
}

/// Two impls, the second being the one reported when they overlap: the later one, a derive
/// written in a file coming after what the files write, whichever is collected first. An impl
/// derived for the prelude has no place in a file, so the program's is the one reported.
fn reported_last<'a>(earlier: &'a ImplDef, later: &'a ImplDef) -> (&'a ImplDef, &'a ImplDef) {
    if earlier.src == Src::Derived && earlier.origin.is_some() && later.src.is_file() {
        (later, earlier)
    } else {
        (earlier, later)
    }
}

/// Why impl method `isig` does not have the signature of trait method `tsig`, if it does not.
/// `args` are `Self` and the trait's arguments.
fn signature_mismatch(
    tree: &ItemTree,
    of_impl: &[crate::items::Pred],
    args: &[Ty],
    tsig: &FnSig,
    isig: &FnSig,
) -> Option<Diagnostic> {
    let at = isig.name_range;
    let mismatch = |what: String| {
        let d = Diagnostic::error(
            Code::E0409,
            at,
            format!("`{}` does not match the trait: {what}", isig.name),
        );
        // A label is a range of the diagnostic's own file: the trait's method is shown only
        // where it is declared there, not one of the prelude's or of another file.
        Some(if tsig.src == isig.src && isig.src.is_file() {
            d.with_label(tsig.name_range, "declared here")
        } else {
            d
        })
    };
    if tsig.self_kind != isig.self_kind {
        return mismatch("it takes `self` differently".to_string());
    }
    if tsig.params.len() != isig.params.len() {
        return mismatch(format!(
            "it has {} parameters, and the trait's has {}",
            isig.params.len(),
            tsig.params.len()
        ));
    }
    let t_own = tsig.generics.params.len() - tsig.generics.parent as usize;
    let i_own = isig.generics.params.len() - isig.generics.parent as usize;
    if t_own != i_own {
        return mismatch(format!(
            "it has {i_own} type parameters, and the trait's has {t_own}"
        ));
    }
    // The trait's method with `Self` and the trait's parameters replaced, and its own type
    // parameters renamed to the impl method's.
    let mut subst = args.to_vec();
    for k in 0..t_own {
        let p = &isig.generics.params[isig.generics.parent as usize + k];
        subst.push(Ty::Param(
            ParamId::new(isig.generics.parent as usize + k),
            p.name.as_str().into(),
        ));
    }
    // It asks of its callers no more than the trait's does, whose bounds are all a call through
    // the trait meets.
    let own: Vec<&crate::items::Pred> = (isig.generics.preds.iter())
        .filter(|p| !of_impl.contains(p))
        .collect();
    if !own.is_empty() {
        let mut given = of_impl.to_vec();
        given.extend(tsig.generics.preds.iter().map(|p| {
            crate::items::Pred {
                ty: p.ty.subst(&subst),
                trait_ref: p.trait_ref.subst(&subst),
                assoc: (p.assoc.iter())
                    .map(|(k, t)| (*k, t.subst(&subst)))
                    .collect(),
                ..p.clone()
            }
        }));
        let mut solver = Solver::new(tree, &given);
        if let Some(asked) = own.iter().find_map(|p| solver.unheld(p)) {
            return mismatch(format!("it asks for `{asked}`, which the trait's does not"));
        }
    }
    // Most are the same as written; the others may be once their associated types are
    // worked out.
    let mut solver = None;
    let mut same = |a: &Ty, b: &Ty| {
        let a = a.subst(&subst);
        if a == *b {
            return true;
        }
        let solver = solver.get_or_insert_with(|| Solver::new(tree, &isig.generics.preds));
        let (a, b) = (solver.deep(&a), solver.deep(b));
        a == b || a.has_error() || b.has_error()
    };
    for (k, (tp, ip)) in tsig.params.iter().zip(&isig.params).enumerate() {
        if !same(&tp.ty, &ip.ty) {
            let t = tp.ty.subst(&subst);
            return mismatch(format!(
                "parameter {} has type `{}`, and the trait's has `{t}`",
                k + 1,
                ip.ty
            ));
        }
    }
    // An `impl Trait` result of the trait's: the impl's result is its own, which meets the
    // bounds (`type.impl.ret.3`).
    if matches!(tsig.ret, Ty::Opaque(_)) {
        let mut solver = Solver::new(tree, &isig.generics.preds);
        for p in &tsig.opaque {
            let tr = p.trait_ref.subst(&subst);
            let tr = tr.map(&mut |t| solver.deep(t));
            if solver.implements(&isig.ret, &tr) == Answer::No {
                return mismatch(format!(
                    "it returns `{}`, which does not implement `{tr}` as the trait's `{}` must",
                    isig.ret, tsig.ret
                ));
            }
            for (k, fixed) in &p.assoc {
                let name = tree.traits[tr.trait_].assoc[*k as usize].0.clone();
                let a = Ty::Assoc(std::sync::Arc::new(crate::ty::AssocTy {
                    self_ty: isig.ret.clone(),
                    trait_ref: tr.clone(),
                    index: *k,
                    name: name.as_str().into(),
                }));
                let got = solver.deep(&a);
                let want = solver.deep(&fixed.subst(&subst));
                if got != want && !got.has_error() && !want.has_error() {
                    return mismatch(format!(
                        "its result's `{name}` is `{got}`, and the trait's `{}` fixes it to `{want}`",
                        tsig.ret
                    ));
                }
            }
        }
    } else if !same(&tsig.ret, &isig.ret) {
        return mismatch(format!(
            "it returns `{}`, and the trait's returns `{}`",
            isig.ret,
            tsig.ret.subst(&subst)
        ));
    }
    // An impl may fail with fewer errors than the trait declares, never more.
    // Each as the impl's bounds make it: `Self::Fails` is the impl's own.
    let fails = isig.fails.members();
    if fails.is_empty() {
        return None;
    }
    let mut solver = Solver::new(tree, &isig.generics.preds);
    let allowed: Vec<Ty> = solver.deep(&tsig.fails.subst(&subst)).members();
    let allowed: Vec<Ty> = allowed.iter().map(|m| solver.deep(m)).collect();
    if let Some(extra) = fails
        .into_iter()
        .find(|m| !allowed.contains(&solver.deep(m)) && !m.has_error())
    {
        return mismatch(format!(
            "it can fail with `{extra}`, which the trait's does not declare"
        ));
    }
    None
}

/// Whether no type meets all of `bounds` that are on one type left open by two impls' overlap
/// (`item.impl.coherence.1`). The program is whole, so a type meets a bound of a trait without
/// built-in impls (none of the prelude's well-known ones) only by an impl written for it, or as
/// a `dyn` type: each impl's type of such a trait, and each trait's `dyn`, is tried against
/// them all. An impl of one of them for any type at all (`impl<T> Wet for T`)
/// leaves it open.
fn unmet(s: &mut Solver, bounds: &[(Ty, TraitRef)]) -> bool {
    let tree = s.tree;
    let closed = |t: TraitId| {
        let def = &tree.traits[t];
        def.src != Src::Prelude || LangTrait::ALL.iter().all(|k| k.name() != def.name)
    };
    for (open, _) in bounds {
        if !matches!(open, Ty::Infer(_)) {
            continue;
        }
        // A type that meets them meets each bound of a trait without built-in impls: the
        // impls of those traits are what it can be.
        let on: Vec<TraitId> = bounds
            .iter()
            .filter(|(t, r)| t == open && closed(r.trait_))
            .map(|(_, r)| r.trait_)
            .collect();
        if on.is_empty() {
            continue;
        }
        let mut candidates: Vec<(usize, Ty)> = Vec::new();
        for &t in &on {
            for &i in tree.impls.of_trait(t) {
                let imp = &tree.impls[i];
                if matches!(imp.self_ty, Ty::Param(..)) {
                    return false;
                }
                candidates.push((imp.generics.params.len(), imp.self_ty.clone()));
            }
        }
        for (t, def) in tree.traits.entries() {
            // Its parameters but `Self`, each left to a variable.
            let n = def.generics.params.len().saturating_sub(1);
            let tr = TraitRef {
                trait_: t,
                name: def.name.as_str().into(),
                args: (0..n)
                    .map(|k| {
                        Ty::Param(
                            ParamId::new(k),
                            def.generics.params[k + 1].name.as_str().into(),
                        )
                    })
                    .collect(),
            };
            candidates.push((n, Ty::Dyn(tr, std::sync::Arc::from([]))));
        }
        let met = candidates.into_iter().any(|(n, ty)| {
            let saved = s.table.clone();
            let args = s.fresh_n(n);
            let ok = s.unify(open, &ty.subst(&args))
                && bounds.iter().all(|(t, r)| {
                    let t = s.deep(t);
                    let r = r.map(&mut |x| s.deep(x));
                    s.implements(&t, &r) != Answer::No
                });
            s.table = saved;
            ok
        });
        if !met {
            return true;
        }
    }
    false
}
