//! Checks on the impls: each against its trait, and impls that could apply to the same type.

use moddil_syntax::TextRange;

use super::Found;
use crate::items::{Counts, FnSig, ImplDef, ItemTree, Src};
use crate::traits::{Answer, Solver};
use crate::{Code, Diagnostic, Ty};

/// Checks each impl of a trait against the trait: it defines every required method and
/// associated type and nothing else, its methods have the trait's signatures, and the type
/// implements the trait's supertraits. Destructors may only be written for the impl's own
/// struct or enum, for all its type arguments.
pub(crate) fn check_impls(tree: &ItemTree, from: &Counts) -> Vec<Found> {
    let mut found: Vec<(Src, Option<TextRange>, Diagnostic)> = Vec::new();
    let drop = tree.lang("Drop");
    let abandon = tree.lang("Abandon");
    for imp in &tree.impls[from.impls..] {
        let push = |found: &mut Vec<_>, d: Diagnostic| found.push((imp.src, imp.origin, d));
        // A refinement's own methods and impls are written beside it (`refine.own.1`): in the
        // source that declares it. Its own `new` would hide the built-in one.
        if let Ty::Refined(t, name, _) = &imp.self_ty {
            let def = &tree.types[*t as usize];
            let why = if def.src != imp.src {
                Some(format!(
                    "methods and impls of `{name}` are written where it is declared; define a \
                     trait for them instead"
                ))
            } else if imp.trait_ref.is_none()
                && imp
                    .methods
                    .iter()
                    .any(|&f| tree.fns[f as usize].name == "new")
            {
                Some(format!(
                    "`{name}::new` is the refinement's own (`refine.new.1`): name this \
                     function otherwise"
                ))
            } else {
                None
            };
            if let Some(why) = why {
                push(&mut found, Diagnostic::error(Code::E0414, imp.range, why));
                continue;
            }
        }
        if let Some(tr) = &imp.trait_ref
            && tree.lang("Refined") == Some(tr.trait_)
            && imp.src != Src::Prelude
        {
            push(
                &mut found,
                Diagnostic::error(
                    Code::E0406,
                    imp.range,
                    "every refinement implements `Refined`, built in, and nothing else may",
                ),
            );
            continue;
        }
        // A handler's promise to keep nothing past a call is not checked: implementing it is
        // unsafe code (`alloc.handler.2`).
        if let Some(tr) = &imp.trait_ref
            && tree.lang("KeepsNothing") == Some(tr.trait_)
            && imp.src != Src::Prelude
            && !tree
                .mods
                .get(tree.mod_of(imp.module) as usize)
                .is_none_or(|m| m.unsafe_ok)
        {
            push(
                &mut found,
                Diagnostic::error(
                    Code::E0219,
                    imp.range,
                    "`KeepsNothing` promises, unchecked, that a handler keeps nothing it is given \
                     or allocates past a call, so it is implemented only in a mod whose manifest \
                     lists the `unsafe` capability: `capabilities = [\"unsafe\"]` under `[mod]`",
                ),
            );
        }
        // An allocator gives memory compiled code writes to: implementing one is unsafe code
        // (`alloc.trait.1`).
        if let Some(tr) = &imp.trait_ref
            && tree.lang("Alloc") == Some(tr.trait_)
            && imp.src != Src::Prelude
            && !tree
                .mods
                .get(tree.mod_of(imp.module) as usize)
                .is_none_or(|m| m.unsafe_ok)
        {
            push(
                &mut found,
                Diagnostic::error(
                    Code::E0219,
                    imp.range,
                    "an allocator gives memory the program writes to, so `Alloc` is implemented \
                     only in a mod whose manifest lists the `unsafe` capability: \
                     `capabilities = [\"unsafe\"]` under `[mod]`",
                ),
            );
        }
        let Some(tr) = &imp.trait_ref else {
            // Inherent impls: only for the file's own structs and enums.
            match imp.self_ty.adt() {
                Some(a) if tree.adts[a as usize].src == imp.src => {}
                // A refinement's, checked above.
                None if matches!(imp.self_ty, Ty::Refined(..)) => {}
                Some(_) | None if imp.self_ty == Ty::Error => {}
                // The prelude gives the built-in types their methods.
                None if imp.src == Src::Prelude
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
                _ => push(
                    &mut found,
                    Diagnostic::error(
                        Code::E0414,
                        imp.range,
                        format!(
                            "methods can be added only to a struct or enum defined here, not \
                             to `{}`; define a trait for them instead",
                            imp.self_ty
                        ),
                    ),
                ),
            }
            continue;
        };
        let tdef = &tree.traits[tr.trait_ as usize];
        // Associated types.
        for (k, (n, _)) in tdef.assoc.iter().enumerate() {
            if imp.assoc.get(k).is_none_or(Option::is_none) {
                push(
                    &mut found,
                    Diagnostic::error(
                        Code::E0407,
                        imp.range,
                        format!("the impl of `{tr}` must define the associated type `{n}`"),
                    ),
                );
            }
        }
        // Methods.
        let mut args = vec![imp.self_ty.clone()];
        args.extend(tr.args.iter().cloned());
        // Their bounds (`item.trait.assoc.bound.1`).
        let mut solver = Solver::new(tree, &imp.generics.preds);
        for (k, bs) in tdef.assoc_bounds.iter().enumerate() {
            let Some(Some(t)) = imp.assoc.get(k) else {
                continue;
            };
            let t = solver.deep(t);
            for b in bs {
                let btr = b.trait_ref.subst(&args).map(&mut |x| solver.deep(x));
                if !t.has_error() && solver.implements(&t, &btr) == Answer::No {
                    push(
                        &mut found,
                        Diagnostic::error(
                            Code::E0402,
                            imp.range,
                            format!(
                                "`{tr}` bounds its `{}` by `{btr}`, and `{t}` does not implement it",
                                tdef.assoc[k].0
                            ),
                        ),
                    );
                }
            }
        }
        for &tm in &tdef.methods {
            let tsig = &tree.fns[tm as usize];
            let Some(&im) = imp
                .methods
                .iter()
                .find(|&&m| tree.fns[m as usize].name == tsig.name)
            else {
                if !tsig.has_body && !tsig.intrinsic {
                    push(
                        &mut found,
                        Diagnostic::error(
                            Code::E0407,
                            imp.range,
                            format!("the impl of `{tr}` must define the method `{}`", tsig.name),
                        ),
                    );
                }
                continue;
            };
            let isig = &tree.fns[im as usize];
            if let Some(d) = signature_mismatch(tree, &args, tsig, isig) {
                found.push((isig.src, isig.origin, d));
            }
        }
        for &im in &imp.methods {
            let isig = &tree.fns[im as usize];
            if !tdef
                .methods
                .iter()
                .any(|&m| tree.fns[m as usize].name == isig.name)
            {
                found.push((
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
        // Supertraits.
        let mut solver = Solver::new(tree, &imp.generics.preds);
        for s in &tdef.supertraits {
            let s = s.subst(&args);
            if solver.implements(&imp.self_ty, &s) == Answer::No {
                push(
                    &mut found,
                    Diagnostic::error(
                        Code::E0402,
                        imp.range,
                        format!(
                            "`{}` must implement `{s}` to implement `{tr}`, and it does not",
                            imp.self_ty
                        ),
                    ),
                );
            }
        }
        // Destructors, and a linear struct's `abandon` (`lin.abandon.1`), which is one.
        if Some(tr.trait_) == drop || Some(tr.trait_) == abandon {
            let own = imp.self_ty.adt().is_some_and(|a| {
                let def = &tree.adts[a as usize];
                def.src == imp.src && imp.self_ty.args() == imp.generics.identity().as_slice()
            });
            if !own && imp.self_ty != Ty::Error {
                push(
                    &mut found,
                    Diagnostic::error(
                        Code::E0411,
                        imp.range,
                        "a destructor is written for a struct or enum defined here, for all \
                         its type arguments: `impl<T> Drop for Name<T>`",
                    ),
                );
            } else if !own_bounds(tree, imp) {
                push(
                    &mut found,
                    Diagnostic::error(
                        Code::E0411,
                        imp.range,
                        "a destructor has no bounds but its type's own: it runs for every value                          of the type",
                    ),
                );
            }
        }
    }
    found
}

/// Whether destructor `imp`'s bounds are only its type's own (`generic.bound.2`), so it runs
/// for every value of the type.
fn own_bounds(tree: &ItemTree, imp: &ImplDef) -> bool {
    let Some(a) = imp.self_ty.adt() else {
        return imp.generics.preds.is_empty();
    };
    let args = imp.self_ty.args();
    let own = &tree.adts[a as usize].generics.preds;
    imp.generics.preds.iter().all(|p| {
        own.iter()
            .any(|q| q.ty.subst(args) == p.ty && q.trait_ref.subst(args) == p.trait_ref)
    })
}

/// Two impls of the same trait that could apply to the same type (E0406), and inherent
/// methods defined twice for the same type (E0103).
pub(crate) fn overlap(tree: &ItemTree, from: &Counts) -> Vec<Found> {
    let mut found = Vec::new();
    for (j, later) in tree.impls.iter().enumerate().skip(from.impls) {
        for earlier in &tree.impls[..j] {
            let (a, b) = reported_last(earlier, later);
            if a.src == Src::Prelude && b.src == Src::Prelude {
                continue;
            }
            let same_trait = match (&a.trait_ref, &b.trait_ref) {
                (Some(x), Some(y)) => x.trait_ == y.trait_,
                (None, None) => true,
                _ => false,
            };
            if !same_trait || a.self_ty == Ty::Error || b.self_ty == Ty::Error {
                continue;
            }
            // Two structs or enums are never one type: most pairs, told apart before anything
            // is solved.
            if let (Ty::Adt(i, ..), Ty::Adt(j, ..)) = (&a.self_ty, &b.self_ty)
                && i != j
            {
                continue;
            }
            let mut s = Solver::new(tree, &[]);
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
                let bounds = a
                    .generics
                    .preds
                    .iter()
                    .map(|p| (p, &xa))
                    .chain(b.generics.preds.iter().map(|p| (p, &xb)));
                for (p, args) in bounds {
                    let ty = s.deep(&p.ty.subst(args));
                    let tr = p.trait_ref.subst(args).map(&mut |t| s.deep(t));
                    if let Answer::No = s.implements(&ty, &tr) {
                        overlaps = false;
                        break;
                    }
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
                        let name = &tree.fns[m as usize].name;
                        if let Some(&first) = a
                            .methods
                            .iter()
                            .find(|&&x| tree.fns[x as usize].name == *name)
                        {
                            found.push((
                                b.src,
                                b.origin,
                                shown(
                                    Diagnostic::error(
                                        Code::E0103,
                                        tree.fns[m as usize].name_range,
                                        format!(
                                            "`{}` already has a method called `{name}`",
                                            b.self_ty
                                        ),
                                    ),
                                    tree.fns[first as usize].name_range,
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
    args: &[Ty],
    tsig: &FnSig,
    isig: &FnSig,
) -> Option<Diagnostic> {
    let at = isig.name_range;
    let mismatch = |what: String| {
        Some(
            Diagnostic::error(
                Code::E0409,
                at,
                format!("`{}` does not match the trait: {what}", isig.name),
            )
            .with_label(tsig.name_range, "declared here"),
        )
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
            isig.generics.parent + k as u32,
            p.name.as_str().into(),
        ));
    }
    let mut solver = Solver::new(tree, &isig.generics.preds);
    let mut same = |a: &Ty, b: &Ty| {
        let a = solver.deep(&a.subst(&subst));
        let b = solver.deep(b);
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
                let name = tree.traits[tr.trait_ as usize].assoc[*k as usize].0.clone();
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
    let mut solver = Solver::new(tree, &isig.generics.preds);
    let allowed: Vec<Ty> = solver.deep(&tsig.fails.subst(&subst)).members();
    let allowed: Vec<Ty> = allowed.iter().map(|m| solver.deep(m)).collect();
    if let Some(extra) = isig
        .fails
        .members()
        .into_iter()
        .find(|m| !allowed.contains(&solver.deep(m)) && !m.has_error())
    {
        return mismatch(format!(
            "it can fail with `{extra}`, which the trait's does not declare"
        ));
    }
    None
}
