//! Reads, writes and syncs of an open file that the OS does while the caller goes on: a runtime's
//! task gives up its turn, other tasks run, and the OS's completion wakes it.
//!
//! - On Linux, `io_uring`: one ring a process, whose completions a thread of its own waits for.
//!   Where the kernel has none, or refuses it (a container's seccomp filter), or lacks what is
//!   needed (5.6's reads and writes at the file's position), nothing here is [`able`] to, and a
//!   runtime does the operation on a thread of its blocking executor instead.
//! - On Windows, a completion port of its own, with a thread waiting on it (`mio`'s port is its
//!   own, and not shared): each file is opened for overlapped I/O, so reads and writes go there.
//!   Windows has no overlapped flush, so a sync goes to the blocking executor.
//! - Elsewhere (macOS, FreeBSD), whose kqueue has no file I/O worth having, nothing is: the
//!   blocking executor does each operation.
//!
//! On Linux the ring opens files too, and says what is at a path ([`Walk`]): a path's steps are
//! `openat2`s, those beneath a root's directory kept there by the kernel (`RESOLVE_BENEATH`).
//!
//! `MODDIL_FILE_IO=threads` in the environment makes nothing able to, everywhere: so the
//! threads' way is tested where the OS's would be taken.
//!
//! The bytes a read gives and a write takes are the operation's own ([`Pending`]): the OS reads
//! and writes them, never the caller's buffer, so a task abandoned while the OS is at work (its
//! run ended by a trap) leaves the OS nothing freed to write to.
//!
//! # Cancelling
//!
//! A [`Pending`], or a [`Walked`], can be cancelled ([`Pending::cancel`], or through its
//! [`Canceller`], from any thread): the OS is asked to end the operation soon
//! (`IORING_OP_ASYNC_CANCEL`, `CancelIoEx`), and what the caller is woken with is still the
//! operation's own completion, whichever way it went:
//!
//! - The OS had done it, or does it all the same (a file on a disk is seldom interrupted): it
//!   has happened, and its result is the one it would have had. A read's bytes are given and the
//!   position is past them; a write is written.
//! - The OS ended it with nothing done: [`CANCELLED`](crate::files::CANCELLED). No byte left
//!   what was read from (a pipe's are there for the next read), and the position is where it was.
//! - A write the OS took some of, and was then cancelled, is `CANCELLED` too: the first bytes
//!   of it are written, in order, and the position is past them, as a write that failed part of
//!   the way leaves it. A read cancelled after it took bytes gives them.
//! - A walk cancelled between two steps, or in one, ends `CANCELLED`, and what it had opened is
//!   closed; one whose last step the kernel had done has opened its file.
//!
//! Nothing of an operation is freed, and its file is not closed, before its own completion has
//! come: the ring and the port each hold every operation under way (its bytes, its `OVERLAPPED`
//! and its file's [`Handle`]) until then, whatever its caller does meanwhile: cancels it, drops
//! its [`Pending`], closes the file's number, or ends.

#![allow(unsafe_code)]

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use crate::files::Handle;

#[cfg(target_os = "linux")]
mod uring;

#[cfg(target_os = "linux")]
mod walk;

#[cfg(windows)]
mod iocp;

#[cfg(all(test, any(target_os = "linux", windows)))]
pub(crate) mod cancel_tests;

/// The most bytes one read, or one step of a write, asks the OS for.
const CHUNK: usize = 1 << 30;

/// What an operation does.
pub enum Op {
    /// Reads up to `len` bytes, at offset `at` or at the file's position (which moves on).
    Read {
        /// Where.
        at: Option<u64>,
        /// How many bytes at most.
        len: usize,
    },
    /// Writes all of `bytes`, at offset `at` or at the file's position (at its end, for a file
    /// open for appending).
    Write {
        /// Where.
        at: Option<u64>,
        /// What.
        bytes: Vec<u8>,
    },
    /// Has the file's data, and its metadata unless `data_only`, reach the device.
    Sync {
        /// Only the data.
        data_only: bool,
    },
}

/// What an operation is, without its bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Read,
    Write,
    Sync { data_only: bool },
}

/// An operation under way, shared by its caller, the OS's side here, and the OS.
#[repr(C)]
pub(crate) struct Shared {
    /// What the OS fills in, on Windows: first, so that a completion's `OVERLAPPED` is its
    /// operation's.
    #[cfg(windows)]
    pub(crate) ov: UnsafeCell<windows_sys::Win32::System::IO::OVERLAPPED>,
    pub(crate) file: Handle,
    pub(crate) kind: Kind,
    pub(crate) at: Option<u64>,
    /// A read's bytes, as many as asked for, or a write's.
    pub(crate) buf: UnsafeCell<Vec<u8>>,
    /// How many of a write's bytes are written.
    pub(crate) written: AtomicUsize,
    /// Whether it has been asked to end ([`cancel`]): set before the OS is asked, and read by
    /// the OS's side after it submits a step, so that no step is left under way uncancelled.
    cancelling: AtomicBool,
    result: AtomicI64,
    wake: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

// SAFETY: the buffer and the `OVERLAPPED` are the OS's while the operation is under way, and the
// caller reads the buffer only once it has completed ([`Pending::result`], with `Acquire`).
unsafe impl Send for Shared {}
// SAFETY: as above.
unsafe impl Sync for Shared {}

/// The result an operation not completed has.
const UNDONE: i64 = i64::MIN;

impl Shared {
    /// The operation has completed with `r`: its caller is woken.
    pub(crate) fn finish(&self, r: i64) {
        self.result.store(r, Ordering::Release);
        let wake = self
            .wake
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(w) = wake {
            w();
        }
    }

