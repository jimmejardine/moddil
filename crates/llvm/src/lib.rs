#![doc = include_str!("../README.md")]

pub mod eh;
mod emit;
mod ffi;
mod ir;
mod load;
mod lower;
mod parts;

pub use parts::build_parts;

use moddil_backend::{Loaded, Native, Observed, Options, Threads};
use moddil_layout::TargetSpec;
use moddil_mir::CompileError;
use moddil_mir::Site;
use moddil_sema::{Db, FnId, Item, ItemTree, Program, TestId, Ty};

pub use emit::Opt;

/// Whether an LLVM this backend can use is installed, and if not, why.
///
/// # Errors
///
/// No library found, or one of another major version.
pub fn available() -> Result<(), CompileError> {
    ffi::api().map(|_| ()).map_err(CompileError::host)
}

/// The version of the LLVM this backend uses, if one is installed: what its code is of.
pub fn version() -> Option<String> {
    ffi::api().ok().map(ffi::version)
}

/// The program's files: each one's path and text.
fn files_of(db: &dyn Db, program: Program) -> Vec<(String, String)> {
    program
        .files(db)
        .iter()
        .map(|f| (f.source.path(db).to_string(), f.source.text(db).to_string()))
        .collect()
}

/// Entry points of a program compiled by LLVM into one module and loaded into this process:
/// each runs as often as asked, a run beginning afresh.
pub struct Compiled<'db> {
    image: load::Image,
    entries: Vec<lower::Entry>,
    sites: Vec<Site>,
    items: &'db ItemTree,
    dyn_types: Vec<Ty>,
    files: Vec<(String, String)>,
}

impl<'db> Compiled<'db> {
    /// Compiles what `entries` (tests, or functions without parameters) of `program` reach,
    /// for this machine and for code that runs on `threads` threads, optimised as `opt`
    /// says.
    ///
    /// # Errors
    ///
    /// [`Native::Unsupported`] with no LLVM installed, or if an entry reaches code LLVM's
    /// lowering does not compile yet.
    pub fn compile(
        db: &'db dyn Db,
        program: Program,
        entries: &[Item],
        threads: Threads,
        opt: Opt,
    ) -> Result<Compiled<'db>, Native> {
        Self::compile_in(db, program, entries, threads, opt).map_err(Native::Unsupported)
    }

    fn compile_in(
        db: &'db dyn Db,
        program: Program,
        entries: &[Item],
        threads: Threads,
        opt: Opt,
    ) -> Result<Compiled<'db>, CompileError> {
        let api = ffi::api().map_err(CompileError::host)?;
        // It runs here: for this machine's own processor.
        let spec = TargetSpec::host().native();
        let machine = emit::Machine::new(api, &spec, opt)?;
        let ir = ir::Ir::new(api, "moddil");
        machine.describe(&ir);
        let mut c =
            lower::Compiler::new(db, program, spec, ir, lower::Link::Process, threads, None)?;
        let entries = c.build(entries)?;
        let object = machine.object(&c.ir)?;
        let image = load::Image::load(&object)?;
        Ok(Compiled {
            image,
            entries,
            sites: c.sites,
            items: c.items,
            dyn_types: c.made.take_dyn_types(),
            files: files_of(db, program),
        })
    }

    /// Runs entry point `k`, as `moddil-cranelift` runs one of Cranelift's: the values it
    /// observed, its result as Moddil source or how it ended, and the process's exit code
    /// if its result is an `ExitCode`. For a run of `main`, `os` holds the program's
    /// arguments.
    ///
    /// # Panics
    ///
    /// If the thread it runs on cannot be made.
    pub fn run(
        &self,
        k: usize,
        os: Option<Vec<String>>,
        options: Options,
    ) -> (Vec<Observed>, Result<String, Native>, Option<u8>) {
        let entry = &self.entries[k];
        let addresses = (self.image.symbol(&entry.entry))
            .and_then(|at| Ok((at, self.image.symbol(&entry.drop_result)?)));
        let (at, drop_result) = match addresses {
            Ok(found) => found,
            Err(why) => return (Vec::new(), Err(Native::Unsupported(why)), None),
        };
        Loaded {
            entry: at,
            drop_result,
            ret: &entry.ret,
            errors: &entry.errors,
            sites: &self.sites,
            items: self.items,
            dyn_types: &self.dyn_types,
            files: &self.files,
        }
        .run(os, options)
    }
}

