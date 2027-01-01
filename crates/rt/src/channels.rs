//! Channels and timers, as compiled code calls them (`task.chan`, `task.select`, `task.timer`).
//! What a channel holds and who waits for it is the scheduler's ([`crate::sched`]); these ask
//! it, and a task that cannot go on waits through [`waiting`], which parks and wakes it.

#![allow(unsafe_code)]

use crate::baton::DropFn;
use crate::run::{bytes, drop_all, me, put, waiting, with};
use crate::sched::Op;
use crate::sched::Wait;
use moddil_cast::{Fit, Low};

/// `channel`: a channel holding up to `capacity` values.
#[unsafe(export_name = "moddil_rt_channel")]
pub extern "C" fn channel(capacity: u64) -> u64 {
    let me = me();
    with(|s| {
        let c = s.sched.channel(capacity.low::<usize>());
        // Both ends are their maker's, until it moves them.
        s.sched.holds(c, me, true, None);
        s.sched.holds(c, me, false, None);
        c as u64
    })
}

/// The running task was moved a value that owns an end of channel `c`, a sender (`sends`) or
/// its receiver: its captures as it starts, a value it received, the result of a task it
/// joined. Or it is `lent` the end, a borrow among its captures. What a deadlock's report
/// follows ([`moddil_sched::Scheduler::holds`]).
#[unsafe(export_name = "moddil_rt_chan_held")]
pub extern "C" fn chan_held(c: u64, sends: u8, lent: u8) {
    let me = me();
    with(|s| {
        // Moved, it was the task's that had the value: its spawner's, the message's
        // sender's, the joined task's.
        let from = if lent == 0 { s.sched.mover(me) } else { None };
        s.sched.holds(c.low::<usize>(), me, sends != 0, from);
    });
}

/// `__timer`: a timer's channel, whose one value arrives `nanos` from now (`task.timer.1`).
#[unsafe(export_name = "moddil_rt_timer")]
pub extern "C" fn timer(nanos: i64) -> u64 {
    with(|s| {
        let t = s.sched.timer(nanos) as u64;
        // The reactor waits for the earliest timer it knew of: this one may be sooner.
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(r) = &s.reactor {
            r.sooner(nanos);
        }
        t
    })
}

/// `Sender::clone`.
#[unsafe(export_name = "moddil_rt_clone_sender")]
pub extern "C" fn clone_sender(c: u64) {
    let me = me();
    with(|s| {
        s.sched.clone_sender(c.low::<usize>());
        s.sched.holds(c.low::<usize>(), me, true, None);
    });
}

/// A `Sender` dropped.
#[unsafe(export_name = "moddil_rt_drop_sender")]
pub extern "C" fn drop_sender(c: u64) {
    let me = me();
    with(|s| {
        s.sched.lets_go(c.low::<usize>(), me);
        s.sched.drop_sender(c.low::<usize>());
    });
}

/// The receiver of channel `c` is gone: what it holds is dropped with `drop`. 0, or the status
/// of a destructor's trap.
#[unsafe(export_name = "moddil_rt_drop_receiver")]
pub extern "C" fn drop_receiver(c: u64, drop: Option<DropFn>) -> u8 {
    let left = with(|s| s.sched.drop_receiver(c.low::<usize>()));
    match drop {
        Some(d) => drop_all(left.into_iter().map(|v| (d, v)).collect()),
        None => 0,
    }
}

/// `Sender::send` of the `n` bytes at `v`: 0, or 2 if the receiver is gone (the value then
/// dropped with `drop`), or 3 to unwind.
#[unsafe(export_name = "moddil_rt_send")]
pub extern "C" fn send(
    c: u64,
    v: *const u8,
    n: u64,
    drop: Option<DropFn>,
    site: u32,
    tracked: u8,
) -> u8 {
    let c = c.low::<usize>();
    let value = bytes(v, n);
    let mut pending = Some(value);
    let mut sent: Option<u64> = None;
    let mut closed = None;
    let status = waiting(site, tracked != 0, |s, me| {
        if s.sched.cancelled(me) {
            s.sched.start_unwinding(me);
            return Some(3);
        }
        if let Some(k) = sent {
            if !s.sched.taken(c, k) {
                s.sched.block(me, Wait::Taken(c, k));
                return None;
            }
            return Some(if s.sched.receiver_alive(c) { 0 } else { 2 });
        }
        if !s.sched.receiver_alive(c) {
            closed = pending.take();
            return Some(2);
        }
        if !s.sched.can_send(c) {
            s.sched.block(me, Wait::Send(c));
            return None;
        }
        s.sched.used(c, me, true);
        let (k, rendezvous) = s.sched.push(c, pending.take().expect("a value to send"));
        if rendezvous {
            sent = Some(k);
            s.sched.block(me, Wait::Taken(c, k));
            return None;
        }
        Some(0)
    });
    if let (Some(v), Some(d)) = (closed.or(if status == 3 { pending } else { None }), drop) {
        let dropped = drop_all(vec![(d, v)]);
        if dropped != 0 {
            return dropped;
        }
    }
    status
}

