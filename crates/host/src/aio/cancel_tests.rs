//! Operations cancelled ([`super::Pending::cancel`], [`super::Canceller`]), on what stays
//! under way until something ends it: a pipe nothing has written to (a FIFO on Linux, a named
//! pipe on Windows). Each test is skipped where this OS does file I/O on threads.

#![allow(unsafe_code)]

use moddil_cast::Fit;
use std::io::Write;
use std::sync::mpsc;
use std::time::Duration;

use super::{Op, Pending, backend, submit};
use crate::files::{AMBIENT, CANCELLED, Files, Handle, READ};

/// How long a test waits for what must come.
const LONG: Duration = Duration::from_secs(30);

/// A pipe by its path, and its far end, which this test keeps open and writes to.
pub(crate) struct Pipe {
    pub(crate) path: String,
    pub(crate) far: std::fs::File,
}

#[cfg(target_os = "linux")]
pub(crate) fn fifo(name: &str) -> String {
    let dir = std::env::temp_dir().join(format!("moddil-host-cancel-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a directory");
    let path = dir.join(name);
    let _ = std::fs::remove_file(&path);
    let c = std::ffi::CString::new(path.to_string_lossy().as_bytes()).expect("a path");
    // SAFETY: a path's text, NUL at its end.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0, "mkfifo");
    path.to_string_lossy().into_owned()
}

/// A pipe nothing has written to. Its far end is open to read and write, which a FIFO's
/// opening does not wait for.
#[cfg(target_os = "linux")]
pub(crate) fn pipe(name: &str) -> Pipe {
    let path = fifo(name);
    let far = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .expect("the far end");
    Pipe { path, far }
}

/// A pipe nothing has written to: the far end is its server's, which writes.
#[cfg(windows)]
pub(crate) fn pipe(name: &str) -> Pipe {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_OUTBOUND;
    use windows_sys::Win32::System::Pipes::CreateNamedPipeW;
    let path = format!(r"\\.\pipe\moddil-host-cancel-{}-{name}", std::process::id());
    let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
    // SAFETY: a new pipe's server end, with one instance, which `far` owns.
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
    // SAFETY: the server's handle, just made.
    let far = unsafe { std::fs::File::from_raw_handle(h as _) };
    Pipe { path, far }
}

/// The near end of `p`, open for reading: its number in `files`, and its handle.
fn near(files: &mut Files, p: &Pipe) -> (i64, Handle) {
    let id = files.open(AMBIENT, &p.path, READ);
    assert!(id >= 0, "{} opened: {id}", p.path);
    (id, files.handle(id).expect("open"))
}

/// Submits a read of up to `len` bytes of `h`: it, and what its waking sends to. It is under way
/// at the OS once this returns.
fn read(h: &Handle, len: usize) -> (Pending, mpsc::Receiver<()>) {
    assert!(super::able(h, false), "able, with {}", backend());
    let (tx, rx) = mpsc::channel();
    let p = submit(
        h,
        Op::Read { at: None, len },
        Box::new(move || {
            let _ = tx.send(());
        }),
    );
    (p, rx)
}

/// Waits for `p`'s completion: its result, and the bytes it read.
fn ended(p: &Pending, rx: &mpsc::Receiver<()>, len: usize) -> (i64, Vec<u8>) {
    rx.recv_timeout(LONG).expect("woken");
    let mut out = vec![0; len];
    let r = p.read_into(&mut out);
    out.truncate(usize::try_from(r).unwrap_or(0));
    (r, out)
}

/// Whether there is no I/O of the OS's to cancel here.
fn threads() -> bool {
    if backend() == "threads" {
        eprintln!("skipped: this OS does file I/O on threads");
        return true;
    }
    false
}

/// Waits until only `n` hold `h`'s file open.
fn held_by(h: &Handle, n: usize) {
    until(&format!("only {n} hold the file"), || h.holders() == n);
}

/// Waits until `so`, which `what` says.
pub(crate) fn until(what: &str, mut so: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !so() {
        assert!(start.elapsed() < LONG, "never: {what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The cancel wins: a read of a pipe with nothing in it ends `CANCELLED`, having taken
/// nothing, so what is written afterwards is the next read's.
#[test]
fn a_read_cancelled_before_the_os_did_it_took_nothing() {
    if threads() {
        return;
    }
    let mut files = Files::default();
    let mut p = pipe("wins");
    let (_, h) = near(&mut files, &p);
    let (r, rx) = read(&h, 16);
    assert_eq!(r.result(), None, "under way");
    r.cancel();
    assert_eq!(ended(&r, &rx, 16), (CANCELLED, Vec::new()));
    // Cancelled again, it is as it was.
    r.cancel();
    r.canceller().cancel();
    assert_eq!(r.result(), Some(CANCELLED));
    p.far.write_all(b"kept").expect("written");
    let (r, rx) = read(&h, 16);
    assert_eq!(ended(&r, &rx, 16), (4, b"kept".to_vec()));
}

/// The cancel loses: a read the OS had done keeps its result, whatever cancels it afterwards.
#[test]
fn a_read_the_os_had_done_keeps_its_result() {
    if threads() {
        return;
    }
    let mut files = Files::default();
    let mut p = pipe("loses");
    let (_, h) = near(&mut files, &p);
    p.far.write_all(b"done").expect("written");
    let (r, rx) = read(&h, 16);
    let k = r.canceller();
    rx.recv_timeout(LONG).expect("woken");
    r.cancel();
    k.cancel();
    let mut out = [0u8; 16];
    assert_eq!(r.read_into(&mut out), 4);
    assert_eq!(&out[..4], b"done");
}

/// Waits none to 60 microseconds, by turns: for what is asked in round `i` of a race to come
/// sooner or later than what it races with.
pub(crate) fn spin(i: u32) {
    let wait = Duration::from_micros(u64::from(i % 16) * 4);
    let from = std::time::Instant::now();
    while from.elapsed() < wait {
        std::hint::spin_loop();
    }
}

/// Waits until the pipe whose end is `far` is full.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn full(far: &std::fs::File) {
    use std::os::fd::AsRawFd;
    let fd = far.as_raw_fd();
    // SAFETY: the far end's descriptor, open.
    let room = unsafe { libc::fcntl(fd, libc::F_GETPIPE_SZ) };
    until("the pipe is full", || {
        let mut held = 0;
        // SAFETY: as above; `held` is what it writes to.
        let ok = unsafe { libc::ioctl(fd, libc::FIONREAD, &raw mut held) };
        ok == 0 && held >= room
    });
}

/// What the pipe whose end is `far` holds, without waiting for more.
#[cfg(unix)]
pub(crate) fn drained(far: &mut std::fs::File) -> Vec<u8> {
    use std::io::Read;
    use std::os::fd::AsRawFd;
    // SAFETY: the far end's descriptor, open.
    #[allow(unsafe_code)]
    unsafe {
        let fd = far.as_raw_fd();
        libc::fcntl(
            fd,
            libc::F_SETFL,
            libc::fcntl(fd, libc::F_GETFL) | libc::O_NONBLOCK,
        );
    }
    let mut got = Vec::new();
    let mut buf = [0u8; 65536];
    loop {
        match far.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => got.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(e) => panic!("the pipe read: {e}"),
        }
    }
    got
}

/// The race: a byte written as its read is cancelled is read by that read, or by the next: in
/// neither order is it lost, or read twice.
#[test]
fn a_byte_written_as_its_read_is_cancelled_is_read_once() {
    if threads() {
        return;
    }
    let mut files = Files::default();
    let mut p = pipe("race");
    let (_, h) = near(&mut files, &p);
    let (mut kept, mut cancelled) = (0, 0);
    for i in 0..400u32 {
        let byte = [(i % 251) as u8];
        let (r, rx) = read(&h, 1);
        let k = r.canceller();
        let go = std::sync::Barrier::new(2);
        std::thread::scope(|s| {
            s.spawn(|| {
                go.wait();
                spin(i);
                k.cancel();
            });
            go.wait();
            p.far.write_all(&byte).expect("written");
        });
        match ended(&r, &rx, 1) {
            (1, got) => {
                assert_eq!(got, byte, "round {i}");
                kept += 1;
            }
            (CANCELLED, _) => {
                let (r, rx) = read(&h, 1);
                assert_eq!(ended(&r, &rx, 1), (1, byte.to_vec()), "round {i}");
                cancelled += 1;
            }
            other => panic!("round {i}: {other:?}"),
        }
    }
    eprintln!("the read kept its byte {kept} times, and was cancelled {cancelled} times");
}

/// A file whose number is closed while a read of it is under way stays open, and the read's
/// bytes its own, until the read's completion has come: what is written then is read.
#[test]
fn a_file_closed_while_a_read_waits_is_open_until_the_read_is_done() {
    if threads() {
        return;
    }
    let mut files = Files::default();
    let mut p = pipe("closed");
    let (id, h) = near(&mut files, &p);
    let (r, rx) = read(&h, 16);
    // The table's, this test's, and the read's.
    assert_eq!(h.holders(), 3);
    assert_eq!(files.close(id), 0);
    assert_eq!(h.holders(), 2);
    assert_eq!(r.result(), None, "under way, its file's number closed");
    p.far.write_all(b"late").expect("written");
    assert_eq!(ended(&r, &rx, 16), (4, b"late".to_vec()));
    drop(r);
    held_by(&h, 1);

    // And cancelled, not done: the file is let go once the cancelled read's completion came.
    let p = pipe("closed-cancelled");
    let (id, h) = near(&mut files, &p);
    let (r, rx) = read(&h, 16);
    assert_eq!(files.close(id), 0);
    r.cancel();
    assert_eq!(ended(&r, &rx, 16), (CANCELLED, Vec::new()));
    drop(r);
    held_by(&h, 1);
}

/// A caller that goes away (its run ended) leaves the operation the OS's side's: cancelled or
/// not, its bytes and its file are kept until its completion has come, and it wakes as it
/// would have.
#[test]
fn an_operation_whose_caller_is_gone_is_kept_until_its_completion() {
    if threads() {
        return;
    }
    let mut files = Files::default();
    let mut p = pipe("gone");
    let (_, h) = near(&mut files, &p);
    // The table's and this test's.
    assert_eq!(h.holders(), 2);

    // Cancelled as the run ends, and nothing waits for it.
    let (r, rx) = read(&h, 4096);
    r.cancel();
    drop(r);
    rx.recv_timeout(LONG).expect("its completion came");
    held_by(&h, 2);

    // Not cancelled: the OS writes to the bytes long after the caller went.
    let (r, rx) = read(&h, 4096);
    drop(r);
    assert_eq!(h.holders(), 3, "the OS's side holds the read");
    p.far.write_all(&[7; 4096]).expect("written");
    rx.recv_timeout(LONG).expect("its completion came");
    held_by(&h, 2);
}

/// Many reads under way at once, each cancelled from another thread as others complete: each
/// ends once, cancelled or with a byte, and no byte is lost.
#[test]
fn reads_cancelled_from_other_threads_each_end_once() {
    if threads() {
        return;
    }
    const N: usize = 64;
    let mut files = Files::default();
    let pipes: Vec<Pipe> = (0..N).map(|i| pipe(&format!("many{i}"))).collect();
    let nears: Vec<Handle> = pipes.iter().map(|p| near(&mut files, p).1).collect();
    let reads: Vec<(Pending, mpsc::Receiver<()>)> = nears.iter().map(|h| read(h, 1)).collect();
    std::thread::scope(|s| {
        for (i, (r, _)) in reads.iter().enumerate() {
            let k = r.canceller();
            let mut far = &pipes[i].far;
            s.spawn(move || {
                if i % 2 == 0 {
                    far.write_all(&[i.fit::<u8>()]).expect("written");
                }
                k.cancel();
            });
        }
    });
    for (i, (r, rx)) in reads.iter().enumerate() {
        match ended(r, rx, 1) {
            (1, got) => assert_eq!(got, [i.fit::<u8>()]),
            (CANCELLED, _) if i % 2 == 0 => {
                let (r, rx) = read(&nears[i], 1);
                assert_eq!(ended(&r, &rx, 1), (1, vec![i.fit::<u8>()]));
            }
            (CANCELLED, _) => {}
            other => panic!("read {i}: {other:?}"),
        }
        assert!(rx.try_recv().is_err(), "read {i} woke twice");
    }
}

/// A write the kernel took some of, and was then cancelled, is `CANCELLED`: the first of its
/// bytes are in the pipe, in order, and none of the rest.
#[cfg(target_os = "linux")]
#[test]
fn a_write_cancelled_part_of_the_way_wrote_its_first_bytes() {
    if threads() {
        return;
    }
    let mut files = Files::default();
    let mut p = pipe("partial");
    let id = files.open(AMBIENT, &p.path, crate::files::WRITE);
    let h = files.handle(id).expect("open");
    // More than a pipe holds (64 KiB, unless the system says otherwise).
    let bytes: Vec<u8> = (0..4usize << 20).map(|i| (i % 253).fit::<u8>()).collect();
    let (tx, rx) = mpsc::channel();
    let w = submit(
        &h,
        Op::Write {
            at: None,
            bytes: bytes.clone(),
        },
        Box::new(move || {
            let _ = tx.send(());
        }),
    );
    full(&p.far);
    assert_eq!(w.result(), None, "under way: the pipe is full");
    w.cancel();
    rx.recv_timeout(LONG).expect("woken");
    assert_eq!(w.result(), Some(CANCELLED));
    let got = drained(&mut p.far);
    eprintln!(
        "the cancelled write wrote {} of {} bytes",
        got.len(),
        bytes.len()
    );
    assert!(!got.is_empty() && got.len() < bytes.len(), "{}", got.len());
    assert!(got == bytes[..got.len()], "the first bytes, in order");
}

/// A write with a position, of which the OS took the first bytes before it was asked to end,
/// is `CANCELLED`, and leaves the position past those bytes: the next write goes on from
/// there. The completion is given to the port as the OS would give it, since a disk takes a
/// write whole.
#[cfg(windows)]
#[test]
fn a_write_cancelled_part_of_the_way_leaves_the_position_past_what_it_wrote() {
    use crate::files::{CURRENT, WRITE};
    if threads() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("moddil-host-cancel-pos-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a directory");
    let mut files = Files::default();
    let id = files.open(AMBIENT, &dir.join("f").to_string_lossy(), WRITE);
    assert!(id >= 0, "{id}");
    assert_eq!(files.write(id, b"abc"), 0);
    let h = files.handle(id).expect("open");
    assert!(super::able(&h, false));
    let (tx, rx) = mpsc::channel();
    let op = Op::Write {
        at: None,
        bytes: b"0123456789".to_vec(),
    };
    let s = super::way::made(
        &h,
        op,
        Box::new(move || {
            let _ = tx.send(());
        }),
    );
    s.cancelling
        .store(true, std::sync::atomic::Ordering::SeqCst);
    super::way::engine::completes(&s, 4, None);
    rx.recv_timeout(LONG).expect("woken");
    assert_eq!(
        s.result.load(std::sync::atomic::Ordering::Acquire),
        CANCELLED
    );
    assert_eq!(files.seek(id, 0, CURRENT), 7);
}

/// A walk asked to end goes no further than the step the kernel had done: a directory on the
/// way is closed again and the walk is `CANCELLED`, as it is when its step is interrupted or
/// cancelled, and its last step's file is opened all the same.
#[cfg(target_os = "linux")]
#[test]
fn a_walk_asked_to_end_stops_at_the_step_the_kernel_had_done() {
    use super::walk::WalkShared;
    use std::os::fd::IntoRawFd;
    let dir = std::env::temp_dir().join(format!("moddil-host-cancel-walk-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a directory");
    std::fs::write(dir.join("f"), "f").expect("a file");
    let steps = [(dir.clone(), false), ("f".into(), true)];
    let walk = || WalkShared::new(&steps, libc::O_RDONLY | libc::O_CLOEXEC).expect("a walk");
    // What the kernel would complete a step with: a descriptor of the walk's own.
    let fd = |p: &std::path::Path| std::fs::File::open(p).expect("opened").into_raw_fd();
    // Not asked to end: on to the next step, and then its file.
    let w = walk();
    assert!(w.stepped(fd(&dir)));
    assert!(!w.stepped(fd(&dir.join("f"))));
    assert!(w.take().expect("ended").is_ok());
    assert!(!w.asks(), "ended: nothing to ask the kernel");
    // Asked to end between its steps: no further, and what it had opened is closed.
    let w = walk();
    assert!(w.asks());
    assert!(!w.stepped(fd(&dir)));
    assert_eq!(w.take().expect("ended").err(), Some(CANCELLED));
    // Its step cancelled, or interrupted in a worker of the kernel's.
    for r in [-libc::ECANCELED, -libc::EINTR, -512] {
        let w = walk();
        assert!(w.stepped(fd(&dir)));
        assert!(w.asks());
        assert!(!w.stepped(r));
        assert_eq!(w.take().expect("ended").err(), Some(CANCELLED), "{r}");
    }
    // Asked to end as the kernel did its last step: the file is opened.
    let w = walk();
    assert!(w.stepped(fd(&dir)));
    assert!(w.asks());
    assert!(!w.stepped(fd(&dir.join("f"))));
    assert!(w.take().expect("ended").is_ok());
    // Not asked to: a step the kernel cancelled is a failure, as before.
    let w = walk();
    assert!(!w.stepped(-libc::ECANCELED));
    assert_eq!(w.take().expect("ended").err(), Some(crate::files::OTHER));
}

/// Walks cancelled as the ring does them each end once: with the file, or `CANCELLED`.
#[cfg(target_os = "linux")]
#[test]
fn walks_cancelled_as_the_ring_does_them_end_once() {
    if !super::able_walk() {
        eprintln!("skipped: no io_uring with openat2 here ({})", backend());
        return;
    }
    let dir = std::env::temp_dir().join(format!("moddil-host-cancel-walks-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("a/b/c")).expect("directories");
    std::fs::write(dir.join("a/b/c/f"), "f").expect("a file");
    let mut files = Files::default();
    let at = files.root(AMBIENT, &dir.to_string_lossy());
    let paths = files.paths();
    let path = dir.join("a/b/c/f").to_string_lossy().into_owned();
    let (mut opened, mut cancelled) = (0, 0);
    for i in 0..400u32 {
        let (tx, rx) = mpsc::channel();
        let walk = paths.walk_open(at, &path, READ).expect("a walk");
        let w = super::submit_walk(
            walk,
            Box::new(move || {
                let _ = tx.send(());
            }),
        );
        let wait = Duration::from_micros(u64::from(i % 16) * 2);
        let from = std::time::Instant::now();
        while from.elapsed() < wait {
            std::hint::spin_loop();
        }
        w.canceller().cancel();
        rx.recv_timeout(LONG).expect("woken");
        match w.take().expect("ended") {
            Ok(_) => opened += 1,
            Err(CANCELLED) => cancelled += 1,
            Err(c) => panic!("round {i}: {c}"),
        }
        assert!(rx.try_recv().is_err(), "round {i} woke twice");
    }
    eprintln!("a walk opened its file {opened} times, and was cancelled {cancelled} times");
}
