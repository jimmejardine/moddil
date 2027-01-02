//! The prelude's `Rc` counting (`reference/2027/prelude/pointers.moddil`), written again in Rust
//! step for step, under `loom` or `shuttle` (`ci.py loom`): the protocol between an allocation's
//! owner task, which counts plainly, and the others, which count atomically and hand it the
//! allocation when they take the shared count below 0 (`__drop_in`, [`crate::deferred`]). In
//! every order the tasks may run in, the value must be dropped, or taken by `try_unwrap`, once,
//! and the allocation freed once; and each access of either must happen before that ([`Memory`]),
//! so a step that gives up an owner is its task's last, and releases what the task did before. A
//! change to the prelude's counting is made here too.
//!
//! The model is of the parallel runtime: tasks run at once, so no task rebiases when it shares
//! (`rc.task.2`), only when it is moved an owner (`__rc_claim`). The owner's count is a plain
//! field in Moddil; here a relaxed atomic, which `loom` reads in every order the machine may.

use moddil_sched::Held as _;
use std::collections::HashMap;
use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release};

use crate::sync::{Arc, AtomicI64, AtomicUsize, Mutex, thread};

const QUEUED: i64 = 1;
const MERGED: i64 = 2;
const CHECKING: i64 = 4;
const DISTURBED: i64 = 8;
const FLAGS: i64 = 15;
const ONE: i64 = 16;

/// Memory whose every access must have happened before it is given up, which `loom` checks: an
/// access at once with that, or after it, fails the model, whatever the access is.
#[cfg(moddil_loom)]
#[derive(Default)]
struct Memory(loom::cell::UnsafeCell<()>);

#[cfg(moddil_loom)]
impl Memory {
    fn used(&self) {
        self.0.with(|_| ());
    }

    fn given_up(&self) {
        self.0.with_mut(|_| ());
    }
}

/// The same, where nothing orders accesses but the order they ran in.
#[cfg(not(moddil_loom))]
#[derive(Default)]
struct Memory(std::sync::atomic::AtomicBool);

#[cfg(not(moddil_loom))]
impl Memory {
    fn used(&self) {
        assert!(!self.0.load(Acquire), "memory used once given up");
    }

    fn given_up(&self) {
        assert!(!self.0.swap(true, AcqRel), "memory given up twice");
    }
}

/// An allocation, and what became of it.
struct RcBox {
    owner: AtomicI64,
    count: AtomicI64,
    shared: AtomicI64,
    weak: AtomicI64,
    /// The value, given up as it is dropped or taken; and the allocation it is in.
    value: Memory,
    memory: Memory,
    /// How many times its value was dropped or taken, and its allocation freed.
    dropped: AtomicUsize,
    freed: AtomicUsize,
}

/// The tasks' queues: each task's, while it has not ended, with how many merges wait in it.
#[derive(Default)]
struct Queues(Mutex<HashMap<i64, usize>>);

/// The allocation, and the tasks' queues.
struct World {
    b: RcBox,
    q: Queues,
}

impl World {
    /// Made by task 0, which holds `owners` owners of it, all counted by its count, and `weak`
    /// weak handles beside the owners' one.
    fn new(owners: i64, weak: i64, tasks: i64) -> Arc<World> {
        let q = Queues::default();
        for t in 0..tasks {
            q.0.lock().held().insert(t, 0);
        }
        Arc::new(World {
            b: RcBox {
                owner: AtomicI64::new(0),
                count: AtomicI64::new(owners),
                shared: AtomicI64::new(0),
                weak: AtomicI64::new(1 + weak),
                value: Memory::default(),
                memory: Memory::default(),
                dropped: AtomicUsize::new(0),
                freed: AtomicUsize::new(0),
            },
            q,
        })
    }

    /// `share`, in task `me`.
    fn share(&self, me: i64) {
        self.b.value.used();
        if self.b().owner.load(Relaxed) == me {
            self.b()
                .count
                .store(self.b().count.load(Relaxed) + 1, Relaxed);
        } else {
            self.b().shared.fetch_add(ONE, Relaxed);
        }
    }

    /// `__rc_claim`, in task `me`, moved an owner: it becomes the owner if that is the only one,
    /// counted by the owner's count, and no weak handle could make another.
    fn claim(&self, me: i64) {
        self.b.value.used();
        if self.b().owner.load(Relaxed) != me
            && self.b().shared.load(Relaxed) == 0
            && self.b().count.load(Acquire) == 1
            && self.b().weak.load(Acquire) == 1
        {
            self.b().owner.store(me, Relaxed);
        }
    }

