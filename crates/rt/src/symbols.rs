//! The runtime's functions that compiled code calls, as one table ([`RtFn`]): each one's
//! symbol, its parameters and result as a code generator declares them, and its address. The
//! JIT binds the symbols ([`symbols`]); a built program and a WASM module link against them.

use crate::allocs::{
    alloc_pop, alloc_push, alloc_top, logger_pop, logger_push, logger_top, meter_pop, meter_push,
    meter_top, range_add, range_own, range_owner, range_remove, span_pop, span_push,
    span_top_of_task, trace_fresh, trace_part, trace_set, tracer_pop, tracer_push, tracer_top,
};
use crate::channels::{
    chan_held, channel, clone_sender, drop_receiver, drop_sender, recv, recv_now, select, send,
    send_now, timer,
};
use crate::frames::frames;
use crate::gpu_calls::{
    gpu_collect, gpu_frame, gpu_instance, gpu_instance_end, gpu_release, gpu_show, gpu_start,
    gpu_trap_tile,
};
use crate::hash::hash_seed;
use crate::host::{convert, log, text, trapped};
use crate::os_calls::{
    os_arg_copy, os_arg_count, os_arg_len, os_channel, os_close, os_connect, os_env_copy,
    os_env_len, os_fetch, os_file_at, os_file_close, os_file_ctl, os_file_open, os_file_path,
    os_file_paths, os_file_read, os_file_set, os_file_write, os_flush_stdout, os_listen, os_random,
    os_send, os_stdin_open, os_take, os_take_line, os_task_tree_copy, os_task_tree_len,
    os_term_open, os_term_raw, os_term_size, os_unsent, os_wall_clock, os_web_crypto,
    os_write_stderr, os_write_stdout,
};
use crate::run::{
    call_begin, call_end, callback_trapped, detach, drop_in, elapsed, executor_new,
    executor_of_task, executor_workers, export_begin, export_trapped, install_runtime, join,
    join_now, parallel, park, safe_point, scope_open, scope_run, spawn, stop, stop_requested,
    task_id, unpark, yield_now,
};
use crate::settings::test_setting;
use crate::sys::baton::{DropFn, TaskSpec};
use crate::unwind::{register_table, throw};
use crate::{
    alloc, at_limit, catch_begin, catch_end, char_at_byte, char_is, escape_lock, escape_unlock,
    fail_at, float_bits, float_fn, float_fn_f32, fmod, fmodf, free, half_bits, half_from_f64,
    half_to_f64, i128_hi, i128_lo, is_between, memmove, note_at, note_count, observe, realloc,
    static_begin, static_end, str_cmp, suppressed, suppressed_at, suppressed_count, too_deep,
    trace, trap, trap_tracked, try_alloc, try_realloc,
};

/// How a value crosses a call of the runtime, in the platform's C convention.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Abi {
    /// A byte: a status, a flag.
    I8,
    /// 32 bits: a site, a code, a `char`.
    I32,
    /// 64 bits: a number, a length, a handle.
    I64,
    /// A 32-bit float.
    F32,
    /// A 64-bit float.
    F64,
    /// An address, or a function's (in a WASM module, its slot in the table): a word.
    Ptr,
}

/// A type of a runtime function's signature: how its values cross the call.
trait Crosses {
    const ABI: Abi;
}

macro_rules! crosses {
    ($($abi:ident: $($t:ty),*;)*) => {
        $($(impl Crosses for $t {
            const ABI: Abi = Abi::$abi;
        })*)*
    };
}

crosses! {
    I8: u8, i8;
    I32: u32, i32;
    I64: u64, i64;
    F32: f32;
    F64: f64;
    Ptr: Option<DropFn>;
}

impl<T> Crosses for *const T {
    const ABI: Abi = Abi::Ptr;
}

impl<T> Crosses for *mut T {
    const ABI: Abi = Abi::Ptr;
}

