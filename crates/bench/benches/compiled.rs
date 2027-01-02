//! The compiled code's benchmarks (P118): the kernels of `benches/compiled/`, each compiled and
//! run by every backend, with what an operation costs and what compiling the kernel took (a
//! test's name ends with its count of operations): the least of its runs, which is what the
//! code costs when nothing else has the machine, and how far above it the runs' median was,
//! which is how busy the machine was. Every run's value is compared with the
//! kernel's `// =>` line, on every backend: a backend that gives another value fails the run.
//! `ci.py bench` prints the table and fails a kernel past its ceiling in
//! `benches/compiled/budgets.toml`.
//!
//! `cargo bench -p moddil-bench --bench compiled [filter] [--csv=PATH] [--backends=a,b]
//! [--against=NAME] [--checks]`
//!
//! - `--csv=PATH` writes the table to `PATH` too:
//!   `benchmark,backend,ns_per_op,median,most,compile_ms`.
//! - `--backends=a,b` runs only the backends named.
//! - `--against=NAME` is the backend the others' costs are shown as ratios of: by default the
//!   first.
//! - `--checks` runs nothing: it shows, for each kernel, how many checks of the code it reaches
//!   their own conditions proved, which every backend's code is without, and how many are left.
//!
//! A backend is an entry of [`BACKENDS`]: its column, its ratio to the baseline and its rows of
//! the CSV follow from that.

use std::time::{Duration, Instant};

use moddil_backend::Observed;
use moddil_bench::{Args, Benchmark, Suite};

/// A kernel a backend has made ready to run.
trait Kernel {
    /// Runs it once: the values of its `// =>` lines.
    fn run(&self) -> Result<Vec<Observed>, String>;
}

/// What makes a kernel ready: `Err` is the backend's refusal.
type Compile = for<'a> fn(&'a Suite, &Benchmark) -> Result<Box<dyn Kernel + 'a>, String>;

/// A backend: a column of the table.
struct Backend {
    name: &'static str,
    compile: Compile,
    /// Whether making a kernel ready compiles it: if not (an interpreter), no compile time is
    /// shown for it.
    compiles: bool,
    /// How many runs a kernel is timed over, at least.
    runs: usize,
    /// How long a kernel is run for, at least: more runs than `runs`, if they are short. The
    /// least of many runs is what the code costs even while other work comes and goes on the
    /// machine.
    run_for: Duration,
    /// The kernels it is not given, by name: its column is empty for them.
    leaves_out: &'static [&'static str],
}

/// The backends, in the table's order. The first is the baseline the others are compared with
/// unless `--against` names another. LLVM's column is left out where no LLVM is installed,
/// unless `--backends` names it.
const BACKENDS: &[Backend] = &[
    Backend {
        name: moddil_backend::Backend::Cranelift.name(),
        compile: cranelift,
        compiles: true,
        runs: 15,
        run_for: Duration::from_millis(400),
        leaves_out: &[],
    },
    // A release build's code: LLVM's, optimised.
    Backend {
        name: moddil_backend::Backend::Llvm.name(),
        compile: llvm,
        compiles: true,
        runs: 15,
        run_for: Duration::from_millis(400),
        leaves_out: &[],
    },
    // The MIR interpreter: no backend, but what every backend's results must equal, and a
    // second column while there is one compiled backend.
    Backend {
        name: moddil_syntax::Runner::Interp.name(),
        compile: interpreter,
        compiles: false,
        runs: 1,
        run_for: Duration::ZERO,
        leaves_out: TOO_SLOW_INTERPRETED,
    },
];

/// The kernels the MIR interpreter is not given: each takes it more than [`LIMIT`]. None
/// now.
const TOO_SLOW_INTERPRETED: &[&str] = &[];

/// How long the MIR interpreter may take over a run of a kernel. One that runs past it fails:
/// it is to be made smaller, or named in [`TOO_SLOW_INTERPRETED`], not left out without a word.
const LIMIT: Duration = Duration::from_secs(10);

/// How many times a kernel is compiled, after once to warm up, for its compile time: the least
/// of them.
const COMPILES: usize = 5;

struct Jitted<'a>(moddil_cranelift::Tests<'a>);

impl Kernel for Jitted<'_> {
    fn run(&self) -> Result<Vec<Observed>, String> {
        let (observed, result) = self.0.run(0, moddil_backend::Options::default());
        result.map(|()| observed).map_err(|e| format!("{e:?}"))
    }
}

/// Cranelift's JIT: the kernel's test and all it reaches lowered and compiled into one module.
fn cranelift<'a>(suite: &'a Suite, b: &Benchmark) -> Result<Box<dyn Kernel + 'a>, String> {
    let threads = moddil_backend::Options::default().threads;
    match moddil_cranelift::Tests::compile(&suite.db, suite.program, &[b.test], threads) {
        Ok(tests) => Ok(Box::new(Jitted(tests))),
        Err(why) => Err(format!("{why:?}")),
    }
}

