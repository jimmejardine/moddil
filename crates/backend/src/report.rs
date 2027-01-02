//! How a run that ended otherwise than by returning is reported, from the sites of its code.

use moddil_mir::{CompileError, Site, TrapClass};
use moddil_sema::{FileId, ItemTree, Ty};
use moddil_syntax::TextRange;

use crate::show::{Memory, Show};
use crate::{Native, TraceStep};

/// The error of id `id` whose value is at `at` in `mem`, shown as Moddil source: a suppressed
/// error's (`err.suppressed.1`), of one of the sets `sites` has.
pub fn show_error(
    items: &ItemTree,
    sites: &[Site],
    show: &mut Show<'_>,
    mem: &dyn Memory,
    id: u32,
    at: usize,
) -> String {
    let sets = sites.iter().filter_map(|s| match s {
        Site::Kept(_, _, set) => Some(set.members()),
        _ => None,
    });
    let of = |t: &Ty| moddil_layout::error_id(items, t) == id;
    match sets.flatten().find(of) {
        Some(ty) => show.render(mem, &ty, at as u64),
        None => "an error".to_string(),
    }
}

/// The steps of an error's trace (`err.trace.1`), from the sites the runtime recorded.
pub fn trace_steps(sites: &[Site], trace: &[(u32, Option<String>)]) -> Vec<TraceStep> {
    trace
        .iter()
        .filter_map(|(s, text)| match sites.get(*s as usize) {
            Some(Site::Trace(file, range, note)) => {
                Some((*file, *range, text.clone().or_else(|| note.clone())))
            }
            _ => None,
        })
        .collect()
}

/// A trap as the interpreter reports it: where it happened, or, in tracked code, at the
/// innermost call untracked code made. A deadlock no site says the place of is reported at the
/// start of the first file, as is a stack overflow no call ran the frame of.
pub fn reported(sites: &[Site], t: &moddil_rt::Trapped) -> Native {
    {
        let Some(site) = sites.get(t.site as usize) else {
            let class = match t.site {
                moddil_rt::Trapped::NO_ROOM => TrapClass::StackOverflow,
                _ => TrapClass::Deadlock,
            };
            return Native::Trap(
                class,
                FileId::new(0),
                TextRange::default(),
                Vec::new(),
                None,
                None,
            );
        };
        let (class, file, range, reason) = match site {
            Site::Trap(class, file, range, reason) => (*class, *file, *range, reason.clone()),
            Site::Call(file, range, _) => (TrapClass::StackOverflow, *file, *range, None),
            Site::Observe(..)
            | Site::Fail(..)
            | Site::Trace(..)
            | Site::Part(..)
            | Site::Kept(..) => {
                return Native::Unsupported(CompileError::internal("a trap at an observation"));
            }
        };
        let at = t.reported_at(|s| matches!(sites.get(s as usize), Some(Site::Call(_, _, false))));
        let (file, range) = match sites.get(at as usize) {
            Some(Site::Call(file, range, false)) if at != t.site => (*file, *range),
            _ => (file, range),
        };
        Native::Trap(class, file, range, Vec::new(), None, reason)
    }
}
