//! The reference interpreter: the executable form of the language reference, running the
//! canonical AST directly. It depends only on `moddil-syntax`; a test enforces this.
//!
//! It is written for clarity, not speed, and follows the reference paragraph by paragraph rather
//! than the compiler's design: it walks the syntax tree, keeps variables in a list of scopes, and
//! leaves loops and functions through Rust's `?`. It runs **checked programs only**: a file the
//! compiler rejects has no meaning to run, so it does not repeat the checks and may panic on one.
//!
//! Slices S0 to S7a. A borrow is a pointer to a variable of some call and a path of fields in it.
//! The prelude (`reference/2027/prelude/`) is read with the program. Values carry enough
//! of their type to choose a method: a trait's method is found from the type of the value it is
//! called on, and a type parameter (for `T::f()`) is known from the values of the arguments
//! given for it, or from type arguments written at the call. Moving a value out of a variable
//! leaves it empty, so it is not dropped again. Derives are built in, structurally. Handlers are
//! kept on a stack in dynamic scope. See this crate's `README.md`.

use std::fmt;

use moddil_syntax::TextRange;

mod half;
mod machine;
mod memory;
mod num;
mod program;
mod texts;
mod units;
mod value;

use program::Program;
use value::Value;

/// The prelude's source: the files of `reference/2027/prelude/`, joined (`moddil-sources`, as
/// the compiler reads them).
pub(crate) const PRELUDE: &str = moddil_sources::PRELUDE;

/// The `core` mod's modules (`reference/2027/core/`): each one's name and source.
pub(crate) const CORE_MODULES: [(&str, &str); 8] = moddil_sources::CORE_MODULES;

/// Why a program traps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TrapClass {
    /// Integer overflow: arithmetic, negation or a shift (`trap.overflow`).
    Overflow,
    /// Integer division or remainder by zero.
    DivisionByZero,
    /// Calls nested more than [`MAX_DEPTH`] deep.
    StackOverflow,
    /// A failed `assert`.
    Assertion,
    /// An error that `?!` said cannot happen.
    Unexpected,
    /// `unreachable("reason")` reached (`expr.unreachable.1`).
    Unreachable,
    /// An index out of bounds (`expr.index.1`).
    IndexOutOfBounds,
    /// More elements pushed into a `Buf` than its capacity (`collections.buf.1`).
    CapacityExceeded,
    /// A `requires` that does not hold, reported at the call (`contract.requires.1`).
    Precondition,
    /// An `ensures` that does not hold (`contract.ensures.1`).
    Postcondition,
    /// A struct's `invariant` that does not hold (`contract.invariant.1`).
    Invariant,
    /// Every task waits, and nothing can wake one (`task.sched.1`).
    Deadlock,
    /// What waits for a runtime: a `select` on an operation other than the prelude's
    /// (`task.select.3`).
    Unimplemented,
}

impl fmt::Display for TrapClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            TrapClass::Overflow => "overflow",
            TrapClass::DivisionByZero => "division by zero",
            TrapClass::StackOverflow => "stack overflow",
            TrapClass::Assertion => "assertion failed",
            TrapClass::Unexpected => "unexpected error",
            TrapClass::Unreachable => "unreachable",
            TrapClass::Unimplemented => "not implemented yet",
            TrapClass::IndexOutOfBounds => "index out of bounds",
            TrapClass::CapacityExceeded => "capacity exceeded",
            TrapClass::Precondition => "precondition broken",
            TrapClass::Postcondition => "postcondition broken",
            TrapClass::Invariant => "invariant broken",
            TrapClass::Deadlock => "deadlock",
        })
    }
}

/// A trap: what kind, and the source of the operation that failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Trap {
    /// What kind of trap.
    pub class: TrapClass,
    /// The file it is in, by its index in the program.
    pub file: u32,
    /// Where.
    pub range: TextRange,
}

/// How deeply calls may nest: the call that would make the stack deeper than this traps.
pub const MAX_DEPTH: usize = 10_000;

/// What running one `test` item did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TestRun {
    /// The test's name.
    pub name: String,
    /// Each observed value (an expression followed by `// =>`), in the order observed: its file,
    /// range and the value as Moddil source.
    pub observed: Vec<(u32, TextRange, String)>,
    /// The trap that stopped the test, if one did.
    pub trap: Option<Trap>,
    /// Where an error left the test (its file and range), failing it, if one did.
    pub error: Option<(u32, TextRange)>,
    /// That error's trace (`err.trace.1`): where it was raised, then each `?` that passed it on
    /// (the file, the range, and the note after the `?`).
    pub trace: Vec<(u32, TextRange, Option<String>)>,
    /// The types of the errors suppressed with it (`err.suppressed.1`).
    pub suppressed: Vec<String>,
}

