//! The runtime's operations: which one each built-in function of the prelude stands for, so
//! that the MIR interpreter, which does them itself, and the back ends, which call `moddil-rt`
//! for them, agree on what there is.

use moddil_sema::{Container, Ty};

/// A group of operations: each one's name, and the built-in function of the prelude that
/// stands for it, a free function or (`in`) a method of a type.
macro_rules! ops {
    (
        $(#[$doc:meta])*
        $ty:ident { $($v:ident = $name:literal $(in $owner:literal)?,)* }
    ) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
        pub enum $ty {
            $(
                #[doc = concat!("The prelude's `", $($owner, "::",)? $name, "`.")]
                $v,
            )*
        }

        impl $ty {
            /// Every one, with the type whose method stands for it (none for a free function)
            /// and the function's name.
            pub const DECLARED: &'static [($ty, &'static str, &'static str)] =
                &[$(($ty::$v, ops!(@owner $($owner)?), $name),)*];

            /// The name of the function that stands for it.
            pub fn name(self) -> &'static str {
                match self {
                    $($ty::$v => $name,)*
                }
            }

            /// The one that method `name` of the type named `owner` (a free function if `""`)
            /// stands for.
            pub(crate) fn declared_as(owner: &str, name: &str) -> Option<$ty> {
                match (owner, name) {
                    $((ops!(@owner $($owner)?), $name) => Some($ty::$v),)*
                    _ => None,
                }
            }
        }
    };
    (@owner) => { "" };
    (@owner $owner:literal) => { $owner };
}
pub(crate) use ops;

ops! {
    /// An operation of the `core` mod's `os` module (`os.1`).
    OsOp {
        ArgCount = "arg_count",
        ArgLen = "arg_len",
        ArgCopy = "arg_copy",
        EnvLen = "env_len",
        EnvCopy = "env_copy",
        WriteStderr = "write_stderr",
        WriteStdout = "write_stdout",
        FlushStdout = "flush_stdout",
        StdinOpen = "stdin_open",
        TaskTreeLen = "task_tree_len",
        TaskTreeCopy = "task_tree_copy",
        Random = "random",
        WallClock = "wall_clock",
        Listen = "listen",
        Incoming = "incoming",
        Connect = "connect",
        Fetch = "fetch",
        Arrivals = "arrivals",
        Take = "take",
        TakeLine = "take_line",
        Send = "send",
        Unsent = "unsent",
        Room = "room",
        WebCrypto = "web_crypto",
        Close = "close",
        Signals = "signals",
        TermOpen = "term_open",
        TermSize = "term_size",
        TermRaw = "term_raw",
        FileOpen = "file_open",
        FileRead = "file_read",
        FileWrite = "file_write",
        FileClose = "file_close",
        FileSeek = "file_seek",
        FileSync = "file_sync",
        FileSyncData = "file_sync_data",
        FileReadAt = "file_read_at",
        FileWriteAt = "file_write_at",
        FileRoot = "file_root",
        FileSize = "file_size",
        FileRemove = "file_remove",
        FileRename = "file_rename",
        DirCreate = "dir_create",
        DirList = "dir_list",
        FileStat = "file_stat",
        LinkStat = "link_stat",
        Symlink = "symlink",
        ReadLink = "read_link",
        FileStatOpen = "file_stat_open",
        HardLink = "hard_link",
        FileSetTimes = "file_set_times",
        FileSetReadOnly = "file_set_read_only",
        FileSetMode = "file_set_mode",
        FileSetTimesOpen = "file_set_times_open",
        FileSetReadOnlyOpen = "file_set_read_only_open",
        FileSetModeOpen = "file_set_mode_open",
    }
}

ops! {
    /// An operation of the `core` mod's `gpu` module (`gpu.1`).
    GpuOp {
        Source = "source",
        Bytes = "bytes",
        Memories = "memories",
        Memory = "memory",
        Crossing = "crossing",
        Start = "start",
        Completion = "completion",
        Collect = "collect",
        Release = "release",
        TrapTile = "trap_tile",
        Instance = "instance",
        InstanceEnd = "instance_end",
        Trap = "trap",
        Show = "show",
        Frame = "frame",
    }
}

