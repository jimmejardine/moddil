#![doc = include_str!("../README.md")]

mod arena;
pub mod backend;
pub mod c_code;
mod dwarf;
mod host;
mod image;
mod jit;
mod lower;
pub mod show;
#[cfg(moddil_tsan)]
mod tsan;

use moddil_mir::CompileError;
use moddil_mir::TrapClass;
use moddil_sema::{Db, Item, Program};
use moddil_syntax::TextRange;

/// Why a run did not give a result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Native {
    /// Something the program reaches is not compiled natively yet: what.
    Unsupported(CompileError),
    /// A check failed: its class, where (the file, by index, and its source), and, for a failed
    /// `assert`, each part of its condition with its value if it was evaluated; and, for a
    /// deadlock, what each task waits for.
    Trap(
        TrapClass,
        u32,
        TextRange,
        Vec<(TextRange, Option<String>)>,
        Option<String>,
    ),
    /// A run that returned left this many allocations unfreed: a bug in the backend's drops.
    Leak(i64),
    /// An error left the run: where it was raised (the file and its source), the error as
    /// Moddil source, its trace (`err.trace.1`), and the types of the errors suppressed with it
    /// (`err.suppressed.1`).
    Failed(u32, TextRange, String, Vec<TraceStep>, Vec<String>),
}

/// An observed `// =>` value: the file, the expression and its value as Moddil source.
pub type Observed = (u32, TextRange, String);

/// A step of an error's trace (`err.trace.1`): the file, the `fail` or `?`, and the note written
/// after the `?`.
pub type TraceStep = (u32, TextRange, Option<String>);

pub use image::Image;
pub use jit::Loaded;
pub use lower::Threads;
pub use moddil_layout::{TargetSpec, target};

/// How a run or a build goes: the order its tasks run in, and how many threads its code may
/// run on.
#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// The deterministic runtime's seed (`task.runtime.1`): with 0, first in, first out.
    pub seed: u64,
    /// How many threads its code may run on.
    pub threads: Threads,
    /// Whether its tasks run under the parallel runtime, one a core (`task.runtime.1`), when its
    /// `main` installs no runtime.
    pub parallel: bool,
    /// How many workers the parallel runtime has, whether these options or `main` start it
    /// (`[[exe]] cores`): by default, one a core.
    pub workers: Option<usize>,
    /// The run's hash seed (`coll.hash.2`). If `None`, a run of `main` draws one from the OS
    /// and a test's is 0.
    pub hash_seed: Option<u64>,
    /// What a test run's properties are told (`test.property.5`): `__test_setting`'s numbers.
    pub settings: &'static [i64],
}

/// How `main` is built ahead of time. The default is a debug build for several threads, for the
/// machine this runs on and its baseline processor.
#[derive(Clone, Copy, Debug)]
pub struct Build {
    /// What it is built for: `target.debug` is `release`'s to say, not its.
    pub target: TargetSpec,
    /// Whether it is a release build: with the functions' line tables (DWARF), in an ELF or
    /// Mach-O object (a COFF one has none yet: debuggers there read PDB).
    pub release: bool,
    /// How many threads its code may run on.
    pub threads: Threads,
    /// Whether its tasks run under the parallel runtime when its `main` installs none
    /// (`[[exe]] runtime`).
    pub parallel: bool,
    /// How many workers the parallel runtime has (`[[exe]] cores`): by default, one a core.
    pub workers: Option<usize>,
}

impl Default for Build {
    fn default() -> Self {
        Build {
            target: TargetSpec::host(),
            release: false,
            threads: Threads::default(),
            parallel: false,
            workers: None,
        }
    }
}

/// Runs test `index` of `program` natively, with `options`: its observed values, and how it
/// ended. The values observed before a trap are given with it.
///
/// # Errors
///
/// [`Native::Unsupported`] if the test reaches code not compiled natively yet, and
/// [`Native::Trap`] if it traps.
pub fn run_test(
    db: &dyn Db,
    program: Program,
    index: u32,
    options: Options,
) -> (Vec<Observed>, Result<(), Native>) {
    match Tests::compile(db, program, &[index], options.threads) {
        Err(why) => (Vec::new(), Err(why)),
        Ok(tests) => tests.run(0, options),
    }
}

/// As [`run_test`], once for each of `runs`, the test compiled once: what each observed
/// and how it ended. For running one test under many seeds (`task.runtime.1`).
pub fn run_test_runs(
    db: &dyn Db,
    program: Program,
    index: u32,
    runs: &[Options],
) -> Vec<(Vec<Observed>, Result<(), Native>)> {
    let threads = runs.first().copied().unwrap_or_default().threads;
    match Tests::compile(db, program, &[index], threads) {
        Err(why) => runs
            .iter()
            .map(|_| (Vec::new(), Err(why.clone())))
            .collect(),
        Ok(tests) => runs.iter().map(|options| tests.run(0, *options)).collect(),
    }
}

