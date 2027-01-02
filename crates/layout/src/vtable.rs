//! A vtable's order: what a `dyn` borrow's second word points to, whichever backend wrote it.
//!
//! The vtable of a type for a trait is words: a header of [`HEADER`] (the type's number among
//! the types `dyn` borrows point to, [`TYPE`]; its drop glue, [`DROP`]; its size, [`SIZE`]; its
//! alignment, [`ALIGN`]; and what a task runs on a value of it that it is moved, [`MOVED`]),
//! then each method's address in the order of [`methods`] (null for
//! one a `dyn` borrow cannot call; [`method`]), then the address of the type's vtable for each
//! supertrait, in the order of [`supertraits`] ([`supertrait`]).

use std::collections::HashSet;

use moddil_sema::{FnId, ItemTree, TraitId, TraitRef, Ty};

/// The header's first word: the type's number among the types `dyn` borrows point to.
pub const TYPE: usize = 0;
/// The header's word for the address of the type's drop glue.
pub const DROP: usize = 1;
/// The header's word for the type's size, in bytes.
pub const SIZE: usize = 2;
/// The header's word for the type's alignment, in bytes.
pub const ALIGN: usize = 3;
/// The header's word for the address of the type's rebias glue, which a task runs on a value
/// it is moved (`rc.task.2`): null for a type that owns no `Rc` and no channel's end.
pub const MOVED: usize = 4;
/// How many words a vtable starts with before its methods.
pub const HEADER: usize = 5;

/// The word of the `k`th method ([`methods`]).
#[must_use]
pub fn method(k: usize) -> usize {
    HEADER + k
}

/// The word of the `k`th supertrait's vtable ([`supertraits`]), in a vtable of `methods`
/// methods.
#[must_use]
pub fn supertrait(methods: usize, k: usize) -> usize {
    HEADER + methods + k
}

/// How many words the vtable of a trait with `methods` methods and `supertraits` supertraits
/// is.
#[must_use]
pub fn words(methods: usize, supertraits: usize) -> usize {
    HEADER + methods + supertraits
}

/// The methods of `tr` and its supertraits, in vtable order, each with the trait (with `Self`
/// as `self_ty`) it is declared in: each supertrait's first, depth first, then the trait's own.
/// So the vtable of a trait starts with the methods of its first supertrait; its supertraits'
/// own vtables follow the methods ([`supertraits`]).
#[must_use]
pub fn methods(items: &ItemTree, self_ty: &Ty, tr: &TraitRef) -> Vec<(FnId, TraitRef)> {
    let mut out = Vec::new();
    methods_into(items, self_ty, tr, &mut out, &mut HashSet::new());
    out
}

fn methods_into(
    items: &ItemTree,
    self_ty: &Ty,
    tr: &TraitRef,
    out: &mut Vec<(FnId, TraitRef)>,
    seen: &mut HashSet<TraitId>,
) {
    if !seen.insert(tr.trait_) {
        return;
    }
    let def = &items.traits[tr.trait_];
    let mut args = vec![self_ty.clone()];
    args.extend(tr.args.iter().cloned());
    for sup in &def.supertraits {
        methods_into(items, self_ty, &sup.trait_ref.subst(&args), out, seen);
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
        seen: &mut HashSet<TraitId>,
    ) {
        if !seen.insert(tr.trait_) {
            return;
        }
        let mut args = vec![self_ty.clone()];
        args.extend(tr.args.iter().cloned());
        for sup in &items.traits[tr.trait_].supertraits {
            let sup = sup.trait_ref.subst(&args);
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
