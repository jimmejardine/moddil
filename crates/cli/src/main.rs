#![doc = include_str!("../README.md")]

mod build;
mod cache;
mod cache_process;
mod contracts;
mod doc;
mod explain;
mod link;
mod lock;
mod perf;
mod program;
mod report;
mod run;
mod test;
mod topology;
mod wheel;

use moddil_cast::Low;
use moddil_sema::TestId;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use moddil_backend::{Backend, Options, TargetSpec, Threads};

use moddil_syntax::Runner;

use program::Checked;

/// Moddil: check and run programs.
#[derive(Parser)]
#[command(name = "moddil", version, about)]
struct Cli {
    /// The configuration of the mod to check, run or build, one its manifest declares
    /// (`[configurations.<name>]`): its `[config]` values as they are if none is named.
    #[arg(long, global = true)]
    configuration: Option<String>,
    /// Show, on standard error, how long reading and checking the program took, and which
    /// mods were checked and which were found in the cache of checked mods.
    #[arg(long, global = true)]
    timings: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Perf {
    /// Lists the overflow, bounds and other checks left in each function of the mod that its
    /// `main` and its tests reach, once those the function's own conditions prove are
    /// removed: where each is, and why it was left.
    Checks {
        /// A file, or a mod's directory (with a `moddil.toml`).
        file: PathBuf,
        /// Only this function's: `total`, `Counter::bump`.
        function: Option<String>,
    },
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
    /// Lists the log's interned events of a program's mods (`obs.log.3`), a line each: the
    /// event's number, its level, the mod that logs it, and its text with `{}` where each hole
    /// is; `out` after one its mod's `LOG_LEVEL` compiles out (`obs.log.4`). What a number a
    /// logger wrote stands for.
    Events {
        /// A file, or a mod's directory (with a `moddil.toml`).
        file: PathBuf,
    },
    /// Prints what the compiler writes for a program's items (`toolchain.explain.1`): the impls
    /// its derives expand to, the hidden items of its wrapped functions and tagged literals,
    /// and each wrapped function's body as the wrapper call it is.
    Explain {
        /// A file, or a mod's directory (with a `moddil.toml`).
        file: PathBuf,
        /// Only what this item's attributes and literals expand to: `Point`, `Counter::bump`.
        item: Option<String>,
    },
    /// Reports what a program's compiled code still pays for.
    Perf {
        #[command(subcommand)]
        what: Perf,
    },
    /// Writes a mod's API pages, one Markdown file per module, once it checks: each public
    /// item's declaration (its signature, effects, errors and contracts) and doc comment.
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
        #[command(flatten)]
        on: On,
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
        #[command(flatten)]
        on: On,
        /// Run each with this seed: its ready tasks run in the order it picks, and with 0 (the
        /// default), first in, first out. A failure under `--seeds` names its seed for this.
        #[arg(long, default_value_t = 0)]
        seed: u64,
        /// Run each with seeds 1 to `n` too, to find an order of its tasks it fails in.
        #[arg(long, default_value_t = 0, conflicts_with = "seed")]
        seeds: u64,
        /// The hash seed their maps' order comes from (`coll.hash.2`). By default a fresh one
        /// each run, which it prints, so a test that depends on map order fails visibly.
        #[arg(long)]
        hash_seed: Option<u64>,
        /// How many values each property is to hold for (`test.property.5`): 100 by default.
        #[arg(long, value_parser = clap::value_parser!(i64).range(1..))]
        cases: Option<i64>,
        /// How long each test may run, under each seed: `30s`, `500ms`, `2m` (a bare number is
        /// seconds). One that runs longer is stopped and reported as timed out, and the rest
        /// still run. None by default.
        #[arg(long, value_parser = test::parse_timeout)]
        timeout: Option<std::time::Duration>,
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
        /// With `--release`, what generates the code: `llvm` (the default, which needs an
        /// LLVM 22 installed) or `cranelift`. A build LLVM cannot make fails; it is never
        /// Cranelift's unless this asks.
        #[arg(long, requires = "release", value_parser = backend_named)]
        backend: Option<Backend>,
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
        /// What to build for: `os-arch`, which is this machine's (`linux-x86_64`,
        /// `windows-x86_64`, `macos-aarch64`), for its baseline processor (x86-64-v2; ARMv8.0, or
        /// an Apple M1 on macOS), so the program runs on every machine of that kind. `+native`
        /// after it, or `native` alone, builds for this machine's own processor instead: every
        /// feature it has, and maybe not for an older one. By default, this machine's baseline.
        #[arg(long, conflicts_with = "wasm", value_parser = TargetSpec::parse)]
        target: Option<TargetSpec>,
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
    /// What is kept between commands. `start` starts the compiler's cache process, a process that
    /// keeps the programs it checked, which `moddil check` asks while it runs; `stop` ends
    /// it, and it ends by itself after 30 minutes without a command. None runs unless
    /// started here.
    Cache {
        #[command(subcommand)]
        what: cache_process::What,
    },
    /// Runs the language server on standard input and output (LSP): diagnostics, hover, go to
    /// definition, inlay hints and completion, for an editor.
    Lsp,
    /// Runs tests natively, for `moddil test`, which runs them in a process of their own
    /// (`test/child.rs`).
    #[command(name = "__native-tests", hide = true)]
    NativeTests {
        file: PathBuf,
        /// The tests, by index.
        indices: Vec<TestId>,
        /// The seeds each runs under, until it fails with one.
        #[arg(long, value_delimiter = ',')]
        seeds: Vec<u64>,
        #[arg(long)]
        hash_seed: u64,
        #[arg(long, default_value_t = 0)]
        cases: i64,
        #[arg(long)]
        threads: Option<String>,
        #[arg(long)]
        runtime: Option<String>,
    },
}

/// What a program or its tests run on.
#[derive(Args)]
struct On {
    /// On the MIR interpreter, not as native code.
    #[arg(long)]
    interp: bool,
    /// As WebAssembly, in Node, not as native code.
    #[arg(long, conflicts_with = "interp")]
    wasm: bool,
    /// The runtime tasks run on (`task.runtime.1`), if `main` installs none: `sim`, the
    /// deterministic one (the default, unless the manifest's `[[exe]] runtime` says), or
    /// `parallel`.
    #[arg(long)]
    runtime: Option<String>,
    /// `one` for a one-thread build: atomics as plain reads and writes, and no checks for
    /// preemption (the default is `many`, unless the manifest's `[[exe]] threads` says).
    #[arg(long)]
    threads: Option<String>,
}

impl On {
    /// The runner these flags choose for `checked`, whose manifest says what they do not,
    /// and how native code runs on it.
    fn runner(&self, checked: &Checked) -> Result<(Runner, Options), String> {
        let options = options(self.runtime.clone(), self.threads.clone(), checked)?;
        if options.parallel && (self.interp || self.wasm || options.threads == Threads::One) {
            return Err(
                "the parallel runtime runs native code built for many threads: not on the \
                 interpreter, as WebAssembly or with `--threads one`"
                    .to_string(),
            );
        }
        let runner = match (self.interp, self.wasm) {
            (true, _) => Runner::Interp,
            (_, true) => Runner::Wasm,
            _ => options.runner(),
        };
        Ok((runner, options))
    }

