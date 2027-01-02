//! The OS does the operation: its engine ([`engine`], the platform's) is given each one under
//! way, and says when it has completed.

#![allow(unsafe_code)]

use moddil_sched::Held as _;
use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use super::Op;
use crate::files::Handle;

#[cfg_attr(target_os = "linux", path = "uring.rs")]
#[cfg_attr(windows, path = "iocp.rs")]
pub(super) mod engine;

/// The most bytes one read, or one step of a write, asks the OS for.
const CHUNK: usize = 1 << 30;

/// What an operation is, without its bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Read,
    Write,
    Sync { data_only: bool },
}

/// An operation under way, shared by its caller, the OS's side here, and the OS.
pub(crate) struct Shared {
    pub(crate) file: Handle,
    pub(crate) kind: Kind,
    pub(crate) at: Option<u64>,
    /// A read's bytes, as many as asked for, or a write's.
    pub(crate) buf: UnsafeCell<Vec<u8>>,
    /// How many of a write's bytes are written.
    pub(crate) written: AtomicUsize,
    /// Whether it has been asked to end ([`Ends`]): set before the OS is asked, and read by
    /// the OS's side after it submits a step, so that no step is left under way uncancelled.
    pub(super) cancelling: AtomicBool,
    pub(super) result: AtomicI64,
    wake: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

// SAFETY: the buffer is the OS's while the operation is under way, and the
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
        let wake = self.wake.lock().held().take();
        if let Some(w) = wake {
            w();
        }
    }

    /// Whether the operation has been asked to end.
    pub(super) fn cancelling(&self) -> bool {
        self.cancelling.load(Ordering::SeqCst)
    }

    /// The buffer's length.
    pub(crate) fn len(&self) -> usize {
        // SAFETY: its length does not change while the operation is under way.
        unsafe { (*self.buf.get()).len() }
    }

    /// Where the buffer's bytes from `from` are.
    pub(crate) fn ptr(&self, from: usize) -> *mut u8 {
        // SAFETY: `from` is within the buffer, which does not move while the operation is
        // under way.
        unsafe { (*self.buf.get()).as_mut_ptr().add(from) }
    }
}

/// An operation submitted ([`submit`]).
pub struct Pending {
    shared: Arc<Shared>,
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
        self.shared.cancel(self.id);
    }

    /// What cancels it, for another thread to keep.
    #[must_use]
    pub fn canceller(&self) -> Canceller {
        Canceller::of(self.shared.clone(), self.id)
    }
}

/// What can be cancelled by the number it was given when it was started.
pub(super) trait Ends: Send + Sync {
    /// Asks the OS to end it, number `id`, if it has not completed.
    fn cancel(&self, id: u64);
}

impl Ends for Shared {
    fn cancel(&self, id: u64) {
        if self.result.load(Ordering::Acquire) != UNDONE {
            return;
        }
        self.cancelling.store(true, Ordering::SeqCst);
        engine::cancel(self, id);
    }
}

/// What cancels an operation or a walk under way, as [`Pending::cancel`] and
/// [`super::Walked::cancel`] do: kept by whoever may have to end it while its caller waits.
/// Cancelling one that has completed does nothing.
#[derive(Clone)]
pub struct Canceller(Arc<dyn Ends>, u64);

impl Canceller {
    pub(super) fn of(what: Arc<dyn Ends>, id: u64) -> Canceller {
        Canceller(what, id)
    }

    /// Asks the OS to end it soon.
    pub fn cancel(&self) {
        self.0.cancel(self.1);
    }
}

/// How this process does file I/O while its tasks go on: `"io_uring"`, `"iocp"`, or
/// `"threads"`, the blocking executor's.
#[must_use]
pub fn backend() -> &'static str {
    if engine::there() {
        engine::NAME
    } else {
        "threads"
    }
}

/// Whether the environment asks for the threads' way (`MODDIL_FILE_IO=threads`).
fn threads_asked() -> bool {
    moddil_env::FILE_IO.is("threads")
}

/// Whether [`submit`] can do an operation on `file` (`sync`: a sync): if not, the caller does it
/// on a thread that may wait.
#[must_use]
pub fn able(file: &Handle, sync: bool) -> bool {
    engine::able(file, sync)
}

/// Submits `op` on `file`, which [`able`] said can be: `wake` is called, on a thread of the
/// OS's side, once it has completed, or at once if it failed to start.
#[must_use]
pub fn submit(file: &Handle, op: Op, wake: Box<dyn FnOnce() + Send>) -> Pending {
    let shared = made(file, op, wake);
    let id = engine::start(&shared);
    Pending { shared, id }
}

/// Operation `op` on `file`, not yet under way.
pub(super) fn made(file: &Handle, op: Op, wake: Box<dyn FnOnce() + Send>) -> Arc<Shared> {
    let (kind, at, buf) = match op {
        Op::Read { at, len } => (Kind::Read, at, vec![0; len.min(CHUNK)]),
        Op::Write { at, bytes } => (Kind::Write, at, bytes),
        Op::Sync { data_only } => (Kind::Sync { data_only }, None, Vec::new()),
    };
    Arc::new(Shared {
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
