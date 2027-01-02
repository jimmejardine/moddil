#![doc = include_str!("../README.md")]

use moddil_sema::{Db, Diagnostic, Item, Owner, Program, Severity};

mod borrowck;
mod lengths;
mod linear;
mod sized;

pub use borrowck::borrowck;

/// Every diagnostic for `program`: the front end's, then, if it found no errors, the ownership
/// and borrow errors of each function and test.
#[salsa::tracked(returns(ref))]
pub fn diagnostics(db: &dyn Db, program: Program) -> Vec<Diagnostic> {
    let mut out = moddil_sema::diagnostics(db, program).clone();
    if !moddil_sema::has_errors(db, program) {
        let items = moddil_sema::item_tree(db, program);
        for owner in moddil_sema::reported_owners(db, program) {
            out.extend(moddil_sema::in_file(
                items,
                owner.item(db),
                borrowck(db, owner),
            ));
            // The calls that give a type without a size where it is used by value
            // (`generic.dyn.1`).
            out.extend(moddil_sema::in_file(
                items,
                owner.item(db),
                sized::dyn_args(db, owner),
            ));
            // The calls that give lengths for which a type has none (`generic.const.3`).
            out.extend(moddil_sema::in_file(
                items,
                owner.item(db),
                lengths::bad_lengths(db, owner),
            ));
            // The linear values it may drop without consuming them (`lin.consume.1`), and those
            // it gives code that may drop them (`lin.generic.1`).
            out.extend(moddil_sema::in_file(
                items,
                owner.item(db),
                linear::unconsumed(db, owner),
            ));
            out.extend(moddil_sema::in_file(
                items,
                owner.item(db),
                linear::generic_drops(db, owner),
            ));
            // The checks that cannot pass (`contract.certain.1`).
            out.extend(moddil_sema::in_file(
                items,
                owner.item(db),
                moddil_mir::certain_checks(db, owner),
            ));
            // Its closures' bodies too.
            let hir = &moddil_sema::body(db, owner).body;
            for (e, x) in hir.exprs.iter() {
                if let moddil_sema::hir::ExprKind::Closure { .. } = x.kind {
                    let item = Item::closure(owner.item(db), e.into_raw().into_u32());
                    let closure = Owner::new(db, program, item);
                    out.extend(moddil_sema::in_file(items, item, borrowck(db, closure)));
                    out.extend(moddil_sema::in_file(
                        items,
                        item,
                        linear::unconsumed(db, closure),
                    ));
                    out.extend(moddil_sema::in_file(
                        items,
                        item,
                        linear::generic_drops(db, closure),
                    ));
                }
            }
        }
        moddil_sema::settle(&mut out);
    }
    out
}

/// Whether `program` has any errors, including ownership and borrow errors.
pub fn has_errors(db: &dyn Db, program: Program) -> bool {
    diagnostics(db, program)
        .iter()
        .any(|d| d.severity == Severity::Error)
}

/// For tests: the program of one file, `t.moddil`, of `text`, which checks: the front end and
/// the ownership and borrow checks find nothing wrong with it. It panics with the diagnostics
/// otherwise.
pub fn checked(db: &dyn Db, text: &str) -> Program {
    Program::checked(db, text, diagnostics)
}

#[cfg(test)]
mod tests;
