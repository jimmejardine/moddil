//! A file function that waits for the OS on its own thread, ended from another
//! ([`crate::interrupt`]), on what stays under way until something ends it: a pipe nothing
//! has written to, and one nothing reads.

#![allow(unsafe_code)]

use moddil_cast::Fit;
use std::io::Write;
use std::sync::mpsc;
use std::time::Duration;

#[cfg(unix)]
use crate::aio::cancel_tests::drained;
use crate::aio::cancel_tests::{Pipe, pipe, spin, until};
use crate::files::{AMBIENT, CANCELLED, Files, Handle, READ};
use crate::interrupt::{Interrupter, begin};

/// How long a test waits for what must come.
const LONG: Duration = Duration::from_secs(30);

/// What ends a call on a thread of its own.
struct Ender {
    call: Interrupter,
    #[cfg(target_os = "linux")]
    thread: libc::pid_t,
}

impl Ender {
    fn interrupt(&self) {
        self.call.interrupt();
    }

    /// Waits until the call's thread waits at the OS: in the system call that reads, writes or
    /// opens, as `/proc` says.
    #[cfg(target_os = "linux")]
    fn waits(&self) {
        let of = format!("/proc/self/task/{}/syscall", self.thread);
        let io = [
            libc::SYS_read,
            libc::SYS_write,
            libc::SYS_openat,
            libc::SYS_openat2,
        ];
        until("the call waits at the OS", || {
            let said = std::fs::read_to_string(&of).expect("what the thread is in");
            // `running` where it is in none.
            let call = said.split(' ').next().and_then(|n| n.parse().ok());
            call.is_some_and(|n| io.contains(&n))
        });
    }

    /// Waits until the call's thread waits at the OS: its I/O is pending.
    #[cfg(windows)]
    fn waits(&self) {
        until("the call waits at the OS", || self.call.waits());
    }
}

/// The near end of `p`, open for reading.
fn near(files: &mut Files, p: &Pipe) -> Handle {
    let id = files.open(AMBIENT, &p.path, READ);
    assert!(id >= 0, "{} opened: {id}", p.path);
    files.handle(id).expect("open")
}

/// `io`, as a call of a thread of its own that can be ended: what ends it, and what gives its
/// result.
fn called<R: Send + 'static>(
    io: impl FnOnce() -> R + Send + 'static,
) -> (Ender, mpsc::Receiver<R>) {
    let (told, ender) = mpsc::channel();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let call = begin();
        let ender = Ender {
            call: call.interrupter(),
            #[cfg(target_os = "linux")]
            // SAFETY: it only says this thread's id.
            thread: unsafe { libc::gettid() },
        };
        told.send(ender).expect("told");
        let r = io();
        drop(call);
        let _ = tx.send(r);
    });
    (ender.recv_timeout(LONG).expect("begun"), rx)
}

/// A read of one byte of `h`, on a thread of its own: its result and the byte.
fn read(h: &Handle) -> (Ender, mpsc::Receiver<(i64, u8)>) {
    let h = h.clone();
    called(move || {
        let mut b = [0u8];
        (h.read(&mut b), b[0])
    })
}

/// A read of a pipe with nothing in it, asked to end, is `CANCELLED`, having taken nothing:
/// what is written afterwards is the next read's.
#[test]
fn a_read_asked_to_end_took_nothing() {
    let mut files = Files::default();
    let mut p = pipe("interrupt-read");
    let h = near(&mut files, &p);
    let (end, r) = read(&h);
    end.waits();
    assert!(r.try_recv().is_err(), "under way: the pipe is empty");
    end.interrupt();
    assert_eq!(r.recv_timeout(LONG).expect("ended").0, CANCELLED);
    p.far.write_all(b"x").expect("written");
    let (_, r) = read(&h);
    assert_eq!(r.recv_timeout(LONG).expect("read"), (1, b'x'));
}

/// A call asked to end before its thread waits at the OS does not wait there.
#[test]
fn a_read_asked_to_end_before_it_began_does_not_wait() {
    let mut files = Files::default();
    let p = pipe("interrupt-before");
    let h = near(&mut files, &p);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let call = begin();
        call.interrupter().interrupt();
        let mut b = [0u8];
        let _ = tx.send(h.read(&mut b));
    });
    assert_eq!(rx.recv_timeout(LONG).expect("ended"), CANCELLED);
}

/// The race: a byte written as its read is asked to end is read by that read, or by the
/// next: in neither order is it lost, or read twice.
#[test]
fn a_byte_written_as_its_read_is_asked_to_end_is_read_once() {
    let mut files = Files::default();
    let mut p = pipe("interrupt-race");
    let h = near(&mut files, &p);
    let (mut kept, mut ended) = (0, 0);
    for i in 0..400u32 {
        let byte = (i % 251) as u8;
        let (end, r) = read(&h);
        end.waits();
        let go = std::sync::Barrier::new(2);
        std::thread::scope(|s| {
            s.spawn(|| {
                go.wait();
                spin(i);
                end.interrupt();
            });
            go.wait();
            p.far.write_all(&[byte]).expect("written");
        });
        match r.recv_timeout(LONG).expect("ended") {
            (1, got) => {
                assert_eq!(got, byte, "round {i}");
                kept += 1;
            }
            (CANCELLED, _) => {
                let (_, r) = read(&h);
                assert_eq!(r.recv_timeout(LONG).expect("read"), (1, byte), "round {i}");
                ended += 1;
            }
            other => panic!("round {i}: {other:?}"),
        }
    }
    eprintln!("the read kept its byte {kept} times, and was ended {ended} times");
}

