//! MIR to Cranelift IR: slices C0 and C1. Scalars, their operators and checks, control flow,
//! direct calls of non-generic functions (C0); tuples, structs, enums and arrays on the stack,
//! their places, and borrows of them (C1).
//!
//! **Values.** A scalar local nobody borrows is a Cranelift variable; an aggregate, and a local
//! something borrows, lives in a stack slot laid out as [`crate::layout`] says. A place is then
//! an address: its local's slot, moved by each field's offset, each element's stride and each
//! borrow it goes through.
//!
//! **The ABI.** Internal functions use Cranelift's `tail` convention, which returns several values
//! in registers. Each returns a status (`i8`: 0 for a return, 1 for a trap) and then its result.
//! A value crosses a call as nothing (`()`), as a scalar, as up to two words (an aggregate of up
//! to 16 bytes whose size splits into at most two 8-, 4-, 2- or 1-byte pieces), or indirectly: a
//! pointer to a copy the caller makes for an argument, and a pointer to where the caller wants it
//! for a result. A failed check calls `moddil-rt`'s `trap` with its site and returns status 1;
//! callers pass 1 on, so the host sees the trap without unwinding. Each call is wrapped in
//! `moddil-rt`'s `enter` and `leave`, which count the frames.
//!
//! **Sites.** Each check that can fail and each `// =>` observation is numbered; the number is
//! what the runtime is given, and [`Compiled::sites`] says what each one is.

mod abi;
mod body;
mod build;
mod c_abi;
mod compile;
mod declare;
mod entry;
mod frozen;
mod header;
mod vtable;

use std::collections::HashMap;

use cranelift_jit::JITModule;
use cranelift_module::{DataId, FuncId, Module};
use moddil_mir::TrapClass;
use moddil_sema::{Db, Item, ItemTree, Program, TraitRef, Ty};
use moddil_syntax::TextRange;

use crate::layout::Layouts;

pub(crate) use abi::{clif_type, word_num};
pub(crate) use build::build;
pub(crate) use compile::{compile, compile_library, compile_object, files_of, isa};
pub(crate) use header::header;

/// What a site is.
#[derive(Clone, Debug)]
pub enum Site {
    /// A check: its class, the file and where.
    Trap(TrapClass, u32, TextRange),
    /// A call: the file, where, and whether the code that makes it is tracked
    /// (`#[track_caller]`, the prelude's or derived code). Too deep a call traps here, and a
    /// trap in tracked code is reported at the innermost call untracked code makes.
    Call(u32, TextRange, bool),
    /// A `// =>` observation: the file, the expression, and its type.
    Observe(u32, TextRange, Ty),
    /// A `fail`: the file and where (the error of a run is reported at the last one).
    Fail(u32, TextRange),
    /// A step of an error's trace (`err.trace.1`): the file, the `fail` or `?`, and the note
    /// written after the `?` if it is known when compiling (the runtime records the text).
    Trace(u32, TextRange, Option<String>),
    /// A part of a failed `assert`'s condition: where it is, its type if it was evaluated, and
    /// whether it is the first part.
    Part(TextRange, Option<Ty>, bool),
}

/// A program compiled for its entry points, ready to run. Its code is freed when it is dropped.
pub(crate) struct Compiled<'db> {
    pub(crate) module: std::mem::ManuallyDrop<JITModule>,
    /// The entry points, in the order they were asked for.
    pub(crate) entries: Vec<Entry>,
    pub(crate) sites: Vec<Site>,
    pub(crate) items: &'db ItemTree,
    /// The types `dyn` borrows point to, by the number their vtables start with.
    pub(crate) dyn_types: Vec<Ty>,
    /// The program's files: each one's path and text.
    pub(crate) files: Vec<(String, String)>,
}

/// Where an error's value is in the error channel and in an error set: after its id, a word.
pub const ERROR_VALUE: u32 = 8;

/// How many words a vtable starts with before its methods.
pub(crate) const VTABLE_HEADER: usize = 4;

