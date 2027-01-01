//! A channel's state: what it holds, and who is at its ends.

use std::collections::VecDeque;

/// How many of the tasks that have sent on a channel it keeps.
const USERS: usize = 8;

/// A channel: its values in order, how many it holds, how many senders it has, whether its
/// receiver is alive, and how many values have been sent and received.
pub(crate) struct Channel<V> {
    /// The values, each with the task that sent it, if known.
    values: VecDeque<(V, Option<usize>)>,
    capacity: usize,
    senders: usize,
    receiver: bool,
    sent: u64,
    received: u64,
    /// The tasks that have sent on it, or waited to, the latest last: up to [`USERS`].
    sent_by: Vec<usize>,
    /// The task that last received from it, or waited to.
    received_by: Option<usize>,
    /// The tasks known to hold a sender of it, each with how many, the latest last: up to
    /// [`USERS`].
    senders_at: Vec<(usize, u32)>,
    /// The task known to hold its receiver.
    receiver_at: Option<usize>,
}

impl<V> Channel<V> {
    /// One holding up to `capacity` values, with one sender and its receiver.
    pub(crate) fn new(capacity: usize) -> Self {
        Channel {
            values: VecDeque::new(),
            capacity,
            senders: 1,
            receiver: true,
            sent: 0,
            received: 0,
            sent_by: Vec::new(),
            received_by: None,
            senders_at: Vec::new(),
            receiver_at: None,
        }
    }

    /// It has another sender.
    pub(crate) fn add_sender(&mut self) {
        self.senders += 1;
    }

    /// One of its senders is gone.
    pub(crate) fn drop_sender(&mut self) {
        self.senders -= 1;
    }

    /// How many senders it has.
    #[cfg(test)]
    pub(crate) fn senders(&self) -> usize {
        self.senders
    }

    /// Nothing sends on it.
    pub(crate) fn close(&mut self) {
        self.senders = 0;
    }

    /// Its receiver is gone: what it holds is given back.
    pub(crate) fn drop_receiver(&mut self) -> Vec<V> {
        self.receiver = false;
        self.values.drain(..).map(|(v, _)| v).collect()
    }

    /// Whether its receiver is alive.
    pub(crate) fn has_receiver(&self) -> bool {
        self.receiver
    }

    /// Whether a `send` can go ahead: it has room, or its receiver is gone.
    pub(crate) fn can_send(&self) -> bool {
        !self.receiver || self.values.len() < self.capacity.max(1)
    }

    /// Whether a `recv` can go ahead: it holds a value, or has no senders.
    pub(crate) fn can_recv(&self) -> bool {
        !self.values.is_empty() || self.senders == 0
    }

    /// Takes `v` in, for which it has room: the number it is among those sent, and whether the
    /// sender waits for it to be received (a rendezvous).
    pub(crate) fn push(&mut self, v: V) -> (u64, bool) {
        // Its sender said so just before ([`Channel::used`]).
        self.values.push_back((v, self.sent_by.last().copied()));
        self.sent += 1;
        (self.sent, self.capacity == 0)
    }

    /// Its next value, if it has one, with the task that sent it, if known.
    pub(crate) fn pop(&mut self) -> Option<(V, Option<usize>)> {
        let v = self.values.pop_front()?;
        self.received += 1;
        Some(v)
    }

    /// Whether the `n`th value sent has been received, or cannot be.
    pub(crate) fn taken(&self, n: u64) -> bool {
        self.received >= n || !self.receiver
    }

    /// Task `t` holds one of its senders more.
    pub(crate) fn sender_held(&mut self, t: usize) {
        let at = &mut self.senders_at;
        let n = (at.iter().position(|&(s, _)| s == t)).map_or(0, |i| at.remove(i).1);
        if at.len() == USERS {
            at.remove(0);
        }
        at.push((t, n + 1));
    }

    /// Task `t` holds one of its senders fewer, if it was known to hold one.
    pub(crate) fn sender_let_go(&mut self, t: usize) {
        let at = &mut self.senders_at;
        if let Some(i) = at.iter().position(|&(s, _)| s == t) {
            at[i].1 -= 1;
            if at[i].1 == 0 {
                at.remove(i);
            }
        }
    }

    /// Task `t` holds its receiver.
    pub(crate) fn receiver_held(&mut self, t: usize) {
        self.receiver_at = Some(t);
    }

    /// Task `t` sends on it (`sends`), or receives from it.
    pub(crate) fn used(&mut self, t: usize, sends: bool) {
        if !sends {
            self.received_by = Some(t);
        } else if self.sent_by.last() != Some(&t) {
            self.sent_by.retain(|&s| s != t);
            if self.sent_by.len() == USERS {
                self.sent_by.remove(0);
            }
            self.sent_by.push(t);
        }
    }

    /// The task that last received from it, or waited to.
    pub(crate) fn received_by(&self) -> Option<usize> {
        self.received_by
    }

    /// The tasks a receiver may be waiting for: those known to hold a sender, then those that
    /// have sent. A deadlock's report follows them last first: those that have sent, then the
    /// latest to hold a sender (a task lent one by the task that made the channel, before that
    /// task, which waits for its scope).
    pub(crate) fn at_senders(&self) -> Vec<usize> {
        let mut ts: Vec<usize> = self.senders_at.iter().map(|&(s, _)| s).collect();
        for s in &self.sent_by {
            if !ts.contains(s) {
                ts.push(*s);
            }
        }
        ts
    }

    /// The tasks a sender may be waiting for: the one known to hold the receiver, then the last
    /// to receive.
    pub(crate) fn at_receiver(&self) -> Vec<usize> {
        let mut ts: Vec<usize> = self.receiver_at.into_iter().collect();
        if self.received_by != self.receiver_at {
            ts.extend(self.received_by);
        }
        ts
    }
}
