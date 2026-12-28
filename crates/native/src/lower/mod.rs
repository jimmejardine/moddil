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
//! in registers. One that can fail returns a status (`i8`: 0 for a return, 2 for an error) and
//! then its result, and takes where its error goes as its last parameter; one that cannot has
//! neither ([`Compiler::returns_status`], and [`Compiler::slot_fails`] for a call through a
//! vtable).
//! A value crosses a call as nothing (`()`), as a scalar, as up to two words (an aggregate of up
//! to 16 bytes whose size splits into at most two 8-, 4-, 2- or 1-byte pieces), or indirectly: a
//! pointer to a copy the caller makes for an argument, and a pointer to where the caller wants it
//! for a result. A failed check calls `moddil-rt`'s `trap` with its site, then throws the trap
//! ([`unwind`]), natively through the runtime, on WASM as WASM's exception.
//! Each call counts itself inline, in a word of its task's ([`frames`]), and calls the runtime
//! only where it would be one too deep.
//!
//! **Sites.** Each check that can fail and each `// =>` observation is numbered; the number is
//! what the runtime is given, and [`Compiled::sites`] says what each one is.

mod abi;
mod body;
mod build;
mod c_abi;
mod compile;
mod data;
mod declare;
mod entry;
mod frames;
mod frozen;
mod header;
mod rt;
mod unwind;
mod vtable;

use std::collections::HashMap;

use cranelift_jit::JITModule;
use cranelift_module::{DataId, FuncId};
use moddil_mir::{Instances, Mono, TrapClass};
use moddil_sema::{Db, Item, ItemTree, Program, TraitRef, Ty};
use moddil_syntax::TextRange;

use crate::backend::Target;
use moddil_layout::Layouts;

pub(crate) use abi::clif;
pub(crate) use build::build;
#[cfg(test)]
pub(crate) use compile::compile_in;
pub(crate) use compile::{compile, compile_library, compile_object, files_of, isa};
pub(crate) use header::header;
use rt::Rt;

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

/// A program compiled for its entry points, ready to run. Its code is freed when it is dropped,
/// with the module's memory ([`crate::arena::Arena`]): a run borrows it until all its tasks
/// have ended.
pub(crate) struct Compiled<'db> {
    pub(crate) module: JITModule,
    /// The entry points, in the order they were asked for.
    pub(crate) entries: Vec<Entry>,
    pub(crate) sites: Vec<Site>,
    pub(crate) items: &'db ItemTree,
    /// The types `dyn` borrows point to, by the number their vtables start with.
    pub(crate) dyn_types: Vec<Ty>,
    /// The program's files: each one's path and text.
    pub(crate) files: Vec<(String, String)>,
    /// Its unwinding table, registered with the runtime while it lives.
    pub(crate) _unwinding: moddil_rt::unwind::Registration,
}

pub use moddil_layout::ERROR_VALUE;

pub(crate) struct Compiler<'db, M: Target> {
    db: &'db dyn Db,
    program: Program,
    /// What it compiles for: which `if const` branches it compiles (`comptime.target.1`, its
    /// `target`), its word, and how its C code passes structs.
    spec: moddil_layout::TargetSpec,
    pub(crate) items: &'db ItemTree,
    /// The program's instances: types made concrete and calls resolved, for the target.
    mono: Mono<'db>,
    layouts: Layouts<'db>,
    pub(crate) module: M,
    rt: Rt,
    /// The functions with a MIR body declared (instances, and types' drop glue), in the order
    /// first named, each with its symbol's name.
    instances: Instances,
    /// Each of them, by its index in `instances`: its id, and its parameters' and result's
    /// types.
    fns: Vec<(FuncId, Vec<Ty>, Ty)>,
    /// The entry points it compiles for, which [`moddil_mir::collect`] finds what the program
    /// reaches from.
    roots: Vec<moddil_mir::Instance>,
    /// Those declared and not yet compiled.
    queue: Vec<usize>,
    /// The functions compiled a second time as a vtable's slot calls them
    /// ([`Compiler::declare_for_slot`]): each one's function, and those still to compile,
    /// with their parameters' and result's types.
    in_slots: HashMap<moddil_mir::Code, FuncId>,
    slot_queue: Vec<(moddil_mir::Code, FuncId, Vec<Ty>, Ty)>,
    pub(crate) sites: Vec<Site>,
    /// Each text constant's data.
    strs: HashMap<String, DataId>,
    /// Each vtable: for a type and a trait (with its arguments).
    vtables: HashMap<(Ty, TraitRef), DataId>,
    pub(crate) dyn_types: Vec<Ty>,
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
    /// The thunks variadic C functions are called through where a call must set `al`.
    va_thunks: HashMap<u32, FuncId>,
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
    /// Where code finds the handlers of exceptions through a table
    /// ([`Target::UNWIND_TABLES`]): its call sites with handlers, and their table.
    unwinding: Option<unwind::Unwinding>,
    /// How its code reaches its task's block of frame words.
    frames: frames::Frames,
    /// Each counted call's site, by the source location its instruction alone has: how a
    /// return address is known for a counted call's, where a trap reads them off the frames.
    counted: HashMap<u32, u32>,
    /// The functions with a MIR body that return a status and take where their error goes
    /// ([`Compiler::returns_status`]).
    fallible: std::collections::HashSet<FuncId>,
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
pub(crate) struct Built<'db, M: Target> {
    pub(crate) c: Compiler<'db, M>,
    pub(crate) entries: Vec<Entry>,
}