/// The runtime functions the code calls.
struct Rt {
    trap: FuncId,
    trap_tracked: FuncId,
    observe: FuncId,
    enter: FuncId,
    leave: FuncId,
    fmod: FuncId,
    fmodf: FuncId,
    /// An `i128` division, remainder or overflow check, which Cranelift cannot compile for
    /// every target: the low and high words of its result (`moddil_rt::num::wide`).
    i128_lo: FuncId,
    i128_hi: FuncId,
    float_fn: FuncId,
    float_fn_f32: FuncId,
    char_at_byte: FuncId,
    float_bits: FuncId,
    /// The 16-bit floats' parsing, and their values as `f64`s and back (`moddil_rt::half`).
    half_bits: FuncId,
    half_to_f64: FuncId,
    half_from_f64: FuncId,
    is_between: FuncId,
    str_cmp: FuncId,
    char_is: FuncId,
    alloc: FuncId,
    free: FuncId,
    realloc: FuncId,
    memmove: FuncId,
    fail_at: FuncId,
    trace: FuncId,
    suppressed: FuncId,
    escape_lock: FuncId,
    escape_unlock: FuncId,
    static_begin: FuncId,
    static_end: FuncId,
    convert: FuncId,
    text: FuncId,
    log: FuncId,
    trapped: FuncId,
    task: HashMap<&'static str, FuncId>,
    /// The running task's number, which code that may run on several threads reads with one
    /// load (`moddil_rt::RUNNING`); a one-thread build calls `task_id` instead.
    running: Option<DataId>,
    /// In code that may run on several threads, the word set when the running task is to give
    /// way (`moddil_rt::PREEMPT`), and the call that does.
    preempt: Option<(DataId, FuncId)>,
}

/// The runtime's task functions: each one's name, parameters and result.
const TASK_FNS: &[(&str, &[char], Option<char>)] = &[
    ("scope_open", &['b', 'w'], Some('w')),
    ("spawn", &['w', 'p', 'w'], Some('w')),
    ("executor_of_task", &[], Some('w')),
    (
        "executor_new",
        &['w', 'w', 'w', 'w', 'w', 'b', 'w'],
        Some('w'),
    ),
    ("scope_run", &['w', 'p', 'p', 'p', 's', 'b'], Some('b')),
    ("stop", &['w'], None),
    ("join", &['w', 'p', 'p', 's', 'b'], Some('b')),
    ("detach", &['w'], Some('b')),
    ("yield_now", &['s', 'b'], Some('b')),
    ("task_id", &[], Some('w')),
    ("install_runtime", &['w', 'w'], None),
    ("parallel", &[], Some('b')),
    ("hash_seed", &[], Some('w')),
    ("alloc_push", &['w', 'w'], None),
    ("alloc_pop", &[], None),
    ("alloc_top", &['p'], None),
    ("range_add", &['w', 'w', 'w', 'w'], None),
    ("range_remove", &['w'], None),
    ("range_owner", &['w', 'p'], None),
    ("range_own", &['w', 'w', 'w'], None),
    ("logger_push", &['w', 'w'], None),
    ("logger_pop", &[], None),
    ("logger_top", &['p'], None),
    ("catch_begin", &[], None),
    ("catch_end", &[], None),
    ("suppressed_count", &['p'], Some('w')),
    ("suppressed_at", &['w', 'p'], None),
    ("note_count", &['p'], Some('w')),
    ("note_at", &['w', 'p'], None),
    ("park", &['p', 'w', 's', 'b'], Some('b')),
    ("unpark", &['p', 'w'], Some('w')),
    ("stop_requested", &['s', 'b'], Some('b')),
    ("channel", &['w'], Some('w')),
    ("timer", &['w'], Some('w')),
    ("os_arg_count", &[], Some('w')),
    ("os_arg_len", &['w'], Some('w')),
    ("os_arg_copy", &['w', 'p', 'w'], None),
    ("os_task_tree_len", &[], Some('w')),
    ("os_task_tree_copy", &['p', 'w'], None),
    ("os_write_stderr", &['p', 'w'], None),
    ("os_random", &[], Some('w')),
    ("os_wall_clock", &[], Some('w')),
    ("os_listen", &['w'], Some('w')),
    ("os_connect", &['p', 'w', 'w'], Some('w')),
    ("os_channel", &['w', 'w'], Some('w')),
    ("os_take", &['w', 'p', 'w'], Some('w')),
    ("os_send", &['w', 'p', 'w'], Some('b')),
    (
        "os_web_crypto",
        &['w', 'p', 'w', 'p', 'w', 'p', 'w', 'p', 'w'],
        Some('w'),
    ),
    ("os_close", &['w'], None),
    ("os_file_open", &['p', 'w', 'w'], Some('w')),
    ("os_file_read", &['w', 'p', 'w'], Some('w')),
    ("os_file_write", &['w', 'p', 'w'], Some('w')),
    ("os_file_close", &['w'], Some('w')),
    ("os_file_path", &['w', 'p', 'w'], Some('w')),
    ("os_file_rename", &['p', 'w', 'p', 'w'], Some('w')),
    ("os_dir_list", &['p', 'w', 'p', 'w'], Some('w')),
    (
        "gpu_dispatch",
        &['p', 'w', 'p', 'w', 'w', 'w', 'w', 'w', 'p', 'w', 'w'],
        Some('w'),
    ),
    ("gpu_frame", &['p'], None),
    ("gpu_show", &['p', 'w', 'w', 'w'], None),
    ("clone_sender", &['w'], None),
    ("drop_sender", &['w'], None),
    ("drop_receiver", &['w', 'p'], Some('b')),
    ("send", &['w', 'p', 'w', 'p', 's', 'b'], Some('b')),
    ("recv", &['w', 'p', 's', 'b'], Some('b')),
    ("select", &['w', 'p', 's', 'b'], Some('w')),
    ("recv_now", &['w', 'p'], Some('b')),
    ("send_now", &['w', 'p', 'w', 'p', 's', 'b'], Some('b')),
    ("join_now", &['w', 'p', 'p'], Some('b')),
];

