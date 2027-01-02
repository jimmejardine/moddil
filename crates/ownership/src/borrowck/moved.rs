//! Which places may have been moved out of, or have no value yet, at a point.

use std::collections::BTreeSet;

use moddil_mir::{Body, Local, Operand, Place, Projection, Rvalue, Statement, Terminator};

/// The places that may have been moved out of, or have no value yet.
#[derive(Clone, Default)]
pub(super) struct Moved {
    /// The locals that may have been moved out of whole, a bit each: most of what is moved is
    /// a whole local, and a body of a thousand has this state at each of its blocks.
    whole: Vec<u64>,
    /// The parts of locals that may have been.
    parts: BTreeSet<PlaceKey>,
    /// The locals declared without a value (`let x;`) that may have been given one.
    given: BTreeSet<u32>,
}

impl Moved {
    /// On entry: the locals declared without a value have none yet (`stmt.let.uninit.1`).
    pub(super) fn entry(body: &Body) -> Moved {
        let mut m = Moved {
            whole: vec![0; body.locals.len().div_ceil(64)],
            ..Moved::default()
        };
        for &(l, _) in &body.late {
            m.insert(PlaceKey::of(&Place::local(l)));
        }
        m
    }

    pub(super) fn insert(&mut self, key: PlaceKey) {
        if key.path.is_empty() {
            let at = key.local as usize / 64;
            if self.whole.len() <= at {
                self.whole.resize(at + 1, 0);
            }
            self.whole[at] |= 1 << (key.local % 64);
        } else {
            self.parts.insert(key);
        }
    }

    /// Records that `local`, declared without a value, may have been given one.
    pub(super) fn give(&mut self, local: Local) {
        self.given.insert(local.0);
    }

    /// Records that `local`, declared without a value, is out of scope.
    pub(super) fn forget_given(&mut self, local: Local) {
        self.given.remove(&local.0);
    }

    /// Whether `local`, declared without a value, may have been given one.
    pub(super) fn is_given(&self, local: u32) -> bool {
        self.given.contains(&local)
    }

    /// The places of `local` that may have been moved, the whole of it first.
    pub(super) fn on(&self, local: u32) -> impl Iterator<Item = PlaceKey> + '_ {
        let whole = PlaceKey {
            local,
            path: Vec::new(),
        };
        let all = (self.whole.get(local as usize / 64)).is_some_and(|w| w >> (local % 64) & 1 == 1);
        let parts = (self.parts.range(whole.clone()..))
            .take_while(move |k| k.local == local)
            .cloned();
        all.then_some(whole).into_iter().chain(parts)
    }

    /// `key` has a value again: it and its parts are not moved.
    pub(super) fn assigned(&mut self, key: &PlaceKey) {
        if key.path.is_empty()
            && let Some(w) = self.whole.get_mut(key.local as usize / 64)
        {
            *w &= !(1 << (key.local % 64));
        }
        let gone: Vec<PlaceKey> = self.on(key.local).filter(|k| key.contains(k)).collect();
        for k in gone {
            self.parts.remove(&k);
        }
    }

    /// Adds what `other` may have moved or given; whether that changed anything.
    pub(super) fn join(&mut self, other: &Moved) -> bool {
        let before = (self.parts.len(), self.given.len());
        self.parts.extend(other.parts.iter().cloned());
        self.given.extend(other.given.iter().copied());
        let mut changed = before != (self.parts.len(), self.given.len());
        if self.whole.len() < other.whole.len() {
            self.whole.resize(other.whole.len(), 0);
        }
        for (mine, more) in self.whole.iter_mut().zip(&other.whole) {
            changed |= *more & !*mine != 0;
            *mine |= *more;
        }
        changed
    }
}

/// A place without `Deref`, ordered so it can live in a set.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) struct PlaceKey {
    pub(super) local: u32,
    pub(super) path: Vec<(u8, u32)>,
}

impl PlaceKey {
    pub(super) fn of(p: &Place) -> PlaceKey {
        PlaceKey {
            local: p.local.0,
            path: p
                .projection
                .iter()
                .map(|e| match e {
                    Projection::Field(i) => (0, *i),
                    // Different variants share the same storage, so they overlap.
                    Projection::Downcast(_) => (1, 0),
                    Projection::Deref => (2, 0),
                    // Which element is known only when it runs, so any two overlap.
                    Projection::Index(_) | Projection::Subslice(..) => (3, 0),
                })
                .collect(),
        }
    }

    /// Whether one of the places contains the other.
    pub(super) fn overlaps(&self, other: &PlaceKey) -> bool {
        self.local == other.local && self.path.iter().zip(&other.path).all(|(a, b)| a == b)
    }

    /// Whether `self` contains `other` (or is it).
    pub(super) fn contains(&self, other: &PlaceKey) -> bool {
        self.local == other.local && other.path.starts_with(&self.path)
    }

    /// Whether `self` is reached through a dereference of `other`, as `(*r).x` is of `r`: it does
    /// not live in `other`, so assigning `other` does not touch it.
    pub(super) fn through(&self, other: &PlaceKey) -> bool {
        self.local == other.local
            && self.path.len() > other.path.len()
            && self.path.starts_with(&other.path)
            && self.path[other.path.len()] == (2, 0)
    }
}

/// What may have been moved, on the edge from `block` to `succ`: past a test that a place still
/// holds its value (`Rvalue::Holds`, which guards an `errdefer` that consumes a linear value),
/// on the edge it holds it, so the place and its parts have their values (`lin.errdefer.1`).
pub(super) fn held_on(
    block: &moddil_mir::BasicBlock,
    succ: moddil_mir::BlockId,
    m: &Moved,
) -> Moved {
    let Terminator::SwitchBool {
        cond: Operand::Copy(t),
        then,
        ..
    } = &block.terminator
    else {
        return m.clone();
    };
    if *then != succ || !t.projection.is_empty() {
        return m.clone();
    }
    let tested = block.statements.iter().rev().find_map(|st| match st {
        Statement::Assign(d, Rvalue::Holds(p)) if d == t => Some(p),
        _ => None,
    });
    let Some(p) = tested else {
        return m.clone();
    };
    let k = PlaceKey::of(p);
    let mut out = m.clone();
    out.assigned(&k);
    out
}
