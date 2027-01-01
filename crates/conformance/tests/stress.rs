//! The stress suite of the runtimes' logic (P41): random trees of tasks (scopes, spawns, joins,
//! channels, `select`s, `yield_now`, `Rc`s shared across tasks, and isolated scopes a task traps
//! in) whose
//! value does not depend on the order the tasks run in. Each is run under many seeds of the
//! deterministic runtime (`task.runtime.1`) on the MIR interpreter and natively: every seed must
//! give the value the tree was made to give, with no trap and, natively, no leak.
//!
//! The trees are the tests of one program, checked once: checking is most of the cost (the
//! prelude's), and running a tree under its seeds little of it. Each test ends in a `// =>` of
//! the tree's value, so every run checks it.
//!
//! `MODDIL_STRESS_TREES` and `MODDIL_STRESS_SEEDS` set how many trees and seeds (natively, a
//! tenth as many seeds). A tree's interpreted runs go on a thread a core; its native runs share
//! one compile (`moddil_native::run_test_runs`), one after another, as the runtime's state is
//! the process's.
//!
//! Built for ThreadSanitizer (`ci.py tsan`), a last test holds the sanitizer to seeing compiled
//! code's accesses: it must report a race two tasks make.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use moddil_project::{File, Mod, Project};
use moddil_sema::{Database, Program};

/// SplitMix64, to make the trees: the same trees every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// A block giving an `int`, and the value it gives.
struct Block {
    code: String,
    value: i64,
}

/// A scope of tasks: each sends what it worked out to the scope's channel, or is joined; the
/// block sums what came back. `depth` limits how deep scopes nest.
fn scope(rng: &mut Rng, depth: u32, at: &mut u32) -> Block {
    *at += 1;
    let me = *at;
    let n = 1 + rng.below(4) as usize;
    let mut code = format!(
        "{{\n    let (tx{me}, rx{me}) = channel::<int>({n});\n    let mut sum{me} = 0;\n    \
         scope(|s| {{\n"
    );
    let mut value = 0;
    let mut sent = 0;
    for k in 0..n {
        let task = task(rng, depth, at);
        value += task.value;
        if rng.below(3) == 0 {
            // Joined: its value comes back through its `Task`.
            code.push_str(&format!(
                "        let t{me}_{k} = s.spawn(|| {});\n        sum{me} += t{me}_{k}.join();\n",
                task.code
            ));
        } else {
            sent += 1;
            code.push_str(&format!(
                "        s.spawn(|| {{\n            let v = {};\n            \
                 tx{me}.send(v) ?! \"the receiver outlives the scope\";\n        }});\n",
                task.code
            ));
        }
    }
    code.push_str(&format!(
        "    }});\n    for _ in 0..{sent} {{\n        sum{me} += rx{me}.recv() ?! \"each task sent\";\n    \
         }}\n    sum{me}\n}}"
    ));
    Block { code, value }
}