/// Compiles `main` (function `index` of `program`) ahead of time, as `how` says, optimised:
/// the objects to link with the `moddil-rt-main` static library into an executable. The
/// first is the program's, which exports what Cranelift's does (`moddil_entry`,
/// `moddil_drop_result`, `moddil_exit_code` and the tables a trap is reported from); the
/// second holds the table the runtime unwinds its code by, which its entry registers.
///
/// # Errors
///
/// [`Native::Unsupported`] with no LLVM installed, or if `main` reaches code LLVM's
/// lowering does not compile yet.
pub fn build_object(
    db: &dyn Db,
    program: Program,
    index: FnId,
    how: moddil_backend::Build,
) -> Result<Vec<Vec<u8>>, Native> {
    let built = || -> Result<Vec<Vec<u8>>, CompileError> {
        let api = ffi::api().map_err(CompileError::host)?;
        // A release build is not a debug one (`target.debug`).
        let spec = how.target.release();
        let machine = emit::Machine::new(api, &spec, Opt::Speed)?;
        let ir = ir::Ir::new(api, "moddil");
        machine.describe(&ir);
        let mut c = lower::Compiler::new(
            db,
            program,
            spec,
            ir,
            lower::Link::Object,
            how.threads,
            None,
        )?;
        let entries = c.build(&[Item::Fn(index)])?;
        c.exit_code(&entries[0].ret)?;
        c.site_tables(&files_of(db, program));
        c.run_options(how.parallel, how.workers);
        c.no_unwind_table();
        let object = machine.object(&c.ir)?;
        let frames = eh::table(&object, lower::shim::FRAMES).map_err(CompileError::internal)?;
        Ok(vec![object, frames])
    };
    built().map_err(Native::Unsupported)
}

/// Tests of a program compiled together by LLVM, into one module: each runs as often as
/// asked, a run beginning afresh.
pub struct Tests<'db> {
    compiled: Compiled<'db>,
    /// For each test, whether it runs with the OS: it takes root capabilities
    /// (`test.cap.1`).
    os: Vec<bool>,
}

impl<'db> Tests<'db> {
    /// Compiles tests `indices` of `program`, for code that runs on `threads` threads,
    /// optimised as `opt` says.
    ///
    /// # Errors
    ///
    /// As [`Compiled::compile`]'s.
    pub fn compile(
        db: &'db dyn Db,
        program: Program,
        indices: &[TestId],
        threads: Threads,
        opt: Opt,
    ) -> Result<Tests<'db>, Native> {
        let entries: Vec<Item> = indices.iter().map(|&i| Item::Test(i)).collect();
        let compiled = Compiled::compile(db, program, &entries, threads, opt)?;
        let tests = &moddil_sema::item_tree(db, program).tests;
        let os = indices.iter().map(|&i| !tests[i].caps.is_empty()).collect();
        Ok(Tests { compiled, os })
    }

    /// Runs the `k`th of the tests compiled, with `options`: its observed values (those
    /// before a trap are given with it), and how it ended.
    pub fn run(&self, k: usize, options: Options) -> (Vec<Observed>, Result<(), Native>) {
        let os = self.os[k].then(Vec::new);
        let (observed, result, _) = self.compiled.run(k, os, options);
        (observed, result.map(|_| ()))
    }
}

