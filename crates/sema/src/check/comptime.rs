//! Compile-time code (`comptime.md`: Evaluation model): a const item's initialiser, a `const fn`'s
//! body and a `const { }` block call only `const fn`s (or the prelude's functions), and have no
//! effect and no error.

use crate::hir::ExprKind;
use crate::items::Lang;
use crate::{Callee, Code, Db, Diagnostic, Item, Program, Ty};

/// The contracts of `owner`'s body are pure: no assignment, and no call of a function with an
/// effect or an error (E1102); and `old(e)` is of a `Clone` value (E1103), kept as a copy or a
/// clone.
///
/// With `whole` (what it is), all of the body is checked: a struct's invariants (its
/// `__holds`, `contract.invariant.1`), or part of a trait's method's contracts (one of its
/// hidden functions, `contract.trait.1`).
fn contracts(
    db: &dyn Db,
    program: Program,
    owner: crate::Owner<'_>,
    whole: Option<&str>,
) -> Vec<Diagnostic> {
    let items = crate::item_tree(db, program);
    let fx = crate::effects(db, program);
    let body = &crate::body(db, owner).body;
    let what = whole.unwrap_or("a contract");
    let roots: Vec<_> = if whole.is_some() {
        body.root.iter().map(|&e| body.exprs[e].range).collect()
    } else {
        body.requires
            .iter()
            .chain(&body.ensures)
            .chain(body.olds.iter().map(|(_, e)| e))
            .map(|&e| body.exprs[e].range)
            .collect()
    };
    if roots.is_empty() {
        return Vec::new();
    }
    let types = crate::infer(db, owner);
    let mut ds = Vec::new();
    let within =
        |at: moddil_syntax::TextRange| roots.iter().any(|r| r.start <= at.start && at.end <= r.end);
    // The local of the function's own (a parameter, not one a clause declares) that the place
    // `e` is of or is reached through, by its name.
    let outer = |mut e: crate::hir::ExprId| loop {
        match &body.exprs[e].kind {
            ExprKind::Local(l) => {
                let local = &body.locals[*l];
                break (!within(local.range)).then(|| local.name.clone());
            }
            ExprKind::Field { base, .. } | ExprKind::Index { base, .. } => e = *base,
            ExprKind::Deref(x) | ExprKind::Ref { expr: x, .. } => e = *x,
            _ => break None,
        }
    };
    for (e, x) in body.exprs.iter() {
        let at = x.range;
        if !within(at) {
            continue;
        }
        // What a call is given for each parameter of its callee, `self` first.
        let given: Vec<crate::hir::ExprId> = match &x.kind {
            ExprKind::MethodCall { receiver, args, .. } => [*receiver]
                .into_iter()
                .chain(args.iter().copied())
                .collect(),
            ExprKind::Call { args, .. } => args.clone(),
            _ => Vec::new(),
        };
        // A borrow by `&mut` of what outlives the clause lets what is called change it: a
        // contract a build leaves out would then change what the program does.
        let lent = |func: u32| {
            let sig = &items.fns[func as usize];
            (given.iter().zip(&sig.params))
                .filter(|(_, p)| matches!(p.ty, Ty::Ref(true, _)))
                .filter(|(a, _)| !matches!(body.exprs[**a].kind, ExprKind::Ref { .. }))
                .find_map(|(a, _)| outer(*a))
                .map(|name| {
                    format!(
                        "{what} changes nothing, so it cannot give `{}` a `&mut` borrow of \
                         `{name}`",
                        sig.name
                    )
                })
        };
        let called = match types.callee(e) {
            Some(Callee::Fn { func, .. } | Callee::Trait { func, .. }) => lent(*func),
            None => None,
        };
        let impure = match &x.kind {
            ExprKind::Assign { .. } => Some(format!("{what} changes nothing")),
            ExprKind::Ref {
                mutable: true,
                expr,
            } => outer(*expr).map(|name| {
                format!("{what} changes nothing, so it cannot borrow `{name}` by `&mut`")
            }),
            _ if called.is_some() => called,
            _ => match types.callee(e) {
                Some(Callee::Fn { func, .. }) => {
                    let f = fx.fns.get(*func as usize);
                    f.filter(|f| !f.needs.is_empty() || f.fails != Ty::Never)
                        .map(|_| {
                            format!(
                                "{what} has no effect and no error, so it cannot call `{}`",
                                items.fns[*func as usize].name
                            )
                        })
                }
                _ => None,
            },
        };
        if let Some(why) = impure {
            ds.push(Diagnostic::error(Code::E1102, at, why));
        }
    }
    let mut solver = crate::traits::Solver::new(items, &[]);
    let clone = items.lang_ref(Lang::Clone);
    for &(local, e) in &body.olds {
        let t = types.local(local);
        let cloned = clone
            .as_ref()
            .is_some_and(|c| matches!(solver.implements(&t, c), crate::traits::Answer::Yes(_)));
        if !t.has_error() && !t.has_param() && !solver.is_copy(&t) && !cloned {
            ds.push(Diagnostic::error(
                Code::E1103,
                body.exprs[e].range,
                format!(
                    "`old` keeps the value on entry, a copy or a clone, so it is `Clone`; `{t}` \
                     is not"
                ),
            ));
        }
    }
    ds
}