/// A task's body: a few steps, each giving a value or waiting.
fn task(rng: &mut Rng, depth: u32, at: &mut u32) -> Block {
    let mut code = String::new();
    let mut value = 0;
    for _ in 0..1 + rng.below(3) {
        match rng.below(7) {
            0 => code.push_str("    yield_now();\n"),
            1 => {
                // An `Rc` the test made, shared in this task, kept across a wait, dropped here.
                code.push_str("    let r = shared.share();\n    yield_now();\n    acc += *r;\n");
                value += 3;
            }
            2 if depth > 0 => {
                let inner = scope(rng, depth - 1, at);
                code.push_str(&format!("    acc += {};\n", inner.code));
                value += inner.value;
            }
            3 if depth > 0 => {
                // An isolated scope one of whose tasks traps: it fails, the others cancelled.
                code.push_str(
                    "    let failed = try {\n        scope(|s| {\n            s.spawn(|| {\n                \
                     yield_now();\n                let zero = 0;\n                10 / zero\n            \
                     });\n            s.spawn(|| yield_now());\n            0\n        }, isolate: \
                     true)?\n    };\n    if failed.is_err() {\n        acc += 1;\n    }\n",
                );
                value += 1;
            }
            4 => {
                // A `select` racing two channels' receives, whichever is ready first, then one on
                // a task's join: each value is taken once, in either order.
                let (a, b, c) = (
                    1 + rng.below(9) as i64,
                    1 + rng.below(9) as i64,
                    1 + rng.below(9) as i64,
                );
                code.push_str(&format!(
                    "    let (sa, ra) = channel::<int>(1);\n    let (sb, rb) = channel::<int>(1);\n    \
                     acc += scope(|s| {{\n        let t = s.spawn(|| {{\n            yield_now();\n            \
                     {c}\n        }});\n        s.spawn(|| {{\n            yield_now();\n            \
                     sa.send({a}) ?! \"the receiver is here\";\n        }});\n        \
                     s.spawn(|| sb.send({b}) ?! \"the receiver is here\");\n        let mut got = 0;\n        \
                     let mut n = 0;\n        while n < 2 {{\n            select {{\n                \
                     v = ra.recv() => {{\n                    got += v.unwrap_or(0);\n                    \
                     n += 1;\n                }},\n                w = rb.recv() => {{\n                    \
                     got += w.unwrap_or(0);\n                    n += 1;\n                }},\n            \
                     }}\n        }}\n        select {{\n            x = t.join() => got + x,\n        }}\n    \
                     }});\n"
                ));
                value += a + b + c;
            }
            _ => {
                let k = 1 + rng.below(9) as i64;
                code.push_str(&format!("    acc += {k};\n"));
                value += k;
            }
        }
    }
    let code = format!("{{\n    let mut acc = 0;\n{code}    acc\n}}");
    Block { code, value }
}

/// Tree `i`: a test of the `stress` file, and the value it gives.
fn tree(i: u64) -> (String, i64) {
    let mut rng = Rng(i.wrapping_mul(0x2545_f491_4f6c_dd1d) | 1);
    let mut at = 0;
    let b = scope(&mut rng, 2, &mut at);
    let text = format!(
        "test \"tree {i}\" {{\n    let shared = 3.to_rc();\n    let v = {};\n    v\n}}\n",
        b.code
    );
    (text, b.value)
}

/// Trees 0 to `n` as the tests of one file, each ending in a `// =>` of its value: the file,
/// each tree's text (for a failure to show), and each one's value.
fn trees(n: u64) -> (String, Vec<String>, Vec<i64>) {
    let mut file = String::new();
    let mut texts = Vec::new();
    let mut values = Vec::new();
    for i in 0..n {
        let (text, want) = tree(i);
        let checked = text.replace("    v\n}", &format!("    v  // => {want}\n}}"));
        file.push_str(&checked);
        file.push('\n');
        texts.push(checked);
        values.push(want);
    }
    (file, texts, values)
}

/// The trees' file, checked once: its database and program.
fn checked(file: &str) -> (Database, Program) {
    let db = moddil_interp::database();
    let program = Program::of_project(&db, &project(file));
    let diagnostics = moddil_interp::diagnostics(&db, program);
    assert!(diagnostics.is_empty(), "{diagnostics:?}\n{file}");
    (db, program)
}

fn project(text: &str) -> Project {
    Project {
        files: vec![File {
            path: PathBuf::from("stress.moddil"),
            display: "stress.moddil".to_string(),
            text: text.to_string(),
            mod_: 0,
            module: Vec::new(),
            exe: false,
        }],
        mods: vec![Mod {
            name: String::new(),
            deps: Vec::new(),
            manifest: None,
            stub: false,
            unsafe_ok: false,
            os_ok: false,
            ffi_ok: false,
            runtime_ok: false,
            alloc_checked: false,
            c: Vec::new(),
            version: None,
            runtime: None,
            threads: None,
            cores: None,
            contracts: Vec::new(),
            config: moddil_project::Config::default(),
        }],
    }
}