/// The opening of a FIFO nothing has opened the other end of waits for one: asked to end, it
/// is `CANCELLED`, and nothing is open.
#[cfg(target_os = "linux")]
#[test]
fn the_opening_of_a_fifo_asked_to_end_opened_nothing() {
    let path = crate::aio::cancel_tests::fifo("interrupt-open");
    let (end, r) = called(move || Files::default().open(AMBIENT, &path, READ));
    end.waits();
    assert!(r.try_recv().is_err(), "under way: no other end");
    end.interrupt();
    assert_eq!(r.recv_timeout(LONG).expect("ended"), CANCELLED);
}

/// And one resolved beneath a root, a directory at a time: its last step, the opening, is
/// ended, and it is `CANCELLED`.
#[cfg(target_os = "linux")]
#[test]
fn the_opening_of_a_fifo_beneath_a_root_asked_to_end_opened_nothing() {
    let path = crate::aio::cancel_tests::fifo("interrupt-open-beneath");
    let dir = std::path::Path::new(&path)
        .parent()
        .expect("its directory")
        .to_string_lossy()
        .into_owned();
    let (end, r) = called(move || {
        let mut files = Files::default();
        let root = files.root(AMBIENT, &dir);
        assert!(root >= 0, "a root: {root}");
        files.open(root, &path, READ)
    });
    end.waits();
    let got = r.try_recv();
    assert!(got.is_err(), "under way: no other end: {got:?}");
    end.interrupt();
    assert_eq!(r.recv_timeout(LONG).expect("ended"), CANCELLED);
}

/// A write the kernel took some of, and was then asked to end, is `CANCELLED`: the first of
/// its bytes are in the pipe, in order, and none of the rest.
#[cfg(target_os = "linux")]
#[test]
fn a_write_asked_to_end_part_of_the_way_wrote_its_first_bytes() {
    let mut files = Files::default();
    let mut p = pipe("interrupt-partial");
    let id = files.open(AMBIENT, &p.path, crate::files::WRITE);
    let h = files.handle(id).expect("open");
    // More than a pipe holds (64 KiB, unless the system says otherwise).
    let bytes: Vec<u8> = (0..4usize << 20).map(|i| (i % 253).fit::<u8>()).collect();
    let all = bytes.clone();
    let (end, r) = called(move || h.write(&all));
    end.waits();
    assert!(r.try_recv().is_err(), "under way: the pipe is full");
    end.interrupt();
    assert_eq!(r.recv_timeout(LONG).expect("ended"), CANCELLED);
    let got = drained(&mut p.far);
    assert!(!got.is_empty() && got.len() < bytes.len(), "{}", got.len());
    assert!(got == bytes[..got.len()], "the first bytes, in order");
}

/// A write to a pipe whose reader took the first of its bytes and no more, asked to end, is
/// `CANCELLED`: those bytes were read, in order, and none of the rest is there to read.
#[cfg(windows)]
#[test]
fn a_write_asked_to_end_part_of_the_way_wrote_its_first_bytes() {
    #![allow(unsafe_code)]
    use std::io::Read;
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_INBOUND;
    use windows_sys::Win32::System::Pipes::CreateNamedPipeW;
    let path = format!(
        r"\\.\pipe\moddil-host-interrupt-{}-partial",
        std::process::id()
    );
    let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
    // SAFETY: a new pipe's server end, with one instance, which `far` owns.
    let server = unsafe {
        CreateNamedPipeW(
            wide.as_ptr(),
            PIPE_ACCESS_INBOUND,
            0,
            1,
            4096,
            4096,
            0,
            std::ptr::null(),
        )
    };
    assert!(server as isize != -1, "a pipe");
    // SAFETY: the server's handle, just made.
    let mut far = unsafe { std::fs::File::from_raw_handle(server as _) };
    // The near end, open to write, for overlapped I/O as every file of this crate's is: a
    // pipe is not opened by the modes that make a file.
    let mut o = std::fs::OpenOptions::new();
    o.write(true);
    std::os::windows::fs::OpenOptionsExt::custom_flags(&mut o, crate::sys::overlapped::OVERLAPPED);
    let near = o.open(&path).expect("the near end");
    let h = Handle::opened(near, crate::files::WRITE).expect("a handle");
    let bytes: Vec<u8> = (0..1usize << 20).map(|i| (i % 253).fit::<u8>()).collect();
    let all = bytes.clone();
    let (end, r) = called(move || h.write(&all));
    end.waits();
    let early = r.try_recv();
    assert!(
        early.is_err(),
        "under way: nothing reads yet, not {early:?}"
    );
    let mut got = vec![0u8; 1000];
    far.read_exact(&mut got).expect("the first bytes");
    assert!(r.try_recv().is_err(), "under way: nothing reads the rest");
    end.interrupt();
    assert_eq!(r.recv_timeout(LONG).expect("ended"), CANCELLED);
    assert!(got == bytes[..1000], "the first bytes, in order");
    // What is left of it to read, its writer's end being closed: what follows, and not all.
    let mut rest = Vec::new();
    let mut buf = [0u8; 65536];
    loop {
        match far.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => rest.extend_from_slice(&buf[..n]),
        }
    }
    eprintln!(
        "{} more bytes of the ended write were in the pipe",
        rest.len()
    );
    assert!(rest.len() < bytes.len() - 1000, "{}", rest.len());
    assert!(rest == bytes[1000..1000 + rest.len()], "in order");
}
