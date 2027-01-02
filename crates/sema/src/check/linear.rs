//! What a linear type cannot be (`lin.forbid.1`): `Copy` or `Clone`, which would make a second
//! value to consume, or `Drop`, whose destructor would end it without consuming it (E0319). Its
//! coercion to `dyn` is checked where coercions are, and a refinement of one where the bases of
//! refinements are (`collect/mod.rs`).

use crate::items::LangTrait;
use crate::items::Src;
use crate::{AdtId, Code, Db, Diagnostic, Program, Solver};

/// E0319 for each impl of `Copy`, `Clone` or `Drop` for a linear type, at the impl or at the
/// `derive` that made it.
pub(crate) fn diagnostics(db: &dyn Db, program: Program) -> Vec<Diagnostic> {
    let items = crate::item_tree(db, program);
    let abandon = items.lang(LangTrait::Abandon);
    if !items.adts.iter().any(|a| a.linear)
        && !items
            .impls
            .iter()
            .any(|i| abandon.is_some() && i.trait_ref.as_ref().map(|t| t.trait_) == abandon)
    {
        return Vec::new();
    }
    let mut solver = Solver::new(items, &[]);
    let mut out = Vec::new();
    // Each `linear struct` has an `abandon`, and nothing else does (`lin.abandon.1`).
    for (a, def) in items.adts.iter().enumerate() {
        let Src::File(f) = def.src else {
            continue;
        };
        let has = items.impls.iter().any(|i| {
            i.trait_ref.as_ref().map(|t| t.trait_) == abandon
                && i.self_ty.adt() == Some(AdtId::new(a))
        });
        if def.linear && !has {
            out.push(
                Diagnostic::error(
                    Code::E0321,
                    def.name_range,
                    format!(
                        "`{}` is linear, so it needs an `abandon`, which a trap's cleanup runs \
                         where it is left unconsumed: `impl Abandon for {} {{ fn abandon(self) \
                         {{ … }} }}`",
                        def.name, def.name
                    ),
                )
                .in_file(f),
            );
        }
    }
    for imp in &items.impls {
        let is_abandon = imp.trait_ref.as_ref().map(|t| t.trait_) == abandon;
        let linear = imp.self_ty.adt().is_some_and(|a| items.adts[a].linear);
        if let (true, false, Src::File(f)) = (is_abandon && abandon.is_some(), linear, imp.src) {
            out.push(
                Diagnostic::error(
                    Code::E0321,
                    imp.range,
                    format!(
                        "only a `linear struct` has an `abandon`: `{}` is dropped as any value is",
                        imp.self_ty
                    ),
                )
                .in_file(f),
            );
        }
    }
    for imp in &items.impls {
        let Some(tr) = &imp.trait_ref else {
            continue;
        };
        let Some(key) = [LangTrait::Copy, LangTrait::Clone, LangTrait::Drop]
            .into_iter()
            .find(|&k| items.lang(k) == Some(tr.trait_))
        else {
            continue;
        };
        if !solver.is_linear(&imp.self_ty) {
            continue;
        }
        let (file, range) = match (imp.src, imp.origin) {
            (Src::File(f), _) => (f, imp.range),
            (_, Some(at)) => (at.file, at.range),
            _ => continue,
        };
        let name = key.name();
        let why = if key == LangTrait::Drop {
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