fn count(var: &str, default: u64) -> u64 {
    std::env::var(var)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// Runs test `index` of `program` on the MIR interpreter under seeds 0 to `seeds`, on a thread a
/// core, each with its own handle to `db` (sharing what is already worked out): the seeds whose
/// runs did not end well, or observed other than `want`, and what they did.
fn interpreted(
    db: &Database,
    program: Program,
    index: u32,
    seeds: u64,
    want: i64,
) -> Vec<(u64, String)> {
    let next = AtomicU64::new(0);
    let next = &next;
    let threads = std::thread::available_parallelism().map_or(1, usize::from);
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                let db = db.clone();
                std::thread::Builder::new()
                    // The interpreter needs more stack than a spawned thread has by default.
                    .stack_size(64 << 20)
                    .spawn_scoped(scope, move || {
                        let mut bad = Vec::new();
                        loop {
                            let seed = next.fetch_add(1, Ordering::Relaxed);
                            if seed >= seeds {
                                return bad;
                            }
                            let items = moddil_sema::item_tree(&db, program);
                            let mut got = Vec::new();
                            let r = moddil_interp::run_test(
                                &db,
                                program,
                                index,
                                moddil_interp::TestOptions {
                                    seed,
                                    ..Default::default()
                                },
                                &mut |_, _, v| got.push(v.render(items)),
                            );
                            match r {
                                Err(e) => bad.push((seed, format!("{e:?}"))),
                                Ok(_) if got != vec![want.to_string()] => {
                                    bad.push((seed, format!("observed {got:?}")));
                                }
                                Ok(_) => {}
                            }
                        }
                    })
                    .expect("a thread")
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().expect("an interpreted run does not panic"))
            .collect()
    })
}

/// Test `index` of `program` natively under each of `runs`, compiled once: the runs that did
/// not end well, or observed other than `want`, and what they did.
fn native(
    db: &Database,
    program: Program,
    index: u32,
    runs: &[moddil_native::Options],
    want: i64,
) -> Vec<(usize, String)> {
    moddil_native::run_test_runs(db, program, index, runs)
        .into_iter()
        .enumerate()
        .filter_map(|(k, (observed, r))| {
            let got: Vec<String> = observed.into_iter().map(|(_, _, v)| v).collect();
            match r {
                Err(e) => Some((k, format!("{e:?}"))),
                Ok(()) if got != vec![want.to_string()] => Some((k, format!("observed {got:?}"))),
                Ok(()) => None,
            }
        })
        .collect()
}

/// Options for the deterministic runtime under each of `seeds`.
fn seeded(seeds: impl Iterator<Item = u64>) -> Vec<moddil_native::Options> {
    seeds
        .map(|seed| moddil_native::Options {
            seed,
            ..Default::default()
        })
        .collect()
}

#[test]
fn every_order_of_a_task_tree_gives_its_value() {
    let seeds = count("MODDIL_STRESS_SEEDS", 300);
    let (file, texts, values) = trees(count("MODDIL_STRESS_TREES", 12));
    // The default trees have each kind of step.
    for kind in [
        "yield_now",
        ".share()",
        "isolate: true",
        "select {",
        ".join()",
        ".recv()",
    ] {
        assert!(
            count("MODDIL_STRESS_TREES", 12) < 12 || file.contains(kind),
            "no tree has a `{kind}`"
        );
    }
    let (db, program) = checked(&file);
    for (i, (text, &want)) in texts.iter().zip(&values).enumerate() {
        let index = u32::try_from(i).expect("a few trees");
        let bad = interpreted(&db, program, index, seeds, want);
        assert!(
            bad.is_empty(),
            "tree {i}, interpreted (seed, how): {bad:?}\n{text}"
        );
        let bad = native(&db, program, index, &seeded(0..seeds.div_ceil(10)), want);
        assert!(
            bad.is_empty(),
            "tree {i}, native (seed, how): {bad:?}\n{text}"
        );
    }
}

