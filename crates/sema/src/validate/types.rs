//! Checks on the structs and enums: recursive types, `Copy` types and derived impls.

use super::Found;
use crate::items::LangTrait;
use crate::items::{COPY_CAP, Counts, ItemTree, Src};
use crate::traits::{Answer, Solver};
use crate::{AdtId, Code, Diagnostic, FileId, ParamId, Ty};
use moddil_cast::Fit;

/// Reports every struct or enum that contains itself without indirection (E0211), and makes
/// the fields of each an error so that later passes need not care.
pub(crate) fn recursive_types(tree: &mut ItemTree, from: &Counts) -> Vec<Found> {
    // A type holds what its fields hold by value: through other structs, enums, tuples and
    // arrays, with their type arguments in place. A `Box` or a `Vec` keeps its values on the
    // heap (its fields hold a `Buf`), which is the indirection (`type.box.1`).
    fn reaches(
        tree: &ItemTree,
        t: &Ty,
        target: AdtId,
        seen: &mut std::collections::HashSet<Ty>,
    ) -> bool {
        match t {
            Ty::Adt(i, ..) if *i == target => true,
            Ty::Adt(i, ..) => {
                if !seen.insert(t.clone()) {
                    return false;
                }
                let n = tree.adts[*i].variants.len().fit::<u32>();
                (0..n).any(|v| {
                    tree.field_types(t, v)
                        .iter()
                        .any(|f| reaches(tree, f, target, seen))
                })
            }
            Ty::Tuple(ts) => ts.iter().any(|x| reaches(tree, x, target, seen)),
            Ty::Array(e, _) | Ty::Quantity(e, _) => reaches(tree, e, target, seen),
            // A refinement is its base, held as the base is.
            Ty::Refined(..) => reaches(tree, &tree.base(t), target, seen),
            _ => false,
        }
    }
    let mut cyclic = Vec::new();
    for start in tree.adts.ids_from(from.adts) {
        let mut seen = std::collections::HashSet::new();
        let found = tree.adts[start]
            .variants
            .iter()
            .flat_map(|v| &v.fields)
            .any(|f| reaches(tree, &f.ty, start, &mut seen));
        if found {
            cyclic.push(start);
        }
    }
    let growing = growing_types(tree, from);
    let mut found = Vec::new();
    for start in tree.adts.ids_from(from.adts) {
        let (inside, grows) = (cyclic.contains(&start), growing.get(&start));
        if !inside && grows.is_none() {
            continue;
        }
        let a = &mut tree.adts[start];
        let message = match grows {
            _ if inside => format!(
                "`{}` contains itself, so it would have infinite size",
                a.name
            ),
            Some(with) => format!(
                "`{}` holds itself with type arguments that grow, `{with}`: each of its \
                 types would hold another, larger one, without end",
                a.name
            ),
            None => unreachable!("one of the two"),
        };
        let d = Diagnostic::error(Code::E0211, a.name_range, message);
        let src = a.src;
        for f in a.variants.iter_mut().flat_map(|v| &mut v.fields) {
            f.ty = Ty::Error;
        }
        found.push((src, d));
    }
    found.into_iter().map(|(src, d)| (src, None, d)).collect()
}

