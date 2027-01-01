//! A completion port of the process's own, started at the first file operation that asks for
//! it, with a thread waiting on it. A file is tied to it at its first read or write here; each
//! operation under way is an [`Issued`], whose first field is its `OVERLAPPED`, kept in `ops` by
//! its address, its number, until its completion comes. A file opened for overlapped I/O has no position of the OS's: a
//! read or write at the position uses the one [`crate::files`] keeps, and moves it on once it
//! has completed, past the bytes it read or wrote, those of a write that failed or was cancelled
//! part of the way too.
//!
//! An operation is cancelled by `CancelIoEx` of its `OVERLAPPED`, once it is marked as asked to
//! end. What says how it went is its own completion: `ERROR_OPERATION_ABORTED` for one the OS
//! ended, with the bytes it had moved by then, or the completion it would have had anyway. The
//! thread that issues the rest of a write looks at the mark after it has, and cancels that step
//! if it is set: so no step stays under way that nothing has asked to end.

#![allow(unsafe_code)]

use moddil_cast::Fit;
use moddil_sched::Held as _;
use std::cell::UnsafeCell;
use std::collections::HashMap;
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};

use windows_sys::Win32::Foundation::{
    ERROR_HANDLE_EOF, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows_sys::Win32::System::IO::{
    CancelIoEx, CreateIoCompletionPort, GetQueuedCompletionStatus, OVERLAPPED,
};
use windows_sys::Win32::System::Threading::INFINITE;

use super::{CHUNK, Kind, Shared};
use crate::files::{CANCELLED, OTHER, code};
use crate::sys::overlapped::{END, overlapped};

/// An operation under way, and what the OS fills in of it: first, so that a completion's
/// `OVERLAPPED` is at its operation's address.
#[repr(C)]
struct Issued {
    ov: UnsafeCell<OVERLAPPED>,
    shared: Arc<Shared>,
}

// SAFETY: the `OVERLAPPED` is the OS's while a step of the operation is under way, and is
// written only before one is issued.
unsafe impl Send for Issued {}
// SAFETY: as above.
unsafe impl Sync for Issued {}

impl Issued {
    fn new(s: &Arc<Shared>) -> Arc<Issued> {
        Arc::new(Issued {
            ov: UnsafeCell::new(overlapped(0, std::ptr::null_mut())),
            shared: s.clone(),
        })
    }

    /// Its number: where its `OVERLAPPED` is.
    fn key(&self) -> usize {
        self.ov.get() as usize
    }

    /// Asks the OS to cancel the step under way, if one is.
    fn cancel(&self) {
        let h = self.shared.file.open().file.as_raw_handle();
        // SAFETY: the file is open while the operation holds it, and the `OVERLAPPED` lives as
        // long as this does.
        unsafe { CancelIoEx(h, self.ov.get()) };
    }
}

pub(super) struct Port {
    /// The port's handle.
    port: usize,
    /// The operations under way, by their `OVERLAPPED`'s address.
    ops: Mutex<HashMap<usize, Arc<Issued>>>,
}

/// The process's port, started at the first call: none where `MODDIL_FILE_IO=threads`, or where
/// the OS gave none.
pub(super) fn port() -> Option<&'static Port> {
    static PORT: OnceLock<Option<Port>> = OnceLock::new();
    PORT.get_or_init(|| {
        if super::threads_asked() {
            return None;
        }
        // SAFETY: a new port, tied to no file yet, for one thread at a time.
        let port =
            unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, std::ptr::null_mut(), 0, 1) };
        if port.is_null() {
            return None;
        }
        Some(Port {
            port: port as usize,
            ops: Mutex::new(HashMap::new()),
        })
    })
    .as_ref()
    .inspect(|p| serve_once(p))
}

/// Starts, once, the thread that waits on the port.
fn serve_once(p: &'static Port) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        std::thread::Builder::new()
            .name("moddil-iocp".to_string())
            .spawn(move || p.serve())
            .expect("the completion port's thread");
    });
}

/// Whether `file` is tied to the port: tied at the first asking.
fn tied(p: &Port, file: &crate::files::Handle) -> bool {
    *file.open().ported.get_or_init(|| {
        let h = file.open().file.as_raw_handle();
        // SAFETY: the file's handle, open while the table or an operation holds it; the port
        // lives as long as the process.
        !unsafe { CreateIoCompletionPort(h, p.port as HANDLE, 0, 0) }.is_null()
    })
}

/// Reads and writes, of a file the port can be tied to: a sync has no overlapped form.
pub(super) fn able(file: &crate::files::Handle, sync: bool) -> bool {
    !sync && port().is_some_and(|p| tied(p, file))
}

/// What [`super::backend`] calls it.
pub(super) const NAME: &str = "iocp";

/// Whether the process has a port.
pub(super) fn there() -> bool {
    port().is_some()
}

/// Starts operation `s`: its number.
pub(super) fn start(s: &Arc<Shared>) -> u64 {
    let p = port().expect("a completion port, as `able` said");
    let op = Issued::new(s);
    let key = op.key();
    p.ops.lock().held().insert(key, op.clone());
    p.issue(&op);
    key as u64
}