    /// `drop` of an owner, in task `me`.
    fn drop_owner(&self, me: i64) {
        self.b.value.used();
        let last = if self.b().owner.load(Relaxed) == me {
            let c = self.b().count.load(Relaxed) - 1;
            if c == 0 {
                self.b().owner.store(-1, Relaxed);
                self.b().shared.fetch_add(MERGED, AcqRel) >> 4 == 0
            } else {
                loop {
                    let v = self.b().shared.load(Acquire);
                    if c + (v >> 4) != 0 {
                        self.b().count.store(c, Release);
                        return;
                    }
                    if self.to(v, (v & QUEUED) + MERGED) {
                        break true;
                    }
                }
            }
        } else {
            loop {
                let v = self.b().shared.load(Acquire);
                // A task checking that it holds the last owner is told that the count went down.
                let n = if v & CHECKING != 0 {
                    (v | DISTURBED) - ONE
                } else {
                    v - ONE
                };
                if v & MERGED != 0 {
                    if self.to(v, n) {
                        break n >> 4 == 0;
                    }
                } else if n >> 4 >= 0 {
                    if self.to(v, n) {
                        return;
                    }
                } else if self.take_last(me) {
                    break true;
                } else if v & QUEUED != 0 {
                    if self.to(v, n) {
                        return;
                    }
                } else {
                    self.b().weak.fetch_add(1, Relaxed);
                    if self.to(v, n + QUEUED) {
                        self.drop_in(self.b().owner.load(Relaxed), me);
                        return;
                    }
                    self.b().weak.fetch_sub(1, Relaxed);
                }
            }
        };
        if last {
            self.dispose();
        }
    }

    /// `rc_take_last`, in task `me`: whether the caller's owner was the only one, the counts then
    /// merged and that owner taken from them.
    fn take_last(&self, me: i64) -> bool {
        loop {
            let v = self.b().shared.load(Acquire);
            if self.owners(v) != 1 {
                return false;
            }
            let taken = (v & QUEUED) + MERGED;
            if v & MERGED != 0 || self.b().owner.load(Relaxed) == me {
                if self.to(v, taken) {
                    return true;
                }
            } else if v & CHECKING != 0 {
                return false;
            } else if self.to(v, v + CHECKING) {
                if self.owners(v) == 1 && self.to(v + CHECKING, taken) {
                    return true;
                }
                loop {
                    let w = self.b().shared.load(Relaxed);
                    if self.to(w, w & !(CHECKING + DISTURBED)) {
                        break;
                    }
                }
            }
        }
    }

    /// One step of the shared count from `v` to `n`: whether it was still `v`.
    fn to(&self, v: i64, n: i64) -> bool {
        (self.b().shared)
            .compare_exchange(v, n, AcqRel, Acquire)
            .is_ok()
    }

    /// `__drop_in(owner, RcMerge { p })`, in task `me`: queued to `owner` if it has not ended,
    /// else merged now.
    fn drop_in(&self, owner: i64, me: i64) {
        if owner >= 0 && owner != me {
            let mut q = self.q.0.lock().held();
            if let Some(n) = q.get_mut(&owner) {
                *n += 1;
                return;
            }
        }
        self.merge();
    }

    /// `RcMerge`'s `drop`.
    fn merge(&self) {
        let last = loop {
            let v = self.b().shared.load(Acquire);
            if v & MERGED != 0 {
                self.b().shared.fetch_sub(QUEUED, AcqRel);
                break false;
            }
            let merged = (v - (v & FLAGS)) + self.b().count.load(Acquire) * ONE + MERGED;
            if self.to(v, merged) {
                self.b().owner.store(-1, Relaxed);
                break merged >> 4 == 0;
            }
        };
        if last {
            self.dispose();
        }
        self.release();
    }

    /// Task `t` resumes: what was queued to it is merged.
    fn drain(&self, t: i64) {
        let n = std::mem::take(self.q.0.lock().held().get_mut(&t).unwrap());
        for _ in 0..n {
            self.merge();
        }
    }

    /// Task `t` ends: its queue goes, and what was queued to it is merged.
    fn end(&self, t: i64) {
        let n = self.q.0.lock().held().remove(&t).unwrap();
        for _ in 0..n {
            self.merge();
        }
    }