/// The same trees under the parallel runtime (`task.runtime.1`), natively: their tasks run at
/// once, in whatever order the machine gives, and each run must still give the tree's value.
#[test]
fn a_task_tree_gives_its_value_in_parallel() {
    let runs = count("MODDIL_STRESS_SEEDS", 300).div_ceil(15);
    let (file, texts, values) = trees(count("MODDIL_STRESS_TREES", 12));
    let (db, program) = checked(&file);
    let options = moddil_native::Options {
        parallel: true,
        ..Default::default()
    };
    for (i, (text, &want)) in texts.iter().zip(&values).enumerate() {
        let index = u32::try_from(i).expect("a few trees");
        let bad = native(&db, program, index, &vec![options; runs as usize], want);
        assert!(
            bad.is_empty(),
            "tree {i}, parallel (run, how): {bad:?}\n{text}"
        );
    }
}

/// More tasks spinning than the machine has cores, and one more that ends them: under the
/// parallel runtime the spinners give way at their loops' back-edges once their slices are
/// over (`runtime.md`: a long CPU loop never yields), so the last one runs. Slices are 10 ms,
/// so a run takes a few of them: one that takes seconds gave way by luck, not by preemption.
#[test]
fn spinning_tasks_give_way_in_parallel() {
    let cores = std::thread::available_parallelism().map_or(4, usize::from);
    let spinners: String = (0..cores * 2)
        .map(|_| "        s.spawn(|| while unsafe(\"the cell is alive here\") { atomic::load(stop.get(), Ordering::Acquire) } == 0 {});\n")
        .collect();
    let text = format!(
        "use core::atomic::{{self, Ordering}};\nuse core::cell::UnsafeCell;\n\n\
         test \"spinners give way\" {{\n    let stop = UnsafeCell::new(0);\n    scope(|s| {{\n\
         {spinners}        s.spawn(|| unsafe(\"the cell is alive here\") {{ atomic::store(stop.get(), 1, Ordering::Release) }});\n    \
         }});\n    1  // => 1\n}}\n"
    );
    let mut p = project(&text);
    p.mods[0].unsafe_ok = true;
    let db = moddil_interp::database();
    let program = Program::of_project(&db, &p);
    let diagnostics = moddil_interp::diagnostics(&db, program);
    assert!(diagnostics.is_empty(), "{diagnostics:?}\n{text}");
    let options = moddil_native::Options {
        parallel: true,
        ..Default::default()
    };
    let start = std::time::Instant::now();
    let runs = moddil_native::run_test_runs(&db, program, 0, &[options; 5]);
    let took = start.elapsed();
    for (k, (observed, r)) in runs.into_iter().enumerate() {
        assert!(r.is_ok(), "run {k}: {r:?}");
        assert_eq!(observed.len(), 1, "run {k}");
    }
    // Compiling and five runs: about a second. Minutes would mean the spinners gave way only
    // by chance.
    assert!(
        took < std::time::Duration::from_secs(60),
        "the spinners took {took:?} to give way five times"
    );
}