/// Tests of a program compiled together, into one module: what they share (the prelude's
/// functions, mostly) is compiled once, and each runs as often as asked, a run beginning afresh.
/// For a file's tests, and for a test under many seeds (`task.runtime.1`).
pub struct Tests<'db> {
    compiled: lower::Compiled<'db>,
    /// For each test, whether it runs with the OS: it takes root capabilities (`test.cap.1`).
    os: Vec<bool>,
}

impl<'db> Tests<'db> {
    /// Compiles tests `indices` of `program`, for code that runs on `threads` threads (the
    /// runs' [`Options::threads`]).
    ///
    /// # Errors
    ///
    /// [`Native::Unsupported`] if one reaches code not compiled natively yet.
    pub fn compile(
        db: &'db dyn Db,
        program: Program,
        indices: &[u32],
        threads: Threads,
    ) -> Result<Tests<'db>, Native> {
        let entries: Vec<Item> = indices.iter().map(|&i| Item::Test(i)).collect();
        let compiled =
            lower::compile(db, program, &entries, threads).map_err(Native::Unsupported)?;
        let tests = &moddil_sema::item_tree(db, program).tests;
        let os = indices
            .iter()
            .map(|&i| !tests[i as usize].caps.is_empty())
            .collect();
        Ok(Tests { compiled, os })
    }

    /// As [`Tests::compile`], the code kept: read from the cache of what this compiler made
    /// (`moddil_interp::checked::made`) if it compiled these tests before for the program as
    /// it is, and kept there if not, so that the next run generates nothing.
    ///
    /// # Errors
    ///
    /// As [`Tests::compile`]'s.
    pub fn compile_kept(
        db: &'db moddil_sema::Database,
        program: Program,
        indices: &[u32],
        threads: Threads,
    ) -> Result<Tests<'db>, Native> {
        let entries: Vec<Item> = indices.iter().map(|&i| Item::Test(i)).collect();
        let compiled =
            lower::compile_kept(db, program, &entries, threads).map_err(Native::Unsupported)?;
        let tests = &moddil_sema::item_tree(db, program).tests;
        let os = indices
            .iter()
            .map(|&i| !tests[i as usize].caps.is_empty())
            .collect();
        Ok(Tests { compiled, os })
    }

    /// Whether the tests' code was read from the cache ([`Tests::compile_kept`]).
    pub fn kept(&self) -> bool {
        self.compiled.kept
    }

    /// The parts the tests' code was compiled in, a mod's each, and which were read from
    /// the cache: none where the code is one object, or made in memory.
    pub fn parts(&self) -> &[CodePart] {
        &self.compiled.parts
    }

    /// Runs the `k`th of the tests compiled, with `options`: its observed values (those before
    /// a trap are given with it), and how it ended.
    pub fn run(&self, k: usize, options: Options) -> (Vec<Observed>, Result<(), Native>) {
        let os = self.os[k].then(Vec::new);
        let (observed, result, _) = self.compiled.run(k, os, options);
        (observed, result.map(|_| ()))
    }
}

/// A part of a run's code, where it is compiled and kept a mod at a time: a mod's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodePart {
    /// The mod's name (`the prelude` for what is of no mod).
    pub name: String,
    /// How many functions it has.
    pub functions: usize,
    /// Whether its code was read from the cache of what the compiler made, and not
    /// generated.
    pub kept: bool,
}

/// Runs `fn main()` (function `index`) of `program` natively, with the program's arguments
/// `args` and the OS (`os.1`), and with `options`: its result, as Moddil source, and the
/// process's exit code if `main` gives an `ExitCode` (`main.exit.1`).
///
/// # Errors
///
/// [`Native::Unsupported`] if it reaches code not compiled natively yet, and [`Native::Trap`]
/// if it traps.
pub fn run_main(
    db: &dyn Db,
    program: Program,
    index: u32,
    args: Vec<String>,
    options: Options,
) -> Result<(String, Option<u8>), Native> {
    let compiled = lower::compile(db, program, &[Item::Fn(index)], options.threads)
        .map_err(Native::Unsupported)?;
    let (_, result, exit) = compiled.run(0, Some(args), options);
    result.map(|shown| (shown, exit))
}