/// The table: each function's name in [`RtFn`], the function, and its signature, which is
/// checked against the function's own. Its symbol is its name after `moddil_rt_`, as its
/// `export_name` says.
macro_rules! runtime_fns {
    ($($(#[$doc:meta])* $variant:ident = $f:ident($($p:ty),*) $(-> $r:ty)?;)*) => {
        /// A function of the runtime that compiled code calls.
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
        pub enum RtFn {
            $(
                #[doc = concat!("The runtime's `", stringify!($f), "`.")]
                $(#[$doc])*
                $variant,
            )*
        }

        impl RtFn {
            /// Every one, in the order of their numbers (`RtFn as usize`).
            pub const ALL: &'static [RtFn] = &[$(RtFn::$variant,)*];

            /// The name it is exported as.
            pub fn symbol(self) -> &'static str {
                match self {
                    $(RtFn::$variant => concat!("moddil_rt_", stringify!($f)),)*
                }
            }

            /// How each of its parameters crosses the call.
            pub fn params(self) -> &'static [Abi] {
                match self {
                    $(RtFn::$variant => &[$(<$p as Crosses>::ABI,)*],)*
                }
            }

            /// How its result crosses the call, if it has one.
            pub fn result(self) -> Option<Abi> {
                match self {
                    $(RtFn::$variant => runtime_fns!(@result $($r)?),)*
                }
            }

            /// Where it is.
            pub fn address(self) -> *const u8 {
                match self {
                    $(RtFn::$variant => {
                        let f: unsafe extern "C" fn($($p),*) $(-> $r)? = $f;
                        f as *const u8
                    })*
                }
            }
        }
    };
    (@result) => { None };
    (@result $r:ty) => { Some(<$r as Crosses>::ABI) };
}

runtime_fns! {
    // Checks, calls and what a run records.
    Trap = trap(u32) -> u8;
    TrapTracked = trap_tracked(u32) -> u8;
    /// The call too deep: a trap ([`crate::frames`]).
    TooDeep = too_deep(u32, u8) -> u8;
    /// A call whose depth is not below [`RtData::Limit`]: too deep, or to give way first.
    AtLimit = at_limit(u32, u8) -> u8;
    /// The running task's block of frame words, for a shim that calls compiled code.
    Frames = frames() -> *mut u8;
    /// Unwinds natively ([`crate::unwind`]): never returns.
    Throw = throw(u8, *const u8);
    /// A built program's or a library's unwinding tables, registered once.
    RegisterTable = register_table(*const u8);
    Observe = observe(u32, *const u8);
    FailAt = fail_at(u32);
    Trace = trace(u32, u8, *const u8, u64);
    Suppressed = suppressed(*mut u8, u64, u64, Option<DropFn>, *const usize);
    CatchBegin = catch_begin();
    CatchEnd = catch_end();
    SuppressedCount = suppressed_count(*const u8) -> u64;
    SuppressedAt = suppressed_at(u64, *mut usize);
    NoteCount = note_count(*const u8) -> u64;
    NoteAt = note_at(u64, *mut usize);
    EscapeLock = escape_lock();
    EscapeUnlock = escape_unlock();
    StaticBegin = static_begin(*mut u8) -> u8;
    StaticEnd = static_end(*mut u8);
    /// A Moddil function C calls begins (`ffi.export.3`, `type.fnptr.1`).
    ExportBegin = export_begin();
    ExportTrapped = export_trapped();
    CallbackTrapped = callback_trapped();
    /// A part of the trap an isolated scope failed with, as text.
    Trapped = trapped(u32, *mut u64) -> *const u8;

    // Numbers and text.
    Fmod = fmod(f64, f64) -> f64;
    Fmodf = fmodf(f32, f32) -> f32;
    I128Lo = i128_lo(u32, u64, u64, u64, u64) -> u64;
    I128Hi = i128_hi(u32, u64, u64, u64, u64) -> u64;
    FloatFn = float_fn(u32, f64, f64) -> f64;
    FloatFnF32 = float_fn_f32(u32, f32, f32) -> f32;
    FloatBits = float_bits(*const u8, u64, u8) -> u64;
    HalfBits = half_bits(*const u8, u64, u8) -> u32;
    HalfToF64 = half_to_f64(u32, u32) -> f64;
    HalfFromF64 = half_from_f64(u32, f64) -> u32;
    Convert = convert(u32, u32, u64, u64, u32, *mut u64) -> u8;
    Text = text(u32, u64, u64, *const u8, u64, *mut u64) -> *const u8;
    CharAtByte = char_at_byte(*const u8, u64, i64) -> u32;
    IsBetween = is_between(*const u8, u64, i64, i64) -> u8;
    StrCmp = str_cmp(*const u8, u64, *const u8, u64) -> i8;
    CharIs = char_is(u32, u32) -> u8;
    Log = log(u32, *const u8, u64);

    // Memory, and the allocators and loggers in scope.
    Alloc = alloc(u64, u64) -> *mut u8;
    Free = free(*mut u8, u64, u64);
    Realloc = realloc(*mut u8, u64, u64, u64) -> *mut u8;
    TryAlloc = try_alloc(u64, u64) -> *mut u8;
    TryRealloc = try_realloc(*mut u8, u64, u64, u64) -> *mut u8;
    Memmove = memmove(*mut u8, *const u8, u64);
    AllocPush = alloc_push(u64, u64);
    AllocPop = alloc_pop();
    AllocTop = alloc_top(*mut usize);
    RangeAdd = range_add(u64, u64, u64, u64);
    RangeRemove = range_remove(u64);
    RangeOwner = range_owner(u64, *mut usize);
    RangeOwn = range_own(u64, u64, u64);
    LoggerPush = logger_push(u64, u64);
    LoggerPop = logger_pop();
    LoggerTop = logger_top(*mut usize);
    TracerPush = tracer_push(u64, u64);
    TracerPop = tracer_pop();
    TracerTop = tracer_top(*mut usize);
    SpanPush = span_push(*const u8, u64) -> i64;
    SpanPop = span_pop();
    SpanTop = span_top_of_task() -> i64;
    MeterPush = meter_push(u64, u64);
    MeterPop = meter_pop();
    MeterTop = meter_top(*mut usize);
    TraceSet = trace_set(i64, i64);
    TracePart = trace_part(i64) -> i64;
    TraceFresh = trace_fresh() -> i64;

    // The runtime a program installs, and its executors.
    InstallRuntime = install_runtime(i64, i64);
    Parallel = parallel() -> u8;
    HashSeed = hash_seed() -> i64;
    TestSetting = test_setting(i64) -> i64;
    ExecutorOfTask = executor_of_task() -> i64;
    ExecutorNew = executor_new(i64, i64, i64, i64, i64, u8, i64) -> i64;
    ExecutorWorkers = executor_workers(i64) -> i64;
    /// The running task gives way, if it is asked to ([`RtData::Limit`]).
    SafePoint = safe_point();
    /// Around a `#[blocking]` C function's call (`ffi.blocking.1`).
    CallBegin = call_begin() -> u8;
    CallEnd = call_end() -> u8;

    // Tasks, scopes and channels.
    TaskId = task_id() -> i64;
    DropIn = drop_in(i64, *mut u8, u64, Option<DropFn>) -> u8;
    ScopeOpen = scope_open(u8, i64) -> u64;
    ScopeRun = scope_run(u64, *const TaskSpec, *mut u8, *mut u8, u32, u8) -> u8;
    Spawn = spawn(u64, *const TaskSpec, i64) -> u64;
    Stop = stop(u64);
    StopRequested = stop_requested(u32, u8) -> u8;
    Join = join(u64, *mut u8, *mut u8, u32, u8) -> u8;
    JoinNow = join_now(u64, *mut u8, *mut u8) -> u8;
    Detach = detach(u64) -> u8;
    YieldNow = yield_now(u32, u8) -> u8;
    Park = park(*const i64, i64, i64, u32, u8) -> u8;
    Unpark = unpark(*const i64, i64) -> i64;
    Channel = channel(u64) -> u64;
    Timer = timer(i64) -> u64;
    Elapsed = elapsed() -> i64;
    CloneSender = clone_sender(u64);
    ChanHeld = chan_held(u64, u8, u8);
    DropSender = drop_sender(u64);
    DropReceiver = drop_receiver(u64, Option<DropFn>) -> u8;
    Send = send(u64, *const u8, u64, Option<DropFn>, u32, u8) -> u8;
    SendNow = send_now(u64, *const u8, u64, Option<DropFn>, u32, u8) -> u8;
    Recv = recv(u64, *mut u8, u32, u8) -> u8;
    RecvNow = recv_now(u64, *mut u8) -> u8;
    Select = select(u64, *const u64, u32, u8) -> i64;

    // The `core` mod's `os` module.
    OsArgCount = os_arg_count() -> u64;
    OsArgLen = os_arg_len(u64) -> u64;
    OsArgCopy = os_arg_copy(u64, *mut u8, u64);
    OsEnvLen = os_env_len(*const u8, u64) -> i64;
    OsEnvCopy = os_env_copy(*const u8, u64, *mut u8, u64);
    OsTaskTreeLen = os_task_tree_len() -> u64;
    OsTaskTreeCopy = os_task_tree_copy(*mut u8, u64);
    OsWriteStderr = os_write_stderr(*const u8, u64);
    OsWriteStdout = os_write_stdout(*const u8, u64);
    OsFlushStdout = os_flush_stdout();
    OsStdinOpen = os_stdin_open() -> u64;
    OsRandom = os_random() -> u64;
    OsWallClock = os_wall_clock() -> u64;
    OsListen = os_listen(u64) -> u64;
    OsTermOpen = os_term_open() -> u64;
    OsTermSize = os_term_size() -> u64;
    OsTermRaw = os_term_raw(u64) -> u64;
    OsConnect = os_connect(*const u8, u64, u64) -> u64;
    OsFetch = os_fetch(*const u8, u64, *const u8, u64, *const u8, u64, *const u8, u64) -> u64;
    /// A channel the OS feeds: a listener's connections, a connection's arrivals, the signals,
    /// a connection's room to write.
    OsChannel = os_channel(u64, u64) -> u64;
    OsTake = os_take(u64, *mut u8, u64) -> u64;
    OsTakeLine = os_take_line(u64, *mut u8, u64) -> u64;
    OsUnsent = os_unsent(u64) -> u64;
    OsSend = os_send(u64, *const u8, u64) -> u8;
    OsWebCrypto = os_web_crypto(
        u64, *const u8, u64, *const u8, u64, *const u8, u64, *mut u8, u64
    ) -> u64;
    OsClose = os_close(u64);
    OsFileOpen = os_file_open(u64, *const u8, u64, u64) -> u64;
    OsFileRead = os_file_read(u64, *mut u8, u64) -> u64;
    OsFileWrite = os_file_write(u64, *const u8, u64) -> u64;
    OsFileClose = os_file_close(u64) -> u64;
    /// What is done to a file open: a seek, or a sync.
    OsFileCtl = os_file_ctl(u64, u64, u64, u64) -> u64;
    /// A read or a write at an offset.
    OsFileAt = os_file_at(u64, u64, u64, *mut u8, u64) -> u64;
    /// What is asked of a path: its file's size, that it goes, a directory there, a root there.
    OsFilePath = os_file_path(u64, u64, *const u8, u64) -> u64;
    /// What is asked of a path with a second path, or a buffer for the answer.
    OsFilePaths = os_file_paths(u64, u64, *const u8, u64, *mut u8, u64) -> u64;
    /// What is set of what is at a path: its times, whether it is read-only, its mode.
    OsFileSet = os_file_set(u64, u64, *const u8, u64, u64, u64) -> u64;

    // The `core` mod's `gpu` module.
    GpuStart = gpu_start(*const u8, u64, *const u8, u64, *const u8, u64, u64, u64, u64, u64, u64) -> u64;
    GpuCollect = gpu_collect(u64, *mut u32, u64) -> u64;
    GpuRelease = gpu_release(u64);
    GpuTrapTile = gpu_trap_tile(u64) -> u64;
    GpuInstance = gpu_instance(u64, u64);
    GpuInstanceEnd = gpu_instance_end();
    GpuFrame = gpu_frame(*mut i64);
    GpuShow = gpu_show(*const u32, u64, u64, u64);
}

impl RtFn {
    /// Whether it only computes or moves memory: it records no trap, waits for nothing and calls
    /// no compiled code. Before a call of any other, native code stores its frame pointer in
    /// its task's block, which is where a trap's walk of the frames begins and what a shim
    /// called meanwhile links ([`crate::frames`]). A function added to the runtime is not one
    /// until it is named here.
    pub fn leaf(self) -> bool {
        matches!(
            self,
            RtFn::Fmod
                | RtFn::Fmodf
                | RtFn::I128Lo
                | RtFn::I128Hi
                | RtFn::FloatFn
                | RtFn::FloatFnF32
                | RtFn::FloatBits
                | RtFn::HalfBits
                | RtFn::HalfToF64
                | RtFn::HalfFromF64
                | RtFn::CharAtByte
                | RtFn::IsBetween
                | RtFn::StrCmp
                | RtFn::CharIs
                | RtFn::Alloc
                | RtFn::Free
                | RtFn::Realloc
                | RtFn::TryAlloc
                | RtFn::TryRealloc
                | RtFn::Memmove
                | RtFn::HashSeed
                | RtFn::TestSetting
                | RtFn::TaskId
        )
    }
}

/// A word of the runtime that compiled code reads where it may run on several threads.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum RtData {
    /// The running task's number.
    Task,
    /// How deep calls may go, 0 when the running task is to give way ([`RtFn::AtLimit`],
    /// [`RtFn::SafePoint`]).
    Limit,
}

