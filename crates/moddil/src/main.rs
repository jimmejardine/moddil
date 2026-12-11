//! The `moddil` command: it checks programs, runs them and their tests (compiled to native code,
//! or on the MIR interpreter), builds them into executables, and formats them. See `crates/moddil/README.md`.

mod doc;
mod link;
mod wheel;

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};

use ariadne::{Config, IndexType, Label, Report, ReportKind, Source};
use clap::{Parser, Subcommand};
use moddil_interp::{Stop, Trap, Value};
use moddil_sema::{
    Database, Db, Diagnostic, ItemTree, ModInfo, Program, ProgramFile, Severity, SourceFile,
};
use moddil_syntax::TextRange;

/// Moddil: check and run programs.
#[derive(Parser)]
#[command(name = "moddil", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Reports the errors in a program.
    Check {
        /// A file, or a mod's directory (with a `moddil.toml`).
        file: PathBuf,
    },
    /// Fetches the C sources a mod and its dependencies pin (`[[c]]` parts, `ffi.c.1`) into
    /// the cache, for a machine without network later, or to warm a CI cache.
    Fetch {
        /// A mod's directory (with a `moddil.toml`).
        dir: PathBuf,
    },
    /// Writes `moddil.lock` beside the mod's manifest (`mod.caps.2`): each mod of the program,
    /// its version, a hash of its tree, the capabilities it declares, and its C code with each
    /// part's source and SHA-256.
    Lock {
        /// A mod's directory (with a `moddil.toml`).
        dir: PathBuf,
    },
    /// Lists each mod of the program with its capabilities and C code, and what changed since
    /// `moddil.lock` (`mod.caps.2`): it fails if a mod now uses a capability it did not, or
    /// its C code is new or changed, until `moddil lock` records it.
    Audit {
        /// A mod's directory (with a `moddil.toml`).
        dir: PathBuf,
    },
    /// Records each component's contract in `contracts/<component>.json` beside the mod's
    /// manifest (`dist.contract.1`), once the mod checks but for broken contracts: what makes a
    /// change to a component's operations or their types deliberate.
    Contracts {
        /// A mod's directory (with a `moddil.toml`).
        dir: PathBuf,
    },
    /// Writes a mod's API pages, one Markdown file per module, once it checks: each public
    /// item's declaration (its signature, effects, errors and contracts) and doc comment.
    /// Prints what the compiler writes for a program's items (`toolchain.explain.1`): the impls
    /// its derives expand to, the hidden items of its wrapped functions and tagged literals,
    /// and each wrapped function's body as the wrapper call it is.
    Explain {
        /// A file, or a mod's directory (with a `moddil.toml`).
        file: PathBuf,
        /// Only what this item's attributes and literals expand to: `Point`, `Counter::bump`.
        item: Option<String>,
    },
    Doc {
        /// A file, or a mod's directory (with a `moddil.toml`).
        file: PathBuf,
        /// Where to write them (by default, `target/doc` beside the mod).
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Runs a program's `fn main()`, compiled to native code, and prints its result.
    Run {
        /// A file, or a mod's directory (with a `moddil.toml`).
        file: PathBuf,
        /// Run it on the MIR interpreter instead.
        #[arg(long)]
        interp: bool,
        /// Compile it to WebAssembly instead, and run that in Node (M1, slice W0).
        #[arg(long, conflicts_with = "interp")]
        wasm: bool,
        /// The runtime its tasks run on, if `main` installs none (`task.runtime.1`): `sim`,
        /// the deterministic one (the default, unless the manifest's `[[exe]] runtime` says).
        #[arg(long)]
        runtime: Option<String>,
        /// `one` for a one-thread build: atomics as plain reads and writes, and no checks for
        /// preemption (the default is `many`, unless the manifest's `[[exe]] threads` says).
        #[arg(long)]
        threads: Option<String>,
        /// Run its components as topology `name` of its `topology.toml` says
        /// (`dist.topology.1`): `processes` starts a process for each component and then one for
        /// the rest of the program, telling each the others' addresses.
        #[arg(long)]
        topology: Option<String>,
        /// The program's own arguments, after `--` (`Args`, `os.1`).
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Runs a program's tests (a mod's, not its dependencies'), compiled to native code.
    Test {
        /// A file, or a mod's directory (with a `moddil.toml`).
        file: PathBuf,
        /// Run them on the MIR interpreter instead.
        #[arg(long)]
        interp: bool,
        /// Compile them to WebAssembly instead, and run them in Node (M1, slice W0).
        #[arg(long, conflicts_with = "interp")]
        wasm: bool,
        /// The runtime their tasks run on (`task.runtime.1`): `sim`, the deterministic one.
        #[arg(long)]
        runtime: Option<String>,
        /// `one` to run them as a one-thread build (see `run`).
        #[arg(long)]
        threads: Option<String>,
        /// Run each with this seed: its ready tasks run in the order it picks, and with 0 (the
        /// default), first in, first out. A failure under `--seeds` names its seed for this.
        #[arg(long, default_value_t = 0, conflicts_with = "wasm")]
        seed: u64,
        /// Run each with seeds 1 to `n` too, to find an order of its tasks it fails in.
        #[arg(long, default_value_t = 0, conflicts_with_all = ["wasm", "seed"])]
        seeds: u64,
        /// The hash seed their maps' order comes from (`coll.hash.2`). By default a fresh one
        /// each run, which it prints, so a test that depends on map order fails visibly.
        #[arg(long)]
        hash_seed: Option<u64>,
    },
    /// Compiles a program's `fn main()` ahead of time into an executable.
    Build {
        /// A file, or a mod's directory (with a `moddil.toml`).
        file: PathBuf,
        /// The executable to write (by default, the file's name, here); with `--wasm`, the
        /// glue (`name.mjs`), the other files beside it.
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Build for the web instead: core WebAssembly modules and the JS glue that runs them,
        /// in a browser or in Node (`name.mjs`, `name.wasm`, `moddil-rt.wasm`, `name.html`).
        #[arg(long)]
        wasm: bool,
        /// A release build: linked with `rust-lld` (or `mold`), with line tables split off
        /// into a debug file where the platform has one.
        #[arg(long, conflicts_with = "wasm")]
        release: bool,
        /// Build the mod's `#[export]` functions as a C library instead (`ffi.export.1`): a
        /// shared library and its header, `name.h`, in the directory `-o` names (by default,
        /// here).
        #[arg(long, conflicts_with_all = ["wasm", "release"])]
        lib: bool,
        /// With `--lib`, a static library instead (`name.lib` or `libname.a`): the mod's code,
        /// the runtime and the mods' C code in one archive, and `name.link`, the system
        /// libraries a program's link needs beside it.
        #[arg(long = "static", requires = "lib")]
        static_lib: bool,
        /// Build the mod's `#[export(python)]` functions and structs as a Python extension
        /// module instead (`ffi.python.1`): the module, its stubs and a wheel, in the directory
        /// `-o` names (by default, here).
        #[arg(long, conflicts_with_all = ["wasm", "release", "lib"])]
        wheel: bool,
        /// `one` for a one-thread build (see `run`).
        #[arg(long)]
        threads: Option<String>,
    },
    /// Rewrites Moddil source in canonical format: the files named, and the `.moddil` files in
    /// the directories named (by default, here).
    Fmt {
        /// Files and directories (by default, `.`).
        paths: Vec<PathBuf>,
        /// Rewrite nothing: list the files that are not formatted, and fail if there are any.
        #[arg(long)]
        check: bool,
    },
    /// Runs the language server on standard input and output (LSP): diagnostics, hover, go to
    /// definition, inlay hints and completion, for an editor.
    Lsp,
    /// Runs test `index` natively, for `moddil test`, which runs each in a process of its own.
    #[command(name = "__native-test", hide = true)]
    NativeTest {
        file: PathBuf,
        index: u32,
        #[arg(long, default_value_t = 0)]
        seed: u64,
        #[arg(long)]
        hash_seed: Option<u64>,
        #[arg(long)]
        threads: Option<String>,
        #[arg(long)]
        runtime: Option<String>,
    },
}

/// The exit code for a trap: 70 (`EX_SOFTWARE`), as a built program's (`lifecycle.md`).
const TRAPPED: u8 = 70;

fn main() -> ExitCode {
    let cli = Cli::parse();
    // The MIR interpreter asks allocators for what native code lays elements out in.
    moddil_interp::set_layout(moddil_native::interp_layout);
    if matches!(cli.command, Command::Lsp) {
        return match moddil_lsp::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("moddil lsp: {e}");
                ExitCode::FAILURE
            }
        };
    }
    if let Command::Fmt { paths, check } = &cli.command {
        return moddil_fmt::command::run(paths, *check);
    }
    if let Command::Run {
        file,
        interp,
        wasm,
        runtime,
        threads,
        topology: Some(name),
        args,
    } = &cli.command
    {
        let mut flags: Vec<String> = Vec::new();
        if *interp {
            flags.push("--interp".into());
        }
        if *wasm {
            flags.push("--wasm".into());
        }
        if let Some(r) = runtime {
            flags.extend(["--runtime".into(), r.clone()]);
        }
        if let Some(t) = threads {
            flags.extend(["--threads".into(), t.clone()]);
        }
        return run_topology(file, name, &flags, args);
    }
    let path = match &cli.command {
        Command::Lsp | Command::Fmt { .. } => unreachable!("handled above"),
        Command::Check { file }
        | Command::Fetch { dir: file }
        | Command::Lock { dir: file }
        | Command::Audit { dir: file }
        | Command::Contracts { dir: file }
        | Command::Doc { file, .. }
        | Command::Explain { file, .. }
        | Command::Run { file, .. }
        | Command::Test { file, .. }
        | Command::Build { file, .. }
        | Command::NativeTest { file, .. } => file,
    };
    let project = match moddil_project::load(path) {
        Ok(p) => p,
        Err(problems) => {
            for p in &problems {
                report_problem(p);
            }
            let n = problems.len();
            eprintln!("moddil: {n} error{}", if n == 1 { "" } else { "s" });
            return ExitCode::FAILURE;
        }
    };
    // The program's supply chain (`mod.caps.2`), from its manifests: nothing is checked.
    if let Command::Lock { dir } | Command::Audit { dir } = &cli.command {
        return lock_or_audit(&project, dir, matches!(cli.command, Command::Audit { .. }));
    }
    // Every mod's source, whether or not a program calls its C.
    if matches!(cli.command, Command::Fetch { .. }) {
        let mut n = 0;
        for m in &project.mods {
            for part in m.c.iter().filter(|p| p.pin().is_some()) {
                if let Err(why) = part.fetched() {
                    eprintln!(
                        "moddil: fetching the C source `{}` of {}: {why}",
                        part.name, m.name
                    );
                    return ExitCode::FAILURE;
                }
                n += 1;
            }
        }
        println!("fetched {n} C source{}", if n == 1 { "" } else { "s" });
        return ExitCode::SUCCESS;
    }
    let files: Vec<(String, String)> = project
        .files
        .iter()
        .map(|f| (f.display.clone(), f.text.clone()))
        .collect();
    let db = moddil_interp::database();
    let program = Program::of_project(&db, &project);
    // Recording the contracts is what mends a broken one.
    let recording = matches!(cli.command, Command::Contracts { .. });
    let all = moddil_interp::diagnostics(&db, program);
    let diagnostics: Vec<&Diagnostic> = all
        .iter()
        .filter(|d| !(recording && d.code == moddil_sema::Code::E0709))
        .collect();
    for d in &diagnostics {
        let (name, text) = &files[d.file as usize];
        report(name, text, d);
    }
    if diagnostics.iter().any(|d| d.severity == Severity::Error) {
        let n = diagnostics.len();
        eprintln!("moddil: {n} error{}", if n == 1 { "" } else { "s" });
        return ExitCode::FAILURE;
    }
    let name = path.display().to_string();
    if matches!(cli.command, Command::Check { .. }) {
        return ExitCode::SUCCESS;
    }
    if recording {
        return record_contracts(&db, program, &project);
    }
    if let Command::Explain { item, .. } = &cli.command {
        return explain(&db, program, &files, item.as_deref());
    }
    if let Command::Doc { output, .. } = &cli.command {
        let base = if path.is_dir() {
            path.to_path_buf()
        } else {
            path.parent().map_or_else(PathBuf::new, Path::to_path_buf)
        };
        let out = output
            .clone()
            .unwrap_or_else(|| base.join("target").join("doc"));
        return match doc::write(&project, &out) {
            Ok(written) => {
                for p in written {
                    println!("{}", p.display());
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("moddil: writing the pages into {}: {e}", out.display());
                ExitCode::FAILURE
            }
        };
    }
    // The runtime and the threads (`task.runtime.1`): as asked, or as the manifest says.
    let (runtime, threads) = match &cli.command {
        Command::Run {
            runtime, threads, ..
        }
        | Command::Test {
            runtime, threads, ..
        }
        | Command::NativeTest {
            runtime, threads, ..
        } => (runtime.clone(), threads.clone()),
        Command::Build { threads, .. } => (None, threads.clone()),
        _ => (None, None),
    };
    let root = &project.mods[0];
    let runtime = runtime.or_else(|| root.runtime.clone());
    let threads = match threads.or_else(|| root.threads.clone()).as_deref() {
        None | Some("many") => moddil_native::Threads::Many,
        Some("one") => moddil_native::Threads::One,
        Some(other) => {
            eprintln!("moddil: `--threads` is `one` or `many`, not `{other}`");
            return ExitCode::FAILURE;
        }
    };
    let parallel = match runtime.as_deref() {
        None | Some("sim") => false,
        Some("parallel") => true,
        Some(other) => {
            eprintln!("moddil: there is no runtime `{other}`: it is `sim` or `parallel`");
            return ExitCode::FAILURE;
        }
    };
    let elsewhere = matches!(
        cli.command,
        Command::Run { interp: true, .. }
            | Command::Test { interp: true, .. }
            | Command::Run { wasm: true, .. }
            | Command::Test { wasm: true, .. }
    );
    if parallel && (elsewhere || threads == moddil_native::Threads::One) {
        eprintln!(
            "moddil: the parallel runtime runs native code built for many threads: not on the \
             interpreter, as WebAssembly or with `--threads one`"
        );
        return ExitCode::FAILURE;
    }
    // C functions (`ffi.native.1`) run only in native code and on the MIR interpreter.
    let items = moddil_sema::item_tree(&db, program);
    let wasm = matches!(
        cli.command,
        Command::Run { wasm: true, .. }
            | Command::Test { wasm: true, .. }
            | Command::Build { wasm: true, .. }
    );
    // Only one it reaches stops it: a C function its dependencies declare but it never calls
    // does not.
    if wasm
        && let Some(f) = moddil_mir::reaches_c(&db, program, moddil_syntax::target::Target::WASM)
    {
        eprintln!(
            "moddil: {name} calls C (`{f}`), which runs only in native code and on the MIR \
             interpreter, not as WebAssembly yet"
        );
        return ExitCode::FAILURE;
    }
    // The mods' C code (`ffi.c.1`), built and loaded for the JIT and the interpreter.
    let c = match c_code(&db, program, &project, items) {
        Ok(c) => c,
        Err(why) => {
            eprintln!("moddil: building the C code: {why}");
            return ExitCode::FAILURE;
        }
    };
    if !matches!(cli.command, Command::Build { .. }) {
        for b in &c {
            if let Err(why) = moddil_ffi::load(&b.shared_lib) {
                eprintln!("moddil: {why}");
                return ExitCode::FAILURE;
            }
        }
    }
    match &cli.command {
        Command::Check { .. }
        | Command::Fetch { .. }
        | Command::Lock { .. }
        | Command::Audit { .. }
        | Command::Contracts { .. }
        | Command::Doc { .. } => ExitCode::SUCCESS,
        Command::Run {
            interp: true, args, ..
        } => run(&db, program, &files, &name, args.clone()),
        Command::Run {
            wasm: true, args, ..
        } => run_wasm(&db, program, &files, &name, args),
        Command::Test {
            wasm: true,
            hash_seed,
            ..
        } => test_wasm(&db, program, &files, test_hash_seed(*hash_seed)),
        Command::Run { args, .. } => {
            let options = moddil_native::Options {
                seed: 0,
                threads,
                parallel,
                hash_seed: None,
            };
            run_native(&db, program, &files, &name, args.clone(), options)
        }
        Command::Test {
            interp,
            seed,
            seeds,
            hash_seed,
            ..
        } => {
            let seeds = if *seeds > 0 {
                (0..=*seeds).collect()
            } else {
                vec![*seed]
            };
            let options = moddil_native::Options {
                seed: 0,
                threads,
                parallel,
                hash_seed: Some(test_hash_seed(*hash_seed)),
            };
            test(&db, program, &files, *interp, path, &seeds, options)
        }
        Command::Build {
            output, wasm: true, ..
        } => finish(build_wasm(&db, program, path, output.as_deref())),
        Command::Build {
            output,
            lib: true,
            static_lib,
            ..
        } => finish(build_lib(
            &db,
            program,
            &project,
            output.as_deref(),
            *static_lib,
            &c,
        )),
        Command::Build {
            output,
            wheel: true,
            ..
        } => finish(build_wheel(&db, program, &project, output.as_deref(), &c)),
        Command::Build {
            output, release, ..
        } => finish(build(
            &db,
            program,
            path,
            output.as_deref(),
            *release,
            threads,
            &c,
        )),
        Command::NativeTest {
            index,
            seed,
            hash_seed,
            ..
        } => {
            let options = moddil_native::Options {
                seed: *seed,
                threads,
                parallel,
                hash_seed: *hash_seed,
            };
            native_test(&db, program, &files, *index, options)
        }
        Command::Lsp | Command::Fmt { .. } | Command::Explain { .. } => {
            unreachable!("handled above")
        }
    }
}