struct ByLlvm<'a>(moddil_llvm::Tests<'a>);

impl Kernel for ByLlvm<'_> {
    fn run(&self) -> Result<Vec<Observed>, String> {
        let (observed, result) = self.0.run(0, moddil_backend::Options::default());
        result.map(|()| observed).map_err(|e| format!("{e:?}"))
    }
}

/// LLVM: the kernel's test and all it reaches lowered, optimised and loaded into this
/// process.
fn llvm<'a>(suite: &'a Suite, b: &Benchmark) -> Result<Box<dyn Kernel + 'a>, String> {
    let threads = moddil_backend::Options::default().threads;
    let opt = moddil_llvm::Opt::Speed;
    match moddil_llvm::Tests::compile(&suite.db, suite.program, &[b.test], threads, opt) {
        Ok(tests) => Ok(Box::new(ByLlvm(tests))),
        Err(why) => Err(format!("{why:?}")),
    }
}

struct Interpreted<'a>(&'a Suite, moddil_sema::TestId);

impl Kernel for Interpreted<'_> {
    fn run(&self) -> Result<Vec<Observed>, String> {
        let Interpreted(suite, test) = *self;
        let items = moddil_sema::item_tree(&suite.db, suite.program);
        let mut observed = Vec::new();
        moddil_interp::run_test(
            &suite.db,
            suite.program,
            test,
            moddil_interp::TestOptions {
                timeout: Some(LIMIT),
                ..moddil_interp::TestOptions::default()
            },
            &mut |file, range, value| observed.push((file, range, value.render(items))),
        )
        .map(|()| observed)
        .map_err(|e| match e {
            moddil_interp::Stop::TimedOut => format!(
                "it ran past {} s: make it smaller, or name it in `TOO_SLOW_INTERPRETED`",
                LIMIT.as_secs()
            ),
            e => format!("{e:?}"),
        })
    }
}

fn interpreter<'a>(suite: &'a Suite, b: &Benchmark) -> Result<Box<dyn Kernel + 'a>, String> {
    Ok(Box::new(Interpreted(suite, b.test)))
}

/// What a kernel cost on a backend.
struct Measured {
    /// The least of its runs, their median and the most, in ns an operation.
    ns: f64,
    median: f64,
    most: f64,
    /// The least of its compiles, in ms, where the backend compiles.
    compile_ms: Option<f64>,
}

impl Measured {
    /// How far above the least its runs' median was, in percent: the machine's noise.
    fn spread(&self) -> f64 {
        if self.ns > 0.0 {
            (self.median - self.ns) / self.ns * 100.0
        } else {
            0.0
        }
    }
}

fn least(xs: &[f64]) -> f64 {
    xs.iter().copied().fold(f64::INFINITY, f64::min)
}

fn median(mut xs: Vec<f64>) -> f64 {
    xs.sort_by(f64::total_cmp);
    let mid = xs.len() / 2;
    if xs.len() % 2 == 1 {
        xs[mid]
    } else {
        (xs[mid - 1] + xs[mid]) / 2.0
    }
}

/// Compiles and runs kernel `b` on `backend`, checking every run's value.
///
/// # Panics
///
/// If the backend refuses the kernel, a run fails, or a run gives another value than the
/// kernel's `// =>` line: a benchmark of a wrong result measures nothing.
fn measure(suite: &Suite, b: &Benchmark, backend: &Backend) -> Measured {
    let name = backend.name;
    let timed = || {
        let start = Instant::now();
        let kernel = (backend.compile)(suite, b)
            .unwrap_or_else(|why| panic!("{} ({name}): not compiled: {why}", b.title));
        (kernel, start.elapsed())
    };
    let run = |kernel: &dyn Kernel| -> Duration {
        let start = Instant::now();
        let observed = kernel
            .run()
            .unwrap_or_else(|why| panic!("{} ({name}): {why}", b.title));
        let took = start.elapsed();
        if let Some(why) = suite.wrong(&observed) {
            panic!("{} ({name}): {why}", b.title);
        }
        took
    };
    // Compiled once first, so that what the front end and the MIR work out (and keep) is not
    // counted: the times are of lowering and code generation.
    let (mut kernel, _) = timed();
    let mut compiles = Vec::new();
    if backend.compiles {
        // Run once to warm up, too.
        run(&*kernel);
        for _ in 0..COMPILES {
            drop(kernel);
            let (k, took) = timed();
            kernel = k;
            compiles.push(took.as_secs_f64() * 1e3);
        }
    }
    let mut runs = Vec::new();
    let mut spent = Duration::ZERO;
    while runs.len() < backend.runs || spent < backend.run_for {
        let took = run(&*kernel);
        spent += took;
        runs.push(took.as_secs_f64() * 1e9 / b.ops);
    }
    Measured {
        ns: least(&runs),
        most: runs.iter().copied().fold(0.0, f64::max),
        median: median(runs),
        compile_ms: backend.compiles.then(|| least(&compiles)),
    }
}