/// A function instance: a function (or a closure's body) and its (concrete) type arguments.
type Instance = (Item, Vec<Ty>);

pub(crate) struct Compiler<'db, M: Module> {
    db: &'db dyn Db,
    program: Program,
    /// What it compiles for (`comptime.target.1`): which `if const` branches it compiles.
    target: moddil_syntax::target::Target,
    pub(crate) items: &'db ItemTree,
    layouts: Layouts<'db>,
    pub(crate) module: M,
    rt: Rt,
    /// Each instance declared: its id, and its parameters' and result's types.
    fns: HashMap<Instance, (FuncId, Vec<Ty>, Ty)>,
    /// The instances declared and not yet compiled.
    queue: Vec<Instance>,
    pub(crate) sites: Vec<Site>,
    /// Each text constant's data.
    strs: HashMap<String, DataId>,
    /// Each vtable: for a type and a trait (with its arguments).
    vtables: HashMap<(Ty, TraitRef), DataId>,
    pub(crate) dyn_types: Vec<Ty>,
    /// Each type's drop glue: `fn(*mut T) -> i8`.
    glues: HashMap<Ty, FuncId>,
    /// The drop glue declared and not yet compiled.
    glue_queue: Vec<Ty>,
    /// Each `const` item's slot: a flag (whether it is computed yet), then its value; or, for
    /// one computed when compiling, its value.
    statics: HashMap<(u32, Vec<Ty>), DataId>,
    /// Each `const { }` block's value computed when compiling, by its item.
    blocks: HashMap<(Item, Vec<Ty>), DataId>,
    /// Each task closure's trampoline, by its type.
    tramps: HashMap<Ty, FuncId>,
    /// Each type's drop glue in the platform's C convention, for the runtime.
    c_drops: HashMap<Ty, FuncId>,
    /// Each C function called (`ffi.extern.1`), imported by its symbol.
    foreigns: HashMap<u32, FuncId>,
    /// Each Moddil function given C as a function pointer (`type.fnptr.1`): its C-ABI wrapper.
    callbacks: HashMap<u32, FuncId>,
    /// The places code comes from: a file and an offset in it, numbered by the source location
    /// (less one) the lowering gives that code.
    places: Vec<(u32, u32)>,
    /// Each place's number.
    place_ids: HashMap<(u32, u32), u32>,
    /// For a release build, each compiled function's lines (`None` when not kept).
    pub(crate) lines: Option<Vec<crate::dwarf::FnLines>>,
    /// Whether the code may run on several threads at once, and so lowers atomics as atomic
    /// instructions.
    threads: Threads,
    /// Whether the program installs an allocator (`alloc.with.1`): then a `Buf`'s storage is
    /// made, grown and freed through the prelude's `__heap_*`, after a header naming its
    /// allocator; if not, through the runtime directly, as before.
    uses_alloc: bool,
}

/// How many threads the compiled code may run on at once (`runtime.md`: Starting a program): a
/// one-thread build, as WASM is, reads and writes atomics plainly (`core.atomic.1`), checks for
/// preemption nowhere, and asks for the running task's number with a call.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Threads {
    /// One thread: under the deterministic runtime only.
    One,
    /// Several, as the parallel runtime runs tasks on.
    #[default]
    Many,
}

/// An entry point compiled: its trampoline, `fn(out: *mut u8, err: *mut u8) -> i8` in the
/// platform's C convention, which calls it and stores its result's bytes at `out` or its error
/// at `err`; `fn(out: *mut u8) -> i8`, which drops the result at `out` once the host has shown it;
/// its result type; and the types of the errors it can fail with.
pub struct Entry {
    /// The trampoline.
    pub entry: FuncId,
    /// What drops the result.
    pub drop_result: FuncId,
    /// The result type.
    pub ret: Ty,
    /// The errors it can fail with.
    pub errors: Vec<Ty>,
}

/// What [`build`] gives: the compiler, with its module holding the code, and the entries.
pub(crate) struct Built<'db, M: Module> {
    pub(crate) c: Compiler<'db, M>,
    pub(crate) entries: Vec<Entry>,
}
