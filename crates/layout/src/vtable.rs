//! A vtable's order: what a `dyn` borrow's second word points to, whichever backend wrote it.
//!
//! The vtable of a type for a trait is words: a header of [`HEADER`] (the type's number among
//! the types `dyn` borrows point to, its drop glue, its size and its alignment), then each
//! method's address in the order of [`methods`] (null for one a `dyn` borrow cannot call), then
//! the address of the type's vtable for each supertrait, in the order of [`supertraits`].

use std::collections::HashSet;

use moddil_sema::{ItemTree, TraitRef, Ty};

/// How many words a vtable starts with before its methods.
pub const HEADER: usize = 4;

/// The methods of `tr` and its supertraits, in vtable order, each with the trait (with `Self`
/// as `self_ty`) it is declared in: each supertrait's first, depth first, then the trait's own.
/// So the vtable of a trait starts with the methods of its first supertrait; its supertraits'
/// own vtables follow the methods ([`supertraits`]).
#[must_use]
pub fn methods(items: &ItemTree, self_ty: &Ty, tr: &TraitRef) -> Vec<(u32, TraitRef)> {
    let mut out = Vec::new();
    methods_into(items, self_ty, tr, &mut out, &mut HashSet::new());
    out
}

fn methods_into(
    items: &ItemTree,
    self_ty: &Ty,
    tr: &TraitRef,
    out: &mut Vec<(u32, TraitRef)>,
    seen: &mut HashSet<u32>,
) {
    if !seen.insert(tr.trait_) {
        return;
    }
    let def = &items.traits[tr.trait_ as usize];
    let mut args = vec![self_ty.clone()];
    args.extend(tr.args.iter().cloned());
    for sup in &def.supertraits {
        methods_into(items, self_ty, &sup.subst(&args), out, seen);
    }
    for &m in &def.methods {
        out.push((m, tr.clone()));
    }
}

/// The supertraits of `tr`, every level, in the order [`methods`] meets them (with `Self` as
/// `self_ty`): after a vtable's methods, a word for each is the address of the type's vtable
/// for that supertrait, which a `dyn` borrow of `tr` becomes when it is used as one of that
/// supertrait (`type.dyn.coerce.1`).
#[must_use]
pub fn supertraits(items: &ItemTree, self_ty: &Ty, tr: &TraitRef) -> Vec<TraitRef> {
    fn walk(
        items: &ItemTree,
        self_ty: &Ty,
        tr: &TraitRef,
        out: &mut Vec<TraitRef>,
        seen: &mut HashSet<u32>,
    ) {
        if !seen.insert(tr.trait_) {
            return;
        }
        let mut args = vec![self_ty.clone()];
        args.extend(tr.args.iter().cloned());
        for sup in &items.traits[tr.trait_ as usize].supertraits {
            let sup = sup.subst(&args);
            walk(items, self_ty, &sup, out, seen);
            if !out.contains(&sup) {
                out.push(sup);
            }
        }
    }
    let mut out = Vec::new();
    walk(items, self_ty, tr, &mut out, &mut HashSet::new());
    out
}