/// Shows, for each kernel, the checks of the code it reaches that were removed as proven, and
/// those left (`moddil_mir::Elided`).
///
/// # Panics
///
/// If a kernel reaches instances without end.
fn checks(suite: &Suite) {
    println!("{:<44} | {:>8} {:>8}", "kernel (checks)", "removed", "left");
    for b in &suite.benchmarks {
        let target = moddil_syntax::target::Target::host();
        let mono = moddil_mir::Mono::new(&suite.db, suite.program, target);
        let root = moddil_mir::Instance::new(moddil_sema::Item::Test(b.test), Vec::new());
        let reached = moddil_mir::collect(&mono, &[root], 100_000).expect("an end to it");
        for (code, _) in reached.instances.iter() {
            mono.code(code);
        }
        let elided = mono.elided();
        println!("{:<44} | {:>8} {:>8}", b.name, elided.removed, elided.kept);
    }
}

fn main() {
    let args = Args::read();
    let backends: Vec<&Backend> = match args.value("backends") {
        None => BACKENDS
            .iter()
            .filter(|b| match (b.name, moddil_llvm::available()) {
                ("llvm", Err(why)) => {
                    println!("no `llvm` column: {why}");
                    false
                }
                _ => true,
            })
            .collect(),
        Some(names) => names
            .split(',')
            .map(|n| {
                BACKENDS
                    .iter()
                    .find(|b| b.name == n)
                    .unwrap_or_else(|| panic!("no backend `{n}`"))
            })
            .collect(),
    };
    let baseline = match args.value("against") {
        None => 0,
        Some(n) => backends
            .iter()
            .position(|b| b.name == n)
            .unwrap_or_else(|| panic!("no backend `{n}` among those run")),
    };
    let suite = Suite::load("compiled", args.filter());
    if args.flag("checks") {
        checks(&suite);
        return;
    }

    // The header: a backend's columns are its cost, how far above it the runs' median was and,
    // if it compiles, its compile time; then each other backend's cost as a ratio of the
    // baseline's.
    print!("{:<44}", "kernel (ns/op, median +%, compile ms)");
    for b in &backends {
        print!(" | {:>10} {:>5}", b.name, "+%");
        if b.compiles {
            print!(" {:>8}", "compile");
        }
    }
    for (i, b) in backends.iter().enumerate() {
        if i != baseline {
            print!(
                " | {:>14}",
                format!("{}/{}", b.name, backends[baseline].name)
            );
        }
    }
    println!();

    let mut rows = vec!["benchmark,backend,ns_per_op,median,most,compile_ms".to_string()];
    // For each backend, the sum of its ratios' logarithms and how many there are, for their
    // geometric mean.
    let mut logs = vec![(0.0, 0); backends.len()];
    for b in &suite.benchmarks {
        let measured: Vec<Option<Measured>> = backends
            .iter()
            .map(|k| (!k.leaves_out.contains(&b.name.as_str())).then(|| measure(&suite, b, k)))
            .collect();
        print!("{:<44}", b.name);
        for (k, m) in backends.iter().zip(&measured) {
            let Some(m) = m else {
                print!(" | {:>10} {:>5}", "", "");
                if k.compiles {
                    print!(" {:>8}", "");
                }
                continue;
            };
            print!(" | {:>10.2} {:>5.0}", m.ns, m.spread());
            let compile = m
                .compile_ms
                .map(|ms| format!("{ms:.1}"))
                .unwrap_or_default();
            if k.compiles {
                print!(" {compile:>8}");
            }
            rows.push(format!(
                "{},{},{:.3},{:.3},{:.3},{compile}",
                b.name, k.name, m.ns, m.median, m.most
            ));
        }
        for (i, m) in measured.iter().enumerate() {
            if i == baseline {
                continue;
            }
            match (m, &measured[baseline]) {
                (Some(m), Some(base)) => {
                    let ratio = m.ns / base.ns;
                    logs[i].0 += ratio.ln();
                    logs[i].1 += 1;
                    print!(" | {ratio:>14.2}");
                }
                _ => print!(" | {:>14}", ""),
            }
        }
        println!();
    }
    if backends.len() > 1 && !suite.benchmarks.is_empty() {
        let width = backends
            .iter()
            .map(|b| if b.compiles { 28 } else { 19 })
            .sum::<usize>();
        print!("{:<44}{:width$}", "geometric mean of the ratios", "");
        for (i, (sum, n)) in logs.iter().enumerate() {
            if i != baseline {
                let mean = (sum / f64::from(*n)).exp();
                print!(" | {mean:>14.2}");
            }
        }
        println!();
    }
    moddil_bench::write_csv(&args, rows);
}