/// The structs and enums that hold themselves, however indirectly, with type arguments
/// that grow (`item.struct.recursive.2`: `struct S<T> { v: Vec<S<(T, T)>> }`), each with
/// the type it names that way. A type parameter of one is given to a parameter of another
/// wherever a field names that other; it is given grown where the argument is more than the
/// parameter alone. A type is one of these if a parameter of it comes back to itself
/// through a step that grows.
fn growing_types(tree: &ItemTree, from: &Counts) -> std::collections::HashMap<AdtId, String> {
    // Each step: from a type's parameter to another's, whether it grows, and the type named.
    type Node = (AdtId, ParamId);
    use std::cell::RefCell;
    let steps: RefCell<Vec<(Node, Node, bool, String)>> = RefCell::new(Vec::new());
    fn named(tree: &ItemTree, at: AdtId, t: &Ty, out: &RefCell<Vec<(Node, Node, bool, String)>>) {
        t.any(&|t: &Ty| {
            if let Ty::Refined(..) = t {
                named(tree, at, &tree.base(t), out);
            }
            let Ty::Adt(b, _, args) = t else { return false };
            for (j, arg) in args.iter().enumerate() {
                let params = RefCell::new(Vec::new());
                arg.any(&|x: &Ty| {
                    if let Ty::Param(i, _) = x {
                        params.borrow_mut().push(*i);
                    }
                    false
                });
                for i in params.into_inner() {
                    let grows = !matches!(arg, Ty::Param(k, _) if *k == i);
                    let step = ((at, i), (*b, ParamId::new(j)), grows, t.to_string());
                    out.borrow_mut().push(step);
                }
            }
            false
        });
    }
    for (a, def) in tree.adts.entries() {
        if def.generics.params.is_empty() {
            continue;
        }
        for f in def.variants.iter().flat_map(|v| &v.fields) {
            named(tree, a, &f.ty, &steps);
        }
    }
    let steps = steps.into_inner();
    // What each parameter reaches, and whether by a way that grows.
    let mut out = std::collections::HashMap::new();
    for (start, def) in tree.adts.iter().enumerate().skip(from.adts) {
        for p in 0..def.generics.params.len() {
            let root = (AdtId::new(start), ParamId::new(p));
            // Reached with no growing step yet, and with one.
            let mut seen: std::collections::HashSet<(Node, bool)> = Default::default();
            let mut work: Vec<(Node, bool, Option<String>)> = vec![(root, false, None)];
            while let Some((at, grown, first)) = work.pop() {
                for (f, to, grows, shown) in &steps {
                    if *f != at {
                        continue;
                    }
                    let grown = grown || *grows;
                    let first = first.clone().or_else(|| Some(shown.clone()));
                    if *to == root && grown {
                        out.entry(AdtId::new(start))
                            .or_insert(first.unwrap_or_default());
                        work.clear();
                        break;
                    }
                    if seen.insert((*to, grown)) {
                        work.push((*to, grown, first));
                    }
                }
            }
        }
    }
    out
}

/// Checks the structs and enums that are `Copy` (derived, or by a hand-written impl): every
/// field must be `Copy`, the type at most 64 bytes, and it may not have a destructor. A
/// type parameter counts as `Copy`, since the impl requires it to be.
/// The types the items' signatures, fields and impl headers name meet the bounds of the
/// structs and enums they name (`generic.bound.2`): E0402 where one does not, as the item's
/// own bounds give it.
pub(crate) fn bounded_types(tree: &ItemTree, from: &Counts) -> Vec<Found> {
    let mut found = Vec::new();
    if tree.adts.iter().all(|a| a.generics.preds.is_empty()) {
        return found;
    }
    let mut check = |src: Src, origin, preds: &[crate::items::Pred], ty: &Ty, range| {
        if !ty.any(&|t| matches!(t, Ty::Adt(..))) {
            return;
        }
        for (named, bound) in Solver::new(tree, preds).unmet_type_bounds(ty) {
            found.push((
                src,
                origin,
                Diagnostic::error(Code::E0402, range, format!("`{named}` needs `{bound}`")),
            ));
        }
    };
    for a in tree.adts.since(from.adts) {
        for f in a.variants.iter().flat_map(|v| &v.fields) {
            check(a.src, None, &a.generics.preds, &f.ty, f.range);
        }
    }
    for f in tree.fns.since(from.fns) {
        for p in &f.params {
            check(f.src, f.origin, &f.generics.preds, &p.ty, p.range);
        }
        let at = f.ret_range.unwrap_or(f.name_range);
        check(f.src, f.origin, &f.generics.preds, &f.ret, at);
    }
    for imp in tree.impls.since(from.impls) {
        check(
            imp.src,
            imp.origin,
            &imp.generics.preds,
            &imp.self_ty,
            imp.range,
        );
        if let Some(tr) = &imp.trait_ref {
            for t in tr.args.iter() {
                check(imp.src, imp.origin, &imp.generics.preds, t, imp.range);
            }
        }
    }
    found
}

/// An odd-width integer (`num.types.3`) as a field of a struct or enum that is not packed:
/// stored in the next standard width there, so more likely a typo for it (W0202).
pub(crate) fn odd_width_fields(tree: &ItemTree, from: &Counts) -> Vec<Found> {
    let mut found = Vec::new();
    for a in tree.adts.since(from.adts) {
        if !a.src.is_file() || a.packed {
            continue;
        }
        for f in a.variants.iter().flat_map(|v| &v.fields) {
            if let Ty::Num(n) = &f.ty
                && n.is_odd()
            {
                let store = n.storage().map_or("int", |s| s.name());
                found.push((
                    a.src,
                    None,
                    Diagnostic::warning(
                        Code::W0202,
                        f.range,
                        format!(
                            "`{}` is stored in a `{store}` here, as only a `#[repr(packed)]` \
                             struct packs it to its bits: write `{store}` if that was meant",
                            n.name()
                        ),
                    ),
                ));
            }
        }
    }
    found
}

