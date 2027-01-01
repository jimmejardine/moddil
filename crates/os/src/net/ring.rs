//! An `io_uring` for a reactor's sockets: the kernel is handed receives and sends, many in one
//! call, and says when each is done, where a wait for readiness says a socket could be read and
//! then takes a call for each read and each write.
//!
//! Entries are [pushed](Ring::push) by any thread and go to the kernel at the next
//! [`Ring::submit`], or with the reactor's [wait](Ring::wait): so a thread that will wait soon
//! pushes what it has and makes one call for it all. What an entry points to is the kernel's
//! until its completion has come.
//!
//! Where the kernel has them (6.0), a connection's receive **stays asked for**: one entry
//! brings each lot of bytes that comes, in a buffer the kernel picks from the ring's own
//! ([`Bufs`]), which is the ring's again once the bytes are copied out. So a connection that
//! waits holds no buffer of its own, and none is asked for again after each lot.
//!
//! A ring is made only where the kernel has what is needed (5.11: a wait with a time limit, and
//! receives that wait for the socket in the kernel, not on a thread of its own each) and allows
//! one (a container's seccomp filter may not).

#![allow(unsafe_code)]

use moddil_cast::Fit;
use std::cell::UnsafeCell;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::time::Duration;

use io_uring::{IoUring, Probe, cqueue, opcode, squeue, types};
use moddil_sched::Held as _;

use super::Lent;

/// The `user_data` of a cancellation's own completion, which says nothing: what it cancelled
/// has a completion of its own.
const CANCEL: u64 = u64::MAX - 1;

/// The `user_data` of a wake another ring sent ([`Ring::wake_from`]).
const MSG: u64 = u64::MAX - 2;

/// The `user_data` of the wake's own receive.
const WAKE: u64 = u64::MAX;

/// How many entries wait for a submission at most: a push to a full queue submits it first.
const ENTRIES: u32 = 1024;

/// `send`'s flag for no `SIGPIPE` when the peer has closed.
const MSG_NOSIGNAL: i32 = 0x4000;

/// `EINTR`, `EAGAIN`, `ECANCELED` and `ENOBUFS`: an operation that did nothing, to be asked
/// for again. The kernel cancels what a thread handed it when that thread ends, and any thread
/// may have handed over a connection's operation; and a receive that stays asked for ends
/// when the ring's buffers are all out, which they are no more once its turn has copied them.
pub(super) const fn again(res: i32) -> bool {
    res == -4 || res == -11 || res == -125 || res == -105
}

/// `EINVAL`: what a kernel that has no receive that stays asked for says of one.
pub(super) const fn refused(res: i32) -> bool {
    res == -22
}

/// How many buffers a ring has for its receives that stay asked for (a power of two), and
/// how long each is.
const BUFFERS: u16 = 64;
const BUFFER: usize = 4096;

/// The most bytes a ring's buffers hold: what a receive that stays asked for may bring
/// before its turn, and again before a cancellation of it reaches the kernel.
pub(super) const MOST: usize = BUFFERS as usize * BUFFER;

/// The buffers' group, of which a ring has one.
const GROUP: u16 = 0;

/// A ring's buffers, which the kernel picks from for a receive that stays asked for: the
/// list the kernel reads (`entries`, a page's worth and more, with its tail in the first), and
/// the bytes. Neither is freed, as a ring may be dropped with a receive under way.
struct Bufs {
    entries: *mut types::BufRingEntry,
    bytes: *mut u8,
    /// How many buffers were ever given to the kernel: the list's tail. The holder of the
    /// reactor's turn alone gives them.
    tail: AtomicU16,
}

// SAFETY: the list and the bytes are the kernel's and the turn's holder's, one thread at a
// time.
unsafe impl Send for Bufs {}
// SAFETY: as for `Send`.
unsafe impl Sync for Bufs {}

impl Bufs {
    /// Buffers registered with `ring`, if its kernel takes them (5.19).
    fn new(ring: &IoUring) -> Option<Bufs> {
        use std::alloc::{Layout, alloc_zeroed};
        let list = Layout::from_size_align(usize::from(BUFFERS) * 16, 4096).ok()?;
        let all = Layout::from_size_align(usize::from(BUFFERS) * BUFFER, 4096).ok()?;
        // SAFETY: both layouts have a size.
        let (entries, bytes) = unsafe { (alloc_zeroed(list), alloc_zeroed(all)) };
        if entries.is_null() || bytes.is_null() {
            return None;
        }
        let bufs = Bufs {
            entries: entries.cast(),
            bytes,
            tail: AtomicU16::new(0),
        };
        // SAFETY: the list is page-aligned, holds `BUFFERS` entries, and is never freed.
        unsafe {
            ring.submitter()
                .register_buf_ring_with_flags(entries as u64, BUFFERS, GROUP, 0)
                .ok()?;
        }
        for id in 0..BUFFERS {
            bufs.give(id);
        }
        Some(bufs)
    }