impl RtData {
    /// Both.
    pub const ALL: &'static [RtData] = &[RtData::Task, RtData::Limit];

    /// The name it is exported as.
    pub fn symbol(self) -> &'static str {
        match self {
            RtData::Task => "moddil_rt_task",
            RtData::Limit => "moddil_rt_limit",
        }
    }

    /// Where it is.
    pub fn address(self) -> *const u8 {
        match self {
            RtData::Task => (&raw const crate::run::RUNNING).cast(),
            RtData::Limit => (&raw const crate::run::LIMIT).cast(),
        }
    }
}

/// What a JIT binds: every function and word compiled code names, by the name it is exported
/// as, and `moddil_trapped`, which C calls after one of a library's exports (`ffi.export.3`).
/// Built for ThreadSanitizer, the sanitizer's entry points too (`--cfg moddil_tsan`).
pub fn symbols() -> Vec<(&'static str, *const u8)> {
    let fns = RtFn::ALL.iter().map(|f| (f.symbol(), f.address()));
    let data = RtData::ALL.iter().map(|d| (d.symbol(), d.address()));
    let all = fns
        .chain(data)
        .chain([("moddil_trapped", crate::run::trapped as *const u8)]);
    #[cfg(moddil_tsan)]
    let all = all.chain(tsan::symbols());
    all.collect()
}

