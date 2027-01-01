//! The prelude's `Rc` counting (`reference/2027/prelude/pointers.moddil`), written again in Rust
//! step for step, under `loom` or `shuttle` (`ci.py loom`): the protocol between an allocation's
//! owner task, which counts plainly, and the others, which count atomically and hand it the
//! allocation when they take the shared count below 0 (`__drop_in`, [`crate::deferred`]). In
//! every order the tasks may run in, the value must be dropped, or taken by `try_unwrap`, once,
//! and the allocation freed once. A change to the prelude's counting is made here too.
//!
//! The model is of the parallel runtime: tasks run at once, so no task rebiases when it shares
//! (`rc.task.2`), only when it is moved an owner (`__rc_claim`). The owner's count is a plain
//! field in Moddil; here a relaxed atomic, which `loom` reads in every order the machine may.

use moddil_sched::Held as _;
use std::collections::HashMap;
use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed};

use crate::sync::{Arc, AtomicBool, AtomicI64, AtomicUsize, Mutex, thread};

const QUEUED: i64 = 1;
const MERGED: i64 = 2;

/// An allocation, and what became of it.
struct RcBox {
    owner: AtomicI64,
    count: AtomicI64,
    shared: AtomicI64,
    weak: AtomicI64,
    alive: AtomicBool,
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
                alive: AtomicBool::new(true),
                dropped: AtomicUsize::new(0),
                freed: AtomicUsize::new(0),
            },
            q,
        })
    }

    /// `share`, in task `me`.
    fn share(&self, me: i64) {
        let b = &self.b;
        self.live();
        if b.owner.load(Relaxed) == me {
            b.count.store(b.count.load(Relaxed) + 1, Relaxed);
        } else {
            b.shared.fetch_add(4, AcqRel);
        }
    }

    /// `__rc_claim`, in task `me`, moved an owner: it becomes the owner if that is the only one,
    /// counted by the owner's count, and no weak handle could make another.
    fn claim(&self, me: i64) {
        let b = &self.b;
        self.live();
        if b.owner.load(Relaxed) != me
            && b.shared.load(Relaxed) == 0
            && b.count.load(Relaxed) == 1
            && b.weak.load(Acquire) == 1
        {
            b.owner.store(me, Relaxed);
        }
    }

    /// `drop` of an owner, in task `me`.
    fn drop_owner(&self, me: i64) {
        let b = &self.b;
        self.live();
        let (last, queued) = if b.owner.load(Relaxed) == me {
            let c = b.count.load(Relaxed) - 1;
            b.count.store(c, Relaxed);
            if c == 0 {
                b.owner.store(-1, Relaxed);
                let v = b.shared.fetch_add(MERGED, AcqRel);
                (v >> 2 == 0, v & QUEUED != 0)
            } else {
                loop {
                    let v = b.shared.load(Acquire);
                    if c + (v >> 2) != 0 {
                        return;
                    }
                    if b.shared
                        .compare_exchange(v, (v & QUEUED) + MERGED, AcqRel, Acquire)
                        .is_ok()
                    {
                        b.count.store(0, Relaxed);
                        b.owner.store(-1, Relaxed);
                        break (true, v & QUEUED != 0);
                    }
                }
            }
        } else {
            loop {
                let v = b.shared.load(Acquire);
                let n = v - 4;
                if v & MERGED != 0 {
                    if b.shared.compare_exchange(v, n, AcqRel, Acquire).is_ok() {
                        break (n >> 2 == 0, n & QUEUED != 0);
                    }
                } else if n >> 2 >= 0 {
                    if b.shared.compare_exchange(v, n, AcqRel, Acquire).is_ok() {
                        return;
                    }
                } else if b.count.load(Relaxed) + (n >> 2) == 0 {
                    if b.shared
                        .compare_exchange(v, (v & QUEUED) + MERGED, AcqRel, Acquire)
                        .is_ok()
                    {
                        b.count.store(0, Relaxed);
                        b.owner.store(-1, Relaxed);
                        break (true, v & QUEUED != 0);
                    }
                } else if v & QUEUED != 0 {
                    if b.shared.compare_exchange(v, n, AcqRel, Acquire).is_ok() {
                        return;
                    }
                } else if b
                    .shared
                    .compare_exchange(v, n + QUEUED, AcqRel, Acquire)
                    .is_ok()
                {
                    self.drop_in(b.owner.load(Relaxed), me);
                    return;
                }
            }
        };
        if last {
            self.dispose_unless(queued);
        }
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
        let b = &self.b;
        self.live();
        let none = loop {
            let v = b.shared.load(Acquire);
            let merged = if v & MERGED != 0 {
                v - QUEUED
            } else {
                (v - (v & 3)) + b.count.load(Relaxed) * 4 + MERGED
            };
            if b.shared
                .compare_exchange(v, merged, AcqRel, Acquire)
                .is_ok()
            {
                break merged >> 2 == 0;
            }
        };
        b.count.store(0, Relaxed);
        b.owner.store(-1, Relaxed);
        if none {
            self.dispose_unless(false);
        }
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

    /// `upgrade` of a weak handle, in a task not the owner: whether it gave an owner.
    fn upgrade(&self) -> bool {
        let b = &self.b;
        loop {
            let v = b.shared.load(Acquire);
            let owners = if v & MERGED != 0 {
                v >> 2
            } else {
                b.count.load(Relaxed) + (v >> 2)
            };
            if owners <= 0 {
                return false;
            }
            if b.shared.compare_exchange(v, v + 4, AcqRel, Acquire).is_ok() {
                return true;
            }
        }
    }

    /// `Rc::try_unwrap` of an owner, in task `me`: whether it took the value. If it did not, the
    /// owner is still the caller's.
    fn try_unwrap(&self, me: i64) -> bool {
        let b = &self.b;
        self.live();
        let v = b.shared.load(Acquire);
        if b.owner.load(Relaxed) == me {
            let c = b.count.load(Relaxed);
            if c + (v >> 2) != 1 {
                return false;
            }
            b.count.store(0, Relaxed);
            b.owner.store(-1, Relaxed);
            b.shared.fetch_add(c * 4 + MERGED, AcqRel);
        } else if v & MERGED == 0 {
            if v != 0 || b.count.load(Relaxed) != 1 {
                return false;
            }
            if b.shared
                .compare_exchange(0, 4 + MERGED, AcqRel, AcqRel)
                .is_err()
            {
                return false;
            }
            b.count.store(0, Relaxed);
            b.owner.store(-1, Relaxed);
        }
        let v = b.shared.load(Acquire);
        if v >> 2 != 1 || b.shared.compare_exchange(v, v - 4, AcqRel, AcqRel).is_err() {
            return false;
        }
        assert!(b.alive.swap(false, AcqRel), "the value taken once dropped");
        b.dropped.fetch_add(1, AcqRel);
        if v & QUEUED == 0 {
            self.release();
        }
        true
    }

    /// `Rc::try_unwrap` of an owner in task `me`, which drops the owner if it gives it back.
    fn unwrap_or_drop(&self, me: i64) {
        if !self.try_unwrap(me) {
            self.drop_owner(me);
        }
    }

    /// `rc_dispose_unless`.
    fn dispose_unless(&self, queued: bool) {
        let b = &self.b;
        if b.alive.swap(false, AcqRel) {
            b.dropped.fetch_add(1, AcqRel);
        }
        if !queued {
            self.release();
        }
    }

    /// `rc_release`.
    fn release(&self) {
        self.live();
        if self.b.weak.fetch_sub(1, AcqRel) == 1 {
            self.b.freed.fetch_add(1, AcqRel);
        }
    }

    /// A step touches the allocation: it must not have been freed.
    fn live(&self) {
        assert_eq!(
            self.b.freed.load(Acquire),
            0,
            "the allocation used once freed"
        );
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
    }

    #[test]
    fn an_rc_is_dropped_and_freed_once() {
        crate::sync::check(3, owner_and_other_let_go_at_once);
        crate::sync::check(3, the_owner_drains_while_others_let_go);
        crate::sync::check(2, three_tasks_let_go);
        crate::sync::check(2, an_upgrade_races_the_last_owner);
        crate::sync::check(3, a_moved_owner_is_claimed);
        crate::sync::check(2, a_claim_races_a_merge);
    }
}
