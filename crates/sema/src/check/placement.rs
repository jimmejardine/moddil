//! Placement (`dist.placement.1`): a component's code uses only the effects its placement may.
//! A trait or struct that `#[placement(…)]` restricts is an effect of those placements only, so
//! a function of a component of another placement that needs it, itself or through what it
//! calls, is an error (E0707).

use crate::items::{ItemTree, Placement};
use crate::{Code, Db, Diagnostic, Item, Program, Ty};

/// The placement of module `m`: its own component's, or that of the nearest module it is inside
/// that is a component (`dist.component.1`).
pub(crate) fn component_of(items: &ItemTree, m: u32) -> Option<(u32, Placement)> {
    let module = items.modules.get(m as usize)?;
    items
        .modules
        .iter()
        .enumerate()
        .filter(|(_, c)| {
            c.mod_ == module.mod_ && c.component.is_some() && module.path.starts_with(&c.path)
        })
        .max_by_key(|(_, c)| c.path.len())
        .and_then(|(i, c)| c.component.map(|p| (i as u32, p)))
}

/// The placements effect `need` may be used in, if it says (`#[placement(…)]`).
fn allowed(items: &ItemTree, need: &Ty) -> Option<(String, Vec<Placement>)> {
    let (name, placements) = match need {
        Ty::Dyn(tr, _) => {
            let t = &items.traits[tr.trait_ as usize];
            (t.name.clone(), t.placements.clone())
        }
        Ty::Adt(a, ..) => {
            let d = &items.adts[*a as usize];
            (d.name.clone(), d.placements.clone())
        }
        _ => return None,
    };
    (!placements.is_empty()).then_some((name, placements))
}

/// E0707 for each function of a component that needs an effect its placement may not use.
pub(crate) fn diagnostics(db: &dyn Db, program: Program) -> Vec<Diagnostic> {
    let items = crate::item_tree(db, program);
    if !items.modules.iter().any(|m| m.component.is_some()) {
        return Vec::new();
    }
    let fx = crate::effects(db, program);
    let mut out = Vec::new();
    for (f, sig) in items.fns.iter().enumerate() {
        if !sig.src.is_file() {
            continue;
        }
        let Some((component, placement)) = component_of(items, sig.module) else {
            continue;
        };
        let Some(effects) = fx.fns.get(f) else {
            continue;
        };
        for need in &effects.needs {
            let Some((name, placements)) = allowed(items, need) else {
                continue;
            };
            if placements.contains(&placement) {
                continue;
            }
            let module = items.modules[component as usize].path.join("::");
            let names: Vec<String> = placements
                .iter()
                .map(|p| format!("`{}`", p.name()))
                .collect();
            let list = match names.split_last() {
                Some((last, rest)) if !rest.is_empty() => format!("{} or {last}", rest.join(", ")),
                _ => names.join(""),
            };
            let d = Diagnostic::error(
                Code::E0707,
                sig.name_range,
                format!(
                    "`{}` is in `{module}`, a `{}` component, and needs `{name}`, which only {} \
                     code may use",
                    sig.name,
                    placement.name(),
                    list
                ),
            );
            out.extend(crate::in_file(items, Item::Fn(f as u32), [&d]));
        }
    }
    out
}
