#![doc = include_str!("../README.md")]

mod arena;
pub mod backend;
mod dwarf;
mod jit;
mod lower;
#[cfg(moddil_tsan)]
mod tsan;

use moddil_backend::{Build, BuiltParts, CodePart, Native, Observed, Options, Threads};
use moddil_layout::TargetSpec;
use moddil_sema::{Db, Item, Program};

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
    /// (`moddil_check::cache::made`) if it compiled these tests before for the program as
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