/// Each mod's C code (its manifest's `[c]` table, `ffi.c.1`), compiled into a cache in the
/// system's temporary directory. A mod's shared library exports the C functions its own
/// `extern "C"` blocks declare.
fn c_code(
    db: &Database,
    program: Program,
    project: &moddil_project::Project,
    items: &ItemTree,
) -> Result<Vec<moddil_ffi::Built>, String> {
    // Only the mods whose C the program may call: one it never calls is not fetched or built.
    let host = moddil_syntax::target::Target::host();
    let reached: std::collections::HashSet<u32> = moddil_mir::reached_c(db, program, host)
        .into_iter()
        .map(|f| items.mod_of(items.fns[f as usize].module))
        .collect();
    let mut out = Vec::new();
    for (i, m) in project.mods.iter().enumerate() {
        if m.c.is_empty() || !reached.contains(&(i as u32)) {
            continue;
        }
        let exports: Vec<String> = items
            .fns
            .iter()
            .filter(|f| f.foreign && items.mod_of(f.module) == i as u32)
            .map(|f| f.name.clone())
            .collect();
        // Each part fetched, in order: a later one may name an earlier one's files.
        let mut parts = Vec::new();
        for part in
            m.c.iter()
                .filter(|p| p.when.as_ref().is_none_or(|w| w.eval(&host)))
        {
            let part = part.fetched()?;
            parts.push(ffi_part(&part)?);
        }
        let spec = moddil_ffi::CSpec {
            parts,
            shared: true,
        };
        // A file name: `moddil.com/aws-lc` is `moddil_com_aws_lc`.
        let name: String = if m.name.is_empty() {
            "c".to_string()
        } else {
            m.name
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                .collect()
        };
        let name = name.as_str();
        let dir = moddil_project::cache_dir().join("c");
        out.push(moddil_ffi::build(&spec, name, &dir, &exports)?);
    }
    Ok(out)
}

