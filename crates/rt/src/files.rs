//! The file system's operations (`os.file.1`), as the task that asks for one gives way while it
//! is done: each gives a number of 0 or more, or an error code (`NO_FS` outside a run of `main`).
//!
//! Natively, under the parallel runtime, a task's read, write or sync goes to the OS's side
//! ([`moddil_os::aio`]: `io_uring` on Linux, a completion port on Windows), and the task gives up
//! its turn until the OS has done it, holding no thread. On Linux the ring opens a file too, and
//! says what is at a path (`moddil_os::aio::Walk`). Where that cannot be (no `io_uring`, a sync
//! on Windows, macOS, the other operations on paths, and opening elsewhere), it moves to a
//! thread of the
//! run's blocking executor for the call, as a `#[blocking]` C function's call does
//! (`ffi.blocking.1`), and gives up its turn so. Either way other tasks run meanwhile. The run's
//! own task, on its thread, and one on an affine executor, do the operation where they are, the
//! first without its turn.
//!
//! A cancelled task (`os.file.cancel.1`), under every runtime: a function that asks the OS
//! (each but closing, seeking and naming a root) called by a task that is cancelled, and not
//! unwinding, does nothing and gives `CANCELLED` ([`cancelled`]). A task cancelled while it
//! waits for the OS's side has its operation cancelled there (`io_uring`'s cancel,
//! `CancelIoEx`): the scheduler calls what the wait left it ([`Scheduler::on_cancel`], under
//! the run's lock, so a cancellation and a wait beginning cannot miss each other), and the task
//! is woken by the operation's own completion, as ever, with what the OS says became of it: its
//! result, if the OS had done it, or `CANCELLED`. One on a thread of the blocking executor, or
//! where it is, has its thread's call ended, where the OS ends one (`moddil_os::interrupt`: a
//! signal that interrupts it, `CancelSynchronousIo`): a read of a pipe, the opening of a FIFO;
//! seldom anything of a file on a disk, which ends first. Either way the task then unwinds at
//! its next suspension point, the next file function being one.
//!
//! In a run a trap ends, a task waiting on the OS's side is woken to end, and the operation is
//! cancelled where the OS can. However a wait ends, the operation's bytes and its file stay
//! the OS's side's (not the task's) until the OS is done with them.
//!
//! [`Scheduler::on_cancel`]: moddil_sched::Scheduler::on_cancel
//!
//! Under the deterministic runtime each operation is done at once, the task keeping its turn: so
//! no completion of the OS's comes between the scheduler's choices, and a run's order of events
//! is the seed's, as the MIR interpreter's is.
//!
//! As WASM the host does each (Node's `fs`, or a browser's origin-private file system),
//! suspending the run through JSPI until its promise settles.

use crate::asked::FileSet;
use crate::run::with_os;

/// The file system's error code for none (`os.file.2`): under a test.
const NO_FS: i64 = -6;
/// Any other failure.
#[cfg(not(target_arch = "wasm32"))]
const OTHER: i64 = -7;
/// The task that asked is cancelled (`os.file.cancel.1`).
const CANCELLED: i64 = -10;

