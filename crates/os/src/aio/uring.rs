//! `io_uring`: one ring a process, started at the first file operation that asks for it, whose
//! completions a thread of its own waits for. Each operation is filed by a number, its entry's
//! `user_data`, until its completion comes; a write the kernel took only some of is submitted
//! again for the rest.

use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use io_uring::{IoUring, Probe, opcode, squeue, types};

use super::walk::WalkShared;
use super::{CHUNK, Kind, Shared};
use crate::files::{OTHER, code};

/// The `user_data` of a cancellation, whose own completion says nothing.
const CANCEL: u64 = u64::MAX;

/// The offset at which a read or write uses the file's position, and moves it on.
const AT_POSITION: u64 = u64::MAX;

pub(super) struct Ring {
    ring: IoUring,
    /// Held while an entry is pushed: the submission queue is one.
    push: Mutex<()>,
    /// The operations under way, by number.
    ops: Mutex<HashMap<u64, Job>>,
    next: AtomicU64,
    /// Whether the kernel has `openat2` for the ring.
    walks: bool,
}

/// What is under way: a file's operation, or a path's walk.
#[derive(Clone)]
enum Job {
    File(Arc<Shared>),
    Walk(Arc<WalkShared>),
}

/// The process's ring, started at the first call: none where the kernel has none, refuses one,
/// or lacks what is needed, or where `MODDIL_FILE_IO=threads`.
pub(super) fn ring() -> Option<&'static Ring> {
    static RING: OnceLock<Option<Ring>> = OnceLock::new();
    RING.get_or_init(|| {
        if super::threads_asked() {
            return None;
        }
        let ring = IoUring::new(256).ok()?;
        let p = ring.params();
        // Reads and writes at the file's position (5.6), and no completion dropped when the
        // queue is full (5.5).
        if !p.is_feature_rw_cur_pos() || !p.is_feature_nodrop() {
            return None;
        }
        let mut probe = Probe::new();
        ring.submitter().register_probe(&mut probe).ok()?;
        let codes = [
            opcode::Read::CODE,
            opcode::Write::CODE,
            opcode::Fsync::CODE,
            opcode::AsyncCancel::CODE,
        ];
        if !codes.iter().all(|&c| probe.is_supported(c)) {
            return None;
        }
        Some(Ring {
            ring,
            push: Mutex::new(()),
            ops: Mutex::new(HashMap::new()),
            next: AtomicU64::new(0),
            walks: probe.is_supported(opcode::OpenAt2::CODE),
        })
    })
    .as_ref()
    .inspect(|r| serve_once(r))
}

/// Starts, once, the thread that waits for the ring's completions.
fn serve_once(r: &'static Ring) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        std::thread::Builder::new()
            .name("moddil-io-uring".to_string())
            .spawn(move || r.serve())
            .expect("the io_uring thread");
    });
}

/// Starts operation `s`: its number.
pub(super) fn start(s: &Arc<Shared>) -> u64 {
    let r = ring().expect("io_uring, as `able` said");
    let id = r.next.fetch_add(1, Ordering::Relaxed);
    r.ops
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(id, Job::File(s.clone()));
    r.push(&entry(s, id));
    id
}

/// Starts walk `w`: its number.
pub(super) fn start_walk(w: &Arc<WalkShared>) -> u64 {
    let r = ring().expect("io_uring, as `able_walk` said");
    let id = r.next.fetch_add(1, Ordering::Relaxed);
    r.ops
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(id, Job::Walk(w.clone()));
    r.push(&w.entry(id));
    id
}

/// Asks the kernel to cancel operation `id`.
pub(super) fn cancel(id: u64) {
    if let Some(r) = ring() {
        r.push(&opcode::AsyncCancel::new(id).build().user_data(CANCEL));
    }
}

/// Operation `s`'s entry: a write's from what is not written yet.
fn entry(s: &Shared, id: u64) -> squeue::Entry {
    let fd = types::Fd(s.file.open().file.as_raw_fd());
    let e = match s.kind {
        Kind::Read => opcode::Read::new(fd, s.ptr(0), s.len() as u32)
            .offset(s.at.unwrap_or(AT_POSITION))
            .build(),
        Kind::Write => {
            let done = s.written.load(Ordering::Acquire);
            let n = (s.len() - done).min(CHUNK);
            opcode::Write::new(fd, s.ptr(done), n as u32)
                .offset(s.at.map_or(AT_POSITION, |a| a + done as u64))
                .build()
        }
        Kind::Sync { data_only } => {
            let flags = if data_only {
                types::FsyncFlags::DATASYNC
            } else {
                types::FsyncFlags::empty()
            };
            opcode::Fsync::new(fd).flags(flags).build()
        }
    };
    e.user_data(id)
}

impl Ring {
    /// Whether it opens paths.
    pub(super) fn walks(&self) -> bool {
        self.walks
    }

    /// Pushes `e` and submits it.
    fn push(&self, e: &squeue::Entry) {
        {
            let _held = self.push.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                // SAFETY: only the holder of `push` uses the submission queue, and each entry's
                // buffer is its operation's, kept in `ops` until its completion has come.
                let mut sq = unsafe { self.ring.submission_shared() };
                if unsafe { sq.push(e) }.is_ok() {
                    break;
                }
                drop(sq);
                // Full: what is in it goes to the kernel first.
                if self.ring.submit().is_err() {
                    std::thread::yield_now();
                }
            }
        }
        let _ = self.ring.submit();
    }

    /// Waits for completions, for ever, and completes their operations.
    fn serve(&self) {
        loop {
            if let Err(e) = self.ring.submitter().submit_and_wait(1)
                && e.raw_os_error() != Some(libc_eintr())
            {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            // SAFETY: only this thread uses the completion queue.
            let got: Vec<(u64, i32)> = unsafe { self.ring.completion_shared() }
                .map(|c| (c.user_data(), c.result()))
                .collect();
            for (id, r) in got {
                self.complete(id, r);
            }
        }
    }

    /// Operation `id` has completed with `r`: the bytes it read or wrote, or `-errno`.
    fn complete(&self, id: u64, r: i32) {
        if id == CANCEL {
            return;
        }
        let job = self
            .ops
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&id)
            .cloned();
        let s = match job {
            None => return,
            Some(Job::File(s)) => s,
            Some(Job::Walk(w)) => {
                // Interrupted before it did anything, or on to the next step: an entry again.
                if r == -libc_eintr() || w.stepped(r) {
                    self.push(&w.entry(id));
                } else {
                    self.ops
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .remove(&id);
                }
                return;
            }
        };
        let result = if r == -libc_eintr() {
            // Interrupted before it did anything: again.
            self.push(&entry(&s, id));
            return;
        } else if r < 0 {
            let e = std::io::Error::from_raw_os_error(-r);
            if r == -libc_ecanceled() {
                OTHER
            } else {
                code(&e)
            }
        } else {
            match s.kind {
                Kind::Read => i64::from(r),
                Kind::Write => {
                    let done = s.written.fetch_add(r as usize, Ordering::AcqRel) + r as usize;
                    if r == 0 {
                        OTHER
                    } else if done < s.len() {
                        self.push(&entry(&s, id));
                        return;
                    } else {
                        0
                    }
                }
                Kind::Sync { .. } => 0,
            }
        };
        self.ops
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
        s.finish(result);
    }
}

/// `EINTR`.
const fn libc_eintr() -> i32 {
    4
}

/// `ECANCELED`.
const fn libc_ecanceled() -> i32 {
    125
}
