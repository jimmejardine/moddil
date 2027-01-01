//! The MIR interpreter: runs analysed or runtime MIR for compile-time evaluation, tests before
//! any backend, the Miri-style checker and the playground.
//!
//! It runs calls on its own stack of frames, not the host's, so deep recursion in a Moddil
//! program is a [`TrapClass::StackOverflow`] trap and never crashes the interpreter. A borrow is
//! a pointer to a frame's local and a path of fields in it; borrows cannot outlive what they
//! point to (the borrow checker sees to that), so the frame is always there. See this crate's
//! `README.md`.
//!
//! Generic code runs once for every type: each frame carries its type arguments, and a call of a
//! trait's method is resolved from them, through a **witness table** built the first time a type
//! is asked for that trait (`types.md`: Generics). Moving a value out of a place leaves the place
//! empty, which is the drop flag: dropping an empty place does nothing.

mod calls;
pub mod checked;
mod checks;
mod cmem;
mod dispatch;
mod frozen;
mod frozen_data;
mod lengths;
mod machine;
mod natives;
mod num;
mod ops;
mod sched;
mod stack;
mod tags;
mod texts;
mod value;

use std::sync::Arc;

use moddil_mir::TrapClass;
use moddil_sema::{Database, Db, Diagnostic, Item, Program};
use moddil_syntax::TextRange;

pub use frozen::{Frozen, FrozenValue};
pub use frozen_data::FrozenRef;
pub use tags::TagEvaluator;
pub use value::{Pointer, Value};

use machine::Run;

/// A database for compiling programs whose tags give their literals fields: it evaluates them
/// while collecting (`comptime.tag.fields.2`).
pub fn database() -> Database {
    Database::with_evaluator(Arc::new(TagEvaluator::default()))
}

/// The size and alignment of a value of type `ty`, as compiled code lays it out on a 64-bit
/// target (`moddil-layout`: a struct's fields reordered, an enum in a niche), so the
/// interpreter asks an allocator for what native code does (`alloc.make.1`). A type the layouts
/// do not cover yet is as large as the checker counts it (`ItemTree::size_of`).
pub(crate) fn layout_of(items: &moddil_sema::ItemTree, ty: &moddil_sema::Ty) -> (u64, u64) {
    match moddil_layout::Layouts::new(items, moddil_layout::NATIVE_WORD).of(ty) {
        Ok(l) => (u64::from(l.size), u64::from(l.align)),
        Err(_) => items.size_of(ty),
    }
}

/// A trap: what kind, and the source of the check that failed (or of the call, for a stack
/// overflow).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trap {
    /// What kind of trap.
    pub class: TrapClass,
    /// The file it is in, by its index in the program.
    pub file: u32,
    /// Where.
    pub range: TextRange,
    /// For a failed `assert`: each part of the condition and its value, or `None` if it was not
    /// evaluated.
    pub parts: Vec<(TextRange, Option<Value>)>,
    /// For a failed `?!`: its reason; for `compile_error`, its message.
    pub reason: Option<String>,
    /// For `compile_error`: the bytes it names, of the text of the tagged literal being
    /// evaluated (`comptime.error.1`).
    pub at: Option<(i64, i64)>,
    /// For a deadlock: the tasks waiting for each other, if some do, and what each task waits
    /// for. For a trap in a kernel instance: which (`gpu.trap.2`).
    pub waits: Option<Box<str>>,
}

/// Why running a function or test stopped without a result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stop {
    /// A trap.
    Trap(Trap),
    /// An error escaped it (a test's, or a function asked to run that can fail): where it left
    /// the function or test, and the error.
    Failed {
        /// The file the error left from.
        file: u32,
        /// Where the error left.
        range: TextRange,
        /// The error.
        error: Value,
        /// Its trace (`err.trace.1`) and the errors suppressed with it (`err.suppressed.1`).
        trace: Box<ErrorTrace>,
    },
    /// It ran past its time limit (`TestOptions::timeout`).
    TimedOut,
}

/// The trace of an error (`err.trace.1`): where it was raised, then each `?` that passed it on;
/// and the types of the errors suppressed with it (`err.suppressed.1`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ErrorTrace {
    /// Its steps, in order.
    pub steps: Vec<TraceStep>,
    /// The suppressed errors' types, by name.
    pub suppressed: Vec<String>,
}

/// A step of an error's trace (`err.trace.1`): where it was raised, or a `?` that passed it on,
/// with the note written after the `?`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceStep {
    /// The file.
    pub file: u32,
    /// The `fail` or `?`.
    pub range: TextRange,
    /// The note after the `?`.
    pub note: Option<String>,
}

/// How deeply calls may nest before a [`TrapClass::StackOverflow`] trap.
pub const MAX_DEPTH: usize = 10_000;

/// Reports the values of observed expressions (those followed by `// =>`): their file, range and
/// value.
pub type Observer<'a> = &'a mut dyn FnMut(u32, TextRange, Value);

/// Calls function `index` of `program` with `args`.
///
/// # Panics
///
/// If the file has errors (check `moddil_mir::has_errors` first), or `args` does not match the
/// function's parameters.
///
/// # Errors
///
/// The trap, if the program traps, or the error, if one escapes.
pub fn call_fn(
    db: &dyn Db,
    program: Program,
    index: u32,
    args: &[Value],
    observer: Observer<'_>,
) -> Result<Value, Stop> {
    machine::run(db, program, Item::Fn(index), args, observer, Run::default())
}

