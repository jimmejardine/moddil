//! A path opened by the ring, a step at a time ([`super::Walk`]): each step's `openat2` is the
//! kernel's to do while the caller goes on, the directory one step opened being where the next
//! is resolved. A step beneath a root's directory is resolved by the kernel so that it stays
//! there (`RESOLVE_BENEATH`): a symbolic link that leads out, or to an absolute path, fails the
//! step (`EXDEV`, [`OUTSIDE`]).

use std::ffi::CString;
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::{Mutex, PoisonError};

use io_uring::{opcode, squeue, types};

use super::AGAIN;
use crate::files::{OTHER, OUTSIDE, code};

/// One `openat2`: the path, and how it is opened.
struct Step {
    path: CString,
    how: types::OpenHow,
}

/// A walk under way, shared by its caller, the ring and the kernel.
pub(crate) struct WalkShared {
    steps: Vec<Step>,
    /// Which step is under way, and the directory it is resolved in: the one before's.
    at: Mutex<(usize, Option<OwnedFd>)>,
    result: Mutex<Option<Result<File, i64>>>,
    wake: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

/// What a step that opens a directory for the next is opened with.
const DIR: i32 = libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC;

impl WalkShared {
    /// A walk of `steps`, each a path and whether it stays beneath the directory before it, the
    /// last opened with `flags`: none for a path with a NUL in it, which names nothing.
    pub(crate) fn new(steps: &[(std::path::PathBuf, bool)], flags: i32) -> Option<WalkShared> {
        use std::os::unix::ffi::OsStrExt;
        let last = steps.len().checked_sub(1)?;
        let steps = steps
            .iter()
            .enumerate()
            .map(|(k, (path, beneath))| {
                let flags = if k == last { flags } else { DIR };
                // A mode only where a file may be made: `openat2` refuses one elsewhere.
                let mode = if flags & libc::O_CREAT == 0 { 0 } else { 0o666 };
                let resolve = if *beneath {
                    libc::RESOLVE_BENEATH | libc::RESOLVE_NO_MAGICLINKS
                } else {
                    0
                };
                let how = types::OpenHow::new()
                    .flags(u64::from(flags.cast_unsigned()))
                    .mode(mode)
                    .resolve(resolve);
                Some(Step {
                    path: CString::new(path.as_os_str().as_bytes()).ok()?,
                    how,
                })
            })
            .collect::<Option<Vec<Step>>>()?;
        Some(WalkShared {
            steps,
            at: Mutex::new((0, None)),
            result: Mutex::new(None),
            wake: Mutex::new(None),
        })
    }

    /// What is called once the walk has ended.
    pub(crate) fn on_end(&self, wake: Box<dyn FnOnce() + Send>) {
        *self.wake.lock().unwrap_or_else(PoisonError::into_inner) = Some(wake);
    }

    /// The entry of the step under way.
    pub(super) fn entry(&self, id: u64) -> squeue::Entry {
        let at = self.at.lock().unwrap_or_else(PoisonError::into_inner);
        let step = &self.steps[at.0];
        let dir = at.1.as_ref().map_or(libc::AT_FDCWD, AsRawFd::as_raw_fd);
        opcode::OpenAt2::new(types::Fd(dir), step.path.as_ptr(), &raw const step.how)
            .build()
            .user_data(id)
    }

    /// The step under way has completed with `r`, a file descriptor or `-errno`: whether there
    /// is a next step to submit. If not, the walk has finished and its caller is woken.
    pub(super) fn stepped(&self, r: i32) -> bool {
        let result = if r < 0 {
            Err(match -r {
                libc::EXDEV => OUTSIDE,
                libc::EAGAIN => AGAIN,
                libc::ECANCELED => OTHER,
                e => code(&std::io::Error::from_raw_os_error(e)),
            })
        } else {
            // SAFETY: the kernel opened it for this walk, which owns it from here.
            let fd = unsafe { OwnedFd::from_raw_fd(r) };
            let mut at = self.at.lock().unwrap_or_else(PoisonError::into_inner);
            if at.0 + 1 < self.steps.len() {
                // The directory before is closed as this one takes its place.
                *at = (at.0 + 1, Some(fd));
                return true;
            }
            at.1 = None;
            Ok(File::from(fd))
        };
        self.finish(result);
        false
    }

    /// The walk has ended with `r`: its caller is woken.
    fn finish(&self, r: Result<File, i64>) {
        *self.result.lock().unwrap_or_else(PoisonError::into_inner) = Some(r);
        let wake = self
            .wake
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(w) = wake {
            w();
        }
    }

    /// What the walk ended with, once: none before it has.
    pub(crate) fn take(&self) -> Option<Result<File, i64>> {
        self.result
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}