/// The diagnostics of the compile-time code of `program`'s files (E1001, E1002).
pub(crate) fn diagnostics(db: &dyn Db, program: Program) -> Vec<Diagnostic> {
    let items = crate::item_tree(db, program);
    let fx = crate::effects(db, program);
    let mut out = Vec::new();
    // Not the bodies of the mods the program trusts: a check before found theirs sound.
    let reported: Option<std::collections::HashSet<_>> = (!program.trusted(db).is_empty())
        .then(|| crate::reported_owners(db, program).into_iter().collect());
    for owner in crate::owners(db, program) {
        if reported.as_ref().is_some_and(|r| !r.contains(&owner)) {
            continue;
        }
        let item = owner.item(db);
        let whole = match item {
            Item::Fn(i) => {
                let sig = &items.fns[i as usize];
                // A struct's invariants, derived into its `__Invariant` impl's `__holds`.
                if let crate::items::Container::Impl(k) = sig.container
                    && items.impls[k as usize]
                        .trait_ref
                        .as_ref()
                        .is_some_and(|t| items.lang(Lang::Invariant) == Some(t.trait_))
                {
                    out.extend(crate::in_file(
                        items,
                        item,
                        &contracts(db, program, owner, Some("an invariant")),
                    ));
                    continue;
                }
                if !sig.src.is_file() {
                    continue;
                }
                sig.is_const
            }
            _ => false,
        };
        let lowered = crate::body(db, owner);
        let body = &lowered.body;
        // A trait's method's `requires` and olds, the whole of their hidden functions' bodies
        // (`contract.trait.1`).
        let whole_contract = match item {
            Item::Fn(i) => matches!(
                items.fns[i as usize].contract(),
                Some((
                    _,
                    crate::items::ContractPart::Requires | crate::items::ContractPart::Olds
                ))
            ),
            _ => false,
        };
        out.extend(crate::in_file(
            items,
            item,
            &contracts(db, program, owner, whole_contract.then_some("a contract")),
        ));
        // The ranges of the `const { }` blocks in the body.
        let blocks: Vec<_> = body
            .exprs
            .iter()
            .filter(|(_, x)| matches!(x.kind, ExprKind::ConstBlock(_)))
            .map(|(_, x)| x.range)
            .collect();
        if !whole && blocks.is_empty() {
            continue;
        }
        let types = crate::infer(db, owner);
        // The functions named where a function pointer is wanted: each is a closure passing
        // its call on, whose address, not its call, is the value (`type.fnptr.1`).
        let pointers: std::collections::HashSet<_> = body
            .exprs
            .iter()
            .filter(|(c, _)| types.fn_ptr(*c).is_some())
            .flat_map(|(c, x)| {
                let mut out = vec![c];
                if let ExprKind::Closure { body: b, .. } = &x.kind {
                    out.push(*b);
                    if let ExprKind::Pass(call) = body.exprs[*b].kind {
                        out.push(call);
                    }
                }
                out
            })
            .collect();
        let mut ds = Vec::new();
        for (e, x) in body.exprs.iter() {
            let at = x.range;
            if !whole
                && !blocks
                    .iter()
                    .any(|b| b.start <= at.start && at.end <= b.end)
            {
                continue;
            }
            let Some(Callee::Fn { func, .. }) = types.callee(e) else {
                continue;
            };
            // Named as a function pointer, not called: its address is data (`comptime.static.2`).
            if pointers.contains(&e) {
                continue;
            }
            let f = &items.fns[*func as usize];
            if f.src.is_file() && !f.is_const {
                ds.push(Diagnostic::error(
                    Code::E1001,
                    at,
                    format!(
                        "`{}` is not a `const fn`, so compile-time code cannot call it",
                        f.name
                    ),
                ));
            }
        }
        if whole
            && let Item::Fn(i) = item
            && let Some(effects) = fx.fns.get(i as usize)
            && !effects.needs.is_empty()
        {
            let sig = &items.fns[i as usize];
            ds.push(Diagnostic::error(
                Code::E1002,
                sig.name_range,
                format!(
                    "`{}` runs when compiling, so it can have no effect (an error it fails with \
                     there is a compile error)",
                    sig.name
                ),
            ));
        }
        out.extend(crate::in_file(items, item, &ds));
    }
    out
}
