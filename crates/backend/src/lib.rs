#![doc = include_str!("../README.md")]

mod asserted;
pub mod c_code;
mod host;
mod image;
pub mod parts;
mod report;
mod run;
pub mod show;

use moddil_mir::{CompileError, TrapClass};
use moddil_sema::FileId;
use moddil_syntax::{Runner, TextRange};

pub use asserted::Asserted;
pub use image::Image;
pub use moddil_layout::{TargetSpec, target};
pub use moddil_lower::Threads;
pub use report::{reported, show_error, trace_steps};
pub use run::Loaded;

/// What generates this machine's code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    /// A debug build's, and what `moddil run` and `moddil test` run.
    Cranelift,
    /// A release build's.
    Llvm,
}

impl Backend {
    /// Its name, as `moddil build --backend` takes it.
    pub const fn name(self) -> &'static str {
        match self {
            Backend::Cranelift => "cranelift",
            Backend::Llvm => "llvm",
        }
    }

    /// The one named `name`.
    pub fn named(name: &str) -> Option<Backend> {
        [Backend::Cranelift, Backend::Llvm]
            .into_iter()
            .find(|b| b.name() == name)
    }
}

/// Why a run did not give a result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Native {
    /// Something the program reaches is not compiled natively yet: what.
    Unsupported(CompileError),
    /// A check failed: its class, where (the file, by index, and its source), and, for a failed
    /// `assert`, each part of its condition with its value if it was evaluated; and, for a
    /// deadlock, what each task waits for. Last, the reason the trap is written with.
    Trap(
        TrapClass,
        FileId,
        TextRange,
        Vec<(TextRange, Option<String>)>,
        Option<String>,
        Option<String>,
    ),
    /// A run that returned left this many allocations unfreed: a bug in the backend's drops.
    Leak(i64),
    /// An error left the run: where it was raised (the file and its source), the error as
    /// Moddil source, its trace (`err.trace.1`), and the types of the errors suppressed with it
    /// (`err.suppressed.1`).
    Failed(FileId, TextRange, String, Vec<TraceStep>, Vec<String>),
}

/// An observed `// =>` value: the file, the expression and its value as Moddil source.
pub type Observed = (FileId, TextRange, String);

/// A step of an error's trace (`err.trace.1`): the file, the `fail` or `?`, and the note written
/// after the `?`.
pub type TraceStep = (FileId, TextRange, Option<String>);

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

impl Options {
    /// As `runner` runs a program.
    pub fn of(runner: Runner) -> Options {
        Options {
            threads: match runner {
                Runner::OneThread => Threads::One,
                _ => Threads::Many,
            },
            parallel: runner == Runner::Parallel,
            ..Options::default()
        }
    }

    /// Which way of running Cranelift's code they are.
    pub fn runner(&self) -> Runner {
        match (self.parallel, self.threads) {
            (true, _) => Runner::Parallel,
            (_, Threads::One) => Runner::OneThread,
            _ => Runner::Native,
        }
    }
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

/// The objects of a build whose code is a mod's an object (`build_parts`).
pub struct BuiltParts {
    /// The objects to link: a part's each, and last the program's tables.
    pub objects: Vec<Vec<u8>>,
    /// Whether all were read from the cache.
    pub kept: bool,
    /// What each part was, unless the program was found whole.
    pub parts: Vec<CodePart>,
}
