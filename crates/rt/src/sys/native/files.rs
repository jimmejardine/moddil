//! The file functions natively, on `moddil-host`'s table of open files: how each gives way is in
//! [`crate::files`].

use moddil_host::aio::{self, Op, Pending};
use moddil_host::files::{Handle, Paths};

use crate::asked::FileSet;
use crate::files::NO_FS;
use crate::run::{call_begin, call_end, ctx, me, parallel, with_os};
use crate::sys::baton::{self, Began};

/// Any failure no other code says.
const OTHER: i64 = -7;

/// The run's file system, for the operations on paths.
pub(crate) type Fs = Paths;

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
/// The call is one the OS can be asked to end (`moddil_host::interrupt`), by its thread:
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
    let call = moddil_host::interrupt::begin();
    let c = ctx();
    let me = me();
    {
        let mut s = c.lock();
        if s.aborted {
            call.interrupter().interrupt();
        }
        s.sys.calls.insert(me, call.interrupter());
        let at_cancel = call.interrupter();
        s.sched
            .on_cancel(me, Box::new(move || at_cancel.interrupt()));
    }
    let r = io();
    {
        let mut s = c.lock();
        s.sched.forget_cancel(me);
        s.sys.calls.remove(&me);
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

/// Sets what `what` says of file `id`, as [`crate::files::set_open`].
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
    match walked(|| paths.walk_stat(at, path, follow)) {
        Ok(Some(f)) => return moddil_host::files::stat_file(&f, out),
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