/// Runs test `index` of `program` as LLVM compiles it, with `options`: its observed values,
/// and how it ended. The values observed before a trap are given with it.
///
/// # Errors
///
/// [`Native::Unsupported`] if the test reaches code LLVM's lowering does not compile yet,
/// and [`Native::Trap`] if it traps.
pub fn run_test(
    db: &dyn Db,
    program: Program,
    index: TestId,
    options: Options,
    opt: Opt,
) -> (Vec<Observed>, Result<(), Native>) {
    match Tests::compile(db, program, &[index], options.threads, opt) {
        Err(why) => (Vec::new(), Err(why)),
        Ok(tests) => tests.run(0, options),
    }
}

/// Runs `fn main()` (function `index`) of `program` as LLVM compiles it, with the
/// program's arguments `args` and the OS (`os.1`), and with `options`: its result, as
/// Moddil source, and the process's exit code if `main` gives an `ExitCode`
/// (`main.exit.1`).
///
/// # Errors
///
/// [`Native::Unsupported`] if it reaches code LLVM's lowering does not compile yet, and
/// [`Native::Trap`] if it traps.
pub fn run_main(
    db: &dyn Db,
    program: Program,
    index: FnId,
    args: Vec<String>,
    options: Options,
    opt: Opt,
) -> Result<(String, Option<u8>), Native> {
    let compiled = Compiled::compile(db, program, &[Item::Fn(index)], options.threads, opt)?;
    let (_, result, exit) = compiled.run(0, Some(args), options);
    result.map(|shown| (shown, exit))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `main` in `text` as LLVM compiles it: its result, or why there is none.
    fn run(text: &str, opt: Opt) -> Result<String, Native> {
        let db = moddil_sema::Database::default();
        let file = moddil_ownership::checked(&db, text);
        let items = moddil_sema::item_tree(&db, file);
        let main = items.main_fn().expect("a main");
        run_main(&db, file, main, Vec::new(), Options::default(), opt).map(|(shown, _)| shown)
    }

    /// The same by Cranelift's code.
    fn by_cranelift(text: &str) -> Result<String, Native> {
        let db = moddil_sema::Database::default();
        let file = moddil_ownership::checked(&db, text);
        let items = moddil_sema::item_tree(&db, file);
        let main = items.main_fn().expect("a main");
        moddil_cranelift::run_main(&db, file, main, Vec::new(), Options::default())
            .map(|(shown, _)| shown)
    }

    /// The tests that need LLVM say they are skipped where there is none. Where there is to be
    /// one (CI's runners), they may not be.
    #[test]
    fn llvm_is_here_where_it_is_required() {
        if !moddil_env::LLVM_REQUIRED.is_set() {
            return;
        }
        assert_eq!(ffi::api().err(), None);
        if !cfg!(llvm_fixtures) {
            panic!("the unwinder's fixtures were not built");
        }
    }

    #[test]
    fn smoke() {
        if ffi::api().is_err() {
            eprintln!("skipped: no LLVM");
            return;
        }
        for opt in [Opt::None, Opt::Speed] {
            assert_eq!(
                run("fn main() -> int { 1 + 2 * 3 - 4 }", opt),
                Ok("3".to_string())
            );
        }
    }

    /// A trap is reported as Cranelift's code reports it: its class, and where it was.
    #[test]
    fn a_trap_is_reported_where_it_was() {
        if ffi::api().is_err() {
            eprintln!("skipped: no LLVM");
            return;
        }
        let text = "fn at(v: &[int], i: int) -> int { v[i] }
fn main() -> int { let v = [1, 2, 3]; at(&v, 7) }";
        for opt in [Opt::None, Opt::Speed] {
            let trapped = run(text, opt);
            assert!(
                matches!(
                    trapped,
                    Err(Native::Trap(moddil_mir::TrapClass::IndexOutOfBounds, ..))
                ),
                "{trapped:?}"
            );
            assert_eq!(trapped, by_cranelift(text));
        }
    }

    /// An isolated scope's trap unwinds through the frames above it, whose cleanup runs,
    /// and is caught where the scope is: by the table read from the object's unwind
    /// sections. And tasks pass values through a channel.
    #[test]
    fn a_trap_unwinds_through_cleanup_to_its_scope() {
        if ffi::api().is_err() {
            eprintln!("skipped: no LLVM");
            return;
        }
        let text = "fn overflow(x: int) -> int { x * 9223372036854775807 }
fn main() -> (bool, bool, int) {
    let mut cleaned = false;
    let r = try {
        scope(|s| {
            s.spawn(|| {
                defer { cleaned = true; }
                yield_now();
            });
            s.spawn(|| overflow(2));
            0
        }, isolate: true)?
    };
    let (tx, rx) = channel::<int>(1);
    let sum = scope(|s| {
        s.spawn(|| { tx.send(20) ?! \"open\"; tx.send(22) ?! \"open\"; });
        rx.recv().unwrap_or(0) + rx.recv().unwrap_or(0)
    });
    (r.is_err(), cleaned, sum)
}";
        for opt in [Opt::None, Opt::Speed] {
            assert_eq!(run(text, opt), by_cranelift(text));
            assert_eq!(run(text, opt), Ok("(true, true, 42)".to_string()));
        }
    }

    /// A program built ahead of time is two objects: its code, which exports what the
    /// runtime's `main` calls, and the table its code is unwound by.
    #[test]
    fn a_built_program_is_its_object_and_its_frames() {
        if ffi::api().is_err() {
            eprintln!("skipped: no LLVM");
            return;
        }
        let db = moddil_sema::Database::default();
        let file = moddil_ownership::checked(&db, "fn main() -> int { 6 * 7 }");
        let main = moddil_sema::item_tree(&db, file).main_fn().expect("a main");
        let how = moddil_backend::Build {
            release: true,
            ..moddil_backend::Build::default()
        };
        let objects = match build_object(&db, file, main, how) {
            Ok(objects) => objects,
            // The table is not written for every object format yet.
            Err(Native::Unsupported(why)) if cfg!(target_vendor = "apple") => {
                eprintln!("skipped: {why}");
                return;
            }
            Err(why) => panic!("{why:?}"),
        };
        use object::{Object, ObjectSymbol};
        let defined = |bytes: &[u8]| -> Vec<String> {
            let file = object::File::parse(bytes).expect("an object file");
            (file.symbols())
                .filter(|s| !s.is_undefined())
                .filter_map(|s| s.name().ok().map(str::to_string))
                .collect()
        };
        let [program, frames] = &objects[..] else {
            panic!("two objects");
        };
        let program = defined(program);
        for name in [
            "moddil_entry",
            "moddil_drop_result",
            "moddil_exit_code",
            "moddil_sites",
            "moddil_unwind_table",
            "moddil_run_options",
        ] {
            assert!(program.iter().any(|s| s == name), "{name}: {program:?}");
        }
        assert!(defined(frames).iter().any(|s| s == lower::shim::FRAMES));
    }

    /// LLVM loads, and compiles a function to an object for this machine.
    #[test]
    fn a_function_becomes_an_object() {
        let Ok(api) = ffi::api() else {
            eprintln!("skipped: no LLVM");
            return;
        };
        let spec = TargetSpec::host();
        let machine = emit::Machine::new(api, &spec, Opt::Speed).expect("a machine");
        let ir = ir::Ir::new(api, "t");
        machine.describe(&ir);
        let f = ir.function("add_one", ir.fn_type(ir.i64, &[ir.i64]));
        ir.at(ir.block(f));
        ir.ret(Some(ir.add(ir.param(f, 0), ir.i64(1))));
        let object = machine.object(&ir).expect("an object");
        let file = object::File::parse(&*object).expect("an object file");
        use object::{Object, ObjectSymbol};
        assert!(file.symbols().any(|s| s.name() == Ok("add_one")));
    }
}
