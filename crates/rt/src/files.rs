//! The file system's operations (`os.file.1`), as the task that asks for one gives way while it
//! is done: each gives a number of 0 or more, or an error code (`NO_FS` outside a run of `main`).
//!
//! Natively, under the parallel runtime, a task's read, write or sync goes to the OS's side
//! ([`moddil_host::aio`]: `io_uring` on Linux, a completion port on Windows), and the task gives up
//! its turn until the OS has done it, holding no thread. On Linux the ring opens a file too, and
//! says what is at a path (`moddil_host::aio::Walk`). Where that cannot be (no `io_uring`, a sync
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
//! where it is, has its thread's call ended, where the OS ends one (`moddil_host::interrupt`: a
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
use crate::sys::files as imp;

/// The file system's error code for none (`os.file.2`): under a test.
pub(crate) const NO_FS: i64 = -6;
/// The task that asked is cancelled (`os.file.cancel.1`).
const CANCELLED: i64 = -10;

/// Whether the running task is cancelled, and not unwinding: a file function that asks the OS
/// then does nothing, and gives `CANCELLED`.
fn cancelled() -> bool {
    let me = crate::run::me();
    crate::run::with(|s| s.sched.cancelled(me))
}

/// The file functions that ask the OS, as a cancelled task finds them: each does nothing, and
/// gives `CANCELLED` (`os.file.cancel.1`). Closing does not ask: a file is closed whoever
/// closes it, and a seek and a root's naming do no I/O.
pub(crate) use imp::{Fs, close, root, seek};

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

    use crate::TaskSpec;
    #[cfg(unix)]
    use crate::os_calls::os_file_write;
    use crate::os_calls::{os_file_close, os_file_open, os_file_read};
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
            assert_eq!(moddil_host::aio::backend(), "threads");
            readers_give_way();
            return;
        }
        eprintln!("file I/O: {}", moddil_host::aio::backend());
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
            assert_eq!(moddil_host::aio::backend(), "threads");
            cancelled_reader_is_woken();
            return;
        }
        eprintln!("file I/O: {}", moddil_host::aio::backend());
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
