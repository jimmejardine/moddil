//! What a linear type cannot be (`lin.forbid.1`): `Copy` or `Clone`, which would make a second
//! value to consume, or `Drop`, whose destructor would end it without consuming it (E0319). Its
//! coercion to `dyn` is checked where coercions are.

use crate::items::Src;
use crate::{Code, Db, Diagnostic, Program, Solver};

/// E0319 for each impl of `Copy`, `Clone` or `Drop` for a linear type, at the impl or at the
/// `derive` that made it.
pub(crate) fn diagnostics(db: &dyn Db, program: Program) -> Vec<Diagnostic> {
    let items = crate::item_tree(db, program);
    if !items.adts.iter().any(|a| a.linear) {
        return Vec::new();
    }
    let mut solver = Solver::new(items, &[]);
    let mut out = Vec::new();
    for imp in &items.impls {
        let Some(tr) = &imp.trait_ref else {
            continue;
        };
        let Some(name) = ["Copy", "Clone", "Drop"]
            .into_iter()
            .find(|n| items.lang(n) == Some(tr.trait_))
        else {
            continue;
        };
        if !solver.is_linear(&imp.self_ty) {
            continue;
        }
        let (file, range) = match (imp.src, imp.origin) {
            (Src::File(f), _) => (f, imp.range),
            (_, Some(at)) => match imp.self_ty.adt().map(|a| items.adts[a as usize].src) {
                Some(Src::File(f)) => (f, at),
                _ => continue,
            },
            _ => continue,
        };
        let why = if name == "Drop" {
            "its values are consumed by its own operations, never dropped; what runs when a \
             trap abandons one is its `abandon`"
        } else {
            "a second value would be a second duty to consume it"
        };
        out.push(
            Diagnostic::error(
                Code::E0319,
                range,
                format!(
                    "`{}` is linear, so it cannot be `{name}`: {why}",
                    imp.self_ty
                ),
            )
            .in_file(file),
        );
    }
    out
}
