//! Where a body can be left by unwinding, and which of its cleanup code the ownership check
//! follows from there (`stmt.defer.2`).
//!
//! Cleanup code drops what holds a value and runs the `defer` blocks. A drop that reads no borrow
//! asks nothing of what the place holds: one moved out is not dropped. So only cleanup code that
//! does more is followed, which most bodies have none of.

use std::collections::HashSet;

use moddil_mir::{Body, Local, Rvalue, Statement, Terminator};

/// The points of a body unwinding can begin at that run cleanup code the check follows.
pub(super) struct Unwinds {
    /// For each block: the points, in order, and the cleanup block each goes on at.
    from: Vec<Vec<(usize, usize)>>,
}

impl Unwinds {
    /// Those of `body`, where the drop of a whole local in `quiet` reads nothing of it.
    pub(super) fn of_body(body: &Body, quiet: &HashSet<Local>) -> Unwinds {
        let n = body.blocks.len();
        let acts = |b: &moddil_mir::BasicBlock| {
            (b.statements.iter()).any(|s| !matches!(s, Statement::StorageDead(_)))
                || match &b.terminator {
                    Terminator::Goto(_) | Terminator::Resume | Terminator::Unreachable => false,
                    Terminator::Drop { place, .. } => {
                        !place.projection.is_empty() || !quiet.contains(&place.local)
                    }
                    _ => true,
                }
        };
        // The cleanup blocks that do more than such drops, or go on at one that does.
        let mut followed: Vec<bool> = (body.blocks.iter()).map(|b| b.cleanup && acts(b)).collect();
        if followed.iter().any(|&f| f) {
            let mut changed = true;
            while changed {
                changed = false;
                // (A chain's blocks are built from its end, so one pass finds most.)
                for (b, block) in body.blocks.iter().enumerate() {
                    if block.cleanup && !followed[b] {
                        followed[b] =
                            (block.terminator.successors().iter()).any(|s| followed[s.index()]);
                        changed |= followed[b];
                    }
                }
            }
        } else {
            return Unwinds {
                from: vec![Vec::new(); n],
            };
        }
        let from = (body.blocks.iter().enumerate())
            .map(|(b, block)| {
                let ends = unwinds_at_end(&block.terminator).then_some(block.statements.len());
                (block.statements.iter().enumerate())
                    .filter(|(_, s)| unwinds(s))
                    .map(|(s, _)| s)
                    .chain(ends)
                    .map(|at| (at, body.cleanup_at(b, at).index()))
                    .filter(|&(_, c)| followed[c])
                    .collect()
            })
            .collect();
        Unwinds { from }
    }

    /// The points of block `b`, and the cleanup block each goes on at.
    pub(super) fn of(&self, b: usize) -> &[(usize, usize)] {
        &self.from[b]
    }

    /// The cleanup block unwinding from point `at` of block `b` goes on at, if it is one to
    /// follow.
    pub(super) fn at(&self, b: usize, at: usize) -> Option<usize> {
        (self.from[b].iter())
            .find(|&&(p, _)| p == at)
            .map(|&(_, c)| c)
    }
}

/// Whether unwinding can begin at `s`.
fn unwinds(s: &Statement) -> bool {
    matches!(
        s,
        Statement::Assign(_, Rvalue::StaticRef(_))
            | Statement::Assert { .. }
            | Statement::Trace { .. }
            | Statement::Suppressed(_)
            | Statement::Observe { .. }
    )
}

/// Whether unwinding can begin at `t`: a trap, a call, a drop, or an operation that waits, where
/// the task may be cancelled.
fn unwinds_at_end(t: &Terminator) -> bool {
    matches!(
        t,
        Terminator::Call { .. }
            | Terminator::Trap(..)
            | Terminator::Drop { .. }
            | Terminator::Select { .. }
            | Terminator::Escape { .. }
    )
}
