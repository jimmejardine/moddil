//! The instances of a program's generic code: each function, test and closure with the type
//! arguments a call reaches it with, from the code that is not generic (`refine.generic.1`).
//! What generic code holds that only an instance can decide, a literal of a refinement whose
//! arguments are type parameters, is checked once for each.

use std::collections::{HashSet, VecDeque};

use moddil_mir::{AggregateKind, Rvalue, Statement, Terminator, mir_for};
use moddil_sema::{Callee, Db, Item, Owner, Program, Ty};

use crate::dispatch::Dispatch;

/// The most instances walked: past it, a program's instances are not all checked.
pub(crate) const CAP: usize = 10_000;

/// Each item a call reaches, with the type arguments it is reached with: those of the
/// non-generic owners (no type arguments), and from them every function, method, trait default,
/// anonymous impl's method and closure their calls, closures and `dyn` conversions reach.
/// `None` if there are more than [`CAP`].
pub(crate) fn instances(db: &dyn Db, program: Program) -> Option<Vec<(Item, Vec<Ty>)>> {
    let items = moddil_sema::item_tree(db, program);
    let mut dispatch = Dispatch::new(items, Some((db, program)));
    let mut seen: HashSet<(Item, Vec<Ty>)> = HashSet::new();
    let mut queue: VecDeque<(Item, Vec<Ty>)> = VecDeque::new();
    let mut out = Vec::new();
    let mut push = |x: (Item, Vec<Ty>), q: &mut VecDeque<_>| {
        if seen.insert(x.clone()) {
            q.push_back(x);
        }
    };
    for owner in moddil_sema::reported_owners(db, program) {
        let item = owner.item(db);
        let generic = match item {
            Item::Fn(f) => !items.fns[f as usize].generics.params.is_empty(),
            Item::Test(_) => false,
            Item::Closure(..) => continue,
        };
        if !generic {
            push((item, Vec::new()), &mut queue);
        }
    }
    while let Some((item, targs)) = queue.pop_front() {
        if out.len() >= CAP {
            return None;
        }
        out.push((item, targs.clone()));
        let host = moddil_syntax::target::Target::host();
        let Some(body) = mir_for(db, Owner::new(db, program, item), host).as_ref() else {
            continue;
        };
        for block in &body.blocks {
            for s in &block.statements {
                let Statement::Assign(place, r) = s else {
                    continue;
                };
                match r {
                    // A const's value, for its instance (`comptime.static.1`).
                    Rvalue::StaticRef(callee) => {
                        if let Some(x) = reached(&mut dispatch, items, callee, &targs) {
                            push(x, &mut queue);
                        }
                    }
                    // A `const { }` block's, for this instance (`comptime.block.2`).
                    Rvalue::StaticBlock(b) => push((*b, targs.clone()), &mut queue),
                    // A closure made here runs with this instance's type arguments.
                    Rvalue::Aggregate(AggregateKind::Closure(t), _) => {
                        if let Ty::Closure(c) = dispatch.concrete(t, &targs) {
                            push(
                                (Item::closure(c.owner, c.expr), c.args.to_vec()),
                                &mut queue,
                            );
                        }
                    }
                    // A value made a `dyn`: each of its trait's methods may run for its type.
                    Rvalue::Unsize(_, from) if place.projection.is_empty() => {
                        let to = dispatch.concrete(&body.locals[place.local.index()].ty, &targs);
                        let from = dispatch.concrete(from, &targs);
                        let (Some(Ty::Dyn(tr, _)), Some(inner)) = (dyn_in(&to), pointee(&from))
                        else {
                            continue;
                        };
                        for &m in &items.traits[tr.trait_ as usize].methods {
                            let mut args = vec![inner.clone()];
                            args.extend(tr.args.iter().cloned());
                            let callee = Callee::Trait { func: m, args };
                            if let Some(x) = reached(&mut dispatch, items, &callee, &[]) {
                                push(x, &mut queue);
                            }
                        }
                    }
                    _ => {}
                }
            }
            if let Terminator::Call { callee, .. } = &block.terminator
                && let Some(x) = reached(&mut dispatch, items, callee, &targs)
            {
                push(x, &mut queue);
            }
        }
    }
    Some(out)
}

/// The item a call of `callee` in a frame with `targs` runs, if it has a body: an anonymous
/// impl's method is its closure.
fn reached(
    dispatch: &mut Dispatch<'_>,
    items: &moddil_sema::ItemTree,
    callee: &Callee,
    targs: &[Ty],
) -> Option<(Item, Vec<Ty>)> {
    let (f, args) = dispatch.target(callee, targs)?;
    if let Some(Ty::Anon(a)) = args.first() {
        let (_, t) = a.methods.iter().find(|(m, _)| *m == f)?;
        let Ty::Closure(c) = t else {
            return None;
        };
        return Some((Item::closure(c.owner, c.expr), c.args.to_vec()));
    }
    let sig = &items.fns[f as usize];
    (sig.has_body && !sig.intrinsic).then_some((Item::Fn(f), args))
}

/// The `dyn` type in a `&dyn Trait`, `Box<dyn Trait>`, `Rc<dyn Trait>` or `Weak<dyn Trait>`.
fn dyn_in(t: &Ty) -> Option<&Ty> {
    match t {
        Ty::Ref(_, inner) if matches!(**inner, Ty::Dyn(..)) => Some(inner),
        Ty::Adt(_, _, args) => args.first().filter(|a| matches!(a, Ty::Dyn(..))),
        _ => None,
    }
}

/// The type a borrow, `Box`, `Rc` or `Weak` converted to a `dyn` one holds.
fn pointee(t: &Ty) -> Option<Ty> {
    match t {
        Ty::Ref(_, inner) => Some((**inner).clone()),
        Ty::Adt(_, _, args) => args.first().cloned(),
        _ => None,
    }
}