/// A source file of a program: its text, and the module it is (`modules.md`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceSpec {
    /// The file's path, as messages show it.
    pub path: String,
    /// The text.
    pub text: String,
    /// The mod it belongs to, by index.
    pub mod_: u32,
    /// Its module path in the mod: empty for the root module.
    pub module: Vec<String>,
}

/// A mod of a program: the mods it depends on, by the names it calls them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModSpec {
    /// The name it calls each dependency, and the dependency's index.
    pub deps: Vec<(String, u32)>,
}

/// Runs every `test` item of a checked program, in order.
///
/// The program runs on its own thread with a large stack, since this interpreter recurses on the
/// host's stack.
///
/// `None` if the program could not run: it does not pass the compiler's checks, which this
/// interpreter does not repeat.
pub fn run_tests(text: &str) -> Option<Vec<TestRun>> {
    let file = SourceSpec {
        path: String::new(),
        text: text.to_string(),
        mod_: 0,
        module: Vec::new(),
    };
    run_program(vec![file], vec![ModSpec::default()])
}

/// Runs every `test` item of a checked program of several files and mods, in order of the files.
///
/// `None` if the program could not run (see [`run_tests`]).
pub fn run_program(files: Vec<SourceSpec>, mods: Vec<ModSpec>) -> Option<Vec<TestRun>> {
    let files = with_components(files, &mods);
    let program = std::thread::Builder::new()
        .stack_size(1 << 30)
        .spawn(move || Program::new(&files, &mods))
        .ok()?
        .join()
        .ok()?;
    // Each test on a thread of its own, at once: they share only the program, which they read.
    let program = &program;
    std::thread::scope(|s| {
        let running: Vec<_> = (0..program.tests.len())
            .map(|i| {
                std::thread::Builder::new()
                    .stack_size(1 << 30)
                    .spawn_scoped(s, move || program.run_test(i))
            })
            .collect();
        running.into_iter().map(|h| h.ok()?.join().ok()).collect()
    })
}

/// `files` with the code of their components (`dist.remote.1`) appended: each component's
/// client and `__serve`, and the root module's `serve`, in a mod that depends on `remote`.
fn with_components(mut files: Vec<SourceSpec>, mods: &[ModSpec]) -> Vec<SourceSpec> {
    let remote = |m: u32| {
        mods.get(m as usize)
            .is_some_and(|d| d.deps.iter().any(|(n, _)| n == "remote"))
    };
    let mut components: Vec<(u32, String)> = Vec::new();
    for file in files.iter_mut().filter(|f| remote(f.mod_)) {
        let root = moddil_syntax::parse(&file.text).syntax();
        let Some(code) = moddil_syntax::component_code(&root, &file.module) else {
            continue;
        };
        for (item, _) in &code.items {
            file.text.push('\n');
            file.text.push_str(item);
        }
        components.push((file.mod_, file.module.join("::")));
    }
    for file in files.iter_mut().filter(|f| f.module.is_empty()) {
        let mine: Vec<String> = components
            .iter()
            .filter(|(m, _)| *m == file.mod_)
            .map(|(_, c)| c.clone())
            .collect();
        if !mine.is_empty() {
            file.text.push('\n');
            file.text.push_str(&moddil_syntax::serve_code(&mine));
        }
    }
    files
}

/// Leaving an expression other than by producing its value.
pub(crate) enum Flow {
    /// A trap, and whether it has been placed in the file's code yet: a trap in the prelude's
    /// code is reported where the file's code called it.
    Trap(Trap, bool),
    Return(Value),
    /// `break`, with its label (including the `'`) and value.
    Break(Option<String>, Value),
    /// `continue`, with its label.
    Continue(Option<String>),
    /// An error, and where it was last raised (by `fail`, `?`, or a `catch` that let it go on).
    Fail(Value, TextRange),
    /// `?` on `None`: the function returns `None`, or the `try` block is `None`.
    Absent,
    /// `escape v` (`expr.escape.1`): the call of the function it leaves, by its number, returns
    /// `v`; the closures and functions in between are left as by an error, their values dropped.
    Escape(u64, Value),
    /// Unwinding a cancelled task, or one that trapped in an isolated scope: its `defer`s,
    /// `errdefer`s and drops run, as for an error (`task.cancel.1`).
    Unwind,
}

pub(crate) type Eval<T = Value> = Result<T, Flow>;

/// A trap of `class` at `range`, not yet placed in a file: the call it leaves places it.
pub(crate) fn trap(class: TrapClass, range: TextRange) -> Flow {
    Flow::Trap(
        Trap {
            class,
            file: 0,
            range,
        },
        false,
    )
}

// Blocks and statements.

// Expressions.

// Patterns.

/// This crate's version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests;
