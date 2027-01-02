//! A ring the kernel refuses: a seccomp filter, as a container's may be, fails `io_uring_setup`
//! with `EPERM`, and file I/O is then the threads' (`os.file.5`). The filter is this process's
//! for good, so the test is a binary of its own.

#![cfg(target_os = "linux")]
#![allow(unsafe_code)]

use moddil_cast::{Fit, Low};
use moddil_host::aio;
use moddil_host::files::{AMBIENT, Files, READ, WRITE};

/// Has `io_uring_setup` fail with `EPERM` on this thread and those it starts.
fn refuse_io_uring() {
    let stmt = |code: u32, k: u32| libc::sock_filter {
        code: code.fit::<u16>(),
        jt: 0,
        jf: 0,
        k,
    };
    let mut filter = [
        // The system call's number: the first field of `seccomp_data`.
        stmt(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, 0),
        libc::sock_filter {
            code: (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K).fit::<u16>(),
            jt: 0,
            jf: 1,
            k: libc::SYS_io_uring_setup.low::<u32>(),
        },
        stmt(
            libc::BPF_RET | libc::BPF_K,
            libc::SECCOMP_RET_ERRNO | libc::EPERM as u32,
        ),
        stmt(libc::BPF_RET | libc::BPF_K, libc::SECCOMP_RET_ALLOW),
    ];
    let prog = libc::sock_fprog {
        len: filter.len().fit::<u16>(),
        filter: filter.as_mut_ptr(),
    };
    // SAFETY: the filter is four valid instructions, alive across the call, which copies them.
    unsafe {
        assert_eq!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), 0);
        assert_eq!(
            libc::prctl(
                libc::PR_SET_SECCOMP,
                libc::SECCOMP_MODE_FILTER,
                &raw const prog
            ),
            0,
            "{}",
            std::io::Error::last_os_error()
        );
    }
}

#[test]
fn a_ring_a_seccomp_filter_refuses_leaves_files_to_threads() {
    refuse_io_uring();
    assert_eq!(aio::backend(), "threads");
    assert!(!aio::able_walk());
    let dir = std::env::temp_dir().join(format!("moddil-host-seccomp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a directory");
    let path = dir.join("a.txt").to_string_lossy().into_owned();
    let mut files = Files::default();
    let w = files.open(AMBIENT, &path, WRITE);
    assert!(w >= 0);
    let h = files.handle(w).expect("open");
    // Nothing is the ring's: the caller does each on a thread that may wait.
    assert!(!aio::able(&h, false) && !aio::able(&h, true));
    assert_eq!(files.write(w, b"threads"), 0);
    assert_eq!(files.sync(w, false), 0);
    files.close(w);
    let r = files.open(AMBIENT, &path, READ);
    let mut buf = [0u8; 16];
    assert_eq!(files.read(r, &mut buf), 7);
    assert_eq!(&buf[..7], b"threads");
}