/// A part of a mod's C code, fetched, as `moddil_ffi` builds it.
fn ffi_part(part: &moddil_project::CPart) -> Result<moddil_ffi::Part, String> {
    let kind = match &part.build {
        moddil_project::Build::Sources {
            sources,
            include,
            defines,
        } => moddil_ffi::PartKind::Sources {
            sources: sources.clone(),
            include: include.clone(),
            defines: defines
                .iter()
                .map(|d| match d.split_once('=') {
                    Some((k, v)) => (k.to_string(), Some(v.to_string())),
                    None => (d.clone(), None),
                })
                .collect(),
        },
        moddil_project::Build::CMake {
            dir,
            options,
            targets,
            link,
        } => moddil_ffi::PartKind::CMake(moddil_ffi::CMake {
            dir: dir.clone(),
            options: options.clone(),
            targets: targets.clone(),
            link: link.clone(),
            pinned: part.pin().map(str::to_string),
        }),
        moddil_project::Build::Prebuilt { .. } => {
            moddil_ffi::PartKind::Prebuilt(part.static_libs()?)
        }
    };
    Ok(moddil_ffi::Part {
        name: part.name.clone(),
        kind,
        libs: part.libs.clone(),
    })
}

fn run(
    db: &Database,
    program: Program,
    files: &[(String, String)],
    name: &str,
    argv: Vec<String>,
) -> ExitCode {
    let items = moddil_sema::item_tree(db, program);
    let Some(main) = items.main_fn() else {
        eprintln!("moddil: {name} has no `fn main()`");
        return ExitCode::FAILURE;
    };
    // The root capabilities `main` takes (`main.root.1`): checked, so each is a struct marked
    // `#[root_capability]`, made here with its fields (its handle) zero.
    let roots: Vec<Value> = items.fns[main as usize]
        .params
        .iter()
        .map(|p| match p.ty {
            moddil_sema::Ty::Adt(adt, ..) => Value::Adt {
                adt,
                variant: 0,
                fields: items.adts[adt as usize].variants[0]
                    .fields
                    .iter()
                    .map(|_| Value::Int(0))
                    .collect(),
            },
            _ => unreachable!("a checked `main` takes root capabilities"),
        })
        .collect();
    match moddil_interp::run_main(db, program, main, &roots, argv) {
        Ok(Value::Unit) => ExitCode::SUCCESS,
        // An `ExitCode` (`main.exit.1`): the number it stands for.
        Ok(Value::Adt {
            adt,
            variant,
            fields,
        }) if items.adts[adt as usize].src == moddil_sema::Src::Prelude
            && items.adts[adt as usize].name == "ExitCode" =>
        {
            const CODES: [u8; 16] = [
                0, 64, 65, 66, 67, 68, 69, 70, 71, 72, 73, 74, 75, 76, 77, 78,
            ];
            match (CODES.get(variant as usize), fields.first()) {
                (Some(&c), _) => ExitCode::from(c),
                (None, Some(Value::Int(n))) => ExitCode::from((*n).clamp(0, 255) as u8),
                _ => ExitCode::FAILURE,
            }
        }
        Ok(v) => {
            println!("{}", v.render(items));
            ExitCode::SUCCESS
        }
        Err(Stop::Trap(trap)) => {
            let (name, text) = &files[trap.file as usize];
            report_trap(&mut std::io::stderr(), name, text, items, &trap);
            ExitCode::from(TRAPPED)
        }
        // `main` cannot fail (R3), so no error can escape it.
        Err(Stop::Failed { .. }) => unreachable!("a checked `main` cannot fail"),
    }
}

/// `moddil run`: `main` compiled to native code and run.
fn run_native(
    db: &Database,
    program: Program,
    files: &[(String, String)],
    name: &str,
    argv: Vec<String>,
    options: moddil_native::Options,
) -> ExitCode {
    let items = moddil_sema::item_tree(db, program);
    let Some(main) = items.main_fn() else {
        eprintln!("moddil: {name} has no `fn main()`");
        return ExitCode::FAILURE;
    };
    match moddil_native::run_main_with(db, program, main, argv, options) {
        // An `ExitCode` (`main.exit.1`): the number it stands for.
        Ok((_, Some(code))) => ExitCode::from(code),
        Ok((v, None)) if v == "()" => ExitCode::SUCCESS,
        Ok((v, None)) => {
            println!("{v}");
            ExitCode::SUCCESS
        }
        Err(moddil_native::Native::Trap(class, file, range, parts)) => {
            let (name, text) = &files[file as usize];
            report_native_trap(name, text, class, range, &parts);
            ExitCode::from(TRAPPED)
        }
        // Native code compiles every checked program, so this is the compiler's own failure.
        Err(moddil_native::Native::Unsupported(what)) => {
            eprintln!("moddil: native code cannot compile {what} (a bug in moddil)");
            ExitCode::FAILURE
        }
        Err(moddil_native::Native::Leak(n)) => {
            eprintln!("moddil: native code leaked {n} allocations (a bug in the backend)");
            ExitCode::FAILURE
        }
        Err(moddil_native::Native::Failed(file, range, error, trace, suppressed)) => {
            report_native_error(files, file, range, &error, &trace, &suppressed);
            ExitCode::FAILURE
        }
    }
}

