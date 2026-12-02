//! Which C function a program reaches, if any (`ffi.native.1`): C runs only in native code and on
//! the MIR interpreter, so a program run as WebAssembly must not call one. Found from its entry
//! points (`main`, the root mod's tests and exports) through what their MIR calls: functions,
//! each impl's method a trait's call may run, function pointers, closures, `const` blocks, and the destructors of
//! the values its bodies hold. A C function that is declared but never reached does not stop it.

use std::collections::HashSet;

use moddil_sema::{Callee, Db, Item, ItemTree, Owner, Program, Ty};

use moddil_syntax::target::Target;

use crate::{AggregateKind, Rvalue, Statement, Terminator, mir_for};

/// The name of a C function `program`, compiled for `target`, may call from its entry points, if
/// there is one.
pub fn reaches_c(db: &dyn Db, program: Program, target: Target) -> Option<String> {
    let items = moddil_sema::item_tree(db, program);
    reached_c(db, program, target)
        .first()
        .map(|&f| items.fns[f as usize].name.clone())
}

/// Every C function `program`, compiled for `target`, may call from its entry points, in the
/// order found: only the `if const` branches for `target` count (`comptime.target.1`).
pub fn reached_c(db: &dyn Db, program: Program, target: Target) -> Vec<u32> {
    let items = moddil_sema::item_tree(db, program);
    let mut found = Vec::new();
    if !items.fns.iter().any(|f| f.foreign) {
        return found;
    }
    let root = |module: u32| items.mod_of(module) == 0;
    let mut todo: Vec<Item> = Vec::new();
    if let Some(m) = items.main_fn() {
        todo.push(Item::Fn(m));
    }
    for (t, test) in items.tests.iter().enumerate() {
        if root(test.module) {
            todo.push(Item::Test(t as u32));
        }
    }
    for (f, sig) in items.fns.iter().enumerate() {
        if (sig.export || sig.py_export) && root(sig.module) {
            todo.push(Item::Fn(f as u32));
        }
    }
    let mut seen: HashSet<Item> = HashSet::new();
    let mut held: HashSet<u32> = HashSet::new();
    while let Some(item) = todo.pop() {
        if !seen.insert(item) {
            continue;
        }
        if let Item::Fn(f) = item {
            let sig = &items.fns[f as usize];
            if sig.foreign {
                found.push(f);
                continue;
            }
            if !sig.has_body {
                continue;
            }
        }
        let owner = Owner::new(db, program, item);
        let Some(body) = mir_for(db, owner, target).as_ref() else {
            continue;
        };
        for block in &body.blocks {
            for st in &block.statements {
                if let Statement::Assign(_, r) = st {
                    match r {
                        Rvalue::FnPtr(f) => todo.push(Item::Fn(*f)),
                        Rvalue::StaticRef(c) => calls(items, c, &mut todo),
                        Rvalue::StaticBlock(b) => todo.push(*b),
                        Rvalue::Aggregate(AggregateKind::Closure(Ty::Closure(c)), _) => {
                            todo.push(Item::closure(c.owner, c.expr));
                        }
                        _ => {}
                    }
                }
            }
            if let Terminator::Call { callee, .. } = &block.terminator {
                calls(items, callee, &mut todo);
            }
        }
        // The destructors of what its live code drops.
        for block in &body.blocks {
            if let Terminator::Drop { place, .. } = &block.terminator {
                adts(&body.place_ty(items, place), &mut |a| {
                    if held.insert(a) {
                        for f in destructors(items, a) {
                            todo.push(Item::Fn(f));
                        }
                    }
                });
            }
        }
    }
    found
}

/// What call `callee` may run: the function, or for a trait's method, its default body and each
/// impl's.
fn calls(items: &ItemTree, callee: &Callee, todo: &mut Vec<Item>) {
    let f = callee.func();
    todo.push(Item::Fn(f));
    if let Callee::Trait { func, .. } = callee {
        let Some(t) = items.trait_of(*func) else {
            return;
        };
        let name = &items.fns[*func as usize].name;
        for imp in &items.impls {
            if imp.trait_ref.as_ref().map(|r| r.trait_) == Some(t) {
                for &m in &imp.methods {
                    if &items.fns[m as usize].name == name {
                        todo.push(Item::Fn(m));
                    }
                }
            }
        }
    }
}

/// The methods dropping a value of struct or enum `a` runs: its destructor's, or its `abandon`.
fn destructors(items: &ItemTree, a: u32) -> Vec<u32> {
    let Some(tr) = items.destructor_trait(a) else {
        return Vec::new();
    };
    items
        .impls
        .iter()
        .filter(|i| {
            i.trait_ref.as_ref().map(|r| r.trait_) == Some(tr.trait_) && i.self_ty.adt() == Some(a)
        })
        .flat_map(|i| i.methods.iter().copied())
        .collect()
}

/// Each struct or enum named in `t`.
fn adts(t: &Ty, f: &mut dyn FnMut(u32)) {
    if let Ty::Adt(a, ..) = t {
        f(*a);
    }
    let _ = t.map(&mut |x| {
        adts(x, f);
        x.clone()
    });
}
