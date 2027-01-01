//! Files ([`crate::files`]). Each is opened for overlapped I/O, so that the completion port of
//! [`crate::aio`] can do its reads and writes; a file opened so has no position of the OS's, so
//! its position is kept here.

use std::fs::{File, Metadata, OpenOptions, Permissions};
use std::io::{ErrorKind, Result, SeekFrom};
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use cap_std::fs::Dir;
use moddil_sched::Held as _;

use super::overlapped;
use crate::files::{APPEND, NO_FS, READ, WRITE};

/// Whether files have Unix mode bits.
pub(crate) const MODES: bool = false;

/// The error of a symbolic link not made as the privilege for it is not held.
const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;

/// `FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES`, for `OpenOptionsExt::access_mode`: what
/// reading and setting a file's times and attributes needs, which a read-only file gives too.
const ATTRIBUTES: u32 = 0x0080 | 0x0100;

/// `FILE_FLAG_BACKUP_SEMANTICS`, for `OpenOptionsExt::custom_flags`: a directory opens too.
const BACKUP_SEMANTICS: u32 = 0x0200_0000;

/// A file open, and whether it was opened for appending, where a write at an offset is refused.
pub(crate) struct Open {
    pub(crate) file: File,
    pub(crate) appends: bool,
    /// Its position.
    pub(crate) pos: Mutex<u64>,
    /// Whether it is tied to the completion port of [`crate::aio`], once asked.
    pub(crate) ported: OnceLock<bool>,
}

impl Open {
    pub(crate) fn new(file: File, appends: bool) -> Open {
        Open {
            file,
            appends,
            pos: Mutex::new(0),
            ported: OnceLock::new(),
        }
    }

    /// Reads into `out` from the position: how many bytes.
    pub(crate) fn read(&self, out: &mut [u8]) -> Result<usize> {
        let mut pos = self.pos.lock().held();
        let n = overlapped::read_at(&self.file, *pos, out)?;
        *pos += n as u64;
        Ok(n)
    }

    /// Writes all of `bytes` at the position, or at the end of a file open for appending.
    pub(crate) fn write(&self, bytes: &[u8]) -> Result<()> {
        let mut pos = self.pos.lock().held();
        let at = if self.appends { overlapped::END } else { *pos };
        let mut done = 0;
        let r = overlapped::write_all_at(&self.file, at, bytes, &mut done);
        // Past what is written, of a write that failed part of the way too.
        *pos = if self.appends {
            self.file.metadata().map_or(*pos, |m| m.len())
        } else {
            *pos + done as u64
        };
        r
    }

    /// Moves the position: where it is now.
    pub(crate) fn seek(&self, to: SeekFrom) -> Result<u64> {
        let mut pos = self.pos.lock().held();
        let (base, offset) = match to {
            SeekFrom::Start(n) => (n, 0),
            SeekFrom::Current(offset) => (*pos, offset),
            SeekFrom::End(offset) => (self.file.metadata()?.len(), offset),
        };
        let to = base
            .checked_add_signed(offset)
            .filter(|&n| i64::try_from(n).is_ok())
            .ok_or(ErrorKind::InvalidInput)?;
        *pos = to;
        Ok(to)
    }

    /// Reads into `out` at `offset`, the position left where it was: how many bytes.
    pub(crate) fn read_at(&self, offset: u64, out: &mut [u8]) -> Result<usize> {
        overlapped::read_at(&self.file, offset, out)
    }

    /// Writes all of `bytes` at `offset`, the position left where it was.
    pub(crate) fn write_at(&self, offset: u64, bytes: &[u8]) -> Result<()> {
        overlapped::write_all_at(&self.file, offset, bytes, &mut 0)
    }
}

/// Opens the file at `path`, as the OS resolves it, in `mode`, for overlapped I/O.
pub(crate) fn open_ambient(path: &Path, mode: i64) -> Result<File> {
    let mut o = OpenOptions::new();
    match mode {
        READ => o.read(true),
        WRITE => o.write(true).create(true).truncate(true),
        APPEND => o.append(true).create(true),
        _ => o.write(true).create_new(true),
    };
    o.custom_flags(overlapped::OVERLAPPED).open(path)
}

/// Has `o` open a file beneath a root for its reads and writes: for overlapped I/O.
pub(crate) fn for_transfers(o: &mut cap_std::fs::OpenOptions) {
    cap_std::fs::OpenOptionsExt::custom_flags(o, overlapped::OVERLAPPED);
}

/// Has `o` open what is at a path to read and set what the OS keeps about it.
pub(crate) fn for_attributes(o: &mut OpenOptions) {
    o.access_mode(ATTRIBUTES).custom_flags(BACKUP_SEMANTICS);
}

/// As [`for_attributes`], beneath a root.
pub(crate) fn for_attributes_beneath(o: &mut cap_std::fs::OpenOptions) {
    use cap_std::fs::OpenOptionsExt;
    o.access_mode(ATTRIBUTES).custom_flags(BACKUP_SEMANTICS);
}

/// Makes `p` read-only, or not.
pub(crate) fn set_read_only(p: &mut Permissions, read_only: bool) {
    p.set_readonly(read_only);
}

/// Sets a file's mode bits: there are none.
pub(crate) fn set_mode(_: &File, _: i64) -> i64 {
    NO_FS
}

/// The mode bits of what a path names: -1, as there are none.
pub(crate) fn mode(_: &Metadata) -> i64 {
    -1
}

/// As [`mode`], of what is beneath a root.
pub(crate) fn mode_beneath(_: &cap_std::fs::Metadata) -> i64 {
    -1
}

/// Whether `target`, read relative to the directory of a link at `path`, is a directory now.
fn to_dir(path: &Path, target: &str, is_dir: impl Fn(&Path) -> bool) -> bool {
    let t = Path::new(target);
    let full = if t.has_root() {
        t.to_path_buf()
    } else {
        path.parent().unwrap_or(Path::new("")).join(t)
    };
    is_dir(&full)
}

/// `target` as Windows keeps a link's: with `\` for each `/`, which it does not follow a
/// link's target through.
fn kept(target: &str) -> String {
    target.replace('/', "\\")
}

/// Makes a symbolic link at `path` to `target`: to a directory, if one is there now.
pub(crate) fn symlink(target: &str, path: &Path) -> Result<()> {
    if to_dir(path, target, Path::is_dir) {
        std::os::windows::fs::symlink_dir(kept(target), path)
    } else {
        std::os::windows::fs::symlink_file(kept(target), path)
    }
}

/// As [`symlink`], beneath the root `d`.
pub(crate) fn symlink_beneath(d: &Dir, target: &str, path: &Path) -> Result<()> {
    if to_dir(path, target, |p| d.metadata(p).is_ok_and(|m| m.is_dir())) {
        d.symlink_dir(kept(target), path)
    } else {
        d.symlink_file(kept(target), path)
    }
}

/// The text of a link's target, `t` as the OS gives it: a relative one as it was written, of a
/// link made here ([`kept`]).
pub(crate) fn link_text(t: &Path) -> String {
    let text = t.to_string_lossy();
    if t.is_relative() {
        text.replace('\\', "/")
    } else {
        text.into_owned()
    }
}

/// Whether `e`, whose kind does not say so, is the OS not allowing what was asked.
pub(crate) fn denied(e: &std::io::Error) -> bool {
    e.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD)
}