/// `moddil run --wasm`: `main` compiled to WebAssembly and run in Node.
fn run_wasm(
    db: &Database,
    program: Program,
    files: &[(String, String)],
    name: &str,
    argv: &[String],
) -> ExitCode {
    let items = moddil_sema::item_tree(db, program);
    let Some(main) = items.main_fn() else {
        eprintln!("moddil: {name} has no `fn main()`");
        return ExitCode::FAILURE;
    };
    match moddil_wasm::run_main(db, program, main, argv) {
        // An `ExitCode` (`main.exit.1`): the number it stands for.
        Ok((_, Some(code))) => ExitCode::from(code),
        Ok((v, None)) if v == "()" => ExitCode::SUCCESS,
        Ok((v, None)) => {
            println!("{v}");
            ExitCode::SUCCESS
        }
        Err(moddil_wasm::Wasm::Trap(class, file, range, parts)) => {
            let (name, text) = &files[file as usize];
            report_native_trap(name, text, class, range, &parts);
            ExitCode::from(TRAPPED)
        }
        Err(moddil_wasm::Wasm::Failed(file, range, error, trace, suppressed)) => {
            report_native_error(files, file, range, &error, &trace, &suppressed);
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("moddil: {}", wasm_problem(&e));
            ExitCode::FAILURE
        }
    }
}

/// What stopped a WASM run, for a person.
fn wasm_problem(e: &moddil_wasm::Wasm) -> String {
    match e {
        moddil_wasm::Wasm::Unsupported(what) => format!("not compiled to WASM yet: {what}"),
        moddil_wasm::Wasm::NoHost(why) => format!("no Node to run WASM in: {why}"),
        moddil_wasm::Wasm::Crash(how) => format!("the WASM run stopped (a backend bug): {how}"),
        moddil_wasm::Wasm::Leak(n) => {
            format!("the WASM run leaked {n} allocations (a backend bug)")
        }
        moddil_wasm::Wasm::Trap(..) => "a trap".to_string(),
        moddil_wasm::Wasm::Failed(..) => "an error".to_string(),
    }
}

/// The hash seed for a run of tests (`coll.hash.2`): `--hash-seed`'s, or a fresh one. It fits
/// in 52 bits, so the WASM host's numbers hold it exactly.
fn test_hash_seed(given: Option<u64>) -> u64 {
    use std::hash::{BuildHasher, Hasher};
    given.unwrap_or_else(|| {
        let drawn = std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish();
        drawn & ((1 << 52) - 1)
    })
}

/// The line `moddil test` prints before its summary: the hash seed, and how to repeat it.
fn show_hash_seed(seed: u64) {
    println!("hash seed {seed} (`--hash-seed {seed}` gives its maps the same order)");
}

/// `moddil test --wasm`: the mod's tests compiled into one WebAssembly module, run in Node.
fn test_wasm(
    db: &Database,
    program: Program,
    files: &[(String, String)],
    hash_seed: u64,
) -> ExitCode {
    let items = moddil_sema::item_tree(db, program);
    let tests: Vec<u32> = (0..items.tests.len() as u32)
        .filter(|&i| items.mod_of(items.tests[i as usize].module) == 0)
        .collect();
    let runs = match moddil_wasm::run_tests(db, program, &tests, hash_seed) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("moddil: {}", wasm_problem(&e));
            return ExitCode::FAILURE;
        }
    };
    let mut failed = 0;
    for (&i, (observed, result)) in tests.iter().zip(&runs) {
        let t = &items.tests[i as usize];
        let name = &t.name;
        match result {
            Ok(()) => {
                // Its values as on wasm32 (`// => v (on wasm32, w)`).
                let runner = moddil_syntax::Runner {
                    parallel: false,
                    wasm32: true,
                };
                let wrong = wrong_values(files, t, observed, runner);
                if wrong.is_empty() {
                    println!("test \"{name}\" ... ok");
                } else {
                    failed += 1;
                    println!("test \"{name}\" ... failed");
                    report_wrong_values(&mut std::io::stderr(), files, t, &wrong);
                }
            }
            Err(moddil_wasm::Wasm::Trap(class, file, range, parts)) => {
                failed += 1;
                println!("test \"{name}\" ... trapped");
                let (fname, text) = &files[*file as usize];
                report_native_trap(fname, text, *class, *range, parts);
            }
            Err(moddil_wasm::Wasm::Failed(file, range, error, trace, suppressed)) => {
                failed += 1;
                println!("test \"{name}\" ... failed");
                report_native_error(files, *file, *range, error, trace, suppressed);
            }
            Err(e) => {
                failed += 1;
                println!("test \"{name}\" ... {}", wasm_problem(e));
            }
        }
        if let Some(l) = real_caps(t) {
            println!("{l}");
        }
    }
    show_hash_seed(hash_seed);
    println!("{} passed, {failed} failed", tests.len() - failed);
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// `moddil __native-test`: test `index` run natively, in a process of `moddil test`'s. Its first
/// line of output says how it went (`ok`, `trapped`, `failed`, `leaked`, or `unsupported` and
/// why); reports go to standard error.
fn native_test(
    db: &Database,
    program: Program,
    files: &[(String, String)],
    index: u32,
    options: moddil_native::Options,
) -> ExitCode {
    let (observed, result) = moddil_native::run_test_with(db, program, index, options);
    match result {
        Ok(()) => {
            let t = &moddil_sema::item_tree(db, program).tests[index as usize];
            let runner = moddil_syntax::Runner {
                parallel: options.parallel,
                wasm32: false,
            };
            let wrong = wrong_values(files, t, &observed, runner);
            if wrong.is_empty() {
                println!("ok");
            } else {
                println!("failed");
                report_wrong_values(&mut std::io::stderr(), files, t, &wrong);
            }
        }
        Err(moddil_native::Native::Trap(class, file, range, parts)) => {
            println!("trapped");
            let (name, text) = &files[file as usize];
            report_native_trap(name, text, class, range, &parts);
        }
        Err(moddil_native::Native::Unsupported(what)) => println!("unsupported {what}"),
        Err(moddil_native::Native::Leak(n)) => {
            println!("leaked");
            eprintln!("moddil: native code leaked {n} allocations (a bug in the backend)");
        }
        Err(moddil_native::Native::Failed(file, range, error, trace, suppressed)) => {
            println!("failed");
            report_native_error(files, file, range, &error, &trace, &suppressed);
        }
    }
    ExitCode::SUCCESS
}

/// How one test went, and what to print for it: its line, and its reports.
struct TestRun {
    passed: bool,
    line: String,
    err: Vec<u8>,
}

/// The line under a test's result that says which root capabilities it used for real, if it
/// takes any (`test.cap.1`).
fn real_caps(t: &moddil_sema::TestSig) -> Option<String> {
    (!t.caps.is_empty()).then(|| {
        let names: Vec<String> = t.caps.iter().map(|(_, ty, _)| ty.to_string()).collect();
        format!("  real capabilities: {}", names.join(", "))
    })
}

impl TestRun {
    fn new(passed: bool, line: String) -> TestRun {
        TestRun {
            passed,
            line,
            err: Vec::new(),
        }
    }

    /// Prints the test's line and reports, as `moddil test` does.
    fn show(&self) {
        println!("{}", self.line);
        let _ = std::io::stdout().flush();
        let _ = std::io::stderr().write_all(&self.err);
    }
}