/// As the spinners, with no loop: each task is in a recursion that would take years, so it
/// gives way only at its calls, each of which is a safe point (the depth's comparison is with a
/// limit the runtime lowers to ask for one).
#[test]
fn recursing_tasks_give_way_in_parallel() {
    let cores = std::thread::available_parallelism().map_or(4, usize::from);
    let spinners: String = (0..cores * 2)
        .map(|_| "        s.spawn(|| spin(&stop, 80));\n")
        .collect();
    let text = format!(
        "use core::atomic::{{self, Ordering}};\nuse core::cell::UnsafeCell;\n\n\
         fn spin(stop: &UnsafeCell<int>, n: int) -> int {{\n    \
         if n == 0 || unsafe(\"the cell is alive here\") {{ atomic::load(stop.get(), Ordering::Acquire) }} != 0 {{\n        return 0;\n    }}\n    \
         spin(stop, n - 1) + spin(stop, n - 1)\n}}\n\n\
         test \"recursions give way\" {{\n    let stop = UnsafeCell::new(0);\n    scope(|s| {{\n\
         {spinners}        s.spawn(|| unsafe(\"the cell is alive here\") {{ atomic::store(stop.get(), 1, Ordering::Release) }});\n    \
         }});\n    1  // => 1\n}}\n"
    );
    let mut p = project(&text);
    p.mods[0].unsafe_ok = true;
    let db = moddil_interp::database();
    let program = Program::of_project(&db, &p);
    let diagnostics = moddil_interp::diagnostics(&db, program);
    assert!(diagnostics.is_empty(), "{diagnostics:?}\n{text}");
    let options = moddil_native::Options {
        parallel: true,
        ..Default::default()
    };
    let start = std::time::Instant::now();
    let runs = moddil_native::run_test_runs(&db, program, 0, &[options; 5]);
    let took = start.elapsed();
    for (k, (observed, r)) in runs.into_iter().enumerate() {
        assert!(r.is_ok(), "run {k}: {r:?}");
        assert_eq!(observed.len(), 1, "run {k}");
    }
    assert!(
        took < std::time::Duration::from_secs(60),
        "the recursions took {took:?} to give way five times"
    );
}

/// A task traps while its scope's body spins, never waiting, under the parallel runtime: the run
/// ends with the trap, the body left at a safe point (`task.runtime.1`).
#[test]
fn a_trap_stops_a_spinning_task_in_parallel() {
    // The task works a while first, so that the body is spinning when it traps.
    let text = "test \"a trap while the run spins\" {\n    scope(|s| {\n        s.spawn(|| {\n            \
                let mut j = 0;\n            while j < 20000000 {\n                j += 1;\n            \
                }\n            let zero = 0;\n            j / zero\n        });\n        let mut i = 0;\n        \
                while i >= 0 {\n            i += 1;\n        }\n    });\n    1\n}\n";
    let db = moddil_interp::database();
    let program = Program::of_project(&db, &project(text));
    let diagnostics = moddil_interp::diagnostics(&db, program);
    assert!(diagnostics.is_empty(), "{diagnostics:?}\n{text}");
    let options = moddil_native::Options {
        parallel: true,
        ..Default::default()
    };
    let start = std::time::Instant::now();
    for (k, (_, r)) in moddil_native::run_test_runs(&db, program, 0, &[options; 3])
        .into_iter()
        .enumerate()
    {
        assert!(
            matches!(r, Err(moddil_native::Native::Trap(..))),
            "run {k}: {r:?}"
        );
    }
    assert!(
        start.elapsed() < std::time::Duration::from_secs(60),
        "the spinning body stopped after {:?}",
        start.elapsed()
    );
}

