//! Paths opened by the ring of [`crate::aio`], while the caller goes on.

use std::path::PathBuf;

use super::{AMBIENT, APPEND, CREATE_NEW, OTHER, OUTSIDE, Paths, READ, WRITE, parts};
use crate::aio::Walk;

impl Paths {
    /// The steps `path` is opened by at root `at`: each a path and whether it stays beneath the
    /// directory the one before opened, as [`Paths::locate`] and [`Paths::dir`] resolve it.
    fn steps(&self, at: i64, path: &str) -> Result<Vec<(PathBuf, bool)>, i64> {
        if at == AMBIENT {
            return Ok(vec![(PathBuf::from(path), false)]);
        }
        let Some(root) = self.root_at(at) else {
            return Err(if at < 0 { at } else { OTHER });
        };
        let ps = parts(path);
        if ps.iter().any(|p| p == "..") || !ps.starts_with(&root.parts) {
            return Err(OUTSIDE);
        }
        let mut steps = self.steps(root.at, &root.path)?;
        let rest = &ps[root.parts.len()..];
        if !rest.is_empty() {
            steps.push((rest.iter().collect(), true));
        }
        Ok(steps)
    }

    /// [`Paths::open`], as a walk the ring does: what it opens is
    /// [`crate::files::Handle::opened`]'s to check.
    ///
    /// # Errors
    ///
    /// The error code, as [`Paths::open`] gives it.
    pub fn walk_open(&self, at: i64, path: &str, mode: i64) -> Result<Walk, i64> {
        let flags = match mode {
            READ => libc::O_RDONLY,
            WRITE => libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC,
            APPEND => libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT,
            CREATE_NEW => libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
            _ => return Err(OTHER),
        };
        Walk::new(&self.steps(at, path)?, flags | libc::O_CLOEXEC).ok_or(OTHER)
    }

    /// [`Paths::stat`], as a walk the ring does: it opens what is at the
    /// path, not to read or write it, for [`crate::files::stat_file`].
    ///
    /// # Errors
    ///
    /// The error code, as [`Paths::stat`] gives it.
    pub fn walk_stat(&self, at: i64, path: &str, follow: bool) -> Result<Walk, i64> {
        let link = if follow { 0 } else { libc::O_NOFOLLOW };
        let flags = libc::O_PATH | libc::O_CLOEXEC | link;
        Walk::new(&self.steps(at, path)?, flags).ok_or(OTHER)
    }
}