/// Whether the running task is cancelled, and not unwinding: a file function that asks the OS
/// then does nothing, and gives `CANCELLED`.
fn cancelled() -> bool {
    let me = crate::run::me();
    crate::run::with(|s| s.sched.cancelled(me))
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use moddil_os::aio::{self, Op, Pending};
    use moddil_os::files::{Handle, Paths};

    use super::{FileSet, NO_FS, OTHER, with_os};
    use crate::baton::{self, Began};
    use crate::run::{call_begin, call_end, ctx, me, parallel};

    /// File `id`, or the code to give: `NO_FS` outside a run of `main`, `OTHER` if it is not
    /// open.
    fn handle(id: i64) -> Result<Handle, i64> {
        with_os(|os| match os {
            Some(os) => os.files().handle(id).ok_or(OTHER),
            None => Err(NO_FS),
        })
    }

    /// The roots the run has named, for an operation on paths.
    fn paths() -> Result<Paths, i64> {
        with_os(|os| os.map(|os| os.files().paths()).ok_or(NO_FS))
    }

    /// Does `io` where the task gives way meanwhile: under the parallel runtime, as a blocking
    /// call, on a thread of the run's blocking executor and with no turn; under the
    /// deterministic runtime, at once.
    ///
    /// The call is one the OS can be asked to end (`moddil_os::interrupt`), by its thread:
    /// the scheduler is left what asks, to call if the task is cancelled meanwhile
    /// (`os.file.cancel.2`), and so is the run, for a trap that ends it. `io` then gives what
    /// the OS says: its result if the OS had done it, `CANCELLED` if it ended it.
    fn given_way(io: impl FnOnce() -> i64) -> i64 {
        if parallel() == 0 {
            return io();
        }
        if call_begin() != 0 {
            return OTHER;
        }
        // On the thread the call is made on, which `call_begin` may have moved the task to.
        let call = moddil_os::interrupt::begin();
        let c = ctx();
        let me = me();
        {
            let mut s = c.lock();
            if s.aborted {
                call.interrupter().interrupt();
            }
            s.calls.insert(me, call.interrupter());
            let at_cancel = call.interrupter();
            s.sched
                .on_cancel(me, Box::new(move || at_cancel.interrupt()));
        }
        let r = io();
        {
            let mut s = c.lock();
            s.sched.forget_cancel(me);
            s.calls.remove(&me);
        }
        drop(call);
        // An aborted run: the task stops at its next safe point.
        let _ = call_end();
        r
    }

    /// As [`given_way`], for a call nothing ends before it is done: closing a file.
    fn given_way_whole(io: impl FnOnce() -> i64) -> i64 {
        if parallel() == 0 {
            return io();
        }
        if call_begin() != 0 {
            return OTHER;
        }
        let r = io();
        let _ = call_end();
        r
    }

    /// How a wait for the OS's side ended.
    enum Waited {
        /// It did the operation.
        Done(Pending),
        /// The run is aborted.
        Aborted,
        /// It could not: the task does the operation itself.
        Not,
    }

    /// Has the OS's side do `op` on `file` while the task waits with no turn, where it can
    /// (`sync`: the operation is a sync).
    fn by_os(file: &Handle, sync: bool, op: impl FnOnce() -> Op) -> Waited {
        if parallel() == 0 || !aio::able(file, sync) {
            return Waited::Not;
        }
        let c = ctx();
        let me = me();
        match baton::begin_wait(&c, c.lock(), me) {
            Began::Given => {}
            Began::Kept => return Waited::Not,
            Began::Aborted => return Waited::Aborted,
        }
        let run = c.clone();
        let p = aio::submit(file, op(), Box::new(move || baton::woken(&run, me)));
        if waited(&c, me, p.canceller()) {
            Waited::Done(p)
        } else {
            Waited::Aborted
        }
    }

    /// The task, having given up its turn and submitted what `cancel` cancels, waits to be
    /// woken by its completion: whether it was, and not by the run's abort. The scheduler is
    /// left `cancel` meanwhile, to call if the task is cancelled, or at once if it is already.
    fn waited(c: &std::sync::Arc<crate::run::Ctx>, me: usize, cancel: aio::Canceller) -> bool {
        let at_abort = cancel.clone();
        c.lock()
            .sched
            .on_cancel(me, Box::new(move || cancel.cancel()));
        let woken = baton::wait_woken(c) == 0;
        c.lock().sched.forget_cancel(me);
        if !woken {
            at_abort.cancel();
        }
        woken
    }

    /// Has the ring open the path `walk` makes, while the task waits with no turn: the file it
    /// opened, or none where it cannot (no ring, the run's own task, a path the kernel could
    /// not keep beneath its root while a directory moved), and the task then does it itself.
    #[cfg(target_os = "linux")]
    fn walked(walk: impl FnOnce() -> Result<aio::Walk, i64>) -> Result<Option<std::fs::File>, i64> {
        if parallel() == 0 || !aio::able_walk() {
            return Ok(None);
        }
        let walk = walk()?;
        let c = ctx();
        let me = me();
        match baton::begin_wait(&c, c.lock(), me) {
            Began::Given => {}
            Began::Kept => return Ok(None),
            Began::Aborted => return Err(OTHER),
        }
        let run = c.clone();
        let p = aio::submit_walk(walk, Box::new(move || baton::woken(&run, me)));
        if !waited(&c, me, p.canceller()) {
            return Err(OTHER);
        }
        match p.take() {
            Some(Ok(f)) => Ok(Some(f)),
            Some(Err(aio::AGAIN)) => Ok(None),
            Some(Err(c)) => Err(c),
            None => Err(OTHER),
        }
    }

    /// An offset, or `OTHER` for one before the start.
    fn offset(at: Option<i64>) -> Result<Option<u64>, i64> {
        at.map(|o| u64::try_from(o).map_err(|_| OTHER)).transpose()
    }

    /// Reads into `out` from file `id`, at `at` or at its position.
    pub(crate) fn read(id: i64, at: Option<i64>, out: &mut [u8]) -> i64 {
        let (h, at) = match (handle(id), offset(at)) {
            (Ok(h), Ok(at)) => (h, at),
            (Err(c), _) | (_, Err(c)) => return c,
        };
        let len = out.len();
        match by_os(&h, false, || Op::Read { at, len }) {
            Waited::Done(p) => p.read_into(out),
            Waited::Aborted => OTHER,
            Waited::Not => given_way(|| match at {
                Some(o) => h.read_at(o.cast_signed(), out),
                None => h.read(out),
            }),
        }
    }

    /// Writes all of `bytes` to file `id`, at `at` or at its position.
    pub(crate) fn write(id: i64, at: Option<i64>, bytes: &[u8]) -> i64 {
        let (h, at) = match (handle(id), offset(at)) {
            (Ok(h), Ok(at)) => (h, at),
            (Err(c), _) | (_, Err(c)) => return c,
        };
        if at.is_some() && h.appends() {
            return OTHER;
        }
        let op = || Op::Write {
            at,
            bytes: bytes.to_vec(),
        };
        match by_os(&h, false, op) {
            Waited::Done(p) => p.result().unwrap_or(OTHER),
            Waited::Aborted => OTHER,
            Waited::Not => given_way(|| match at {
                Some(o) => h.write_at(o.cast_signed(), bytes),
                None => h.write(bytes),
            }),
        }
    }

    /// Has file `id`'s data, and its metadata unless `data_only`, reach the device.
    pub(crate) fn sync(id: i64, data_only: bool) -> i64 {
        let h = match handle(id) {
            Ok(h) => h,
            Err(c) => return c,
        };
        match by_os(&h, true, || Op::Sync { data_only }) {
            Waited::Done(p) => p.result().unwrap_or(OTHER),
            Waited::Aborted => OTHER,
            Waited::Not => given_way(|| h.sync(data_only)),
        }
    }

    /// Moves file `id`'s position: no I/O, so at once.
    pub(crate) fn seek(id: i64, offset: i64, from: i64) -> i64 {
        handle(id).map_or_else(|c| c, |h| h.seek(offset, from))
    }

    /// What file `id` is now, to `out`: the OS is asked where the task gives way.
    pub(crate) fn stat_open(id: i64, out: &mut [u8]) -> i64 {
        match handle(id) {
            Ok(h) => given_way(|| h.stat(out)),
            Err(c) => c,
        }
    }

    /// Sets what `what` says of file `id`, as [`super::set_open`].
    pub(crate) fn set_open(what: FileSet, id: i64, a: i64, b: i64) -> i64 {
        match handle(id) {
            Ok(h) => given_way(|| match what {
                FileSet::Times | FileSet::TimesOpen => h.set_times(a, b),
                FileSet::ReadOnly | FileSet::ReadOnlyOpen => h.set_read_only(a != 0),
                FileSet::Mode | FileSet::ModeOpen => h.set_mode(a),
            }),
            Err(c) => c,
        }
    }

    /// Closes file `id`: the OS closes it once no operation of its is under way, on a thread
    /// that may wait.
    pub(crate) fn close(id: i64) -> i64 {
        let taken = with_os(|os| match os {
            Some(os) => os.files().take(id).ok_or(OTHER),
            None => Err(NO_FS),
        });
        match taken {
            Ok(h) => given_way_whole(move || {
                drop(h);
                0
            }),
            Err(c) => c,
        }
    }

    /// Opens the file at `path`, at root `at`, in `mode`: its number.
    pub(crate) fn open(at: i64, path: &str, mode: i64) -> i64 {
        let paths = match paths() {
            Ok(p) => p,
            Err(c) => return c,
        };
        #[cfg(target_os = "linux")]
        match walked(|| paths.walk_open(at, path, mode)) {
            Ok(Some(f)) => {
                return match Handle::opened(f, mode) {
                    Ok(h) => with_os(|os| os.map_or(NO_FS, |os| os.files().insert(h))),
                    Err(c) => c,
                };
            }
            Ok(None) => {}
            Err(c) => return c,
        }
        let mut opened = None;
        let r = given_way(|| match paths.open(at, path, mode) {
            Ok(h) => {
                opened = Some(h);
                0
            }
            Err(c) => c,
        });
        match opened {
            Some(h) => with_os(|os| os.map_or(NO_FS, |os| os.files().insert(h))),
            None => r,
        }
    }

    /// What is at `path`, at root `at`, written to `out` (`os.file.4`).
    pub(crate) fn stat(at: i64, path: &str, follow: bool, out: &mut [u8]) -> i64 {
        let paths = match paths() {
            Ok(p) => p,
            Err(c) => return c,
        };
        #[cfg(target_os = "linux")]
        match walked(|| paths.walk_stat(at, path, follow)) {
            Ok(Some(f)) => return moddil_os::files::stat_file(&f, out),
            Ok(None) => {}
            Err(c) => return c,
        }
        given_way(|| paths.stat(at, path, follow, out))
    }

    /// Names a root (`os.file.root.1`): nothing is opened, so at once.
    pub(crate) fn root(at: i64, path: &str) -> i64 {
        with_os(|os| os.map_or(NO_FS, |os| os.files().root(at, path)))
    }

    /// An operation on paths, on the roots the run has named.
    pub(crate) fn on_paths(io: impl FnOnce(&Paths) -> i64) -> i64 {
        match paths() {
            Ok(p) => given_way(|| io(&p)),
            Err(c) => c,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
use native as imp;

/// The run's file system natively, for the operations on paths ([`on_paths`]).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) type Fs = moddil_os::files::Paths;

#[cfg(target_arch = "wasm32")]
mod host {
    use super::{FileSet, NO_FS, with_os};

    /// The host's file system: the run's OS, whose functions each call the host.
    pub(crate) type Fs = crate::os::Os;

    pub(crate) fn read(id: i64, at: Option<i64>, out: &mut [u8]) -> i64 {
        with_os(|os| {
            os.map_or(NO_FS, |os| match at {
                Some(o) => os.file_read_at(id, o, out),
                None => os.file_read(id, out),
            })
        })
    }

    pub(crate) fn write(id: i64, at: Option<i64>, bytes: &[u8]) -> i64 {
        with_os(|os| {
            os.map_or(NO_FS, |os| match at {
                Some(o) => os.file_write_at(id, o, bytes),
                None => os.file_write(id, bytes),
            })
        })
    }

    pub(crate) fn sync(id: i64, data_only: bool) -> i64 {
        with_os(|os| os.map_or(NO_FS, |os| os.file_sync(id, data_only)))
    }

    pub(crate) fn seek(id: i64, offset: i64, from: i64) -> i64 {
        with_os(|os| os.map_or(NO_FS, |os| os.file_seek(id, offset, from)))
    }

    pub(crate) fn close(id: i64) -> i64 {
        with_os(|os| os.map_or(NO_FS, |os| os.file_close(id)))
    }

    pub(crate) fn stat_open(id: i64, out: &mut [u8]) -> i64 {
        with_os(|os| os.map_or(NO_FS, |os| os.file_stat_open(id, out)))
    }

    pub(crate) fn set_open(what: FileSet, id: i64, a: i64, b: i64) -> i64 {
        // As the host numbers them (`moddil_host_fs_fset`).
        let what = match what {
            FileSet::Times | FileSet::TimesOpen => 0,
            FileSet::ReadOnly | FileSet::ReadOnlyOpen => 1,
            FileSet::Mode | FileSet::ModeOpen => 2,
        };
        with_os(|os| os.map_or(NO_FS, |os| os.file_set_open(what, id, [a, b])))
    }

    pub(crate) fn stat(at: i64, path: &str, follow: bool, out: &mut [u8]) -> i64 {
        on_paths(|fs| fs.stat(at, path, follow, out))
    }

    pub(crate) fn open(at: i64, path: &str, mode: i64) -> i64 {
        with_os(|os| os.map_or(NO_FS, |os| os.file_open(at, path, mode)))
    }

    pub(crate) fn root(at: i64, path: &str) -> i64 {
        with_os(|os| os.map_or(NO_FS, |os| os.file_root(at, path)))
    }

    pub(crate) fn on_paths(io: impl FnOnce(&Fs) -> i64) -> i64 {
        with_os(|os| os.map_or(NO_FS, |os| io(os)))
    }
}

#[cfg(target_arch = "wasm32")]
use host as imp;
#[cfg(target_arch = "wasm32")]
pub(crate) use host::Fs;

/// The file functions that ask the OS, as a cancelled task finds them: each does nothing, and
/// gives `CANCELLED` (`os.file.cancel.1`). Closing does not ask: a file is closed whoever
/// closes it, and a seek and a root's naming do no I/O.
pub(crate) use imp::{close, root, seek};

/// Reads into `out` from file `id`, at `at` or at its position.
pub(crate) fn read(id: i64, at: Option<i64>, out: &mut [u8]) -> i64 {
    if cancelled() {
        return CANCELLED;
    }
    imp::read(id, at, out)
}

/// Writes all of `bytes` to file `id`, at `at` or at its position.
pub(crate) fn write(id: i64, at: Option<i64>, bytes: &[u8]) -> i64 {
    if cancelled() {
        return CANCELLED;
    }
    imp::write(id, at, bytes)
}

/// Has file `id`'s data, and its metadata unless `data_only`, reach the device.
pub(crate) fn sync(id: i64, data_only: bool) -> i64 {
    if cancelled() {
        return CANCELLED;
    }
    imp::sync(id, data_only)
}

/// What file `id` is now, to `out`.
pub(crate) fn stat_open(id: i64, out: &mut [u8]) -> i64 {
    if cancelled() {
        return CANCELLED;
    }
    imp::stat_open(id, out)
}

/// Sets what `what` says of open file `id`: its times (modified `a`, accessed `b`), whether it is
/// read-only (`a`) or its mode (`a`).
pub(crate) fn set_open(what: FileSet, id: i64, a: i64, b: i64) -> i64 {
    if cancelled() {
        return CANCELLED;
    }
    imp::set_open(what, id, a, b)
}

/// Opens the file at `path`, at root `at`, in `mode`: its number.
pub(crate) fn open(at: i64, path: &str, mode: i64) -> i64 {
    if cancelled() {
        return CANCELLED;
    }
    imp::open(at, path, mode)
}

/// What is at `path`, at root `at`, written to `out` (`os.file.4`).
pub(crate) fn stat(at: i64, path: &str, follow: bool, out: &mut [u8]) -> i64 {
    if cancelled() {
        return CANCELLED;
    }
    imp::stat(at, path, follow, out)
}

/// An operation on paths, on the run's file system.
pub(crate) fn on_paths(io: impl FnOnce(&Fs) -> i64) -> i64 {
    if cancelled() {
        return CANCELLED;
    }
    imp::on_paths(io)
}

/// Tasks waiting for the OS's file I/O hold no turn: two readers of pipes nothing has written
/// yet, with two turns, and a task that writes to them, which runs only if the readers gave
/// their turns up while they waited. Were they to keep them, the run would wait for ever.
#[cfg(all(test, any(unix, windows)))]
mod tests {
    #![allow(unsafe_code)]

    use std::sync::atomic::{AtomicI64, Ordering};

    use moddil_cast::Low;

    #[cfg(unix)]
    use crate::os_calls::os_file_write;
    use crate::os_calls::{os_file_close, os_file_open, os_file_read};
    use crate::run::TaskSpec;
    use crate::{alloc, begin_run, end_run, join, scope_open, set_os, set_workers, spawn};

    /// The pipes' paths, for the tasks.
    static PATHS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    /// What each reader read.
    static READ: [AtomicI64; 2] = [AtomicI64::new(-100), AtomicI64::new(-100)];

    fn path(i: usize) -> String {
        PATHS.lock().expect("the paths")[i].clone()
    }

    extern "C" fn reader(captures: *mut u8, _: u64, _: *mut u8, _: *mut u8) -> i8 {
        // SAFETY: the captures are the reader's number.
        let i = (unsafe { *captures.cast::<u64>() }).low::<usize>();
        let p = path(i);
        // SAFETY: the path's bytes, and a buffer, live across the calls.
        unsafe {
            let f = os_file_open(0, p.as_ptr(), p.len() as u64, 0).cast_signed();
            assert!(f >= 0, "{p} opened: {f}");
            let mut buf = [0u8; 16];
            let n = os_file_read(f.cast_unsigned(), buf.as_mut_ptr(), 16).cast_signed();
            READ[i].store(n, Ordering::SeqCst);
            os_file_close(f.cast_unsigned());
        }
        0
    }

    #[cfg(unix)]
    extern "C" fn writer(_: *mut u8, _: u64, _: *mut u8, _: *mut u8) -> i8 {
        for i in 0..2 {
            let p = path(i);
            // SAFETY: as the reader's.
            unsafe {
                let f = os_file_open(0, p.as_ptr(), p.len() as u64, 1).cast_signed();
                assert!(f >= 0, "{p} opened: {f}");
                assert_eq!(os_file_write(f.cast_unsigned(), b"pipe".as_ptr(), 4), 0);
                os_file_close(f.cast_unsigned());
            }
        }
        0
    }

    /// The pipes' writing ends, on Windows: the servers' handles, made before the readers open
    /// the pipes.
    static SERVERS: Servers = std::sync::Mutex::new(Vec::new());

    #[cfg(windows)]
    extern "C" fn writer(_: *mut u8, _: u64, _: *mut u8, _: *mut u8) -> i8 {
        use std::io::Write;
        use std::os::windows::io::FromRawHandle;
        let servers: Vec<usize> = SERVERS.lock().expect("the servers").drain(..).collect();
        for h in servers {
            // SAFETY: the server's handle, which this file then owns. The reader may not have
            // opened its end yet: this waits until it has (or says it has already).
            unsafe {
                windows_sys::Win32::System::Pipes::ConnectNamedPipe(h as _, std::ptr::null_mut())
            };
            // SAFETY: as above.
            let mut f = unsafe { std::fs::File::from_raw_handle(h as _) };
            f.write_all(b"pipe").expect("written");
        }
        0
    }

    /// The writing ends of the pipes a test makes: on Windows, their servers' handles.
    type Servers = std::sync::Mutex<Vec<usize>>;

    /// Makes two pipes.
    #[cfg(unix)]
    fn pipes(dir: &std::path::Path, _: &str, _: &Servers) -> Vec<String> {
        (0..2)
            .map(|i| {
                let p = dir.join(format!("pipe{i}"));
                let made = std::process::Command::new("mkfifo").arg(&p).status();
                assert!(made.is_ok_and(|s| s.success()), "mkfifo");
                p.to_string_lossy().into_owned()
            })
            .collect()
    }

    /// Makes two pipes named with `tag`, their servers' handles kept in `servers`.
    #[cfg(windows)]
    fn pipes(_: &std::path::Path, tag: &str, servers: &Servers) -> Vec<String> {
        use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_OUTBOUND;
        use windows_sys::Win32::System::Pipes::CreateNamedPipeW;
        (0..2)
            .map(|i| {
                let name = format!(r"\\.\pipe\moddil-rt-files-{tag}-{}-{i}", std::process::id());
                let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
                // SAFETY: a new pipe's server end, with one instance, owned by `servers`.
                let h = unsafe {
                    CreateNamedPipeW(
                        wide.as_ptr(),
                        PIPE_ACCESS_OUTBOUND,
                        0,
                        1,
                        4096,
                        4096,
                        0,
                        std::ptr::null(),
                    )
                };
                assert!(h as isize != -1, "a pipe");
                servers.lock().expect("the servers").push(h as usize);
                name
            })
            .collect()
    }

    fn task(code: crate::TaskFn, i: u64) -> TaskSpec {
        let captures = alloc(8, 8);
        // SAFETY: room for the number.
        unsafe { *captures.cast::<u64>() = i };
        TaskSpec {
            code,
            captures,
            size: 8,
            align: 8,
            arg: 0,
            out: 0,
            err: 0,
            drop: None,
            err_drop: None,
            err_vtables: std::ptr::null(),
        }
    }

    /// The readers and the writer, under the parallel runtime with two turns.
    fn readers_give_way() {
        let dir = std::env::temp_dir().join(format!("moddil-rt-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a directory");
        *PATHS.lock().expect("the paths") = pipes(&dir, "turns", &SERVERS);
        // A run that hangs fails, rather than waiting for ever.
        let (done, watched) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            if watched.recv_timeout(std::time::Duration::from_secs(60))
                == Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            {
                eprintln!("the readers held their turns: the writer never ran");
                std::process::exit(101);
            }
        });
        begin_run();
        set_workers(Some(2));
        set_os(Vec::new());
        let s = scope_open(0, -1);
        let specs = [task(reader, 0), task(reader, 1), task(writer, 0)];
        // SAFETY: each spec is a task to start.
        let ts: Vec<u64> = specs
            .iter()
            .map(|spec| unsafe { spawn(s, &raw const *spec, -1) })
            .collect();
        for t in ts {
            assert_eq!(join(t, std::ptr::null_mut(), std::ptr::null_mut(), 0, 0), 0);
        }
        end_run();
        let _ = done.send(());
        assert_eq!(READ[0].load(Ordering::SeqCst), 4);
        assert_eq!(READ[1].load(Ordering::SeqCst), 4);
    }

    /// With the OS's side (`io_uring`, a completion port) where there is one, and in a process
    /// of its own, with the blocking executor's threads (`MODDIL_FILE_IO=threads`).
    #[test]
    fn a_task_waiting_for_a_read_holds_no_turn() {
        if moddil_env::RT_FILES_CHILD.is_set() {
            assert_eq!(moddil_os::aio::backend(), "threads");
            readers_give_way();
            return;
        }
        eprintln!("file I/O: {}", moddil_os::aio::backend());
        readers_give_way();
        let out = std::process::Command::new(std::env::current_exe().expect("this test"))
            .args([
                "--exact",
                "files::tests::a_task_waiting_for_a_read_holds_no_turn",
                "--nocapture",
            ])
            .env(moddil_env::RT_FILES_CHILD.name(), "1")
            .env(moddil_env::FILE_IO.name(), "threads")
            .output()
            .expect("the test runs again");
        assert!(
            out.status.success(),
            "with threads: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// The pipe a cancelled task waits for, and what its file functions gave it: the read it
    /// waited in, the read after it, and the closing.
    static WAITED: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
    static GIVEN: [AtomicI64; 3] = [
        AtomicI64::new(-100),
        AtomicI64::new(-100),
        AtomicI64::new(-100),
    ];
    /// Whether the waiter has opened its pipe, and reads next.
    static OPENED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    extern "C" fn waiter(_: *mut u8, _: u64, _: *mut u8, _: *mut u8) -> i8 {
        let p = WAITED.lock().expect("the path").clone();
        // SAFETY: the path's bytes, and a buffer, live across the calls.
        unsafe {
            let f = os_file_open(0, p.as_ptr(), p.len() as u64, 0).cast_signed();
            assert!(f >= 0, "{p} opened: {f}");
            OPENED.store(true, Ordering::SeqCst);
            let mut buf = [0u8; 16];
            for given in &GIVEN[..2] {
                let n = os_file_read(f.cast_unsigned(), buf.as_mut_ptr(), 16).cast_signed();
                given.store(n, Ordering::SeqCst);
            }
            GIVEN[2].store(
                os_file_close(f.cast_unsigned()).cast_signed(),
                Ordering::SeqCst,
            );
        }
        0
    }

    /// Fails, once the waiter has opened its pipe and had time to wait in its read: with an
    /// error, of no bytes. (Were the waiter not to wait yet, its read would find it cancelled
    /// and say the same.)
    extern "C" fn failer(_: *mut u8, _: u64, _: *mut u8, _: *mut u8) -> i8 {
        while !OPENED.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        2
    }

    /// A task that waits for a read of a pipe nothing writes to has its read ended when its
    /// scope is cancelled (`os.file.cancel.2`): the read gives `CANCELLED`, and so does the
    /// next, which asks nothing of the OS (`os.file.cancel.1`), while the closing is done.
    /// Without it the task would wait for ever, and the run with it. With the OS's side
    /// (`io_uring`, a completion port) where there is one, and in a process of its own, on a
    /// thread of the blocking executor (`MODDIL_FILE_IO=threads`), whose call is interrupted.
    #[test]
    fn a_task_cancelled_while_it_waits_for_a_read_is_woken_with_cancelled() {
        if moddil_env::RT_FILES_CHILD.is_set() {
            assert_eq!(moddil_os::aio::backend(), "threads");
            cancelled_reader_is_woken();
            return;
        }
        eprintln!("file I/O: {}", moddil_os::aio::backend());
        cancelled_reader_is_woken();
        let out = std::process::Command::new(std::env::current_exe().expect("this test"))
            .args([
                "--exact",
                "files::tests::a_task_cancelled_while_it_waits_for_a_read_is_woken_with_cancelled",
                "--nocapture",
            ])
            .env(moddil_env::RT_FILES_CHILD.name(), "1")
            .env(moddil_env::FILE_IO.name(), "threads")
            .output()
            .expect("the test runs again");
        assert!(
            out.status.success(),
            "with threads: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// The waiter and the failer, under the parallel runtime with two turns.
    fn cancelled_reader_is_woken() {
        let dir = std::env::temp_dir().join(format!("moddil-rt-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a directory");
        let servers = Servers::default();
        let path = pipes(&dir, "cancel", &servers).swap_remove(0);
        // A FIFO's other end, open so that its opening and its read wait for bytes alone.
        #[cfg(unix)]
        let _far = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("the far end");
        *WAITED.lock().expect("the path") = path;
        let (done, watched) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            if watched.recv_timeout(std::time::Duration::from_secs(60))
                == Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            {
                eprintln!("the task waiting for a read was not cancelled");
                std::process::exit(101);
            }
        });
        begin_run();
        set_workers(Some(2));
        set_os(Vec::new());
        let s = scope_open(0, -1);
        let specs = [task(waiter, 0), task(failer, 0)];
        // SAFETY: each spec is a task to start.
        let ts: Vec<u64> = specs
            .iter()
            .map(|spec| unsafe { spawn(s, &raw const *spec, -1) })
            .collect();
        // Given up, the failer's error fails the scope, which cancels the waiter.
        assert_eq!(crate::detach(ts[1]), 0);
        assert_eq!(
            join(ts[0], std::ptr::null_mut(), std::ptr::null_mut(), 0, 0),
            0
        );
        end_run();
        let _ = done.send(());
        let given: Vec<i64> = GIVEN.iter().map(|g| g.load(Ordering::SeqCst)).collect();
        assert_eq!(given, [super::CANCELLED, super::CANCELLED, 0]);
    }
}