    /// How many owners the counts say there are, the shared one read as `v`.
    fn owners(&self, v: i64) -> i64 {
        if v & MERGED != 0 {
            v >> 4
        } else {
            self.b().count.load(Acquire) + (v >> 4)
        }
    }

    /// `upgrade` of a weak handle: whether it gave an owner.
    fn upgrade(&self) -> bool {
        loop {
            let v = self.b().shared.load(Acquire);
            if self.owners(v) <= 0 {
                return false;
            }
            if self.to(v, v + ONE) {
                return true;
            }
        }
    }

    /// `Rc::try_unwrap` of an owner, in task `me`: whether it took the value. If it did not, the
    /// owner is still the caller's.
    fn try_unwrap(&self, me: i64) -> bool {
        self.b.value.used();
        if !self.take_last(me) {
            return false;
        }
        self.gone();
        self.release();
        true
    }

    /// `Rc::try_unwrap` of an owner in task `me`, which drops the owner if it gives it back.
    fn unwrap_or_drop(&self, me: i64) {
        if !self.try_unwrap(me) {
            self.drop_owner(me);
        }
    }

    /// `rc_dispose`.
    fn dispose(&self) {
        self.gone();
        self.release();
    }

    /// `rc_release`.
    fn release(&self) {
        if self.b().weak.fetch_sub(1, AcqRel) == 1 {
            self.b.memory.given_up();
            self.b.freed.fetch_add(1, Relaxed);
        }
    }

    /// The value is dropped or taken.
    fn gone(&self) {
        self.b().value.given_up();
        self.b.dropped.fetch_add(1, Relaxed);
    }

    /// The allocation, for one access of it: it must not have been freed.
    fn b(&self) -> &RcBox {
        self.b.memory.used();
        &self.b
    }

    /// Once every task has ended: dropped and freed once each.
    fn check(&self) {
        assert_eq!(self.b.dropped.load(Acquire), 1, "the value dropped once");
        assert_eq!(self.b.freed.load(Acquire), 1, "the allocation freed once");
    }
}

#[cfg(test)]
mod model {
    use super::*;

    /// Task 0 makes the value and moves an owner to task 1: both let go, and end, in any order,
    /// so task 1 may queue to task 0 before or after it has ended.
    fn owner_and_other_let_go_at_once() {
        let w = World::new(2, 0, 2);
        let w1 = w.clone();
        let t1 = thread::spawn(move || {
            w1.drop_owner(1);
            w1.end(1);
        });
        w.drop_owner(0);
        w.end(0);
        t1.join().unwrap();
        w.check();
    }

    /// Task 1, given an owner, shares it in its own count, then lets go of both, while task 0
    /// resumes (draining its queue) and lets go of its own.
    fn the_owner_drains_while_others_let_go() {
        let w = World::new(2, 0, 2);
        let w1 = w.clone();
        let t1 = thread::spawn(move || {
            w1.share(1);
            w1.drop_owner(1);
            w1.drop_owner(1);
            w1.end(1);
        });
        w.drain(0);
        w.drop_owner(0);
        w.end(0);
        t1.join().unwrap();
        w.check();
    }

    /// Task 0 moves an owner to each of tasks 1 and 2: one may queue the allocation to task 0,
    /// which merges after its own last owner has gone, while the other's is the last.
    fn three_tasks_let_go() {
        let w = World::new(3, 0, 3);
        let others: Vec<_> = (1..3)
            .map(|t| {
                let w = w.clone();
                thread::spawn(move || {
                    w.drop_owner(t);
                    w.end(t);
                })
            })
            .collect();
        w.drop_owner(0);
        w.end(0);
        for t in others {
            t.join().unwrap();
        }
        w.check();
    }

    /// A weak handle in task 2 upgrades while the owners in tasks 0 and 1 let go.
    fn an_upgrade_races_the_last_owner() {
        let w = World::new(2, 1, 3);
        let (w1, w2) = (w.clone(), w.clone());
        let t1 = thread::spawn(move || {
            w1.drop_owner(1);
            w1.end(1);
        });
        let t2 = thread::spawn(move || {
            if w2.upgrade() {
                w2.drop_owner(2);
            }
            w2.release();
            w2.end(2);
        });
        w.drop_owner(0);
        w.end(0);
        t1.join().unwrap();
        t2.join().unwrap();
        w.check();
    }

