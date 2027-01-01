//! The timers not yet fired (`task.timer.1`).

use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// The timers, earliest first, those due at once in the order made.
#[derive(Default)]
pub(crate) struct Timers {
    /// When each fires, its number, and its channel.
    queue: BinaryHeap<Reverse<(i64, u64, usize)>>,
    /// The next timer's number.
    next: u64,
}

impl Timers {
    /// Channel `c` is told at `at`.
    pub(crate) fn add(&mut self, at: i64, c: usize) {
        self.queue.push(Reverse((at, self.next, c)));
        self.next += 1;
    }

    /// When the earliest fires.
    pub(crate) fn earliest(&self) -> Option<i64> {
        self.queue.peek().map(|Reverse((at, _, _))| *at)
    }

    /// Takes the earliest: when it fires, and its channel.
    pub(crate) fn pop(&mut self) -> Option<(i64, usize)> {
        self.queue.pop().map(|Reverse((at, _, c))| (at, c))
    }
}