/// `Receiver::recv`: 0 and the value at `out`, 5 for `None` (no senders left), or 3 to
/// unwind.
#[unsafe(export_name = "moddil_rt_recv")]
pub extern "C" fn recv(c: u64, out: *mut u8, site: u32, tracked: u8) -> u8 {
    let c = c.low::<usize>();
    waiting(site, tracked != 0, |s, me| {
        if s.sched.cancelled(me) {
            s.sched.start_unwinding(me);
            return Some(3);
        }
        if !s.sched.can_recv(c) {
            s.sched.block(me, Wait::Recv(c));
            return None;
        }
        s.sched.used(c, me, false);
        Some(match s.sched.pop(c) {
            Some(v) => {
                put(&v, out);
                0
            }
            None => 5,
        })
    })
}

/// `__select`'s wait: the first of the `n` operations (each a kind and a handle: 0 receive,
/// 1 send, 2 join, 3 stop) that is ready, by its index; or -1 for a trap, -3 to unwind.
///
/// # Safety
///
/// `ops` points to `n` pairs of words.
#[unsafe(export_name = "moddil_rt_select")]
pub unsafe extern "C" fn select(n: u64, ops: *const u64, site: u32, tracked: u8) -> i64 {
    // SAFETY: as the caller says.
    let raw = unsafe { std::slice::from_raw_parts(ops, 2 * n.low::<usize>()) };
    let ops: Vec<Op> = raw
        .chunks(2)
        .map(|p| match p[0] {
            0 => Op::Recv(p[1].low::<usize>()),
            1 => Op::Send(p[1].low::<usize>()),
            2 => Op::Join(p[1].low::<usize>()),
            _ => Op::Stop,
        })
        .collect();
    let mut chosen = 0;
    let status = waiting(site, tracked != 0, |s, me| {
        if s.sched.cancelled(me) {
            s.sched.start_unwinding(me);
            return Some(3);
        }
        match ops.iter().position(|o| s.sched.op_ready(me, o)) {
            Some(i) => {
                chosen = i;
                Some(0)
            }
            None => {
                s.sched.block(me, Wait::Select(ops.clone()));
                None
            }
        }
    });
    match status {
        0 => chosen.fit::<i64>(),
        3 => -3,
        _ => -1,
    }
}

/// A `select` arm's receive, which is ready: as [`recv`].
#[unsafe(export_name = "moddil_rt_recv_now")]
pub extern "C" fn recv_now(c: u64, out: *mut u8) -> u8 {
    let me = me();
    with(|s| {
        s.sched.used(c.low::<usize>(), me, false);
        popped(s.sched.pop(c.low::<usize>()), out)
    })
}

/// A value received, written to `out`: 0, or 5 for none.
fn popped(v: Option<Vec<u8>>, out: *mut u8) -> u8 {
    match v {
        Some(v) => {
            put(&v, out);
            0
        }
        None => 5,
    }
}

/// A `select` arm's send, which is ready: 0, or 2 if the receiver is gone (the value dropped).
/// On a rendezvous channel the arm is done once the value is received (`task.select.1`): it
/// waits for that, giving 2 if the receiver goes first, or 1 or 3 to trap or unwind.
#[unsafe(export_name = "moddil_rt_send_now")]
pub extern "C" fn send_now(
    c: u64,
    v: *const u8,
    n: u64,
    drop: Option<DropFn>,
    site: u32,
    tracked: u8,
) -> u8 {
    let c = c.low::<usize>();
    let value = bytes(v, n);
    let (closed, sent) = with(|s| {
        if s.sched.receiver_alive(c) {
            s.sched.used(c, me(), true);
            let (k, rendezvous) = s.sched.push(c, value);
            (None, rendezvous.then_some(k))
        } else {
            (Some(value), None)
        }
    });
    if let Some(k) = sent {
        return waiting(site, tracked != 0, |s, me| {
            if s.sched.cancelled(me) {
                s.sched.start_unwinding(me);
                return Some(3);
            }
            if !s.sched.taken(c, k) {
                s.sched.block(me, Wait::Taken(c, k));
                return None;
            }
            Some(if s.sched.receiver_alive(c) { 0 } else { 2 })
        });
    }
    match (closed, drop) {
        (Some(v), Some(d)) => match drop_all(vec![(d, v)]) {
            0 => 2,
            trapped => trapped,
        },
        (Some(_), None) => 2,
        (None, _) => 0,
    }
}
