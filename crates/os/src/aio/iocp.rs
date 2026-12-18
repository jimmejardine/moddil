//! A completion port of the process's own, started at the first file operation that asks for
//! it, with a thread waiting on it. A file is tied to it at its first read or write here; each
//! operation's `OVERLAPPED` is the first field of its [`Shared`], kept in `ops` by its address
//! until its completion comes. A file opened for overlapped I/O has no position of the OS's: a
//! read or write at the position uses the one [`crate::files`] keeps, and moves it on once it
//! has completed.

use std::collections::HashMap;
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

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
use crate::files::{OTHER, code};
use crate::win::{END, overlapped};

pub(super) struct Port {
    /// The port's handle.
    port: usize,
    /// The operations under way, by their `OVERLAPPED`'s address.
    ops: Mutex<HashMap<usize, Arc<Shared>>>,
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

/// Starts operation `s`.
pub(super) fn start(s: &Arc<Shared>) {
    let p = port().expect("a completion port, as `able` said");
    p.ops
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(s.ov.get() as usize, s.clone());
    p.issue(s);
}

/// Asks the OS to cancel operation `s`.
pub(super) fn cancel(s: &Shared) {
    let h = s.file.open().file.as_raw_handle();
    // SAFETY: the file is open while `s` holds it, and `s`'s `OVERLAPPED` lives until its
    // completion has come.
    unsafe { CancelIoEx(h, s.ov.get()) };
}

impl Port {
    /// Issues operation `s`, or the rest of a write.
    fn issue(&self, s: &Shared) {
        let open = s.file.open();
        let done = s.written.load(Ordering::Acquire);
        let at = match (s.at, open.appends) {
            (Some(a), _) => a + done as u64,
            (None, true) if s.kind == Kind::Write => END,
            (None, _) => *open.pos.lock().unwrap_or_else(PoisonError::into_inner) + done as u64,
        };
        let h = open.file.as_raw_handle();
        let ov: *mut OVERLAPPED = s.ov.get();
        // SAFETY: the `OVERLAPPED` and the buffer are the operation's, which `ops` keeps until
        // the completion has come; neither moves.
        let ok = unsafe {
            *ov = overlapped(at, std::ptr::null_mut());
            match s.kind {
                Kind::Read => ReadFile(h, s.ptr(0), s.len() as u32, std::ptr::null_mut(), ov),
                _ => {
                    let n = (s.len() - done).min(CHUNK) as u32;
                    WriteFile(h, s.ptr(done), n, std::ptr::null_mut(), ov)
                }
            }
        };
        if ok == 0 {
            // SAFETY: the calling thread's last error.
            let e = unsafe { GetLastError() };
            if e != ERROR_IO_PENDING {
                // Failed to start: no completion comes.
                self.complete(ov as usize, Err(e));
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
            let r = if ok == 0 {
                // SAFETY: the calling thread's last error.
                Err(unsafe { GetLastError() })
            } else {
                Ok(n as usize)
            };
            self.complete(ov as usize, r);
        }
    }

    /// The operation whose `OVERLAPPED` is at `key` has completed with `r`.
    fn complete(&self, key: usize, r: Result<usize, u32>) {
        let Some(s) = self
            .ops
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .cloned()
        else {
            return;
        };
        let open = s.file.open();
        let positional = s.at.is_none();
        let result = match (s.kind, r) {
            (Kind::Read, Ok(n)) => {
                if positional {
                    *open.pos.lock().unwrap_or_else(PoisonError::into_inner) += n as u64;
                }
                n as i64
            }
            (Kind::Read, Err(ERROR_HANDLE_EOF)) => 0,
            (_, Err(ERROR_OPERATION_ABORTED) | Ok(0)) => OTHER,
            (_, Err(e)) => code(&std::io::Error::from_raw_os_error(e as i32)),
            (_, Ok(n)) => {
                let done = s.written.fetch_add(n, Ordering::AcqRel) + n;
                if done < s.len() {
                    self.issue(&s);
                    return;
                }
                if positional {
                    let mut pos = open.pos.lock().unwrap_or_else(PoisonError::into_inner);
                    *pos = if open.appends {
                        open.file.metadata().map_or(*pos, |m| m.len())
                    } else {
                        *pos + done as u64
                    };
                }
                0
            }
        };
        self.ops
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&key);
        s.finish(result);
    }
}
