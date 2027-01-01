//! The parallel runtime's benchmarks (P41): the tests of `benches/runtime/`, each compiled once
//! and run under the deterministic runtime and the parallel one, with what an operation costs (a
//! test's name ends with its count of operations). Every run's value is compared with the
//! benchmark's `// =>` line, under each runtime: one that gives another value fails the run.
//! `ci.py bench` prints the table and fails a benchmark past its ceiling in
//! `benches/runtime/budgets.toml`.
//!
//! `cargo bench -p moddil-native --bench runtime [filter] [--csv=PATH] [--scaling]`
//!
//! - `--csv=PATH` writes the table to `PATH` too: `benchmark,sim,parallel`. Its last row,
//!   [`HANDOFF`], is no benchmark but the machine's own measure: what it costs one OS thread
//!   to hand a value to another that waits for it and to wait in turn (a wake and a sleep),
//!   which is hundreds of nanoseconds on a machine and tens of microseconds in some virtual
//!   ones (WSL2). A benchmark whose tasks hand off between workers costs a few of those
//!   whatever the runtime does, so `budgets.toml` gives such a one's ceiling in them too.
//! - `--scaling` runs the benchmarks whose work spreads over the workers instead, under the
//!   parallel runtime with 2, 4, 8 … workers up to one a core (it has two turns at least), and
//!   writes `benchmark,workers,ns_per_op` to the `--csv` path.

// Shared with the other benchmark, which uses other parts of it.
#[allow(dead_code)]
mod harness;

use std::time::Instant;

use harness::{Args, Suite};
use moddil_backend::Options;
use moddil_native::run_test_runs;

/// How many runs each is timed over.
const RUNS: usize = 3;

/// What `--scaling` runs: the benchmarks whose work spreads over the workers. Those "on every
/// core" spawn a task a worker, so their curves go as far as the machine's cores; the rc's and
/// the lock's spawn 4, so theirs show what idle workers cost past 4.
const SCALING: [&str; 4] = [
    "a loop's iteration on every core",
    "an allocation on every core",
    "an rc shared across tasks",
    "a contended lock",
];

/// The name of the table's row for [`handoff`].
const HANDOFF: &str = "a thread's hand-off by the OS";

/// What one OS thread's hand-off to another costs here, in ns: two threads pass a value back
/// and forth over channels without room, each asleep while the other runs. The least of a few
/// rounds.
fn handoff() -> f64 {
    use std::sync::mpsc::sync_channel;
    const TRIPS: u32 = 2000;
    let round = || {
        let (there, arrived) = sync_channel::<u32>(0);
        let (back, returned) = sync_channel::<u32>(0);
        let other = std::thread::spawn(move || {
            while let Ok(i) = arrived.recv() {
                if back.send(i).is_err() {
                    break;
                }
            }
        });
        let start = Instant::now();
        for i in 0..TRIPS {
            there.send(i).expect("the other thread");
            returned.recv().expect("the other thread");
        }
        let took = start.elapsed();
        drop(there);
        other.join().expect("the other thread");
        // A trip is two hand-offs.
        took.as_secs_f64() * 1e9 / f64::from(TRIPS * 2)
    };
    (0..5).map(|_| round()).fold(f64::INFINITY, f64::min)
}

fn main() {
    let args = Args::read();
    let scaling = args.flag("scaling");
    let suite = Suite::load("runtime", args.filter());
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let workers: Vec<usize> = std::iter::successors(Some(2), |n| Some(n * 2))
        .take_while(|&n| n < cores)
        .chain([cores])
        .collect();
    let mut rows = Vec::new();
    if scaling {
        print!("{:<40}", "benchmark (ns/op), workers:");
        for w in &workers {
            print!(" {w:>9}");
        }
        println!();
        rows.push("benchmark,workers,ns_per_op".to_string());
    } else {
        println!(
            "{:<52} {:>12} {:>12}",
            "benchmark", "sim (ns/op)", "parallel"
        );
        rows.push("benchmark,sim,parallel".to_string());
    }
    for b in &suite.benchmarks {
        let (name, ops) = (b.name.as_str(), b.ops);
        if scaling && !SCALING.contains(&name) {
            continue;
        }
        let timed = |options: &[Options]| {
            let start = Instant::now();
            let runs = run_test_runs(&suite.db, suite.program, b.test, options);
            for (observed, r) in &runs {
                assert!(r.is_ok(), "{}: {r:?}", b.title);
                if let Some(why) = suite.wrong(observed) {
                    panic!("{}: {why}", b.title);
                }
            }
            start.elapsed()
        };
        // Warmed up (what compiling it first works out is kept), compiled and run once, then
        // compiled and run once more `RUNS` times: what the more runs took, each.
        let per_op = |options: Options| {
            timed(&[options]);
            let one = timed(&[options]);
            let more = timed(&[options; RUNS + 1]);
            let each = more.saturating_sub(one).as_secs_f64() / RUNS as f64;
            each * 1e9 / ops
        };
        if scaling {
            print!("{name:<40}");
            for &w in &workers {
                let ns = per_op(Options {
                    parallel: true,
                    workers: Some(w),
                    ..Options::default()
                });
                print!(" {ns:>9.1}");
                rows.push(format!("{name},{w},{ns:.1}"));
            }
            println!();
        } else {
            let sim = per_op(Options::default());
            let parallel = per_op(Options {
                parallel: true,
                ..Options::default()
            });
            println!("{:<52} {sim:>12.1} {parallel:>12.1}", b.title);
            rows.push(format!("{name},{sim:.1},{parallel:.1}"));
        }
    }
    if !scaling && args.filter().is_none() {
        let ns = handoff();
        println!("{HANDOFF:<52} {ns:>12.1} {ns:>12.1}");
        rows.push(format!("{HANDOFF},{ns:.1},{ns:.1}"));
    }
    harness::write_csv(&args, rows);
}