    /// Task 0 makes the value and moves its only owner to task 2, which claims it, shares it and
    /// lets go of both, while task 0 ends.
    fn a_moved_owner_is_claimed() {
        let w = World::new(1, 0, 3);
        let w2 = w.clone();
        let t2 = thread::spawn(move || {
            w2.claim(2);
            w2.share(2);
            w2.drop_owner(2);
            w2.drop_owner(2);
            w2.end(2);
        });
        w.end(0);
        t2.join().unwrap();
        w.check();
    }

    /// Task 0 moves one owner to task 1, which lets go of it (queuing a merge to task 0, or
    /// merging), and then its other to task 2, which may claim it while that merge runs.
    fn a_claim_races_a_merge() {
        let w = World::new(2, 0, 3);
        let w1 = w.clone();
        let t1 = thread::spawn(move || {
            w1.drop_owner(1);
            w1.end(1);
        });
        let w2 = w.clone();
        let t2 = thread::spawn(move || {
            w2.claim(2);
            w2.share(2);
            w2.drop_owner(2);
            w2.drop_owner(2);
            w2.end(2);
        });
        w.end(0);
        t1.join().unwrap();
        t2.join().unwrap();
        w.check();
    }

    /// Task 0 makes the value and moves an owner to task 1, which unwraps it while task 0 shares
    /// its own and lets go of both: task 1 takes the value only once task 0 has no owner left.
    fn an_unwrap_races_the_owners_share_and_drops() {
        let w = World::new(2, 0, 2);
        let w1 = w.clone();
        let t1 = thread::spawn(move || {
            w1.unwrap_or_drop(1);
            w1.end(1);
        });
        w.share(0);
        w.drop_owner(0);
        w.drop_owner(0);
        w.end(0);
        t1.join().unwrap();
        w.check();
    }

    /// Task 0, the owner, unwraps its own while task 1, moved the other, shares that and lets go
    /// of both (queuing a merge to task 0, or merging).
    fn the_owner_unwraps_while_another_shares_and_drops() {
        let w = World::new(2, 0, 2);
        let w1 = w.clone();
        let t1 = thread::spawn(move || {
            w1.share(1);
            w1.drop_owner(1);
            w1.drop_owner(1);
            w1.end(1);
        });
        w.unwrap_or_drop(0);
        w.drain(0);
        w.end(0);
        t1.join().unwrap();
        w.check();
    }

    /// Task 0 moves an owner to each of tasks 1 and 2: task 2 shares its own and lets go of both
    /// while task 1 unwraps.
    fn an_unwrap_races_another_tasks_share() {
        let w = World::new(2, 0, 3);
        let (w1, w2) = (w.clone(), w.clone());
        let t1 = thread::spawn(move || {
            w1.unwrap_or_drop(1);
            w1.end(1);
        });
        let t2 = thread::spawn(move || {
            w2.share(2);
            w2.drop_owner(2);
            w2.drop_owner(2);
            w2.end(2);
        });
        w.end(0);
        t1.join().unwrap();
        t2.join().unwrap();
        w.check();
    }

    /// Task 0 moves its only owner to task 1, which unwraps it while a weak handle in task 2
    /// upgrades: one of them has the owner, never both.
    fn an_unwrap_races_an_upgrade() {
        let w = World::new(1, 1, 3);
        let (w1, w2) = (w.clone(), w.clone());
        let t1 = thread::spawn(move || {
            w1.unwrap_or_drop(1);
            w1.end(1);
        });
        let t2 = thread::spawn(move || {
            if w2.upgrade() {
                w2.drop_owner(2);
            }
            w2.release();
            w2.end(2);
        });
        w.end(0);
        t1.join().unwrap();
        t2.join().unwrap();
        w.check();
    }

    /// Task 0, whose count holds task 1's only owner, has a weak handle it upgrades while task 1
    /// unwraps: what it then lets go of is counted as the owner's or not, as it finds the counts.
    fn an_unwrap_races_the_owner_tasks_upgrade() {
        let w = World::new(1, 1, 2);
        let w1 = w.clone();
        let t1 = thread::spawn(move || {
            w1.unwrap_or_drop(1);
            w1.end(1);
        });
        if w.upgrade() {
            w.share(0);
            w.drop_owner(0);
            w.drop_owner(0);
        }
        w.release();
        w.end(0);
        t1.join().unwrap();
        w.check();
    }