    /// Gives buffer `id` to the kernel, to pick: at first, and once its bytes are copied out.
    fn give(&self, id: u16) {
        let tail = self.tail.load(Ordering::Relaxed);
        // SAFETY: the entry is within the list; the kernel reads it only once the tail says
        // it is there. The tail is the first entry's last two bytes, which `set_*` leave.
        unsafe {
            let e = &mut *self.entries.add(usize::from(tail & (BUFFERS - 1)));
            e.set_addr(self.bytes.add(usize::from(id) * BUFFER) as u64);
            e.set_len(BUFFER.fit::<u32>());
            e.set_bid(id);
            let shared = types::BufRingEntry::tail(self.entries).cast::<AtomicU16>();
            (*shared).store(tail.wrapping_add(1), Ordering::Release);
        }
        self.tail.store(tail.wrapping_add(1), Ordering::Relaxed);
    }

    /// The first `n` bytes of buffer `id`, which a completion said the kernel filled.
    fn filled(&self, id: u16, n: usize) -> &[u8] {
        let n = n.min(BUFFER);
        // SAFETY: the kernel has given the buffer back with the completion, and it is not
        // given again until the caller has done with these bytes.
        unsafe { std::slice::from_raw_parts(self.bytes.add(usize::from(id % BUFFERS) * BUFFER), n) }
    }
}