/// Runs test `index` natively in a child process (so that a crash in compiled code fails it,
/// not the run).
fn native_child(path: &Path, index: u32, name: &str, options: moddil_native::Options) -> TestRun {
    let threads = match options.threads {
        moddil_native::Threads::One => "one",
        moddil_native::Threads::Many => "many",
    };
    let out = std::env::current_exe().and_then(|exe| {
        std::process::Command::new(exe)
            .arg("__native-test")
            .arg(path)
            .arg(index.to_string())
            .arg(format!("--seed={}", options.seed))
            .arg(format!("--hash-seed={}", options.hash_seed.unwrap_or(0)))
            .arg(format!("--threads={threads}"))
            .arg(format!(
                "--runtime={}",
                if options.parallel { "parallel" } else { "sim" }
            ))
            .output()
    });
    let Ok(out) = out else {
        let line = format!("test \"{name}\" ... could not start a process to run it in");
        return TestRun::new(false, line);
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    let status = stdout.lines().next().unwrap_or("");
    let (passed, line) = match status.split_once(' ').map_or(status, |(s, _)| s) {
        "ok" => return TestRun::new(true, format!("test \"{name}\" ... ok")),
        // Native code compiles every checked program, so this is the compiler's own failure.
        "unsupported" => (
            false,
            format!(
                "test \"{name}\" ... native code cannot compile {} (a bug in moddil)",
                &status["unsupported ".len()..]
            ),
        ),
        "trapped" | "failed" | "leaked" => (false, format!("test \"{name}\" ... {status}")),
        _ => (
            false,
            format!("test \"{name}\" ... crashed (a bug in the native backend)"),
        ),
    };
    TestRun {
        passed,
        line,
        err: out.stderr,
    }
}

/// `f` of each of `0..n`, in that order, worked out on a thread for each core. Each thread
/// starts with a value `start` makes, which `f` is given with each index.
fn in_parallel<S: Send, T: Send>(
    n: usize,
    start: impl Fn() -> S,
    f: impl Fn(&mut S, usize) -> T + Sync,
) -> Vec<T> {
    let next = AtomicUsize::new(0);
    // What each thread borrows.
    let (next, f) = (&next, &f);
    let workers = std::thread::available_parallelism()
        .map_or(1, |p| p.get())
        .min(n);
    let mut done: Vec<(usize, T)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                let mut state = start();
                std::thread::Builder::new()
                    // The main thread's stack, which the interpreter is used to, is smaller.
                    .stack_size(64 << 20)
                    .spawn_scoped(scope, move || {
                        let mut mine = Vec::new();
                        loop {
                            let i = next.fetch_add(1, Ordering::Relaxed);
                            if i >= n {
                                return mine;
                            }
                            mine.push((i, f(&mut state, i)));
                        }
                    })
                    .expect("a thread to run tests on")
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
            .collect()
    });
    done.sort_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, t)| t).collect()
}

/// A build command's outcome as the process's exit code: on failure, its message, printed here
/// for every command.
fn finish(r: Result<(), String>) -> ExitCode {
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("moddil: {why}");
            ExitCode::FAILURE
        }
    }
}

/// Native code built for `name`, or why it could not be.
fn native_object(
    name: &str,
    built: Result<Vec<u8>, moddil_native::Native>,
) -> Result<Vec<u8>, String> {
    match built {
        Ok(o) => Ok(o),
        Err(moddil_native::Native::Unsupported(what)) => {
            Err(format!("`{name}` cannot be built yet: {what}"))
        }
        // Building gives no other failure: anything else is the compiler's own.
        Err(_) => Err(format!("building `{name}` failed (a bug in moddil)")),
    }
}

/// The functions marked `#[export]` of mod `mod_` (`ffi.export.1`), in the order they are
/// declared.
fn exports(items: &ItemTree, mod_: u32) -> Vec<u32> {
    (0..items.fns.len() as u32)
        .filter(|&f| {
            let sig = &items.fns[f as usize];
            sig.export && items.mod_of(sig.module) == mod_
        })
        .collect()
}

/// `moddil build --wasm`: `main` compiled to WebAssembly, written as the files that run it in a
/// browser or in Node.
fn build_wasm(
    db: &Database,
    program: Program,
    path: &Path,
    output: Option<&Path>,
) -> Result<(), String> {
    let name = path.display();
    let items = moddil_sema::item_tree(db, program);
    let main = items
        .main_fn()
        .ok_or_else(|| format!("{name} has no `fn main()`"))?;
    let glue = output.map_or_else(
        || {
            let stem = path
                .file_stem()
                .map_or_else(|| "main".into(), |s| s.to_os_string());
            PathBuf::from(stem).with_extension("mjs")
        },
        Path::to_path_buf,
    );
    let stem = glue
        .file_stem()
        .map_or_else(|| "main".to_string(), |s| s.to_string_lossy().into_owned());
    let dir = glue.parent().unwrap_or(Path::new("")).to_path_buf();
    let p = moddil_wasm::package(db, program, main, &stem)
        .map_err(|what| format!("{name} cannot be built for WASM yet: {what}"))?;
    let files: [(&str, &[u8]); 4] = [
        (&p.glue.0, p.glue.1.as_bytes()),
        (&p.program.0, &p.program.1),
        (&p.runtime.0, p.runtime.1),
        (&p.html.0, p.html.1.as_bytes()),
    ];
    for (file, bytes) in files {
        let at = dir.join(file);
        std::fs::write(&at, bytes).map_err(|e| format!("writing {}: {e}", at.display()))?;
    }
    Ok(())
}

/// `moddil build`: `main` compiled ahead of time, linked into an executable.
fn build(
    db: &Database,
    program: Program,
    path: &Path,
    output: Option<&Path>,
    release: bool,
    threads: moddil_native::Threads,
    c: &[moddil_ffi::Built],
) -> Result<(), String> {
    let name = path.display().to_string();
    let items = moddil_sema::item_tree(db, program);
    let main = items
        .main_fn()
        .ok_or_else(|| format!("{name} has no `fn main()`"))?;
    let built = moddil_native::build_object_with(db, program, main, release, threads);
    let object = native_object(&name, built)?;
    let out = output.map_or_else(
        || {
            let stem = path
                .file_stem()
                .map_or_else(|| "main".into(), |s| s.to_os_string());
            PathBuf::from(stem).with_extension(std::env::consts::EXE_EXTENSION)
        },
        Path::to_path_buf,
    );
    link::link(&object, &out, release, c).map_err(|why| format!("linking {}: {why}", out.display()))
}

/// `moddil build --wheel` (`ffi.python.1`): the root mod's `#[export(python)]` functions and
/// structs as a Python extension module, its stubs and a wheel, in `dir`.
fn build_wheel(
    db: &Database,
    program: Program,
    project: &moddil_project::Project,
    dir: Option<&Path>,
    c: &[moddil_ffi::Built],
) -> Result<(), String> {
    let items = moddil_sema::item_tree(db, program);
    let name = project
        .mods
        .first()
        .map_or("module", |m| m.name.as_str())
        .to_string();
    let bindings = moddil_py::generate(items, &name, 0).map_err(|problems| {
        let mut lines = problems.iter().map(ToString::to_string).collect::<Vec<_>>();
        lines.push(format!("`{name}` cannot be built as a Python module yet"));
        lines.join("\nmoddil: ")
    })?;
    let python = wheel::find_python()?;
    // The program with the shims: a mod of their own, over the user's.
    let shim_mod = project.mods.len() as u32;
    let mut files: Vec<ProgramFile> = program.files(db).clone();
    files.push(ProgramFile {
        source: SourceFile::new(db, "<python shims>".to_string(), bindings.shims.clone()),
        mod_: shim_mod,
        module: Vec::new(),
        exe: false,
    });
    let mut mods: Vec<ModInfo> = program.mods(db).clone();
    mods.push(ModInfo {
        name: "__python".to_string(),
        deps: vec![(name.clone(), 0)],
        stub: false,
        unsafe_ok: true,
        os_ok: false,
        // The shims are the glue C calls: foreign code (`mod.caps.2`).
        ffi_ok: true,
        contracts: Vec::new(),
    });
    let with_shims = Program::new(db, files, mods);
    let diagnostics = moddil_interp::diagnostics(db, with_shims);
    if moddil_interp::has_errors(db, with_shims) {
        let shim_file = with_shims.files(db).len() as u32 - 1;
        for d in &diagnostics {
            if d.file == shim_file {
                report("<python shims>", &bindings.shims, d);
            }
        }
        return Err(format!(
            "the Python shims for `{name}` do not check (a bug in moddil)"
        ));
    }
    let shim_items = moddil_sema::item_tree(db, with_shims);
    let exports = exports(shim_items, shim_mod);
    let object = native_object(
        &name,
        moddil_native::build_library(db, with_shims, &exports),
    )?;
    let dir = dir.map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let build = dir.join("build");
    std::fs::create_dir_all(&build).map_err(|e| format!("creating {}: {e}", build.display()))?;
    let glue_c = build.join(format!("{name}_glue.c"));
    std::fs::write(&glue_c, &bindings.glue)
        .map_err(|e| format!("writing {}: {e}", glue_c.display()))?;
    let spec = moddil_ffi::CSpec {
        parts: vec![moddil_ffi::Part {
            name: "glue".to_string(),
            kind: moddil_ffi::PartKind::Sources {
                sources: vec![glue_c],
                include: vec![python.include.clone()],
                defines: Vec::new(),
            },
            libs: Vec::new(),
        }],
        shared: false,
    };
    let glue = moddil_ffi::build(&spec, &format!("{name}_glue"), &build, &[])
        .map_err(|why| format!("compiling the Python glue: {why}"))?;
    let module_name = if cfg!(windows) {
        format!("{name}.pyd")
    } else {
        format!("{name}.abi3.so")
    };
    let module = dir.join(&module_name);
    link::link_extension(
        &object,
        &module,
        &name,
        &glue.static_libs[0],
        python.lib.as_deref(),
        c,
    )
    .map_err(|why| format!("linking the Python module `{name}`: {why}"))?;
    let pyi = dir.join(format!("{name}.pyi"));
    std::fs::write(&pyi, &bindings.pyi).map_err(|e| format!("writing {}: {e}", pyi.display()))?;
    // The manifest's version (`mod.1`), or 0.1.0.
    let version = project
        .mods
        .first()
        .and_then(|m| m.version.as_deref())
        .unwrap_or("0.1.0");
    let w = wheel::write(&dir, &name, version, &module, &module_name, &bindings.pyi)?;
    eprintln!(
        "moddil: wrote {} (for {}), and {} beside it",
        w.display(),
        python.exe,
        module.display()
    );
    Ok(())
}