    /// Task 1 lets go of an owner task 0 counted while it has more, so a merge waits in its queue;
    /// then tasks 0 and 2 let go of theirs, and a weak handle in task 1 upgrades.
    fn an_upgrade_races_a_queued_merge() {
        let w = World::new(3, 1, 3);
        let (w1, w2) = (w.clone(), w.clone());
        let t1 = thread::spawn(move || {
            w1.drop_owner(1);
            if w1.upgrade() {
                w1.drop_owner(1);
            }
            w1.release();
            w1.end(1);
        });
        let t2 = thread::spawn(move || {
            w2.drop_owner(2);
            w2.end(2);
        });
        w.drop_owner(0);
        w.drain(0);
        w.end(0);
        t1.join().unwrap();
        t2.join().unwrap();
        w.check();
    }

    /// Task 1 lets go of (or unwraps) the only owner, which task 0 counted, while task 0 upgrades a
    /// weak handle, shares what it gets and gives one of the two to task 2, which lets go of it:
    /// the shared count is then what task 1 read, but task 0's is not.
    fn the_shared_count_comes_back(unwrap: bool) {
        let w = World::new(1, 1, 3);
        let w1 = w.clone();
        let t1 = thread::spawn(move || {
            if unwrap {
                w1.unwrap_or_drop(1);
            } else {
                w1.drop_owner(1);
            }
            w1.end(1);
        });
        if w.upgrade() {
            w.share(0);
            let w2 = w.clone();
            let t2 = thread::spawn(move || {
                w2.drop_owner(2);
                w2.end(2);
            });
            t2.join().unwrap();
            w.drain(0);
            w.drop_owner(0);
        } else {
            w.end(2);
        }
        w.release();
        w.end(0);
        t1.join().unwrap();
        w.check();
    }

    /// The same with no weak handle: task 1 lets go of one of the two owners task 0 counted, while
    /// task 2 shares the other, lent to it, and task 0 lets go of that one, shares what task 2
    /// made and gives one of the two to task 3.
    fn the_shared_count_comes_back_by_a_loan(unwrap: bool) {
        let w = World::new(2, 0, 4);
        let (w1, w2) = (w.clone(), w.clone());
        let t1 = thread::spawn(move || {
            if unwrap {
                w1.unwrap_or_drop(1);
            } else {
                w1.drop_owner(1);
            }
            w1.end(1);
        });
        let t2 = thread::spawn(move || {
            w2.share(2);
            w2.end(2);
        });
        t2.join().unwrap();
        w.drop_owner(0);
        w.share(0);
        let w3 = w.clone();
        let t3 = thread::spawn(move || {
            w3.drop_owner(3);
            w3.end(3);
        });
        t3.join().unwrap();
        w.drain(0);
        w.drop_owner(0);
        w.end(0);
        t1.join().unwrap();
        w.check();
    }

    /// An owner that is the only one, by either count, is unwrapped: by the task the counts are
    /// biased to, and by another.
    #[test]
    fn the_only_owner_is_unwrapped() {
        crate::sync::check(1, || {
            let w = World::new(1, 0, 1);
            assert!(w.try_unwrap(0));
            w.end(0);
            w.check();
        });
        crate::sync::check(1, || {
            let w = World::new(1, 0, 2);
            assert!(w.try_unwrap(1));
            w.end(0);
            w.end(1);
            w.check();
        });
    }

    #[test]
    fn an_unwrap_takes_the_value_once() {
        crate::sync::check(3, an_unwrap_races_the_owners_share_and_drops);
        crate::sync::check(3, the_owner_unwraps_while_another_shares_and_drops);
        crate::sync::check(2, an_unwrap_races_another_tasks_share);
        crate::sync::check(2, an_unwrap_races_an_upgrade);
        crate::sync::check(3, an_unwrap_races_the_owner_tasks_upgrade);
    }

    #[test]
    fn an_rc_is_dropped_and_freed_once() {
        crate::sync::check(3, owner_and_other_let_go_at_once);
        crate::sync::check(3, the_owner_drains_while_others_let_go);
        crate::sync::check(2, three_tasks_let_go);
        crate::sync::check(2, an_upgrade_races_the_last_owner);
        crate::sync::check(3, a_moved_owner_is_claimed);
        crate::sync::check(2, a_claim_races_a_merge);
        crate::sync::check(2, an_upgrade_races_a_queued_merge);
        crate::sync::check(3, || the_shared_count_comes_back(false));
        crate::sync::check(3, || the_shared_count_comes_back(true));
        crate::sync::check(3, || the_shared_count_comes_back_by_a_loan(false));
        crate::sync::check(3, || the_shared_count_comes_back_by_a_loan(true));
    }
}