/// Where the wake's bytes are received: the kernel's alone, and never freed, as a ring may be
/// dropped with its receive under way.
struct Sink(&'static UnsafeCell<[u8; 16]>);

// SAFETY: only the kernel writes it, and nothing reads it.
unsafe impl Sync for Sink {}
// SAFETY: as above.
unsafe impl Send for Sink {}

/// The number of `socket`, for a ring.
pub(super) fn fd(socket: &impl AsRawFd) -> i32 {
    socket.as_raw_fd()
}

pub(super) struct Ring {
    ring: IoUring,
    /// Held while an entry is pushed: the submission queue is one.
    push: Mutex<()>,
    /// Whether entries were pushed since the last submission.
    dirty: AtomicBool,
    /// A pair of sockets: a byte written to the second completes the receive on the first,
    /// which ends a wait.
    wake: (UnixStream, UnixStream),
    /// Whether a byte was written and its completion not seen yet: one is enough.
    woken: AtomicBool,
    sink: Sink,
    /// The buffers of its receives that stay asked for, where the kernel has those.
    bufs: Option<Bufs>,
    /// Whether a receive that stays asked for was refused: the kernel has none.
    no_multi: AtomicBool,
    /// Whether one that was to end after so many bytes was refused: the kernel (before 6.17)
    /// has none that does.
    no_limit: AtomicBool,
    /// Whether the kernel sends a completion from one ring to another (5.18).
    msg: bool,
}

/// Whether a completion's `flags` say its receive stays asked for.
pub(super) fn more(flags: u32) -> bool {
    cqueue::more(flags)
}

impl Ring {
    /// A ring, if the kernel has one with what is needed.
    pub(super) fn new() -> Option<Ring> {
        let ring = IoUring::new(ENTRIES).ok()?;
        let p = ring.params();
        // No completion dropped when the queue is full (5.5), a receive that waits for its
        // socket in the kernel (5.7), a wait with a time limit (5.11).
        if !p.is_feature_nodrop() || !p.is_feature_fast_poll() || !p.is_feature_ext_arg() {
            return None;
        }
        let mut probe = Probe::new();
        ring.submitter().register_probe(&mut probe).ok()?;
        let codes = [opcode::Recv::CODE, opcode::Send::CODE];
        if !codes.iter().all(|&c| probe.is_supported(c)) {
            return None;
        }
        let wake = UnixStream::pair().ok()?;
        wake.1.set_nonblocking(true).ok()?;
        let bufs = Bufs::new(&ring);
        let ring = Ring {
            msg: probe.is_supported(opcode::MsgRingData::CODE),
            bufs,
            no_multi: AtomicBool::new(false),
            no_limit: AtomicBool::new(false),
            ring,
            push: Mutex::new(()),
            dirty: AtomicBool::new(false),
            wake,
            woken: AtomicBool::new(false),
            sink: Sink(Box::leak(Box::new(UnsafeCell::new([0; 16])))),
        };
        ring.listen();
        ring.submit();
        Some(ring)
    }

    /// Asks for the next wake's byte.
    fn listen(&self) {
        let e = opcode::Recv::new(
            types::Fd(self.wake.0.as_raw_fd()),
            self.sink.0.get().cast::<u8>(),
            16,
        )
        .build()
        .user_data(WAKE);
        // SAFETY: the sink is never freed, and only the kernel writes it.
        unsafe { self.push(&e) };
    }

    /// Queues `e` for the next submission.
    ///
    /// # Safety
    /// What `e` points to stays where it is, and is not read or written, until the completion
    /// with its `user_data` has come.
    unsafe fn push(&self, e: &squeue::Entry) {
        let _held = self.push.lock().held();
        loop {
            // SAFETY: only the holder of `push` uses the submission queue; the entry's buffer
            // is the caller's promise.
            let mut sq = unsafe { self.ring.submission_shared() };
            if unsafe { sq.push(e) }.is_ok() {
                break;
            }
            drop(sq);
            // Full: what is in it goes to the kernel first.
            if self.ring.submit().is_err() {
                std::thread::yield_now();
            }
        }
        self.dirty.store(true, Ordering::SeqCst);
    }

    /// Whether entries wait for a submission.
    #[cfg(test)]
    pub(super) fn dirty(&self) -> bool {
        self.dirty.load(Ordering::Acquire)
    }

    /// Says nothing waits for a submission, before the queue is looked at for one: a push
    /// after this is either seen by that look, or leaves the ring dirty. The look must not be
    /// taken before the flag is seen cleared by every thread, as a store followed by a load of
    /// another place may be: hence the fence.
    fn clean(&self) -> bool {
        let was = self.dirty.swap(false, Ordering::SeqCst);
        std::sync::atomic::fence(Ordering::SeqCst);
        was
    }

    /// Hands the kernel what was pushed, if anything was.
    pub(super) fn submit(&self) {
        if self.clean() && self.ring.submit().is_err() {
            // Not taken (the kernel was busy): the next submission's.
            self.dirty.store(true, Ordering::Release);
        }
    }

    /// Hands the kernel what was pushed and waits, up to `wait` (for ever if `None`), for a
    /// completion or a [wake](Ring::wake); then `got` is given each completion that has come:
    /// its `user_data`, its result and its flags. Whether a wake was among them. Only for the
    /// holder of the reactor's turn: the completion queue is one.
    pub(super) fn wait(&self, wait: Option<Duration>, got: &mut Vec<(u64, i32, u32)>) -> bool {
        self.clean();
        let s = self.ring.submitter();
        // An error is a wait that ended (its time, a signal) or a kernel too busy to take the
        // entries now, which the next call hands it.
        let taken = match wait {
            Some(d) if d.is_zero() => s.submit(),
            Some(d) => {
                let ts = types::Timespec::new()
                    .sec(d.as_secs())
                    .nsec(d.subsec_nanos());
                s.submit_with_args(1, &types::SubmitArgs::new().timespec(&ts))
            }
            None => s.submit_and_wait(1),
        };
        if taken.is_err() {
            self.dirty.store(true, Ordering::Release);
        }
        // SAFETY: only the holder of the reactor's turn uses the completion queue.
        let done: Vec<(u64, i32, u32)> = unsafe { self.ring.completion_shared() }
            .map(|c| (c.user_data(), c.result(), c.flags()))
            .collect();
        let mut woken = false;
        for (data, res, flags) in done {
            if data == WAKE {
                woken = true;
                // Before what the wake was for is looked at: a wake from now on writes again.
                self.woken.store(false, Ordering::Release);
                self.listen();
            } else if data == MSG {
                woken = true;
                self.woken.store(false, Ordering::Release);
            } else if data == CANCEL {
            } else {
                got.push((data, res, flags));
            }
        }
        woken
    }

    /// Ends the wait under way, or the next.
    pub(super) fn wake(&self) {
        if !self.woken.swap(true, Ordering::AcqRel) {
            let _ = (&self.wake.1).write(&[1]);
        }
    }

    /// As [`Ring::wake`], by a thread that has ring `from` to itself to hand entries to (its
    /// worker's): a completion sent from that ring to this one, where the kernel does that,
    /// in place of a byte through a socket and the receive asked for after it. What `from`
    /// was given before goes to the kernel with it.
    pub(super) fn wake_from(&self, from: &Ring) {
        if !(self.msg && from.msg) || std::ptr::eq(self, from) {
            return self.wake();
        }
        if self.woken.swap(true, Ordering::AcqRel) {
            return;
        }
        let e = opcode::MsgRingData::new(types::Fd(self.ring.as_raw_fd()), 0, MSG, None)
            .build()
            .user_data(CANCEL);
        // SAFETY: the entry points to nothing.
        unsafe { from.push(&e) };
        from.clean();
        if from.ring.submit().is_err() {
            // Not taken now: the byte wakes it, and the entry, later, for nothing.
            from.dirty.store(true, Ordering::Release);
            let _ = (&self.wake.1).write(&[1]);
        }
    }

    /// Asks for bytes of socket `fd`, as many as `to` has at most, when the socket has some:
    /// `to` is lent until the completion with `data` has come.
    pub(super) fn receive(&self, fd: i32, to: &mut Lent, data: u64) {
        let len = u32::try_from(to.bytes.len()).unwrap_or(u32::MAX);
        let e = opcode::Recv::new(types::Fd(fd), to.bytes.as_mut_ptr(), len)
            .build()
            .user_data(data);
        to.lent = true;
        // SAFETY: bytes that are lent are neither touched nor freed (`Lent`).
        unsafe { self.push(&e) };
    }

    /// Whether its receives stay asked for ([`Ring::receive_on`]).
    pub(super) fn stays(&self) -> bool {
        self.bufs.is_some() && !self.no_multi.load(Ordering::Relaxed)
    }

    /// The kernel refused a receive that stays asked for: from now on none is.
    pub(super) fn refuse(&self) {
        self.no_multi.store(true, Ordering::Relaxed);
    }

    /// Whether a receive that stays asked for can be told to end after so many bytes.
    pub(super) fn limits(&self) -> bool {
        self.stays() && !self.no_limit.load(Ordering::Relaxed)
    }

    /// The kernel refused a receive that was to end after so many bytes: from now on none
    /// is told to.
    pub(super) fn refuse_limit(&self) {
        self.no_limit.store(true, Ordering::Relaxed);
    }

    /// Asks for the bytes of socket `fd` as they come, each lot in a buffer of the ring's:
    /// a completion with `data` for each, until one whose flags say there are [no
    /// more](more), which comes once `limit` bytes have, if that is not 0 (where the ring
    /// [limits](Ring::limits)). Nothing is lent.
    pub(super) fn receive_on(&self, fd: i32, data: u64, limit: u32) {
        let e = opcode::RecvMulti::new(types::Fd(fd), GROUP)
            .total_len(limit)
            .build()
            .user_data(data);
        // SAFETY: the entry points to nothing of the caller's.
        unsafe { self.push(&e) };
    }

    /// The bytes a completion with `res` and `flags` brought in a buffer of the ring's, if it
    /// brought one: `then` is given them, and the buffer is the kernel's to pick again. Only
    /// for the holder of the reactor's turn.
    pub(super) fn brought(&self, res: i32, flags: u32, then: impl FnOnce(&[u8])) {
        if let (Some(bufs), Some(id)) = (&self.bufs, cqueue::buffer_select(flags)) {
            then(bufs.filled(id, usize::try_from(res).unwrap_or(0)));
            bufs.give(id);
        }
    }

    /// Asks for the operation whose completion has `data` to be ended: its completion then
    /// comes with what it did before that, or as one that did nothing ([`again`]).
    pub(super) fn cancel(&self, data: u64) {
        let e = opcode::AsyncCancel::new(data).build().user_data(CANCEL);
        // SAFETY: the entry points to nothing.
        unsafe { self.push(&e) };
    }

    /// Asks for the bytes of `from` after the first `at` to be sent on socket `fd`, when it has
    /// room: the completion with `data` says how many were, and `from` is lent until it has
    /// come.
    pub(super) fn send(&self, fd: i32, from: &mut Lent, at: usize, data: u64) {
        let rest = &from.bytes[at..];
        let len = u32::try_from(rest.len()).unwrap_or(u32::MAX);
        let e = opcode::Send::new(types::Fd(fd), rest.as_ptr(), len)
            .flags(MSG_NOSIGNAL)
            .build()
            .user_data(data);
        from.lent = true;
        // SAFETY: bytes that are lent are neither touched nor freed (`Lent`).
        unsafe { self.push(&e) };
    }
}