/// As [`run_main`], the code kept, as [`Tests::compile_kept`] keeps a test's. `ready` is told,
/// once the code is there to run, whether it was read from the cache, and of each part it
/// was compiled in.
///
/// # Errors
///
/// As [`run_main`]'s.
pub fn run_main_kept(
    db: &moddil_sema::Database,
    program: Program,
    index: u32,
    args: Vec<String>,
    options: Options,
    ready: &dyn Fn(bool, &[CodePart]),
) -> Result<(String, Option<u8>), Native> {
    let compiled = lower::compile_kept(db, program, &[Item::Fn(index)], options.threads)
        .map_err(Native::Unsupported)?;
    ready(compiled.kept, &compiled.parts);
    let (_, result, exit) = compiled.run(0, Some(args), options);
    result.map(|shown| (shown, exit))
}

/// Which part of a program's code a function is compiled in, where the code is an object
/// for each mod that has some of it: what `moddil-llvm` shares with the lowering here.
pub mod parts {
    use moddil_mir::Code;
    use moddil_sema::{ItemTree, ProgramFile};

    /// The unit of the program's own mod.
    pub const OWN: u32 = crate::lower::OWN;
    /// The unit of what names no mod.
    pub const PRELUDE: u32 = crate::lower::PRELUDE;

    /// The unit `code`'s function is compiled in: the program's own mod's if it names
    /// anything of that mod; or else the mod its item is written in, or the last its type
    /// names; the prelude's if it names none.
    pub fn unit_of(items: &ItemTree, files: &[ProgramFile], code: &Code) -> u32 {
        crate::lower::unit(items, files, code)
    }

    /// The name of unit `unit`'s part, as `--timings` shows it.
    pub fn name_of(items: &ItemTree, unit: u32) -> String {
        crate::lower::name_of(items, unit)
    }

    /// A part's name among those linked together, as a symbol has it.
    pub fn tag(name: &str) -> String {
        crate::lower::tag(name)
    }

    /// Whether code is kept whole, not in parts: `MODDIL_CODE_PARTS=off`.
    pub fn whole() -> bool {
        crate::lower::code_whole()
    }
}

/// The objects of a build whose code is a mod's an object ([`build_parts`]).
pub struct BuiltParts {
    /// The objects to link: a part's each, and last the program's tables.
    pub objects: Vec<Vec<u8>>,
    /// Whether all were read from the cache.
    pub kept: bool,
    /// What each part was, unless the program was found whole.
    pub parts: Vec<CodePart>,
}

/// As [`build_object`] for a debug build, the code an object for each mod that has some of
/// it, each kept in the cache under the key of what it is made from and read where the
/// compiler made the same before, so a program that changed compiles the code of the mods
/// whose code changed. `made_as` is what the objects depend on beside the program. `None`
/// for a program that is built as one object (too large to list, or with a `main` whose
/// result has a `dyn` value the program shows).
///
/// # Errors
///
/// As [`build_object`]'s.
pub fn build_parts(
    db: &moddil_sema::Database,
    program: Program,
    index: u32,
    how: Build,
    made_as: &str,
) -> Result<Option<BuiltParts>, Native> {
    lower::build_parts(db, program, Item::Fn(index), how, made_as).map_err(Native::Unsupported)
}

/// Compiles `main` (function `index` of `program`) ahead of time, as `how` says: an object file
/// to link with the `moddil-rt-main` static library into an executable.
///
/// # Errors
///
/// [`Native::Unsupported`] if it reaches code not compiled natively yet, or if `main` takes root
/// capabilities or gives something other than `()` or `ExitCode`.
pub fn build_object(
    db: &dyn Db,
    program: Program,
    index: u32,
    how: Build,
) -> Result<Vec<u8>, Native> {
    lower::compile_object(db, program, Item::Fn(index), how).map_err(Native::Unsupported)
}

/// Compiles the `#[export]` functions `exports` of `program` (`ffi.export.1`) into an object
/// file for `target`, each also under its own name with the target's C convention, to link with
/// the runtime into a shared library.
///
/// # Errors
///
/// What the functions reach that is not compiled to native code yet.
pub fn build_library(
    db: &dyn Db,
    program: Program,
    exports: &[u32],
    target: TargetSpec,
) -> Result<Vec<u8>, Native> {
    lower::compile_library(db, program, exports, target).map_err(Native::Unsupported)
}

/// The C header for the `#[export]` functions `exports` of `program` (`ffi.export.1`): their
/// prototypes, and the structs their signatures name (each `#[repr(C)]` one in full, the others
/// as incomplete types), as `name.h` gives them.
pub fn header(db: &dyn Db, program: Program, exports: &[u32], name: &str) -> String {
    lower::header(db, program, exports, name)
}

#[cfg(test)]
mod tests;