/// Tasks in blocking C calls (`ffi.blocking.1`) give up their turns and leave their workers:
/// four tasks each sleeping 300 ms in C, on a parallel runtime of two workers, sleep at once
/// rather than two at a time.
#[test]
fn blocking_calls_leave_the_workers_free_in_parallel() {
    let naps: String = (0..4)
        .map(|k| {
            format!(
                "        s.spawn(|| {{\n            nap(300);\n            \
                 tx.send({k}) ?! \"the receiver is here\";\n        }});\n"
            )
        })
        .collect();
    let text = format!(
        "extern \"C\" {{\n    #[blocking]\n    fn Sleep(ms: u32);\n    #[blocking]\n    \
         fn usleep(us: u32) -> i32;\n}}\n\nfn nap(ms: u32) {{\n    \
         if const target.os == Os::Windows {{\n        unsafe(\"a C sleep\") {{\n            \
         Sleep(ms);\n        }}\n    }} else {{\n        unsafe(\"a C sleep\") {{\n            \
         usleep(ms * 1000);\n        }}\n    }}\n}}\n\ntest \"naps at once\" {{\n    \
         let (tx, rx) = channel::<int>(4);\n    scope(|s| {{\n{naps}    }});\n    let mut sum = 0;\n    \
         for _ in 0..4 {{\n        sum += rx.recv() ?! \"sent\";\n    }}\n    sum  // => 6\n}}\n"
    );
    let text = text.as_str();
    let mut p = project(text);
    p.mods[0].unsafe_ok = true;
    p.mods[0].ffi_ok = true;
    let db = moddil_interp::database();
    let program = Program::of_project(&db, &p);
    let diagnostics = moddil_interp::diagnostics(&db, program);
    assert!(diagnostics.is_empty(), "{diagnostics:?}\n{text}");
    let options = moddil_native::Options {
        parallel: true,
        workers: Some(2),
        ..Default::default()
    };
    // Each call compiles: one run's time taken from three's.
    let timed = |n: usize| {
        let start = std::time::Instant::now();
        let runs = moddil_native::run_test_runs(&db, program, 0, &vec![options; n]);
        for (k, (observed, r)) in runs.iter().enumerate() {
            assert!(r.is_ok(), "run {k}: {r:?}");
            let values: Vec<&str> = observed.iter().map(|(_, _, v)| v.as_str()).collect();
            assert_eq!(values, ["6"], "run {k}");
        }
        start.elapsed()
    };
    let one = timed(1);
    let each = timed(3).saturating_sub(one) / 2;
    // Two naps at a time would take 0.6 s; four, 0.3 s.
    assert!(
        each < std::time::Duration::from_millis(500),
        "four naps on two workers took {each:?}"
    );
}

/// Built for ThreadSanitizer (`ci.py tsan`), compiled code tells the sanitizer of its accesses:
/// two tasks writing one word at once through a raw pointer, on two workers, are a race it
/// reports. The run is the test's binary again, which the sanitizer ends with its report.
#[cfg(moddil_tsan)]
#[test]
fn a_race_in_compiled_code_is_reported_in_parallel() {
    const NAME: &str = "a_race_in_compiled_code_is_reported_in_parallel";
    const CHILD: &str = "MODDIL_STRESS_RACE";
    if std::env::var_os(CHILD).is_none() {
        let out = std::process::Command::new(std::env::current_exe().expect("the test's binary"))
            .args(["--exact", NAME, "--nocapture"])
            .env(CHILD, "1")
            .output()
            .expect("the test's binary runs");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success()
                && err.contains("WARNING: ThreadSanitizer: data race")
                && err.contains("Write of size 8"),
            "{}\n{err}",
            out.status
        );
        return;
    }
    let text = "use core::cell::UnsafeCell;\n\nfn scribble(p: *mut int) {\n    let mut i = 0;\n    \
                while i < 100000 {\n        unsafe(\"racing the other task\") {\n            \
                *p = i;\n        }\n        i += 1;\n    }\n}\n\n\
                test \"two tasks write a word at once\" {\n    let word = UnsafeCell::new(0);\n    \
                scope(|s| {\n        s.spawn(|| scribble(word.get()));\n        \
                s.spawn(|| scribble(word.get()));\n    });\n    1  // => 1\n}\n";
    let mut p = project(text);
    p.mods[0].unsafe_ok = true;
    let db = moddil_interp::database();
    let program = Program::of_project(&db, &p);
    let diagnostics = moddil_interp::diagnostics(&db, program);
    assert!(diagnostics.is_empty(), "{diagnostics:?}\n{text}");
    let options = moddil_native::Options {
        parallel: true,
        workers: Some(2),
        ..Default::default()
    };
    let runs = moddil_native::run_test_runs(&db, program, 0, &[options]);
    assert!(runs[0].1.is_ok(), "{:?}", runs[0].1);
}
