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
//! `MODDIL_FILE_IO=threads` in the environment makes nothing able to, everywhere: so the
//! threads' way is tested where the OS's would be taken.
//!
//! The bytes a read gives and a write takes are the operation's own ([`Pending`]): the OS reads
//! and writes them, never the caller's buffer, so a task abandoned while the OS is at work (its
//! run ended by a trap) leaves the OS nothing freed to write to. A [`Pending`] can be
//! [cancelled](Pending::cancel), where the OS can: the operation then ends sooner, with an error.

#![allow(unsafe_code)]

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use crate::files::Handle;

#[cfg(target_os = "linux")]
mod uring;

#[cfg(windows)]
mod iocp;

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
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    id: u64,
}

impl Pending {
    /// Its result, once it has completed: how many bytes a read gave, 0 for a write or a sync,
    /// or an error code (`os.file.2`).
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

    /// Asks the OS to end the operation soon, if it has not completed: it then completes with
    /// an error, and its bytes stay the operation's until it has.
    pub fn cancel(&self) {
        if self.result().is_some() {
            return;
        }
        #[cfg(target_os = "linux")]
        uring::cancel(self.id);
        #[cfg(windows)]
        iocp::cancel(&self.shared);
    }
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
    let (kind, at, buf) = match op {
        Op::Read { at, len } => (Kind::Read, at, vec![0; len.min(CHUNK)]),
        Op::Write { at, bytes } => (Kind::Write, at, bytes),
        Op::Sync { data_only } => (Kind::Sync { data_only }, None, Vec::new()),
    };
    let shared = Arc::new(Shared {
        #[cfg(windows)]
        // SAFETY: an `OVERLAPPED` of zeros is a valid one.
        ov: UnsafeCell::new(unsafe { std::mem::zeroed() }),
        file: file.clone(),
        kind,
        at,
        buf: UnsafeCell::new(buf),
        written: AtomicUsize::new(0),
        result: AtomicI64::new(UNDONE),
        wake: Mutex::new(Some(wake)),
    });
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

#[cfg(test)]
mod tests {
    use super::{Op, able, backend, submit};
    use crate::files::{AMBIENT, Files, READ, WRITE};
    use std::sync::mpsc;

    /// Submits `op` and waits for it: its result, and the bytes a read gave.
    fn done(f: &crate::files::Handle, op: Op) -> (i64, Vec<u8>) {
        let len = match &op {
            Op::Read { len, .. } => *len,
            _ => 0,
        };
        assert!(
            able(f, matches!(op, Op::Sync { .. })),
            "able, with {}",
            backend()
        );
        let (tx, rx) = mpsc::channel();
        let p = submit(f, op, Box::new(move || tx.send(()).expect("sent")));
        rx.recv().expect("woken");
        let mut out = vec![0; len];
        let r = p.read_into(&mut out);
        out.truncate(usize::try_from(r).unwrap_or(0));
        (r, out)
    }

    #[test]
    fn reads_writes_and_syncs_complete_on_the_os_side() {
        if backend() == "threads" {
            eprintln!("skipped: this OS does file I/O on threads");
            return;
        }
        let dir = std::env::temp_dir().join(format!("moddil-os-aio-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a directory");
        let path = dir.join("a.txt").to_string_lossy().into_owned();
        let mut files = Files::default();
        let w = files.open(AMBIENT, &path, WRITE);
        let h = files.handle(w).expect("open");
        let write = |at, b: &[u8]| Op::Write {
            at,
            bytes: b.to_vec(),
        };
        assert_eq!(done(&h, write(None, b"hello, ")).0, 0);
        assert_eq!(done(&h, write(None, b"world")).0, 0);
        assert_eq!(done(&h, write(Some(0), b"J")).0, 0);
        // Windows has no overlapped sync: its blocking executor's thread does it.
        let sync = Op::Sync { data_only: false };
        if able(&h, true) {
            assert_eq!(done(&h, sync).0, 0);
        }
        assert_eq!(h.seek(0, crate::files::CURRENT), 12);
        files.close(w);
        let r = files.open(AMBIENT, &path, READ);
        let h = files.handle(r).expect("open");
        assert_eq!(
            done(&h, Op::Read { at: None, len: 5 }),
            (5, b"Jello".to_vec())
        );
        assert_eq!(
            done(
                &h,
                Op::Read {
                    at: Some(7),
                    len: 9
                }
            ),
            (5, b"world".to_vec())
        );
        assert_eq!(h.seek(0, crate::files::CURRENT), 5);
        assert_eq!(
            done(&h, Op::Read { at: None, len: 64 }),
            (7, b", world".to_vec())
        );
        assert_eq!(done(&h, Op::Read { at: None, len: 64 }), (0, Vec::new()));
        // A write to a file open for reading fails, as the OS's does.
        assert!(done(&h, write(None, b"x")).0 < 0);
    }
}