/// The pointers of C functions' and exports' signatures through which C could leave a value
/// breaking its refinement's predicate or its struct's invariants, which nothing could ask
/// (`ffi.refine.2`: E0222).
pub(crate) fn c_pointers(tree: &ItemTree, from: &Counts) -> Vec<Found> {
    let mut found = Vec::new();
    for sig in tree.fns.since(from.fns) {
        let foreign = sig.is_c();
        if !foreign && sig.export.is_none() {
            continue;
        }
        // C gives a C function's result and an export's arguments, and takes the others.
        let params = sig.params.iter().map(|p| (&p.ty, p.range, !foreign));
        let ret = (&sig.ret, sig.ret_range.unwrap_or(sig.name_range), foreign);
        for (ty, range, gives) in params.chain([ret]) {
            if let Some(t) = tree.unasked_of_c(ty, gives) {
                let why = unasked_why(ty, &t);
                found.push((sig.src, None, Diagnostic::error(Code::E0222, range, why)));
            }
        }
    }
    found
}

/// Why `ty` is not in a signature C has, as C could leave the `t` behind a pointer of it
/// breaking what its type says ([`ItemTree::unasked_of_c`]).
pub(crate) fn unasked_why(ty: &Ty, t: &Ty) -> String {
    let what = match t {
        Ty::Refined(..) => "predicate",
        _ => "invariants",
    };
    format!(
        "C could leave a `{t}` that its {what} do{} not hold of behind a pointer of `{ty}`, where \
         nothing asks: give C a pointer to values of a type with none, and make the `{t}` of them",
        if what == "predicate" { "es" } else { "" }
    )
}

/// A `#[repr(packed)]` struct (`num.packed.1`): not generic, its fields integers, `bool`s and
/// packed structs, of at most 128 bits together (E0231).
pub(crate) fn packed_structs(tree: &ItemTree, from: &Counts) -> Vec<Found> {
    let mut found = Vec::new();
    for (k, a) in tree.adts.iter().enumerate().skip(from.adts) {
        if !a.packed {
            continue;
        }
        let mut bad = |range, why: String| {
            found.push((a.src, None, Diagnostic::error(Code::E0231, range, why)));
        };
        if !a.generics.params.is_empty() {
            bad(
                a.name_range,
                "a packed struct is not generic: its layout is its fields' widths".to_string(),
            );
            continue;
        }
        if tree.has_invariants(AdtId::new(k)) {
            bad(
                a.name_range,
                "a packed struct has no invariants: `from_bits` makes one of any bits".to_string(),
            );
        }
        let mut ok = true;
        for f in a.variants.iter().flat_map(|v| &v.fields) {
            if tree.packed_width(&f.ty).is_none() && f.ty != Ty::Error {
                ok = false;
                bad(
                    f.range,
                    format!(
                        "a packed struct holds integers, `bool`s and packed structs, not `{}`",
                        f.ty
                    ),
                );
            }
        }
        let ty = a.ty_with(AdtId::new(k), Vec::new());
        if let Some(w) = tree.packed_width(&ty)
            && ok
            && w > 128
        {
            bad(
                a.name_range,
                format!("a packed struct's fields are 128 bits at most together, not {w}"),
            );
        }
    }
    found
}

pub(crate) fn copy_types(tree: &ItemTree, from: &Counts) -> Vec<Found> {
    let Some(copy) = tree.lang(LangTrait::Copy) else {
        return Vec::new();
    };
    let mut found: Vec<Found> = Vec::new();
    for imp in tree.impls.since(from.impls) {
        if imp.trait_ref.as_ref().map(|t| t.trait_) != Some(copy) {
            continue;
        }
        let Some(a) = imp.self_ty.adt() else {
            continue;
        };
        let def = &tree.adts[a];
        // A derived impl is reported at the type's name, a hand-written one at the impl.
        let (src, at) = if imp.origin.is_some() {
            (def.src, def.name_range)
        } else {
            (imp.src, imp.range)
        };
        let mut solver = Solver::new(tree, &imp.generics.preds);
        let bad: Vec<String> = (0..def.variants.len().fit::<u32>())
            .flat_map(|v| {
                let types = tree.field_types(&imp.self_ty, v);
                tree.variant(a, v)
                    .fields
                    .iter()
                    .zip(types)
                    .collect::<Vec<_>>()
            })
            .filter(|(_, t)| !matches!(t, Ty::Param(..)) && !solver.is_copy(t))
            .map(|(f, t)| format!("`{}: {t}`", f.name))
            .collect();
        if !bad.is_empty() {
            found.push((
                src,
                None,
                Diagnostic::error(
                    Code::E0311,
                    at,
                    format!(
                        "`{}` cannot be `Copy`: the field {} is not `Copy`",
                        def.name,
                        bad.join(", ")
                    ),
                ),
            ));
            continue;
        }
        if tree.has_drop_impl(a) {
            found.push((
                src,
                None,
                Diagnostic::error(
                    Code::E0411,
                    at,
                    format!(
                        "`{}` has a destructor, so it cannot be `Copy`: a copy would run it \
                         twice",
                        def.name
                    ),
                ),
            ));
            continue;
        }
        let size = tree.size_of(&imp.self_ty).0;
        if size > COPY_CAP {
            found.push((
                src,
                None,
                Diagnostic::error(
                    Code::E0312,
                    at,
                    format!(
                        "`{}` is {size} bytes, over the {COPY_CAP}-byte cap for `Copy` types; \
                         copy it with `.clone()` instead",
                        def.name
                    ),
                ),
            ));
        }
    }
    found
}

