//! `moddil test`: a mod's tests natively, on the MIR interpreter or as WebAssembly.

mod child;

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};

use moddil_native::Observed;
use moddil_sema::{Db, Program, TestSig};
use moddil_syntax::TextRange;

pub(crate) use child::serve;

use crate::program::Checked;
use crate::report::{self, Stopped};
use crate::run::Runner;

/// The hash seed for a run of tests (`coll.hash.2`): `--hash-seed`'s, or a fresh one. It fits
/// in 52 bits, so the WASM host's numbers hold it exactly.
pub(crate) fn hash_seed(given: Option<u64>) -> u64 {
    use std::hash::{BuildHasher, Hasher};
    given.unwrap_or_else(|| {
        let drawn = std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish();
        drawn & ((1 << 52) - 1)
    })
}

/// `moddil test`: each test of the mod being built, on `runner`, under each of `seeds` until it
/// fails with one (`task.runtime.1`), with `hash_seed` (`coll.hash.2`): a line a test, its
/// reports, and how many passed.
pub(crate) fn test(
    checked: &Checked,
    path: &Path,
    runner: Runner,
    seeds: &[u64],
    hash_seed: u64,
) -> Result<ExitCode, String> {
    let tests = checked.tests();
    let items = checked.items();
    let (program, files) = (checked.program, &checked.files[..]);
    let mut runs =
        match runner {
            // As many at once as there are cores. Each thread has its own handle to the database,
            // which shares what is already worked out.
            Runner::Interp => in_parallel(
                tests.len(),
                || checked.db.clone(),
                |db, k| {
                    under_seeds(seeds, |seed| {
                        interpreted(db, program, files, tests[k], seed, hash_seed)
                    })
                },
            ),
            Runner::Native(options) => {
                let options = moddil_native::Options {
                    hash_seed: Some(hash_seed),
                    ..options
                };
                let name = |i: u32| items.tests[i as usize].name.clone();
                child::run(path, &tests, seeds, options, &name)
            }
            Runner::Wasm => {
                let runs = moddil_wasm::run_tests(&checked.db, program, &tests, hash_seed)
                    .map_err(|e| match Stopped::wasm(e) {
                        Stopped::Broken(why) => why,
                        _ => unreachable!("a test's own stop is its run's"),
                    })?;
                // Its values as on wasm32 (`// => v (on wasm32, w)`).
                let runner = moddil_syntax::Runner {
                    parallel: false,
                    wasm32: true,
                };
                tests
                    .iter()
                    .zip(runs)
                    .map(|(&i, (observed, result))| {
                        let t = &items.tests[i as usize];
                        judged(files, t, &observed, result.map_err(Stopped::wasm), runner)
                    })
                    .collect()
            }
        };
    let mut failed = 0;
    for (run, &i) in runs.iter_mut().zip(&tests) {
        // The root capabilities it used for real, if it takes any (`test.cap.1`).
        let caps = &items.tests[i as usize].caps;
        if !caps.is_empty() {
            let names: Vec<String> = caps.iter().map(|(_, ty, _)| ty.to_string()).collect();
            run.line
                .push_str(&format!("\n  real capabilities: {}", names.join(", ")));
        }
        run.show();
        failed += usize::from(!run.passed);
    }
    println!("hash seed {hash_seed} (`--hash-seed {hash_seed}` gives its maps the same order)");
    println!("{} passed, {failed} failed", tests.len() - failed);
    Ok(if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// How one test went, and what to print for it: its line, and its reports.
struct TestRun {
    passed: bool,
    line: String,
    err: Vec<u8>,
}

impl TestRun {
    /// A test that did not pass, for a reason that is not its own.
    fn broken(name: &str, why: &str) -> TestRun {
        TestRun {
            passed: false,
            line: format!("test \"{name}\" ... {why}"),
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

/// A test's run under the first of `seeds` it fails with, which its line then names, or under
/// the last if it passes with them all.
fn under_seeds(seeds: &[u64], mut run: impl FnMut(u64) -> TestRun) -> TestRun {
    let mut last = None;
    for &seed in seeds {
        let mut r = run(seed);
        if !r.passed {
            if seed != 0 {
                r.line
                    .push_str(&format!(" with seed {seed} (`--seed {seed}`)"));
            }
            return r;
        }
        last = Some(r);
    }
    last.expect("a seed")
}

/// Test `t` as it went, whichever runtime ran it: it passed if it ended well and each `// =>`
/// line saw the value it states, as `runner` gives it.
fn judged(
    files: &[(String, String)],
    t: &TestSig,
    observed: &[Observed],
    result: Result<(), Stopped>,
    runner: moddil_syntax::Runner,
) -> TestRun {
    let mut err = Vec::new();
    let mut passed = false;
    let how = match result {
        Ok(()) => {
            let wrong = wrong_values(files, t, observed, runner);
            passed = wrong.is_empty();
            report::wrong_values(&mut err, files, t.file, &wrong);
            if passed { "ok" } else { "failed" }.to_string()
        }
        Err(Stopped::Broken(why)) => why,
        Err(stopped) => {
            stopped.report(&mut err, files);
            match stopped {
                Stopped::Trap { .. } => "trapped",
                _ => "failed",
            }
            .to_string()
        }
    };
    TestRun {
        passed,
        line: format!("test \"{}\" ... {how}", t.name),
        err,
    }
}

/// Test `index` on the MIR interpreter, with `seed` and `hash_seed`.
fn interpreted(
    db: &dyn Db,
    program: Program,
    files: &[(String, String)],
    index: u32,
    seed: u64,
    hash_seed: u64,
) -> TestRun {
    let items = moddil_sema::item_tree(db, program);
    let mut observed = Vec::new();
    let result = moddil_interp::run_test_hashed(
        db,
        program,
        index,
        seed,
        hash_seed,
        &mut |file, range, value| observed.push((file, range, value.render(items))),
    );
    judged(
        files,
        &items.tests[index as usize],
        &observed,
        result.map_err(|stop| Stopped::interpreted(stop, items)),
        moddil_syntax::Runner::default(),
    )
}

/// The `// =>` lines of test `t` (`testing.md`: Examples are tests) whose values were not what
/// they say: each comment's range, and what was wrong. `observed` is what the run showed, each
/// value at the expression it is the value of, as Moddil source.
fn wrong_values(
    files: &[(String, String)],
    t: &TestSig,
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

/// How many tests run at once: one for each core.
fn workers() -> usize {
    std::thread::available_parallelism().map_or(1, |p| p.get())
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
    let workers = workers().min(n);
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
