//! An `io_uring` for a reactor's sockets: the kernel is handed receives and sends, many in one
//! call, and says when each is done, where a wait for readiness says a socket could be read and
//! then takes a call for each read and each write.
//!
//! Entries are [pushed](Ring::push) by any thread and go to the kernel at the next
//! [`Ring::submit`], or with the reactor's [wait](Ring::wait): so a thread that will wait soon
//! pushes what it has and makes one call for it all. What an entry points to is the kernel's
//! until its completion has come.
//!
//! A ring is made only where the kernel has what is needed (5.11: a wait with a time limit, and
//! receives that wait for the socket in the kernel, not on a thread of its own each) and allows
//! one (a container's seccomp filter may not).

#![allow(unsafe_code)]

use std::cell::UnsafeCell;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use io_uring::{IoUring, Probe, opcode, squeue, types};

use super::{Lent, lock};

/// The `user_data` of a cancellation's own completion, which says nothing: what it cancelled
/// has a completion of its own.
const CANCEL: u64 = u64::MAX - 1;

/// The `user_data` of the wake's own receive.
const WAKE: u64 = u64::MAX;

/// How many entries wait for a submission at most: a push to a full queue submits it first.
const ENTRIES: u32 = 1024;

/// `send`'s flag for no `SIGPIPE` when the peer has closed.
const MSG_NOSIGNAL: i32 = 0x4000;

/// `EINTR`, `EAGAIN` and `ECANCELED`: an operation that did nothing, to be asked for again.
/// The kernel cancels what a thread handed it when that thread ends, and any thread may have
/// handed over a connection's operation.
pub(super) const fn again(res: i32) -> bool {
    res == -4 || res == -11 || res == -125
}

/// Where the wake's bytes are received: the kernel's alone, and never freed, as a ring may be
/// dropped with its receive under way.
struct Sink(&'static UnsafeCell<[u8; 16]>);

// SAFETY: only the kernel writes it, and nothing reads it.
unsafe impl Sync for Sink {}
// SAFETY: as above.
unsafe impl Send for Sink {}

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
        let ring = Ring {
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
        let _held = lock(&self.push);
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
    /// its `user_data` and its result. Whether a wake was among them. Only for the holder of
    /// the reactor's turn: the completion queue is one.
    pub(super) fn wait(&self, wait: Option<Duration>, got: &mut Vec<(u64, i32)>) -> bool {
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
        let done: Vec<(u64, i32)> = unsafe { self.ring.completion_shared() }
            .map(|c| (c.user_data(), c.result()))
            .collect();
        let mut woken = false;
        for (data, res) in done {
            if data == WAKE {
                woken = true;
                // Before what the wake was for is looked at: a wake from now on writes again.
                self.woken.store(false, Ordering::Release);
                self.listen();
            } else if data == CANCEL {
            } else {
                got.push((data, res));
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
