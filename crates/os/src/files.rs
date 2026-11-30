//! The file system (`os.file.1`): files open in a run, by number, and the operations on paths.
//! Each gives a number of 0 or more, or one of the error codes below, less than 0
//! (`os.file.2`), which `core::os` names and `moddil/fs` reads as an `FsError`. Reads and writes
//! go straight to the OS, unbuffered: `moddil/fs` buffers.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};

/// Nothing is at the path.
pub const NOT_FOUND: i64 = -1;
/// The OS does not allow it.
pub const DENIED: i64 = -2;
/// Something is already at the path.
pub const EXISTS: i64 = -3;
/// The path is a directory, where a file is wanted.
pub const IS_DIR: i64 = -4;
/// A part of the path is not a directory, where one is wanted.
pub const NOT_DIR: i64 = -5;
/// There is no file system: under a test, or in a browser.
pub const NO_FS: i64 = -6;
/// Any other failure: the device's, a directory not empty, a bad name.
pub const OTHER: i64 = -7;

/// A failure's code.
#[must_use]
pub fn code(e: &std::io::Error) -> i64 {
    match e.kind() {
        ErrorKind::NotFound => NOT_FOUND,
        ErrorKind::PermissionDenied => DENIED,
        ErrorKind::AlreadyExists => EXISTS,
        ErrorKind::IsADirectory => IS_DIR,
        ErrorKind::NotADirectory => NOT_DIR,
        _ => OTHER,
    }
}

fn status(r: std::io::Result<()>) -> i64 {
    r.map_or_else(|e| code(&e), |()| 0)
}

/// A file opened for reading.
pub const READ: i64 = 0;
/// For writing: created, or emptied.
pub const WRITE: i64 = 1;
/// For appending: created if missing.
pub const APPEND: i64 = 2;
/// For writing a file that must not exist yet.
pub const CREATE_NEW: i64 = 3;

/// The files a run has open.
#[derive(Default)]
pub struct Files {
    open: Vec<Option<File>>,
}

impl Files {
    /// Opens the file at `path` in `mode`: its number, or an error code.
    pub fn open(&mut self, path: &str, mode: i64) -> i64 {
        let mut o = OpenOptions::new();
        match mode {
            READ => o.read(true),
            WRITE => o.write(true).create(true).truncate(true),
            APPEND => o.append(true).create(true),
            CREATE_NEW => o.write(true).create_new(true),
            _ => return OTHER,
        };
        match o.open(path) {
            // A directory opens for reading on some systems: refused, as everywhere.
            Ok(f) if f.metadata().is_ok_and(|m| m.is_dir()) => IS_DIR,
            Ok(f) => {
                let at = match self.open.iter().position(Option::is_none) {
                    Some(i) => {
                        self.open[i] = Some(f);
                        i
                    }
                    None => {
                        self.open.push(Some(f));
                        self.open.len() - 1
                    }
                };
                at as i64
            }
            Err(e) => code(&e),
        }
    }

    fn file(&mut self, id: i64) -> Option<&mut File> {
        usize::try_from(id)
            .ok()
            .and_then(|i| self.open.get_mut(i))
            .and_then(Option::as_mut)
    }

    /// Reads into `out` from file `id`: how many bytes, 0 at its end, or an error code.
    pub fn read(&mut self, id: i64, out: &mut [u8]) -> i64 {
        match self.file(id) {
            Some(f) => loop {
                match f.read(out) {
                    Ok(n) => break n as i64,
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    Err(e) => break code(&e),
                }
            },
            None => OTHER,
        }
    }

    /// Writes all of `bytes` to file `id`: 0, or an error code.
    pub fn write(&mut self, id: i64, bytes: &[u8]) -> i64 {
        match self.file(id) {
            Some(f) => status(f.write_all(bytes)),
            None => OTHER,
        }
    }

    /// Closes file `id`: 0, or an error code. Its data is the OS's to write to the device.
    pub fn close(&mut self, id: i64) -> i64 {
        let taken = usize::try_from(id)
            .ok()
            .and_then(|i| self.open.get_mut(i))
            .and_then(Option::take);
        match taken {
            Some(mut f) => status(f.flush()),
            None => OTHER,
        }
    }
}

/// The size in bytes of the file at `path`, or an error code (a directory's is `IS_DIR`).
#[must_use]
pub fn size(path: &str) -> i64 {
    match std::fs::metadata(path) {
        Ok(m) if m.is_dir() => IS_DIR,
        Ok(m) => i64::try_from(m.len()).unwrap_or(i64::MAX),
        Err(e) => code(&e),
    }
}

/// Removes the file, or the empty directory, at `path`: 0, or an error code.
#[must_use]
pub fn remove(path: &str) -> i64 {
    match std::fs::metadata(path) {
        Ok(m) if m.is_dir() => status(std::fs::remove_dir(path)),
        Ok(_) => status(std::fs::remove_file(path)),
        Err(e) => code(&e),
    }
}

/// Renames `from` to `to`, replacing a file there: 0, or an error code.
#[must_use]
pub fn rename(from: &str, to: &str) -> i64 {
    status(std::fs::rename(from, to))
}

/// Makes a directory at `path`, whose parent exists: 0, or an error code.
#[must_use]
pub fn create_dir(path: &str) -> i64 {
    status(std::fs::create_dir(path))
}

/// The names in the directory at `path`, sorted, each followed by a line break, as much as
/// fits in `out`: how many bytes they are in all (more than `out` holds, if they did not fit),
/// or an error code.
pub fn list(path: &str, out: &mut [u8]) -> i64 {
    let entries = match std::fs::read_dir(path) {
        Ok(d) => d,
        Err(e) => return code(&e),
    };
    let mut names: Vec<String> = Vec::new();
    for e in entries {
        match e {
            Ok(e) => names.push(e.file_name().to_string_lossy().into_owned()),
            Err(e) => return code(&e),
        }
    }
    names.sort();
    let mut text = String::new();
    for n in names {
        text.push_str(&n);
        text.push('\n');
    }
    let k = text.len().min(out.len());
    out[..k].copy_from_slice(&text.as_bytes()[..k]);
    text.len() as i64
}
