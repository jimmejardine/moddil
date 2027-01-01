//! Entry points: an error that reaches one has nowhere to go, so `main` cannot declare errors
//! (R3, `err.entry.1`). A test may fail, and a destructor's trait method declares none.

use moddil_syntax::TextRange;

use crate::items::{Counts, ItemTree, Src};
use crate::{AdtId, Code, Diagnostic, FnId, Ty};

use super::Found;

/// `main` declaring `with fail(…)` (E0507), or taking what is not a root capability, or one
/// twice (E0608, `main.root.1`); and a test taking such (`test.cap.1`).
pub(crate) fn entry_points(tree: &ItemTree, from: &Counts) -> Vec<Found> {
    let mut out = Vec::new();
    for (i, f) in tree.fns.iter().enumerate().skip(from.fns) {
        if !tree.is_main(FnId::new(i)) {
            continue;
        }
        if let Some(at) = f.fails_range {
            out.push((
                f.src,
                None,
                Diagnostic::error(
                    Code::E0507,
                    at,
                    "`main` is an entry point, so it cannot fail: handle its errors in it",
                ),
            ));
        }
        let params: Vec<(&Ty, TextRange)> = f.params.iter().map(|p| (&p.ty, p.range)).collect();
        roots(tree, f.src, "`main`", &params, &mut out);
    }
    for t in &tree.tests {
        let caps: Vec<(&Ty, TextRange)> = t.caps.iter().map(|(_, ty, r)| (ty, *r)).collect();
        roots(tree, Src::File(t.file), "a test", &caps, &mut out);
    }
    out
}

/// The root capabilities `who` takes, `taken`: each must be one, and taken once (E0608).
fn roots(tree: &ItemTree, src: Src, who: &str, taken: &[(&Ty, TextRange)], out: &mut Vec<Found>) {
    let mut seen: Vec<(AdtId, TextRange)> = Vec::new();
    for &(ty, range) in taken {
        let root = match ty {
            Ty::Adt(a, ..) => tree.adts[*a].root.then_some(*a),
            Ty::Error => continue,
            _ => None,
        };
        match root {
            None => out.push((
                src,
                None,
                Diagnostic::error(
                    Code::E0608,
                    range,
                    format!(
                        "{who} takes only root capabilities (such as `Args` and `Stdio`), not \
                         `{ty}`"
                    ),
                ),
            )),
            Some(a) => {
                if let Some(&(_, first)) = seen.iter().find(|(b, _)| *b == a) {
                    out.push((
                        src,
                        None,
                        Diagnostic::error(Code::E0608, range, format!("{who} takes `{ty}` once"))
                            .with_label(first, "first taken here"),
                    ));
                } else {
                    seen.push((a, range));
                }
            }
        }
    }
}
