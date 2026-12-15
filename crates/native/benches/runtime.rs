//! The parallel runtime's benchmarks (P41): the tests of `benches/runtime/`, each compiled once
//! and run under the deterministic runtime and the parallel one, with what an operation costs (a
//! test's name ends with its count of operations). `ci.py bench` prints the table and fails a
//! benchmark past its ceiling in `benches/runtime/budgets.toml`.
//!
//! `cargo bench -p moddil-native --bench runtime [filter] [--csv=PATH] [--scaling]`
//!
//! - `--csv=PATH` writes the table to `PATH` too: `benchmark,sim,parallel`.
//! - `--scaling` runs the benchmarks whose work spreads over the workers instead, under the
//!   parallel runtime with 2, 4, 8 … workers up to one a core (it has two turns at least), and
//!   writes `benchmark,workers,ns_per_op` to the `--csv` path.

use std::path::Path;
use std::time::Instant;

use moddil_native::{Options, run_test_runs};
use moddil_sema::{Database, Program};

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

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let filter = args.iter().find(|a| !a.starts_with('-'));
    let csv = args.iter().find_map(|a| a.strip_prefix("--csv="));
    let scaling = args.iter().any(|a| a == "--scaling");
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("benches/runtime");
    let project = moddil_project::load(&dir).unwrap_or_else(|p| panic!("the benchmarks: {p:?}"));
    let db = Database::default();
    let program = Program::of_project(&db, &project);
    let items = moddil_sema::item_tree(&db, program);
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
    for (i, t) in items.tests.iter().enumerate() {
        if items.mod_of(t.module) != 0 || filter.is_some_and(|f| !t.name.contains(f.as_str())) {
            continue;
        }
        let (name, ops) = match t.name.rsplit_once(", ") {
            Some((name, n)) => (name, n.parse().unwrap_or(1.0)),
            None => (t.name.as_str(), 1.0),
        };
        if scaling && !SCALING.contains(&name) {
            continue;
        }
        let timed = |options: &[Options]| {
            let start = Instant::now();
            let runs = run_test_runs(&db, program, i as u32, options);
            for (_, r) in &runs {
                assert!(r.is_ok(), "{}: {r:?}", t.name);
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
            println!("{:<52} {sim:>12.1} {parallel:>12.1}", t.name);
            rows.push(format!("{name},{sim:.1},{parallel:.1}"));
        }
    }
    if let Some(path) = csv {
        rows.push(String::new());
        std::fs::write(path, rows.join("\n")).unwrap_or_else(|e| panic!("{path}: {e}"));
    }
}