/// `moddil build --lib` (`ffi.export.1`): the root mod's `#[export]` functions, as a shared
/// library linked with the runtime (or, `static_lib`, a static library holding it), and their
/// header, in `dir`.
fn build_lib(
    db: &Database,
    program: Program,
    project: &moddil_project::Project,
    dir: Option<&Path>,
    static_lib: bool,
    c: &[moddil_ffi::Built],
) -> Result<(), String> {
    let items = moddil_sema::item_tree(db, program);
    let exports = exports(items, 0);
    let name = project
        .mods
        .first()
        .map_or("lib", |m| m.name.as_str())
        .to_string();
    if exports.is_empty() {
        return Err(format!(
            "`{name}` has no `#[export]` function to build a library of"
        ));
    }
    let object = native_object(&name, moddil_native::build_library(db, program, &exports))?;
    let dir = dir.map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    // The exports, and `moddil_trapped`, which says whether the last call trapped (`ffi.export.3`).
    let symbols: Vec<String> = exports
        .iter()
        .map(|&f| items.fns[f as usize].name.clone())
        .chain(["moddil_trapped".to_string()])
        .collect();
    let header = moddil_native::header(db, program, &exports, &name);
    let h = dir.join(format!("{name}.h"));
    std::fs::write(&h, header).map_err(|e| format!("writing {}: {e}", h.display()))?;
    if static_lib {
        let (lib, args) = link::archive_library(&object, &dir, &name, c)
            .map_err(|why| format!("archiving `{name}`: {why}"))?;
        let line = dir.join(format!("{name}.link"));
        std::fs::write(&line, format!("{}\n", args.join(" ")))
            .map_err(|e| format!("writing {}: {e}", line.display()))?;
        eprintln!(
            "moddil: wrote {}, {} and {} (link a program with it and: {})",
            lib.display(),
            h.display(),
            line.display(),
            args.join(" ")
        );
        return Ok(());
    }
    let lib = link::link_library(&object, &dir, &name, &symbols, c)
        .map_err(|why| format!("linking `{name}`: {why}"))?;
    eprintln!("moddil: wrote {} and {}", lib.display(), h.display());
    Ok(())
}

fn report_native_trap(
    name: &str,
    text: &str,
    class: moddil_mir::TrapClass,
    range: TextRange,
    parts: &[(TextRange, Option<String>)],
) {
    let span = (name, range.to_range());
    let mut report = Report::build(ReportKind::Error, span.clone())
        .with_config(config())
        .with_message(format!("trap: {class}"))
        .with_label(Label::new(span).with_message("here"));
    // A failed `assert` shows the value of each part of its condition.
    if !parts.is_empty() {
        report = report.with_note(parts_note(text, parts));
    }
    let _ = report.finish().eprint((name, Source::from(text)));
}