    /// The flags, as a command line gives them.
    fn flags(&self) -> Vec<String> {
        let mut flags = Vec::new();
        if self.interp {
            flags.push("--interp".to_string());
        }
        if self.wasm {
            flags.push("--wasm".to_string());
        }
        if let Some(r) = &self.runtime {
            flags.extend(["--runtime".to_string(), r.clone()]);
        }
        if let Some(t) = &self.threads {
            flags.extend(["--threads".to_string(), t.clone()]);
        }
        flags
    }
}

/// The code generator `--backend` names.
fn backend_named(name: &str) -> Result<Backend, String> {
    Backend::named(name).ok_or_else(|| "a backend is `llvm` or `cranelift`".to_string())
}

/// How native code runs (`task.runtime.1`): the runtime and the threads as asked, or as the
/// root mod's manifest says.
fn options(
    runtime: Option<String>,
    threads: Option<String>,
    checked: &Checked,
) -> Result<Options, String> {
    let root = &checked.project.mods[0];
    let threads = match threads.or_else(|| root.threads.clone()).as_deref() {
        None | Some("many") => Threads::Many,
        Some("one") => Threads::One,
        Some(other) => return Err(format!("`--threads` is `one` or `many`, not `{other}`")),
    };
    let parallel = match runtime.or_else(|| root.runtime.clone()).as_deref() {
        None | Some("sim") => false,
        Some("parallel") => true,
        Some(other) => {
            return Err(format!(
                "there is no runtime `{other}`: it is `sim` or `parallel`"
            ));
        }
    };
    Ok(Options {
        seed: 0,
        threads,
        parallel,
        workers: root.cores,
        hash_seed: None,
        settings: &[],
    })
}

/// The stack the compiler runs on. Each pass follows a program's nesting by calling itself,
/// and a process's first thread has a megabyte on Windows: three hundred `else if`s, or
/// eighty loops each in the last, overflowed it.
const STACK: usize = 256 << 20;

fn main() -> ExitCode {
    let run = std::thread::Builder::new()
        .name("main".into())
        .stack_size(STACK)
        .spawn(run)
        .expect("a thread to run on");
    match run.join() {
        Ok(code) => code,
        // Rust has printed the panic's message and where it was. It is never the program's
        // fault: say so, with what a report of it needs.
        Err(_) => {
            let command: Vec<String> = std::env::args().skip(1).collect();
            eprintln!(
                "moddil: this is a bug in moddil, not in your program. Please report it, with \
                 the message above and:\n  moddil {} ({} {})\n  moddil {}",
                env!("CARGO_PKG_VERSION"),
                std::env::consts::OS,
                std::env::consts::ARCH,
                command.join(" "),
            );
            ExitCode::from(BUG)
        }
    }
}

/// The exit code after a panic of `moddil`'s own: Rust's, which no command gives otherwise (a
/// refused program is 1, a trap of the program's 70).
const BUG: u8 = 101;

fn run() -> ExitCode {
    // For the test of what a panic of our own looks like.
    assert!(
        !moddil_env::TEST_PANIC.is_set(),
        "asked to panic, by MODDIL_TEST_PANIC"
    );
    let cli = Cli::parse();
    let _ = program::CONFIGURATION.set(cli.configuration);
    let _ = program::TIMINGS.set(cli.timings);
    match command(cli.command) {
        Ok(code) => code,
        Err(why) => {
            eprintln!("moddil: {why}");
            ExitCode::FAILURE
        }
    }
}

/// Runs `command`: the process's exit code, or why it failed.
fn command(command: Command) -> Result<ExitCode, String> {
    match command {
        Command::Lsp => moddil_lsp::run()
            .map(|()| ExitCode::SUCCESS)
            .map_err(|e| format!("the language server: {e}")),
        Command::Fmt { paths, check } => Ok(moddil_fmt::command::run(&paths, check)),
        // The program's supply chain (`mod.caps.2`), from its manifests: nothing is checked.
        Command::Lock { dir } => lock::run(&program::load(&dir)?, &dir, false),
        Command::Audit { dir } => lock::run(&program::load(&dir)?, &dir, true),
        Command::Fetch { dir } => build::fetch(&program::load(&dir)?),
        Command::Cache { what } => cache_process::command(&what),
        Command::Check { file } => match cache_process::check(&file) {
            Some(done) => done,
            None => Checked::new(&file).map(|_| ExitCode::SUCCESS),
        },
        // Recording the contracts is what mends a broken one.
        Command::Contracts { dir } => contracts::record(&Checked::but_for(&dir, |d| {
            d.code == moddil_sema::Code::E0709
        })?),
        Command::Events { file } => {
            let checked = Checked::new(&file)?;
            for e in moddil_mir::events::of(&checked.db, checked.program) {
                let level = moddil_mir::events::LEVELS[e.level.low::<usize>()];
                let out = if e.out { " out" } else { "" };
                println!("{:016x} {level} {} {:?}{out}", e.id, e.mod_name, e.template);
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Explain { file, item } => explain::run(&Checked::new(&file)?, item.as_deref()),
        Command::Perf {
            what: Perf::Checks { file, function },
        } => perf::checks(&Checked::new(&file)?, function.as_deref()),
        Command::Doc { file, output } => doc::run(&Checked::new(&file)?, &file, output.as_deref()),
        Command::Run {
            file,
            on,
            topology: Some(name),
            args,
        } => topology::run(&file, &name, &on.flags(), &args),
        Command::Run { file, on, args, .. } => {
            let checked = Checked::asking(&file, on.wasm)?;
            let (runner, options) = on.runner(&checked)?;
            let checked = checked.retarget(runner.target());
            build::load_c(&checked, runner)?;
            run::run(&checked, (runner, options), args)
        }
        Command::Test {
            file,
            on,
            seed,
            seeds,
            hash_seed,
            cases,
            timeout,
        } => {
            let checked = Checked::asking(&file, on.wasm)?;
            let (runner, options) = on.runner(&checked)?;
            let checked = checked.retarget(runner.target());
            build::load_c(&checked, runner)?;
            let seeds: Vec<u64> = if seeds > 0 {
                (0..=seeds).collect()
            } else {
                vec![seed]
            };
            test::test(
                &checked,
                &file,
                (runner, options),
                &seeds,
                test::hash_seed(hash_seed),
                cases.unwrap_or(0),
                timeout,
            )
        }
        Command::Build {
            file,
            output,
            wasm,
            release,
            backend,
            lib,
            static_lib,
            wheel,
            threads,
            target,
        } => {
            let target = target.unwrap_or_else(TargetSpec::host);
            // Before anything is compiled for it: only this machine's is here.
            target.host_only("the runtime library")?;
            let checked = Checked::asking(&file, wasm)?;
            // The manifest's `runtime` and `cores` too: what the executable runs on.
            let options = options(None, threads, &checked)?;
            if options.parallel && options.threads == Threads::One && !wasm {
                return Err(
                    "the parallel runtime runs native code built for many threads: not with                      `--threads one`"
                        .to_string(),
                );
            }
            let output = output.as_deref();
            if wasm {
                checked.runs_as_wasm()?;
                let checked = checked.retarget(moddil_syntax::target::Target::WASM);
                build::wasm(&checked, &file, output)?;
            } else {
                // What compile-time code finds of `target.debug` is this build's too.
                let checked = checked.retarget(match release {
                    true => target.target.release(),
                    false => target.target,
                });
                let c = build::c_code(&checked, &target)?;
                if lib {
                    build::library(&checked, output, static_lib, &c, &target)?;
                } else if wheel {
                    build::wheel(&checked, output, &c, &target)?;
                } else {
                    let how = build::How {
                        release,
                        backend,
                        options: &options,
                        target: &target,
                    };
                    build::executable(&checked, &file, output, &how, &c)?;
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::NativeTests {
            file,
            indices,
            seeds,
            hash_seed,
            cases,
            threads,
            runtime,
        } => {
            let checked = Checked::new(&file)?;
            let options = Options {
                hash_seed: Some(hash_seed),
                settings: test::settings(&checked, &file, cases),
                ..options(runtime, threads, &checked)?
            };
            build::load_c(&checked, options.runner())?;
            Ok(test::serve(&checked, &indices, &seeds, options))
        }
    }
}