ops! {
    /// An operation on the allocators (`alloc.with.1`), the loggers (`obs.log.2`) and the
    /// tracers (`obs.span.2`) and the meters (`obs.metric.2`) in scope, on the spans
    /// (`obs.span.1`) and the trace (`obs.trace.1`) the task is in, on the
    /// ranges allocators own (`alloc.claim.1`), or on memory itself.
    AllocOp {
        Push = "__alloc_push",
        PushNone = "__alloc_push_none",
        Pop = "__alloc_pop",
        Top = "__alloc_top",
        RangeAdd = "__range_add",
        RangeRemove = "__range_remove",
        RangeOwner = "__range_owner",
        RangeOwn = "__range_own",
        LoggerPush = "__logger_push",
        LoggerPop = "__logger_pop",
        LoggerTop = "__logger_top",
        TracerPush = "__tracer_push",
        TracerPop = "__tracer_pop",
        TracerTop = "__tracer_top",
        SpanPush = "__span_push",
        SpanPop = "__span_pop",
        SpanTop = "__span_top",
        MeterPush = "__meter_push",
        MeterPop = "__meter_pop",
        MeterTop = "__meter_top",
        TraceSet = "__trace_set",
        TracePart = "__trace_part",
        TraceFresh = "__trace_fresh",
        RawAlloc = "__raw_alloc",
        RawTryAlloc = "__raw_try_alloc",
        RawFree = "__raw_free",
        RawMove = "__raw_move",
    }
}

ops! {
    /// An operation of a `catch` arm: on the errors suppressed with the one it catches, and on
    /// that one's notes (`err.suppressed.1`).
    CatchOp {
        Begin = "__catch_begin",
        End = "__catch_end",
        SuppressedCount = "__suppressed_count",
        SuppressedAt = "__suppressed_at",
        NoteCount = "__note_count",
        NoteAt = "__note_at",
    }
}

ops! {
    /// An operation of the scheduler: on the runtime a program installs and its executors, and
    /// on tasks, scopes and channels (`task.sched.1`).
    TaskOp {
        InstallRuntime = "__install_runtime",
        Parallel = "__parallel",
        HashSeed = "__hash_seed",
        TestSetting = "__test_setting",
        ExecutorOfTask = "__executor_of_task",
        ExecutorNew = "__executor_new",
        ExecutorWorkers = "__executor_workers",
        TaskId = "__task_id",
        DropIn = "__drop_in",
        YieldNow = "yield_now",
        StopRequested = "stop_requested",
        Park = "__park",
        Unpark = "__unpark",
        ScopeOpen = "__scope_open",
        ScopeRun = "__scope_run",
        Spawn = "spawn" in "Scope",
        Stop = "stop" in "Scope",
        Join = "join" in "Task",
        Channel = "__channel",
        Timer = "__timer",
        Elapsed = "__elapsed",
        Send = "send" in "Sender",
        Clone = "clone" in "Sender",
        Held = "__chan_held",
        Recv = "recv" in "Receiver",
    }
}

/// An operation of the runtime that a built-in function of the prelude stands for.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum RuntimeOp {
    /// Of the `os` module.
    Os(OsOp),
    /// Of the `gpu` module.
    Gpu(GpuOp),
    /// On allocators, loggers and memory.
    Alloc(AllocOp),
    /// Of a `catch` arm.
    Catch(CatchOp),
    /// Of the scheduler.
    Task(TaskOp),
}

impl RuntimeOp {
    /// The name of the function that stands for it.
    pub fn name(self) -> &'static str {
        match self {
            RuntimeOp::Os(op) => op.name(),
            RuntimeOp::Gpu(op) => op.name(),
            RuntimeOp::Alloc(op) => op.name(),
            RuntimeOp::Catch(op) => op.name(),
            RuntimeOp::Task(op) => op.name(),
        }
    }
}

/// The runtime's operation that built-in function `f` of the prelude stands for, if it is one.
pub fn runtime_op(items: &moddil_sema::ItemTree, f: u32) -> Option<RuntimeOp> {
    let sig = &items.fns[f as usize];
    if !sig.is_intrinsic() {
        return None;
    }
    let name = sig.name.as_str();
    match items.core_module(sig.module) {
        Some("os") => return OsOp::declared_as("", name).map(RuntimeOp::Os),
        Some("gpu") => return GpuOp::declared_as("", name).map(RuntimeOp::Gpu),
        _ => {}
    }
    let owner = match sig.container {
        Container::Impl(k) => match &items.impls[k as usize].self_ty {
            Ty::Adt(a, ..) => items.adts[*a as usize].name.as_str(),
            _ => return None,
        },
        _ => "",
    };
    None.or_else(|| AllocOp::declared_as(owner, name).map(RuntimeOp::Alloc))
        .or_else(|| CatchOp::declared_as(owner, name).map(RuntimeOp::Catch))
        .or_else(|| TaskOp::declared_as(owner, name).map(RuntimeOp::Task))
}
