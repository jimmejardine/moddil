//! The file functions in WebAssembly: the host's.

use crate::asked::FileSet;
use crate::files::NO_FS;
use crate::run::with_os;

/// The host's file system: the run's OS, whose functions each call the host.
pub(crate) type Fs = crate::sys::os::Os;

pub(crate) fn read(id: i64, at: Option<i64>, out: &mut [u8]) -> i64 {
    with_os(|os| {
        os.map_or(NO_FS, |os| match at {
            Some(o) => os.file_read_at(id, o, out),
            None => os.file_read(id, out),
        })
    })
}

pub(crate) fn write(id: i64, at: Option<i64>, bytes: &[u8]) -> i64 {
    with_os(|os| {
        os.map_or(NO_FS, |os| match at {
            Some(o) => os.file_write_at(id, o, bytes),
            None => os.file_write(id, bytes),
        })
    })
}

pub(crate) fn sync(id: i64, data_only: bool) -> i64 {
    with_os(|os| os.map_or(NO_FS, |os| os.file_sync(id, data_only)))
}

pub(crate) fn seek(id: i64, offset: i64, from: i64) -> i64 {
    with_os(|os| os.map_or(NO_FS, |os| os.file_seek(id, offset, from)))
}

pub(crate) fn close(id: i64) -> i64 {
    with_os(|os| os.map_or(NO_FS, |os| os.file_close(id)))
}

pub(crate) fn stat_open(id: i64, out: &mut [u8]) -> i64 {
    with_os(|os| os.map_or(NO_FS, |os| os.file_stat_open(id, out)))
}

pub(crate) fn set_open(what: FileSet, id: i64, a: i64, b: i64) -> i64 {
    // As the host numbers them (`moddil_host_fs_fset`).
    let what = match what {
        FileSet::Times | FileSet::TimesOpen => 0,
        FileSet::ReadOnly | FileSet::ReadOnlyOpen => 1,
        FileSet::Mode | FileSet::ModeOpen => 2,
    };
    with_os(|os| os.map_or(NO_FS, |os| os.file_set_open(what, id, [a, b])))
}

pub(crate) fn stat(at: i64, path: &str, follow: bool, out: &mut [u8]) -> i64 {
    on_paths(|fs| fs.stat(at, path, follow, out))
}

pub(crate) fn open(at: i64, path: &str, mode: i64) -> i64 {
    with_os(|os| os.map_or(NO_FS, |os| os.file_open(at, path, mode)))
}

pub(crate) fn root(at: i64, path: &str) -> i64 {
    with_os(|os| os.map_or(NO_FS, |os| os.file_root(at, path)))
}

pub(crate) fn on_paths(io: impl FnOnce(&Fs) -> i64) -> i64 {
    with_os(|os| os.map_or(NO_FS, |os| io(os)))
}