    /// Whether the operation has been asked to end.
    #[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
    pub(crate) fn cancelling(&self) -> bool {
        self.cancelling.load(Ordering::SeqCst)
    }

    /// The buffer's length.
    #[cfg(any(target_os = "linux", windows))]
    pub(crate) fn len(&self) -> usize {
        // SAFETY: its length does not change while the operation is under way.
        unsafe { (*self.buf.get()).len() }
    }

    /// Where the buffer's bytes from `from` are.
    #[cfg(any(target_os = "linux", windows))]
    pub(crate) fn ptr(&self, from: usize) -> *mut u8 {
        // SAFETY: `from` is within the buffer, which does not move while the operation is
        // under way.
        unsafe { (*self.buf.get()).as_mut_ptr().add(from) }
    }
}

/// An operation submitted ([`submit`]).
pub struct Pending {
    shared: Arc<Shared>,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    id: u64,
}

impl Pending {
    /// Its result, once it has completed: how many bytes a read gave, 0 for a write or a sync,
    /// or an error code (`os.file.2`), [`CANCELLED`](crate::files::CANCELLED) for one cancelled
    /// before the OS had done it.
    #[must_use]
    pub fn result(&self) -> Option<i64> {
        let r = self.shared.result.load(Ordering::Acquire);
        (r != UNDONE).then_some(r)
    }

    /// The bytes a completed read gave, copied into `out`: its result.
    #[must_use]
    pub fn read_into(&self, out: &mut [u8]) -> i64 {
        let Some(r) = self.result() else {
            return crate::files::OTHER;
        };
        if let Ok(n) = usize::try_from(r) {
            let n = n.min(out.len());
            // SAFETY: the operation has completed, so the OS is done with the buffer.
            out[..n].copy_from_slice(unsafe { &(&*self.shared.buf.get())[..n] });
        }
        r
    }

    /// Asks the OS to end the operation soon, if it has not completed: it then completes as the
    /// module says (cancelled with nothing done, or done all the same), and its bytes stay the
    /// operation's until it has.
    pub fn cancel(&self) {
        cancel(&self.shared, self.id);
    }

    /// What cancels it, for another thread to keep.
    #[must_use]
    pub fn canceller(&self) -> Canceller {
        Canceller(Target::File(self.shared.clone(), self.id))
    }
}

/// Asks the OS to end operation `s`, number `id`, if it has not completed.
fn cancel(s: &Arc<Shared>, id: u64) {
    if s.result.load(Ordering::Acquire) != UNDONE {
        return;
    }
    s.cancelling.store(true, Ordering::SeqCst);
    let _ = id;
    #[cfg(target_os = "linux")]
    uring::cancel(id);
    #[cfg(windows)]
    iocp::cancel(s);
}

/// What cancels an operation or a walk under way, as [`Pending::cancel`] and [`Walked::cancel`]
/// do: kept by whoever may have to end it while its caller waits. Cancelling one that has
/// completed does nothing.
#[derive(Clone)]
pub struct Canceller(Target);

#[derive(Clone)]
enum Target {
    File(Arc<Shared>, u64),
    #[cfg(target_os = "linux")]
    Walk(Arc<walk::WalkShared>, u64),
}

impl Canceller {
    /// Asks the OS to end it soon.
    pub fn cancel(&self) {
        match &self.0 {
            Target::File(s, id) => cancel(s, *id),
            #[cfg(target_os = "linux")]
            Target::Walk(w, id) => cancel_walk(w, *id),
        }
    }
}

/// Asks the kernel to end walk `w`, number `id`, if it has not ended.
#[cfg(target_os = "linux")]
fn cancel_walk(w: &walk::WalkShared, id: u64) {
    if w.cancel() {
        uring::cancel(id);
    }
}

/// What a [`Walk`] ends with where the kernel could not say whether a step stays beneath its
/// directory (one above it was renamed meanwhile): the caller resolves the path the other way.
#[cfg(target_os = "linux")]
pub const AGAIN: i64 = i64::MIN + 1;

/// A path to open a step at a time, each step resolved in the directory the one before opened
/// (the first as the OS resolves it): what [`crate::files::Paths::walk_open`] and
/// [`crate::files::Paths::walk_stat`] make, for [`submit_walk`].
#[cfg(target_os = "linux")]
pub struct Walk(Arc<walk::WalkShared>);

#[cfg(target_os = "linux")]
impl Walk {
    /// A walk of `steps`, each a path and whether it stays beneath the directory before it, the
    /// last opened with the `open` flags `flags`: none for a path that names nothing (a NUL in
    /// it, or no step).
    pub(crate) fn new(steps: &[(std::path::PathBuf, bool)], flags: i32) -> Option<Walk> {
        walk::WalkShared::new(steps, flags).map(|w| Walk(Arc::new(w)))
    }
}

/// A walk submitted ([`submit_walk`]).
#[cfg(target_os = "linux")]
pub struct Walked {
    shared: Arc<walk::WalkShared>,
    id: u64,
}

#[cfg(target_os = "linux")]
impl Walked {
    /// What it ended with, once: the file its last step opened, or an error code (`os.file.2`,
    /// or [`AGAIN`]). None before it has ended.
    #[must_use]
    pub fn take(&self) -> Option<Result<std::fs::File, i64>> {
        self.shared.take()
    }