/// Runs `main`, function `index` of `program`, with its root capabilities `args`, as a program
/// runs (`os.1`): with the OS, given the program's arguments `argv`, and the wall clock's time.
///
/// # Errors
///
/// The trap, if it traps.
pub fn run_main(
    db: &dyn Db,
    program: Program,
    index: u32,
    args: &[Value],
    argv: Vec<String>,
) -> Result<Value, Stop> {
    machine::run(
        db,
        program,
        Item::Fn(index),
        args,
        &mut |_, _, _| {},
        // A run of `main` draws its hash seed from the OS.
        Run {
            os: Some(argv),
            hash_seed: None,
            callbacks_end: true,
            ..Run::default()
        },
    )
}

/// The steps compile-time evaluation may take (`comptime.md`: Evaluation model).
pub const FUEL: u64 = 10_000_000;

/// Evaluates const item `index` of `program` as compiling does (`comptime.static.1`), with
/// [`FUEL`] steps at most, and freezes its value: what it is, and what its pointers point to.
///
/// # Errors
///
/// The trap, if it traps or runs out of fuel; or, inside, what in the value cannot be static
/// data.
pub fn frozen(
    db: &dyn Db,
    program: Program,
    index: u32,
) -> Result<Result<FrozenValue, String>, Stop> {
    frozen_item(db, program, Item::Fn(index))
}

/// As [`frozen`], for a const item or a `const { }` block's item (`comptime.block.2`).
///
/// # Errors
///
/// As [`frozen`]'s.
pub fn frozen_item(
    db: &dyn Db,
    program: Program,
    item: Item,
) -> Result<Result<FrozenValue, String>, Stop> {
    machine::run_frozen(
        db,
        program,
        item,
        Vec::new(),
        Some(fuel_of(db, program, item)),
    )
}

/// As [`frozen_item`], for the instance of a generic const or of a `const { }` block in a
/// generic function with type arguments `targs` (`comptime.static.1`, `comptime.block.2`).
///
/// # Errors
///
/// As [`frozen`]'s.
pub fn frozen_instance(
    db: &dyn Db,
    program: Program,
    item: Item,
    targs: Vec<moddil_sema::Ty>,
) -> Result<Result<FrozenValue, String>, Stop> {
    machine::run_frozen(db, program, item, targs, Some(fuel_of(db, program, item)))
}

/// The steps evaluating `item` when compiling may take: [`FUEL`], or what a `#[fuel(n)]` on
/// the const or the block's statement gives (`comptime.eval.2`).
pub fn fuel_of(db: &dyn Db, program: Program, item: Item) -> u64 {
    let given = match item {
        Item::Fn(_) => {
            let b = &moddil_sema::body(db, moddil_sema::Owner::new(db, program, item)).body;
            b.root.and_then(|r| b.fuel.get(&r).copied())
        }
        Item::Closure(_, _, e) => {
            let base = moddil_sema::Owner::new(db, program, item.owner());
            let b = &moddil_sema::body(db, base).body;
            let e = moddil_sema::hir::ExprId::from_raw(la_arena::RawIdx::from_u32(e));
            b.fuel.get(&e).copied()
        }
        Item::Test(_) => None,
    };
    given.unwrap_or(FUEL)
}

/// Every diagnostic for `program`: the front end's and the ownership check's, then, if it has
/// no errors, those of evaluating its const items when compiling (E1004), and of a value that
/// cannot be static data (E1008).
pub fn diagnostics(db: &dyn Db, program: Program) -> Vec<Diagnostic> {
    checks::diagnostics(db, program)
}

/// Whether `program` has any errors, including those of evaluating its consts.
pub fn has_errors(db: &dyn Db, program: Program) -> bool {
    diagnostics(db, program)
        .iter()
        .any(|d| d.severity == moddil_sema::Severity::Error)
}

thread_local! {
    /// What this thread is running, for a trap that ends the process ([`running`]).
    static RUNNING: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Names what this thread runs next (`test "it adds"`), or nothing: a trap in a Moddil function
/// C calls ends the process (`ffi.native.2`), and says what it was in, since whoever started the
/// run gets no result to report.
pub fn running(what: Option<String>) {
    RUNNING.with(|r| *r.borrow_mut() = what);
}

/// What [`running`] named on this thread.
pub(crate) fn now_running() -> Option<String> {
    RUNNING.with(|r| r.borrow().clone())
}

/// How a test runs. The default is what every implementation's conformance tests see.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TestOptions {
    /// The seed that picks the order its tasks run in (`task.runtime.1`): with 0, first in,
    /// first out.
    pub seed: u64,
    /// The hash seed that orders its maps (`coll.hash.2`).
    pub hash_seed: u64,
    /// What the run's properties are told (`test.property.5`): `__test_setting`'s numbers.
    pub settings: &'static [i64],
    /// How long it may run (`moddil test --timeout`): past it, it stops with [`Stop::TimedOut`].
    pub timeout: Option<std::time::Duration>,
}

/// Runs test `index` of `program`, as `options` says.
///
/// # Panics
///
/// If the file has errors.
///
/// # Errors
///
/// The trap, if the test traps, the error, if one escapes it (which fails it), or
/// [`Stop::TimedOut`] if it runs past its time limit.
pub fn run_test(
    db: &dyn Db,
    program: Program,
    index: u32,
    options: TestOptions,
    observer: Observer<'_>,
) -> Result<(), Stop> {
    let item = Item::Test(index);
    // A test that takes root capabilities runs with the OS, as `main` does (`test.cap.1`).
    let os = (!moddil_sema::item_tree(db, program).tests[index as usize]
        .caps
        .is_empty())
    .then(Vec::new);
    machine::run(
        db,
        program,
        item,
        &[],
        observer,
        Run {
            os,
            seed: options.seed,
            hash_seed: Some(options.hash_seed),
            settings: options.settings,
            deadline: options.timeout.map(|t| std::time::Instant::now() + t),
            callbacks_end: true,
            ..Run::default()
        },
    )
    .map(|_| ())
}

#[cfg(test)]
mod tests;