/// Asks the OS to cancel operation `s`, number `id`.
pub(super) fn cancel(s: &Shared, id: u64) {
    let Some(p) = port() else { return };
    let op = usize::try_from(id)
        .ok()
        .and_then(|key| p.ops.lock().held().get(&key).cloned());
    // None once it has completed; another's, if its place has been taken since.
    if let Some(op) = op
        && std::ptr::eq(&raw const *op.shared, s)
    {
        op.cancel();
    }
}

/// A step of operation `s`, which nothing issued, completes as the port is told one has:
/// having moved `n` bytes, with the error `failed` if it did not succeed.
#[cfg(test)]
pub(in crate::aio) fn completes(s: &Arc<Shared>, n: usize, failed: Option<u32>) {
    let p = port().expect("a completion port");
    let op = Issued::new(s);
    let key = op.key();
    p.ops.lock().held().insert(key, op);
    p.complete(key, n, failed);
}

impl Port {
    /// Issues operation `op`, or the rest of a write.
    fn issue(&self, op: &Issued) {
        let s = &op.shared;
        let open = s.file.open();
        let done = s.written.load(Ordering::Acquire);
        let at = match (s.at, open.appends) {
            (Some(a), _) => a + done as u64,
            (None, true) if s.kind == Kind::Write => END,
            (None, _) => *open.pos.lock().held() + done as u64,
        };
        let h = open.file.as_raw_handle();
        let ov: *mut OVERLAPPED = op.ov.get();
        // SAFETY: the `OVERLAPPED` and the buffer are the operation's, which `ops` keeps until
        // the completion has come; neither moves.
        let ok = unsafe {
            *ov = overlapped(at, std::ptr::null_mut());
            match s.kind {
                Kind::Read => ReadFile(h, s.ptr(0), s.len().fit::<u32>(), std::ptr::null_mut(), ov),
                _ => {
                    let n = (s.len() - done).min(CHUNK).fit::<u32>();
                    WriteFile(h, s.ptr(done), n, std::ptr::null_mut(), ov)
                }
            }
        };
        if ok == 0 {
            // SAFETY: the calling thread's last error.
            let e = unsafe { GetLastError() };
            if e != ERROR_IO_PENDING {
                // Failed to start: no completion comes.
                self.complete(ov as usize, 0, Some(e));
            }
        }
    }

    /// Waits on the port, for ever, and completes the operations whose completions come.
    fn serve(&self) {
        loop {
            let (mut n, mut key, mut ov) = (0u32, 0usize, std::ptr::null_mut::<OVERLAPPED>());
            // SAFETY: the port lives as long as the process; the OS writes the three.
            let ok = unsafe {
                GetQueuedCompletionStatus(
                    self.port as HANDLE,
                    &raw mut n,
                    &raw mut key,
                    &raw mut ov,
                    INFINITE,
                )
            };
            if ov.is_null() {
                continue;
            }
            // SAFETY: the calling thread's last error.
            let failed = (ok == 0).then(|| unsafe { GetLastError() });
            self.complete(ov as usize, n as usize, failed);
        }
    }

    /// The step of the operation whose `OVERLAPPED` is at `key` has completed, having moved
    /// `n` bytes, with the error `failed` if it did not succeed.
    fn complete(&self, key: usize, n: usize, failed: Option<u32>) {
        let Some(op) = self.ops.lock().held().get(&key).cloned() else {
            return;
        };
        let s = &op.shared;
        let open = s.file.open();
        let positional = s.at.is_none();
        let cancelling = s.cancelling();
        // What the OS ended as asked is cancelled; ended by anything else, a failure.
        let aborted = if cancelling { CANCELLED } else { OTHER };
        let error = |e: u32| match e {
            ERROR_OPERATION_ABORTED => aborted,
            e => code(&std::io::Error::from_raw_os_error(e.cast_signed())),
        };
        let result = if s.kind == Kind::Read {
            // The bytes it read are given, though it was asked to end: they have left the file.
            if positional {
                *open.pos.lock().held() += n as u64;
            }
            match failed {
                Some(ERROR_OPERATION_ABORTED) if n > 0 => n.fit::<i64>(),
                Some(ERROR_HANDLE_EOF) => 0,
                Some(e) => error(e),
                None => n.fit::<i64>(),
            }
        } else {
            let done = s.written.fetch_add(n, Ordering::AcqRel) + n;
            let result = match failed {
                Some(e) => error(e),
                None if n == 0 => OTHER,
                None if done == s.len() => 0,
                // The first of its bytes are written, and the rest are not asked for.
                None if cancelling => CANCELLED,
                None => {
                    self.issue(&op);
                    // Asked to end while no step was under way: the asking's own cancel found
                    // nothing then.
                    if s.cancelling() {
                        op.cancel();
                    }
                    return;
                }
            };
            // The position is past what was written, whether or not that is all of it.
            if positional {
                let mut pos = open.pos.lock().held();
                *pos = if open.appends {
                    open.file.metadata().map_or(*pos, |m| m.len())
                } else {
                    *pos + done as u64
                };
            }
            result
        };
        self.ops.lock().held().remove(&key);
        s.finish(result);
    }
}
