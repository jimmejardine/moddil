//! What every compiler lowers the same way, whatever instructions it emits: Cranelift's
//! lowering here and LLVM's (`moddil-llvm`) both read these.

use moddil_mir::OsOp;
use moddil_rt::RtFn;
use moddil_sema::Ty;

/// An argument of one of the runtime's OS functions.
#[derive(Clone, Copy, Debug)]
pub enum OsArg {
    /// The value of the call's argument.
    Value(usize),
    /// The same, or 0 if the call has none there.
    ValueOr0(usize),
    /// The address and the length of the text or bytes the call's argument is.
    Text(usize),
    /// A number.
    Number(i64),
    /// No address.
    Null,
}

/// What one of the runtime's OS functions gives.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OsGives {
    /// Nothing the call asks for.
    Nothing,
    /// The call's result.
    Result,
    /// The id of a channel the OS feeds: the call's `Receiver`'s.
    Channel,
}

/// How a call of the `core` mod's `os` module is made.
#[derive(Clone, Copy, Debug)]
pub struct OsCall {
    /// The runtime's function: the operation's own, or one it shares.
    pub func: RtFn,
    /// What it is given.
    pub args: &'static [OsArg],
    /// What it gives.
    pub gives: OsGives,
}

/// How `op` is called. A function several operations share is given first which of them it is,
/// as `moddil-rt` numbers them.
pub fn os_call(op: OsOp) -> OsCall {
    use OsArg::{Null, Number as N, Text as T, Value as V, ValueOr0 as Or0};
    use OsGives::{Channel, Nothing, Result};
    let (func, args, gives): (RtFn, &[OsArg], OsGives) = match op {
        OsOp::ArgCount => (RtFn::OsArgCount, &[], Result),
        OsOp::ArgLen => (RtFn::OsArgLen, &[V(0)], Result),
        OsOp::ArgCopy => (RtFn::OsArgCopy, &[V(0), T(1)], Nothing),
        OsOp::EnvLen => (RtFn::OsEnvLen, &[T(0)], Result),
        OsOp::EnvCopy => (RtFn::OsEnvCopy, &[T(0), T(1)], Nothing),
        OsOp::WriteStderr => (RtFn::OsWriteStderr, &[T(0)], Nothing),
        OsOp::WriteStdout => (RtFn::OsWriteStdout, &[T(0)], Nothing),
        OsOp::FlushStdout => (RtFn::OsFlushStdout, &[], Nothing),
        OsOp::StdinOpen => (RtFn::OsStdinOpen, &[], Result),
        OsOp::TaskTreeLen => (RtFn::OsTaskTreeLen, &[], Result),
        OsOp::TaskTreeCopy => (RtFn::OsTaskTreeCopy, &[T(0)], Nothing),
        OsOp::Random => (RtFn::OsRandom, &[], Result),
        OsOp::WallClock => (RtFn::OsWallClock, &[], Result),
        OsOp::TermOpen => (RtFn::OsTermOpen, &[], Result),
        OsOp::TermSize => (RtFn::OsTermSize, &[], Result),
        OsOp::TermRaw => (RtFn::OsTermRaw, &[V(0)], Result),
        OsOp::Listen => (RtFn::OsListen, &[V(0)], Result),
        OsOp::Connect => (RtFn::OsConnect, &[T(0), V(1)], Result),
        OsOp::Fetch => (RtFn::OsFetch, &[T(0), T(1), T(2), T(3)], Result),
        OsOp::Incoming => (RtFn::OsChannel, &[N(0), V(0)], Channel),
        OsOp::Arrivals => (RtFn::OsChannel, &[N(1), V(0)], Channel),
        OsOp::Signals => (RtFn::OsChannel, &[N(2), N(0)], Channel),
        OsOp::Room => (RtFn::OsChannel, &[N(3), V(0)], Channel),
        OsOp::Take => (RtFn::OsTake, &[V(0), T(1)], Result),
        OsOp::TakeLine => (RtFn::OsTakeLine, &[V(0), T(1)], Result),
        OsOp::Unsent => (RtFn::OsUnsent, &[V(0)], Result),
        OsOp::Send => (RtFn::OsSend, &[V(0), T(1)], Result),
        OsOp::WebCrypto => (RtFn::OsWebCrypto, &[V(0), T(1), T(2), T(3), T(4)], Result),
        OsOp::Close => (RtFn::OsClose, &[V(0)], Nothing),
        // The file system (`os.file.1`).
        OsOp::FileOpen => (RtFn::OsFileOpen, &[V(0), T(1), V(2)], Result),
        OsOp::FileRead => (RtFn::OsFileRead, &[V(0), T(1)], Result),
        OsOp::FileWrite => (RtFn::OsFileWrite, &[V(0), T(1)], Result),
        OsOp::FileClose => (RtFn::OsFileClose, &[V(0)], Result),
        OsOp::FileSeek => (RtFn::OsFileCtl, &[N(0), V(0), V(1), V(2)], Result),
        OsOp::FileSync => (RtFn::OsFileCtl, &[N(1), V(0), N(0), N(0)], Result),
        OsOp::FileSyncData => (RtFn::OsFileCtl, &[N(2), V(0), N(0), N(0)], Result),
        OsOp::FileReadAt => (RtFn::OsFileAt, &[N(0), V(0), V(1), T(2)], Result),
        OsOp::FileWriteAt => (RtFn::OsFileAt, &[N(1), V(0), V(1), T(2)], Result),
        OsOp::FileStatOpen => (RtFn::OsFileAt, &[N(2), V(0), N(0), T(1)], Result),
        OsOp::FileSetTimes => (RtFn::OsFileSet, &[N(0), V(0), T(1), V(2), Or0(3)], Result),
        OsOp::FileSetReadOnly => (RtFn::OsFileSet, &[N(1), V(0), T(1), V(2), Or0(3)], Result),
        OsOp::FileSetMode => (RtFn::OsFileSet, &[N(2), V(0), T(1), V(2), Or0(3)], Result),
        OsOp::FileSetTimesOpen => (
            RtFn::OsFileSet,
            &[N(3), V(0), Null, N(0), V(1), Or0(2)],
            Result,
        ),
        OsOp::FileSetReadOnlyOpen => (
            RtFn::OsFileSet,
            &[N(4), V(0), Null, N(0), V(1), Or0(2)],
            Result,
        ),
        OsOp::FileSetModeOpen => (
            RtFn::OsFileSet,
            &[N(5), V(0), Null, N(0), V(1), Or0(2)],
            Result,
        ),
        OsOp::FileSize => (RtFn::OsFilePath, &[N(0), V(0), T(1)], Result),
        OsOp::FileRemove => (RtFn::OsFilePath, &[N(1), V(0), T(1)], Result),
        OsOp::DirCreate => (RtFn::OsFilePath, &[N(2), V(0), T(1)], Result),
        OsOp::FileRoot => (RtFn::OsFilePath, &[N(3), V(0), T(1)], Result),
        OsOp::FileRename => (RtFn::OsFilePaths, &[N(0), V(0), T(1), T(2)], Result),
        OsOp::DirList => (RtFn::OsFilePaths, &[N(1), V(0), T(1), T(2)], Result),
        OsOp::FileStat => (RtFn::OsFilePaths, &[N(2), V(0), T(1), T(2)], Result),
        OsOp::LinkStat => (RtFn::OsFilePaths, &[N(3), V(0), T(1), T(2)], Result),
        OsOp::Symlink => (RtFn::OsFilePaths, &[N(4), V(0), T(1), T(2)], Result),
        OsOp::ReadLink => (RtFn::OsFilePaths, &[N(5), V(0), T(1), T(2)], Result),
        OsOp::HardLink => (RtFn::OsFilePaths, &[N(6), V(0), T(1), T(2)], Result),
    };
    OsCall { func, args, gives }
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
