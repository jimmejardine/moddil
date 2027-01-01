//! The suspended tasks, in the order they began to wait, and which change wakes which.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::{Key, Wait};

/// The tasks that wait.
#[derive(Default)]
pub(crate) struct Waiting {
    /// The suspended tasks, by their places in the order they began to wait.
    blocked: BTreeMap<u64, usize>,
    /// The places of the tasks waiting on each channel or parked place: what a change to one may
    /// wake, so a change wakes only those, in the order they began to wait.
    waiters: HashMap<Key, BTreeSet<u64>>,
    /// The next wait's place.
    next: u64,
    /// The task holding each sync cell a task is parked at, as the parking task said: while one
    /// is, the holder is as urgent as the most urgent of them (priority inheritance).
    holders: HashMap<u64, usize>,
}

impl Waiting {
    /// Task `t` begins to wait for `w`: its place, greater than that of each that waits.
    pub(crate) fn add(&mut self, t: usize, w: &Wait) -> u64 {
        let seq = self.next;
        self.next += 1;
        for k in w.keys() {
            self.waiters.entry(k).or_default().insert(seq);
        }
        self.blocked.insert(seq, t);
        seq
    }

    /// The task at place `seq`, which waited for `w`, waits no more.
    pub(crate) fn remove(&mut self, seq: u64, w: &Wait) {
        self.blocked.remove(&seq);
        for k in w.keys() {
            if let Some(set) = self.waiters.get_mut(&k) {
                set.remove(&seq);
                if set.is_empty() {
                    self.waiters.remove(&k);
                    if let Key::Park(cell) = k {
                        self.holders.remove(&cell);
                    }
                }
            }
        }
    }

    /// Every task that waits, in the order they began to.
    pub(crate) fn all(&self) -> Vec<usize> {
        self.blocked.values().copied().collect()
    }

    /// Those waiting on `k`, in the order they began to.
    pub(crate) fn on(&self, k: Key) -> impl Iterator<Item = usize> {
        let places = self.waiters.get(&k).into_iter().flatten();
        places.map(|seq| self.blocked[seq])
    }

    /// Task `h` holds sync cell `cell`, at which a task is parked, until none is.
    pub(crate) fn hold(&mut self, cell: u64, h: usize) {
        self.holders.insert(cell, h);
    }

    /// The task holding sync cell `cell`, if a task parked at it named one.
    pub(crate) fn holder(&self, cell: u64) -> Option<usize> {
        self.holders.get(&cell).copied()
    }

    /// Whether a task is parked at a cell another holds.
    pub(crate) fn any_held(&self) -> bool {
        !self.holders.is_empty()
    }

    /// The tasks parked at the cells task `t` holds.
    pub(crate) fn parked_at(&self, t: usize) -> impl Iterator<Item = usize> {
        let cells = self.holders.iter().filter(move |&(_, &h)| h == t);
        cells.flat_map(|(cell, _)| self.on(Key::Park(*cell)))
    }
}