/// A derive needs every field to implement the trait derived (E0402, at the attribute). A
/// type parameter's field counts, since the impl requires it to. `Clone` with `Copy` is
/// left to the `Copy` check.
pub(crate) fn derived_fields(tree: &ItemTree, from: &Counts) -> Vec<Diagnostic> {
    let mut found = Vec::new();
    for imp in tree.impls.since(from.impls) {
        let (Some(origin), Some(tr), Some(a)) = (imp.origin, &imp.trait_ref, imp.self_ty.adt())
        else {
            continue;
        };
        let def = &tree.adts[a];
        let is = |key: LangTrait| tree.lang(key) == Some(tr.trait_);
        // A struct's invariants are its own code, checked where they are written.
        if [
            LangTrait::Copy,
            LangTrait::Eq,
            LangTrait::Invariant,
            LangTrait::Packed,
        ]
        .into_iter()
        .any(is)
            || (is(LangTrait::Clone) && def.copy)
        {
            continue;
        }
        // A derive with a template asks of the fields only what the template's code does,
        // and that is checked where it is (`comptime.template.1`). The prelude's derives
        // (`attr.derive.1`) ask each field for the trait, and are checked here, at the derive.
        if tree.traits[tr.trait_].derive_by.is_some()
            && !crate::derive::DERIVABLE.iter().any(|&key| is(key))
        {
            continue;
        }
        // Nor does one a mod's `#[derive_for]` makes, whatever the trait
        // (`comptime.derive.for.1`): its methods are written in a file.
        if (imp.methods.first()).is_some_and(|&m| tree.fns[m].src.is_file()) {
            continue;
        }
        let mut solver = Solver::new(tree, &imp.generics.preds);
        let bad = (0..def.variants.len().fit::<u32>())
            .flat_map(|v| tree.field_types(&imp.self_ty, v))
            .find(|t| !matches!(t, Ty::Param(..)) && solver.implements(t, tr) == Answer::No);
        if let Some(t) = bad {
            found.push(
                Diagnostic::error(
                    Code::E0402,
                    origin.range,
                    format!(
                        "`{}` cannot derive `{tr}`: its field of type `{t}` does not implement it",
                        def.name
                    ),
                )
                .in_file(def.src.file().unwrap_or(FileId::new(0))),
            );
        }
    }
    found
}

/// The const parameters of a struct's or enum's type (`generic.const.5`) whose fields are not
/// all of types such a parameter may have (I0001, for now): its values are worked out when
/// compiling and compared, so they are made of integers, `bool`s, `char`s and strings.
pub(crate) fn const_params(tree: &ItemTree) -> Vec<Found> {
    let mut found = Vec::new();
    let mut done = std::collections::HashSet::new();
    let generics = tree
        .adts
        .iter()
        .map(|a| (a.src, &a.generics))
        .chain(tree.fns.iter().map(|f| (f.src, &f.generics)))
        .chain(tree.impls.iter().map(|i| (i.src, &i.generics)))
        .chain(tree.traits.iter().map(|t| (t.src, &t.generics)));
    for (src, g) in generics {
        for p in &g.params {
            let Some(t @ Ty::Adt(..)) = &p.const_ty else {
                continue;
            };
            if !src.is_file() || !done.insert((src, p.range)) {
                continue;
            }
            if let Err(why) = crate::constvalue::valued(tree, t, &mut Vec::new()) {
                found.push((
                    src,
                    None,
                    Diagnostic::error(
                        Code::I0001,
                        p.range,
                        format!("a const parameter of type `{t}` is not supported yet: {why}"),
                    ),
                ));
            }
        }
    }
    found
}
