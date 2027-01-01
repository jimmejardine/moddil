//! What every compiler lowers the same way, whatever instructions it emits: Cranelift's
//! lowering here and LLVM's (`moddil-llvm`) both read these.

use moddil_mir::OsOp;
use moddil_rt::RtFn;
use moddil_sema::Ty;

/// The runtime's function for `op`: its own, or one it shares (a channel the OS feeds, what is
/// asked of a path).
pub fn os_fn(op: OsOp) -> RtFn {
    match op {
        OsOp::ArgCount => RtFn::OsArgCount,
        OsOp::ArgLen => RtFn::OsArgLen,
        OsOp::ArgCopy => RtFn::OsArgCopy,
        OsOp::EnvLen => RtFn::OsEnvLen,
        OsOp::EnvCopy => RtFn::OsEnvCopy,
        OsOp::WriteStderr => RtFn::OsWriteStderr,
        OsOp::WriteStdout => RtFn::OsWriteStdout,
        OsOp::FlushStdout => RtFn::OsFlushStdout,
        OsOp::StdinOpen => RtFn::OsStdinOpen,
        OsOp::TaskTreeLen => RtFn::OsTaskTreeLen,
        OsOp::TaskTreeCopy => RtFn::OsTaskTreeCopy,
        OsOp::Random => RtFn::OsRandom,
        OsOp::WallClock => RtFn::OsWallClock,
        OsOp::Listen => RtFn::OsListen,
        OsOp::TermOpen => RtFn::OsTermOpen,
        OsOp::TermSize => RtFn::OsTermSize,
        OsOp::TermRaw => RtFn::OsTermRaw,
        OsOp::Connect => RtFn::OsConnect,
        OsOp::Fetch => RtFn::OsFetch,
        OsOp::Incoming | OsOp::Arrivals | OsOp::Signals | OsOp::Room => RtFn::OsChannel,
        OsOp::Take => RtFn::OsTake,
        OsOp::TakeLine => RtFn::OsTakeLine,
        OsOp::Unsent => RtFn::OsUnsent,
        OsOp::Send => RtFn::OsSend,
        OsOp::WebCrypto => RtFn::OsWebCrypto,
        OsOp::Close => RtFn::OsClose,
        OsOp::FileOpen => RtFn::OsFileOpen,
        OsOp::FileRead => RtFn::OsFileRead,
        OsOp::FileWrite => RtFn::OsFileWrite,
        OsOp::FileClose => RtFn::OsFileClose,
        OsOp::FileSeek | OsOp::FileSync | OsOp::FileSyncData => RtFn::OsFileCtl,
        OsOp::FileReadAt | OsOp::FileWriteAt | OsOp::FileStatOpen => RtFn::OsFileAt,
        OsOp::FileSetTimes
        | OsOp::FileSetReadOnly
        | OsOp::FileSetMode
        | OsOp::FileSetTimesOpen
        | OsOp::FileSetReadOnlyOpen
        | OsOp::FileSetModeOpen => RtFn::OsFileSet,
        OsOp::FileSize | OsOp::FileRemove | OsOp::DirCreate | OsOp::FileRoot => RtFn::OsFilePath,
        OsOp::FileRename
        | OsOp::DirList
        | OsOp::FileStat
        | OsOp::LinkStat
        | OsOp::Symlink
        | OsOp::ReadLink
        | OsOp::HardLink => RtFn::OsFilePaths,
    }
}

/// What the runtime's function shared by several file operations is asked: as `moddil-rt`'s
/// `os_file_ctl`, `os_file_at`, `os_file_path` and `os_file_paths` number them.
pub fn file_what(op: OsOp) -> i64 {
    match op {
        OsOp::FileSync
        | OsOp::FileRemove
        | OsOp::FileWriteAt
        | OsOp::DirList
        | OsOp::FileSetReadOnly => 1,
        OsOp::FileSyncData
        | OsOp::DirCreate
        | OsOp::FileStat
        | OsOp::FileStatOpen
        | OsOp::FileSetMode => 2,
        OsOp::FileRoot | OsOp::LinkStat | OsOp::FileSetTimesOpen => 3,
        OsOp::Symlink | OsOp::FileSetReadOnlyOpen => 4,
        OsOp::ReadLink | OsOp::FileSetModeOpen => 5,
        OsOp::HardLink => 6,
        _ => 0,
    }
}

/// A `Simd`'s lane type and lane count, from the call's type arguments.
pub fn lane_type(targs: &[Ty]) -> Result<(Ty, usize), String> {
    let n = targs
        .iter()
        .find_map(|t| match t {
            Ty::Len(n) => Some(*n as usize),
            _ => None,
        })
        .ok_or("a `Simd` without its lane count")?;
    let t = targs
        .iter()
        .find(|t| !matches!(t, Ty::Len(_)))
        .cloned()
        .unwrap_or(Ty::Bool);
    Ok((t, n))
}
