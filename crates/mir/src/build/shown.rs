//! What a failed `assert` shows: the parts of its condition.

use std::collections::{HashMap, HashSet};

use moddil_sema::hir::ExprId;

use super::cfg::Cfg;
use crate::{AssertPart, Local, Place};

/// Where the control-flow graph was ([`Cfg::mark`]).
type Mark = Vec<(usize, bool)>;

/// The parts of the `assert`s being built, each until its condition is.
#[derive(Default)]
pub(super) struct Shown {
    /// The locals to hold a part's value and whether it was evaluated, until it is built.
    awaited: HashMap<ExprId, (Local, Local)>,
    /// The parts whose values were moved away (to a call that takes them, say), so a failure
    /// cannot show them: their locals are empty then.
    moved: HashSet<ExprId>,
    /// The parts borrowed where they live, not computed into a local of their own (a method's
    /// receiver): the place a failure shows, and where the graph was.
    in_place: HashMap<ExprId, (Place, Mark)>,
}

impl Shown {
    /// Part `e` is to be built into `value`, and `evaluated` then set.
    pub(super) fn await_part(&mut self, e: ExprId, value: Local, evaluated: Local) {
        self.awaited.insert(e, (value, evaluated));
    }

    /// The locals part `e` is to be built into, if it is one not built yet.
    pub(super) fn awaited(&self, e: ExprId) -> Option<(Local, Local)> {
        self.awaited.get(&e).copied()
    }

    /// As [`Shown::awaited`], for part `e` being built now: each is built once.
    pub(super) fn take(&mut self, e: ExprId) -> Option<(Local, Local)> {
        self.awaited.remove(&e)
    }

    /// Part `e`'s value is moved away.
    pub(super) fn moved(&mut self, e: ExprId) {
        self.moved.insert(e);
    }

    /// Part `e` is not computed, and is shown from `place`, where it was at `mark`.
    pub(super) fn in_place(&mut self, e: ExprId, place: Place, mark: Mark) {
        self.awaited.remove(&e);
        self.in_place.insert(e, (place, mark));
    }

    /// Of `parts`, those of an `assert` whose condition is built in `cfg`, the ones a failure
    /// can show. One moved away has no value left (and reading it would read what its new
    /// owner may have freed).
    pub(super) fn finish(
        &mut self,
        parts: Vec<(ExprId, AssertPart)>,
        cfg: &Cfg,
    ) -> Vec<AssertPart> {
        let mut kept = Vec::with_capacity(parts.len());
        for (e, mut part) in parts {
            self.awaited.remove(&e);
            let mut moved = self.moved.remove(&e);
            if let Some((p, mark)) = self.in_place.remove(&e) {
                // Shown where it lives, unless the rest of the condition moved it away.
                moved |= cfg.moved_since(&mark, p.local);
                part.value = p;
            }
            if !moved {
                kept.push(part);
            }
        }
        kept
    }
}