/// ThreadSanitizer's entry points that compiled code calls when the process is built for the
/// sanitizer (`--cfg moddil_tsan`, `ci.py tsan`): `moddil-cranelift` tells it of each read and
/// write of memory outside the function's own stack slots, and makes each atomic instruction
/// through it. The sanitizer's runtime, linked into the process, defines them.
#[cfg(moddil_tsan)]
#[allow(unsafe_code)] // The sanitizer's functions, declared.
mod tsan {
    macro_rules! entry_points {
        ($($f:ident($($p:ty),*) $(-> $r:ty)?;)*) => {
            unsafe extern "C" {
                $(fn $f($(_: $p),*) $(-> $r)?;)*
            }

            /// Each one, by its name.
            pub(super) fn symbols() -> Vec<(&'static str, *const u8)> {
                vec![$({
                    let f: unsafe extern "C" fn($($p),*) $(-> $r)? = $f;
                    (stringify!($f), f as *const u8)
                },)*]
            }
        };
    }

    // A plain access of 1 to 16 bytes, at its address; an atomic one of 8 to 64 bits, with its
    // memory orders (`__tsan_memory_order`, a C `int`) after its operands.
    entry_points! {
        __tsan_read1(*const u8);
        __tsan_read2(*const u8);
        __tsan_read4(*const u8);
        __tsan_read8(*const u8);
        __tsan_read16(*const u8);
        __tsan_write1(*mut u8);
        __tsan_write2(*mut u8);
        __tsan_write4(*mut u8);
        __tsan_write8(*mut u8);
        __tsan_write16(*mut u8);
        __tsan_atomic8_load(*const u8, i32) -> u8;
        __tsan_atomic16_load(*const u16, i32) -> u16;
        __tsan_atomic32_load(*const u32, i32) -> u32;
        __tsan_atomic64_load(*const u64, i32) -> u64;
        __tsan_atomic8_store(*mut u8, u8, i32);
        __tsan_atomic16_store(*mut u16, u16, i32);
        __tsan_atomic32_store(*mut u32, u32, i32);
        __tsan_atomic64_store(*mut u64, u64, i32);
        __tsan_atomic8_exchange(*mut u8, u8, i32) -> u8;
        __tsan_atomic16_exchange(*mut u16, u16, i32) -> u16;
        __tsan_atomic32_exchange(*mut u32, u32, i32) -> u32;
        __tsan_atomic64_exchange(*mut u64, u64, i32) -> u64;
        __tsan_atomic8_compare_exchange_val(*mut u8, u8, u8, i32, i32) -> u8;
        __tsan_atomic16_compare_exchange_val(*mut u16, u16, u16, i32, i32) -> u16;
        __tsan_atomic32_compare_exchange_val(*mut u32, u32, u32, i32, i32) -> u32;
        __tsan_atomic64_compare_exchange_val(*mut u64, u64, u64, i32, i32) -> u64;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::symbols;

    /// The names the crate's sources export functions and words as.
    fn exported() -> BTreeSet<String> {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut names = BTreeSet::new();
        let mut left = vec![src];
        while let Some(at) = left.pop() {
            if at.is_dir() {
                let inside = std::fs::read_dir(at).expect("the crate's sources");
                left.extend(inside.map(|file| file.expect("a file").path()));
                continue;
            }
            let text = std::fs::read_to_string(at).expect("its text");
            for after in text.split("export_name = \"").skip(1) {
                let end = after.find('"').expect("the name's end");
                names.insert(after[..end].to_string());
            }
        }
        names
    }

    /// What only a program LLVM compiled calls ([`crate::landing`]), which is linked against
    /// the exports: no JIT binds them and no WASM module imports them, so the table, which
    /// Cranelift's lowering declares its calls from, does not name them.
    const LINKED_ONLY: [&str; 2] = ["moddil_rt_raise", "moddil_rt_register_frames"];

    /// The table names what the functions are exported as, each once: a WASM module and a built
    /// program link against the exports, a JIT binds the table.
    #[test]
    fn the_table_names_the_exports() {
        // ThreadSanitizer's own entry points aside.
        let bound: Vec<&str> = symbols()
            .into_iter()
            .map(|(name, _)| name)
            .filter(|name| !name.starts_with("__tsan_"))
            .collect();
        let table: BTreeSet<String> = bound.iter().map(|n| n.to_string()).collect();
        assert_eq!(table.len(), bound.len(), "a symbol bound twice");
        let mut exported = exported();
        for name in LINKED_ONLY {
            assert!(exported.remove(name), "`{name}` is not exported");
        }
        assert_eq!(table, exported);
    }
}