/// Each part of a failed `assert`'s condition, its source and its value, a line each.
fn parts_note(text: &str, parts: &[(TextRange, Option<String>)]) -> String {
    let width = parts
        .iter()
        .map(|(r, _)| text[r.to_range()].len())
        .max()
        .unwrap_or(0);
    parts
        .iter()
        .map(|(r, v)| {
            let shown = v.as_deref().unwrap_or("not evaluated");
            format!("{:width$} = {shown}", &text[r.to_range()])
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `moddil test`: each test of the mod being built, compiled to native code (each in a process
/// of its own) or, with `--interp`, on the MIR interpreter, as many at once as there are cores.
fn test(
    db: &Database,
    program: Program,
    files: &[(String, String)],
    interp: bool,
    path: &Path,
    seeds: &[u64],
    options: moddil_native::Options,
) -> ExitCode {
    let items = moddil_sema::item_tree(db, program);
    // The tests of the mod being built, not of its dependencies.
    let tests: Vec<u32> = (0..items.tests.len() as u32)
        .filter(|&i| items.mod_of(items.tests[i as usize].module) == 0)
        .collect();
    // Each thread has its own handle to the database, which shares what is already worked out.
    let runs = in_parallel(
        tests.len(),
        || db.clone(),
        |db, k| {
            let i = tests[k];
            // The first seed it fails with, if any (`task.runtime.1`).
            let mut run = None;
            for &seed in seeds {
                let r = if interp {
                    interp_test(db, program, files, i, seed, options.hash_seed.unwrap_or(0))
                } else {
                    let options = moddil_native::Options { seed, ..options };
                    native_child(path, i, &items.tests[i as usize].name, options)
                };
                let passed = r.passed;
                run = Some(r);
                if !passed {
                    if seed != 0 {
                        let r = run.as_mut().expect("a run");
                        r.line
                            .push_str(&format!(" with seed {seed} (`--seed {seed}`)"));
                    }
                    break;
                }
            }
            let mut run = run.expect("a seed");
            if let Some(l) = real_caps(&items.tests[i as usize]) {
                run.line.push('\n');
                run.line.push_str(&l);
            }
            run
        },
    );
    let mut failed = 0;
    for run in runs {
        run.show();
        if !run.passed {
            failed += 1;
        }
    }
    show_hash_seed(options.hash_seed.unwrap_or(0));
    println!("{} passed, {failed} failed", tests.len() - failed);
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Test `index` on the MIR interpreter: whether it passed, and what `moddil test` prints for it.
fn interp_test(
    db: &dyn Db,
    program: Program,
    files: &[(String, String)],
    index: u32,
    seed: u64,
    hash_seed: u64,
) -> TestRun {
    let items = moddil_sema::item_tree(db, program);
    let t = &items.tests[index as usize];
    let mut observed = Vec::new();
    let result = moddil_interp::run_test_hashed(
        db,
        program,
        index,
        seed,
        hash_seed,
        &mut |file, range, value| {
            observed.push((file, range, value.render(items)));
        },
    );
    let mut err = Vec::new();
    let (passed, how) = match result {
        Ok(()) => {
            let wrong = wrong_values(files, t, &observed, moddil_syntax::Runner::default());
            if wrong.is_empty() {
                (true, "ok")
            } else {
                report_wrong_values(&mut err, files, t, &wrong);
                (false, "failed")
            }
        }
        Err(Stop::Trap(trap)) => {
            let (name, text) = &files[trap.file as usize];
            report_trap(&mut err, name, text, items, &trap);
            (false, "trapped")
        }
        Err(Stop::Failed {
            file,
            range,
            error,
            trace,
        }) => {
            report_error(&mut err, files, items, file, range, &error, &trace);
            (false, "failed")
        }
    };
    let line = format!("test \"{}\" ... {how}", t.name);
    TestRun { passed, line, err }
}

/// The `// =>` lines of test `t` (`testing.md`: Examples are tests) whose values were not what
/// they say: each comment's range, and what was wrong. `observed` is what the run showed, each
/// value at the expression it is the value of, as Moddil source.
fn wrong_values(
    files: &[(String, String)],
    t: &moddil_sema::TestSig,
    observed: &[(u32, TextRange, String)],
    runner: moddil_syntax::Runner,
) -> Vec<(TextRange, String)> {
    let file = &files[t.file as usize].1;
    // An example in a doc comment: its expectations are in its source (`test.doc.1`).
    let example = t.doc.then(|| {
        let parse = moddil_syntax::parse(file);
        moddil_syntax::doc_examples(&parse.syntax(), file)
            .into_iter()
            .find(|e| e.range == t.node)
            .map(|e| e.source)
    });
    let text = example.as_ref().and_then(|e| e.as_deref()).unwrap_or(file);
    let mut wrong = Vec::new();
    let mut offset = 0u32;
    for tok in moddil_syntax::lex(text).0 {
        let at = offset;
        offset += tok.len;
        if tok.kind != moddil_syntax::SyntaxKind::LINE_COMMENT
            || at < t.node.start
            || offset > t.node.end
        {
            continue;
        }
        let comment = &text[at as usize..offset as usize];
        let range = TextRange::new(at, offset);
        let expected = match moddil_syntax::expected(comment) {
            None => continue,
            Some(Ok(e)) => e,
            Some(Err(why)) => {
                wrong.push((range, why));
                continue;
            }
        };
        let line = moddil_syntax::line_col(text, at).0;
        let seen: Vec<&String> = observed
            .iter()
            .filter(|(f, r, _)| *f == t.file && moddil_syntax::line_col(text, r.end).0 == line)
            .map(|(_, _, v)| v)
            .collect();
        let value = match expected.wasm32 {
            Some(w) if runner.wasm32 => w,
            _ => expected.value,
        };
        if seen.is_empty() {
            wrong.push((range, format!("expected {value}, but the line never ran")));
        }
        for v in seen {
            if !expected.accepts(v, runner) {
                wrong.push((range, format!("expected {value}, found {v}")));
            }
        }
    }
    wrong
}

/// Reports the `// =>` lines [`wrong_values`] found.
fn report_wrong_values(
    w: &mut dyn Write,
    files: &[(String, String)],
    t: &moddil_sema::TestSig,
    wrong: &[(TextRange, String)],
) {
    let (name, text) = &files[t.file as usize];
    for (range, message) in wrong {
        let span = (name.as_str(), range.to_range());
        let report = Report::build(ReportKind::Error, span.clone())
            .with_config(config())
            .with_message(message)
            .with_label(Label::new(span).with_message("this value"));
        let _ = report
            .finish()
            .write((name.as_str(), Source::from(text.as_str())), &mut *w);
    }
}

/// A problem reading the program (a manifest, a missing file).
/// `moddil contracts`: each component's contract written to `contracts/<component>.json` beside
/// the root mod's manifest, and the path of each file whose text changed printed.
fn record_contracts(db: &dyn Db, program: Program, project: &moddil_project::Project) -> ExitCode {
    let Some(manifest) = &project.mods[0].manifest else {
        eprintln!("moddil: contracts are a mod's: give its directory, with a `moddil.toml`");
        return ExitCode::FAILURE;
    };
    let dir = manifest
        .parent()
        .map_or_else(PathBuf::new, Path::to_path_buf)
        .join("contracts");
    let contracts: Vec<_> = moddil_sema::contracts(db, program)
        .into_iter()
        .filter(|c| c.mod_ == 0)
        .collect();
    if contracts.is_empty() {
        println!("no components with operations: nothing to record");
        return ExitCode::SUCCESS;
    }
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("moddil: creating {}: {e}", dir.display());
        return ExitCode::FAILURE;
    }
    for c in contracts {
        let path = dir.join(format!("{}.json", c.name));
        let old = std::fs::read_to_string(&path)
            .ok()
            .map(|t| t.replace("\r\n", "\n"));
        if old.as_deref() == Some(c.text.as_str()) {
            continue;
        }
        if let Err(e) = std::fs::write(&path, &c.text) {
            eprintln!("moddil: writing {}: {e}", path.display());
            return ExitCode::FAILURE;
        }
        println!("{}", path.display());
    }
    ExitCode::SUCCESS
}

/// `moddil run --topology name` (`dist.topology.1`): `single-process` runs the program as it is;
/// `sim` runs it with `--moddil-sim <seed>`; `processes` starts this command again for each
/// component, with `--moddil-serve <component>` and every component's address as
/// `--moddil-peers`, waits until each listens, then runs the program with the addresses, and
/// stops the components once it ends.
fn run_topology(file: &Path, name: &str, flags: &[String], args: &[String]) -> ExitCode {
    use std::process::Command as Process;
    let dir = if file.is_dir() {
        file
    } else {
        file.parent().unwrap_or(Path::new("."))
    };
    let topology = match moddil_project::topology(dir, name) {
        Ok(t) => t,
        Err(why) => {
            eprintln!("moddil: {why}");
            return ExitCode::FAILURE;
        }
    };
    let me = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("moddil: {e}");
            return ExitCode::FAILURE;
        }
    };
    // Each component's calls' default deadline and retries, to every process
    // (`dist.retry.2`).
    let policy: Vec<String> = if topology.policies.is_empty() {
        Vec::new()
    } else {
        vec!["--moddil-policy".to_string(), topology.policies.join(",")]
    };
    let run = |extra: &[String]| {
        let mut p = Process::new(&me);
        p.arg("run")
            .args(flags)
            .arg(file)
            .arg("--")
            .args(args)
            .args(extra)
            .args(&policy);
        p
    };
    let code = |status: std::process::ExitStatus| {
        ExitCode::from(status.code().map_or(1, |c| u8::try_from(c).unwrap_or(1)))
    };
    match topology.mode.as_str() {
        "single-process" => match run(&[]).status() {
            Ok(s) => code(s),
            Err(e) => {
                eprintln!("moddil: {e}");
                ExitCode::FAILURE
            }
        },
        "processes" => {
            let peers: Vec<String> = topology
                .components
                .iter()
                .map(|(c, at)| format!("{c}={at}"))
                .collect();
            let peers = peers.join(",");
            let mut servers = Vec::new();
            let stop = |servers: &mut Vec<std::process::Child>| {
                for s in servers.iter_mut() {
                    let _ = s.kill();
                    let _ = s.wait();
                }
            };
            for (component, at) in &topology.components {
                let extra = [
                    "--moddil-serve".to_string(),
                    component.clone(),
                    "--moddil-peers".to_string(),
                    peers.clone(),
                ];
                match run(&extra).spawn() {
                    Ok(child) => servers.push(child),
                    Err(e) => {
                        eprintln!("moddil: starting `{component}`: {e}");
                        stop(&mut servers);
                        return ExitCode::FAILURE;
                    }
                }
                // Ready once it accepts a connection.
                let start = std::time::Instant::now();
                while std::net::TcpStream::connect(at.as_str()).is_err() {
                    let ended = servers
                        .last_mut()
                        .and_then(|c| c.try_wait().ok().flatten())
                        .is_some();
                    if ended || start.elapsed() > std::time::Duration::from_secs(300) {
                        eprintln!("moddil: `{component}` is not listening at {at}");
                        stop(&mut servers);
                        return ExitCode::FAILURE;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
            let status = run(&["--moddil-peers".to_string(), peers]).status();
            stop(&mut servers);
            match status {
                Ok(s) => code(s),
                Err(e) => {
                    eprintln!("moddil: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        _ => match run(&["--moddil-sim".to_string(), topology.seed]).status() {
            Ok(s) => code(s),
            Err(e) => {
                eprintln!("moddil: {e}");
                ExitCode::FAILURE
            }
        },
    }
}

fn report_problem(p: &moddil_project::Problem) {
    let name = p.display.as_str();
    if p.text.is_empty() {
        eprintln!("[{}] Error: {name}: {}", p.code, p.message);
        return;
    }
    let span = (name, p.range.clone());
    let r = Report::build(ReportKind::Error, span.clone())
        .with_config(config())
        .with_code(p.code)
        .with_message(&p.message)
        .with_label(Label::new(span).with_message("here"));
    let _ = r.finish().eprint((name, Source::from(p.text.as_str())));
}

fn config() -> Config {
    Config::default()
        .with_index_type(IndexType::Byte)
        .with_color(std::io::stderr().is_terminal())
}

/// `moddil explain`: each piece of the expansion of the program's files (or of `item`'s), under
/// a comment saying what it comes from, in the formatter's layout.
fn explain(
    db: &dyn Db,
    program: Program,
    files: &[(String, String)],
    item: Option<&str>,
) -> ExitCode {
    let pieces: Vec<moddil_sema::Explained> = moddil_sema::explain(db, program)
        .into_iter()
        .filter(|e| item.is_none_or(|i| e.item == i))
        .collect();
    if pieces.is_empty() {
        match item {
            Some(i) => eprintln!("moddil: nothing is written for `{i}`"),
            None => eprintln!("moddil: nothing is written for this program's items"),
        }
        return ExitCode::FAILURE;
    }
    let mut last = None;
    for e in &pieces {
        let (name, text) = &files[e.file as usize];
        // What it comes from, once for the pieces of each attribute or literal.
        if last != Some((e.file, e.origin)) {
            let line = moddil_syntax::line_col(text, e.origin.start).0 + 1;
            let from = text
                .get(e.origin.start as usize..e.origin.end as usize)
                .unwrap_or_default();
            let from: String = from.split_whitespace().collect::<Vec<_>>().join(" ");
            println!("// {}: {from} ({name}:{line})", e.item);
            last = Some((e.file, e.origin));
        }
        match moddil_fmt::format(&e.text) {
            Ok(t) => print!("{t}"),
            Err(_) => println!("{}", e.text),
        }
        if let Some(t) = &e.template {
            println!("// its members: the template of `{t}` (`#[derive_by({t})]`), for this type");
        }
        println!();
    }
    ExitCode::SUCCESS
}

fn report(name: &str, text: &str, d: &Diagnostic) {
    let kind = match d.severity {
        Severity::Error => ReportKind::Error,
        Severity::Warning => ReportKind::Warning,
    };
    let span = (name, d.range.to_range());
    let mut r = Report::build(kind, span.clone())
        .with_config(config())
        .with_code(d.code)
        .with_message(&d.message)
        .with_label(Label::new(span).with_message(d.code.description()));
    for (range, message) in &d.labels {
        r = r.with_label(Label::new((name, range.to_range())).with_message(message));
    }
    // Writing to stderr can only fail if stderr is gone, and then there is nobody to tell.
    let _ = r.finish().eprint((name, Source::from(text)));
}

/// An error's trace (`err.trace.1`), a line a step: where it was raised, then each `?` that
/// passed it on, with the note written after it.
fn trace_lines(files: &[(String, String)], trace: &[moddil_native::TraceStep]) -> Vec<String> {
    trace
        .iter()
        .enumerate()
        .map(|(i, (file, range, note))| {
            let (name, text) = files
                .get(*file as usize)
                .map_or(("", ""), |(n, t)| (n.as_str(), t.as_str()));
            let (line, col) = moddil_syntax::line_col(text, range.start);
            let what = if i == 0 { "raised at" } else { "passed on at" };
            match note {
                Some(n) => format!("{what} {name}:{line}:{col}, while {n}"),
                None => format!("{what} {name}:{line}:{col}"),
            }
        })
        .collect()
}

/// An error that left a natively run test or `main`, as [`report_error`] reports one.
fn report_native_error(
    files: &[(String, String)],
    file: u32,
    range: TextRange,
    error: &str,
    trace: &[moddil_native::TraceStep],
    suppressed: &[String],
) {
    let (name, text) = &files[file as usize];
    let span = (name.as_str(), range.to_range());
    let mut report = Report::build(ReportKind::Error, span.clone())
        .with_config(config())
        .with_message(format!("error: {error}"))
        .with_label(Label::new(span).with_message("the error leaves the test here"));
    for line in trace_lines(files, trace) {
        report = report.with_note(line);
    }
    for s in suppressed {
        report = report.with_note(format!("suppressed: {s}"));
    }
    let _ = report.finish().eprint((name.as_str(), Source::from(text)));
}

/// An error that escaped a test: where it left the test, the error, and its trace.
fn report_error(
    w: &mut dyn Write,
    files: &[(String, String)],
    items: &ItemTree,
    file: u32,
    range: TextRange,
    error: &Value,
    trace: &moddil_interp::ErrorTrace,
) {
    let (name, text) = &files[file as usize];
    let span = (name.as_str(), range.to_range());
    let mut report = Report::build(ReportKind::Error, span.clone())
        .with_config(config())
        .with_message(format!("error: {}", error.render(items)))
        .with_label(Label::new(span).with_message("the error leaves the test here"));
    let steps: Vec<moddil_native::TraceStep> = trace
        .steps
        .iter()
        .map(|s| (s.file, s.range, s.note.clone()))
        .collect();
    for line in trace_lines(files, &steps) {
        report = report.with_note(line);
    }
    for s in &trace.suppressed {
        report = report.with_note(format!("suppressed: {s}"));
    }
    let _ = report
        .finish()
        .write((name.as_str(), Source::from(text)), w);
}

fn report_trap(w: &mut dyn Write, name: &str, text: &str, items: &ItemTree, trap: &Trap) {
    let span = (name, trap.range.to_range());
    let message = match &trap.reason {
        Some(r) => format!("trap: {}: {r}", trap.class),
        None => format!("trap: {}", trap.class),
    };
    let mut report = Report::build(ReportKind::Error, span.clone())
        .with_config(config())
        .with_message(message)
        .with_label(Label::new(span).with_message("here"));
    // A failed `assert` shows the value of each part of its condition.
    if !trap.parts.is_empty() {
        let width = trap
            .parts
            .iter()
            .map(|(r, _)| text[r.to_range()].len())
            .max()
            .unwrap_or(0);
        let lines: Vec<String> = trap
            .parts
            .iter()
            .map(|(r, v)| {
                let shown = v
                    .as_ref()
                    .map_or_else(|| "not evaluated".to_string(), |v| v.render(items));
                format!("{:width$} = {shown}", &text[r.to_range()])
            })
            .collect();
        report = report.with_note(lines.join(
            "
",
        ));
    }
    let _ = report.finish().write((name, Source::from(text)), w);
}

/// `moddil lock` and `moddil audit` (`mod.caps.2`): writes the lockfile of the program whose
/// root mod is in `dir`, or lists its mods' capabilities and C code and what changed since the
/// lockfile, failing if a capability or C code did.
fn lock_or_audit(project: &moddil_project::Project, dir: &Path, audit: bool) -> ExitCode {
    use moddil_project::audit;
    let base = if dir.is_dir() {
        dir.to_path_buf()
    } else {
        dir.parent().map_or_else(PathBuf::new, Path::to_path_buf)
    };
    let lockfile = base.join(audit::LOCKFILE);
    let now = audit::locked(project);
    if !audit {
        return match std::fs::write(&lockfile, audit::lock_text(&now)) {
            Ok(()) => {
                println!("wrote {} ({} mods)", lockfile.display(), now.len());
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("moddil: writing {}: {e}", lockfile.display());
                ExitCode::FAILURE
            }
        };
    }
    for m in &now {
        let version = m
            .version
            .as_deref()
            .map_or(String::new(), |v| format!(" {v}"));
        let caps = if m.capabilities.is_empty() {
            "no capabilities".to_string()
        } else {
            m.capabilities.join(", ")
        };
        // Foreign and unsafe code is what an audit looks at first.
        let risk = if m.capabilities.iter().any(|c| c == "ffi" || c == "unsafe") {
            "  (foreign or unsafe code: review it)"
        } else {
            ""
        };
        println!("{}{version}: {caps}{risk}", m.name);
        for c in &m.c {
            println!("  C `{}`: {} ({})", c.name, c.source, c.sha256);
        }
    }
    let before = match std::fs::read_to_string(&lockfile) {
        Ok(text) => match audit::parse_lock(&text) {
            Ok(b) => b,
            Err(why) => {
                eprintln!("moddil: {} is not a lockfile: {why}", lockfile.display());
                return ExitCode::FAILURE;
            }
        },
        Err(_) => {
            println!("no {}: `moddil lock` writes one", audit::LOCKFILE);
            return ExitCode::SUCCESS;
        }
    };
    let changes = audit::changes(&before, &now);
    if changes.is_empty() {
        println!("as {} records", audit::LOCKFILE);
        return ExitCode::SUCCESS;
    }
    println!("since {}:", audit::LOCKFILE);
    for (line, flagged) in &changes {
        println!("  {}{line}", if *flagged { "! " } else { "" });
    }
    let flagged = changes.iter().filter(|(_, f)| *f).count();
    if flagged == 0 {
        return ExitCode::SUCCESS;
    }
    eprintln!(
        "moddil: {flagged} change{} to capabilities or C code to review: `moddil lock` records them",
        if flagged == 1 { "" } else { "s" }
    );
    ExitCode::FAILURE
}