    /// Asks the kernel to end the step under way soon: the walk then ends
    /// [`CANCELLED`](crate::files::CANCELLED), what it had opened closed, unless the kernel had
    /// done its last step, whose file it then gives.
    pub fn cancel(&self) {
        cancel_walk(&self.shared, self.id);
    }

    /// What cancels it, for another thread to keep.
    #[must_use]
    pub fn canceller(&self) -> Canceller {
        Canceller(Target::Walk(self.shared.clone(), self.id))
    }
}

/// Whether [`submit_walk`] can open a path: the ring is there, and has `openat2`.
#[cfg(target_os = "linux")]
#[must_use]
pub fn able_walk() -> bool {
    uring::ring().is_some_and(uring::Ring::walks)
}

/// Submits `walk`, which [`able_walk`] said can be: `wake` is called, on the ring's thread,
/// once it has ended.
#[cfg(target_os = "linux")]
#[must_use]
pub fn submit_walk(walk: Walk, wake: Box<dyn FnOnce() + Send>) -> Walked {
    walk.0.on_end(wake);
    let id = uring::start_walk(&walk.0);
    Walked { shared: walk.0, id }
}

/// How this process does file I/O while its tasks go on: `"io_uring"`, `"iocp"`, or
/// `"threads"`, the blocking executor's.
#[must_use]
pub fn backend() -> &'static str {
    #[cfg(target_os = "linux")]
    if uring::ring().is_some() {
        return "io_uring";
    }
    #[cfg(windows)]
    if iocp::port().is_some() {
        return "iocp";
    }
    "threads"
}

/// Whether the environment asks for the threads' way (`MODDIL_FILE_IO=threads`).
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
fn threads_asked() -> bool {
    std::env::var("MODDIL_FILE_IO").is_ok_and(|v| v == "threads")
}

/// Whether [`submit`] can do an operation on `file` (`sync`: a sync): if not, the caller does it
/// on a thread that may wait.
#[must_use]
pub fn able(file: &Handle, sync: bool) -> bool {
    let _ = (file, sync);
    #[cfg(target_os = "linux")]
    return uring::ring().is_some();
    #[cfg(windows)]
    return iocp::able(file, sync);
    #[cfg(not(any(target_os = "linux", windows)))]
    false
}

/// Submits `op` on `file`, which [`able`] said can be: `wake` is called, on a thread of the
/// OS's side, once it has completed, or at once if it failed to start.
#[must_use]
pub fn submit(file: &Handle, op: Op, wake: Box<dyn FnOnce() + Send>) -> Pending {
    let shared = made(file, op, wake);
    #[cfg(target_os = "linux")]
    let id = uring::start(&shared);
    #[cfg(windows)]
    let id = {
        iocp::start(&shared);
        0
    };
    #[cfg(not(any(target_os = "linux", windows)))]
    let id = {
        shared.finish(crate::files::OTHER);
        0
    };
    Pending { shared, id }
}

/// Operation `op` on `file`, not yet under way.
fn made(file: &Handle, op: Op, wake: Box<dyn FnOnce() + Send>) -> Arc<Shared> {
    let (kind, at, buf) = match op {
        Op::Read { at, len } => (Kind::Read, at, vec![0; len.min(CHUNK)]),
        Op::Write { at, bytes } => (Kind::Write, at, bytes),
        Op::Sync { data_only } => (Kind::Sync { data_only }, None, Vec::new()),
    };
    Arc::new(Shared {
        #[cfg(windows)]
        // SAFETY: an `OVERLAPPED` of zeros is a valid one.
        ov: UnsafeCell::new(unsafe { std::mem::zeroed() }),
        file: file.clone(),
        kind,
        at,
        buf: UnsafeCell::new(buf),
        written: AtomicUsize::new(0),
        cancelling: AtomicBool::new(false),
        result: AtomicI64::new(UNDONE),
        wake: Mutex::new(Some(wake)),
    })
}

#[cfg(test)]
mod tests;
