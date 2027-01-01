//! `moddil test`: a mod's tests natively, on the MIR interpreter or as WebAssembly.

mod child;
mod failures;

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use moddil_backend::Observed;
use moddil_sema::{Db, Program, TestSig};
use moddil_syntax::TextRange;

pub(crate) use child::serve;
pub(crate) use failures::settings;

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

/// `--timeout`'s value: a number and a unit (`500ms`, `30s`, `2m`), seconds if none.
pub(crate) fn parse_timeout(text: &str) -> Result<Duration, String> {
    let digits = text.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let n: u64 = digits
        .parse()
        .map_err(|_| format!("`{text}` is not a time: a number, then `ms`, `s` or `m`"))?;
    let d = match &text[digits.len()..] {
        "ms" => Duration::from_millis(n),
        "" | "s" => Duration::from_secs(n),
        "m" => Duration::from_secs(n * 60),
        unit => return Err(format!("`{unit}` is not a unit of time: `ms`, `s` or `m`")),
    };
    if d.is_zero() {
        return Err("a time limit of 0".to_string());
    }
    Ok(d)
}

/// A test's line when it ran past `limit`.
fn timed_out(limit: Duration) -> String {
    let ms = limit.as_millis();
    if ms.is_multiple_of(1000) {
        format!("timed out after {}s", ms / 1000)
    } else {
        format!("timed out after {ms}ms")
    }
}

/// `moddil test`: each test of the mod being built, on `runner`, under each of `seeds` until it
/// fails with one (`task.runtime.1`), with `hash_seed` (`coll.hash.2`), each property for
/// `cases` values (by default, if 0), each run under a seed stopped after `timeout`: a line a
/// test, its reports, and how many passed.
pub(crate) fn test(
    checked: &Checked,
    path: &Path,
    runner: Runner,
    seeds: &[u64],
    hash_seed: u64,
    cases: i64,
    timeout: Option<Duration>,
) -> Result<ExitCode, String> {
    let settings = settings(checked, path, cases);
    let tests = checked.tests();
    let items = checked.items();
    let (program, files) = (checked.program, &checked.files[..]);
    let mut runs = match runner {
        // As many at once as there are cores. Each thread has its own handle to the database,
        // which shares what is already worked out.
        Runner::Interp => in_parallel(
            tests.len(),
            || checked.db.clone(),
            |db, k| {
                under_seeds(seeds, |seed| {
                    let options = moddil_interp::TestOptions {
                        seed,
                        hash_seed,
                        settings,
                        timeout,
                    };
                    interpreted(db, program, files, tests[k], options)
                })
            },
        ),
        Runner::Native(options) => {
            let options = moddil_backend::Options {
                hash_seed: Some(hash_seed),
                ..options
            };
            let name = |i: u32| items.tests[i as usize].name.clone();
            child::run(path, &tests, seeds, options, cases, timeout, &name)
        }
        Runner::Wasm => {
            // Its values as on wasm32 (`// => v (on wasm32, w)`).
            let runner = moddil_syntax::Runner {
                parallel: false,
                wasm32: true,
            };
            // Each test's run under the first seed it fails with, or the last (`under_seeds`).
            let mut runs: Vec<Option<TestRun>> = tests.iter().map(|_| None).collect();
            let hosts = moddil_wasm::Hosts::with_settings(settings);
            let began = std::time::Instant::now();
            // `--timings`: where the code came from, as a native run says it.
            let ready = |kept: bool| {
                if crate::program::TIMINGS.get() == Some(&true) {
                    let how = if kept {
                        "from the cache, read"
                    } else {
                        "generated"
                    };
                    let took = crate::program::took(began.elapsed());
                    eprintln!("timings: the code of {} tests {how} in {took}", tests.len());
                }
            };
            moddil_os::capture(|| {
                hosts.run_tests_kept(
                    &checked.db,
                    program,
                    &tests,
                    seeds,
                    hash_seed,
                    timeout,
                    &ready,
                    |k, seed, observed, result| {
                        // What the test wrote, which the host sent as it ran.
                        let (out, said) = moddil_os::captured();
                        let t = &items.tests[tests[k] as usize];
                        let result = result.map_err(|stop| match (stop, timeout) {
                            (moddil_wasm::Wasm::TimedOut, Some(limit)) => {
                                Stopped::Broken(timed_out(limit))
                            }
                            (stop, _) => Stopped::wasm(&checked.db, program, stop),
                        });
                        let mut run = judged(files, t, &observed, result, runner);
                        (run.out, run.said) = (out, said);
                        let passed = run.passed;
                        if !passed && seed != 0 {
                            run.line
                                .push_str(&format!(" with seed {seed} (`--seed {seed}`)"));
                        }
                        runs[k] = Some(run);
                        passed
                    },
                )
            })
            .map_err(|e| match Stopped::wasm(&checked.db, program, e) {
                Stopped::Broken(why) => why,
                refused @ Stopped::NotCompiled(_) => {
                    refused.report(&mut std::io::stderr(), files);
                    "the tests cannot be compiled to WASM yet".to_string()
                }
                _ => unreachable!("a test's own stop is its run's"),
            })?;
            runs.into_iter().map(|r| r.expect("a seed")).collect()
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
    let broken = (runs.iter().zip(&tests))
        .filter(|(run, i)| !run.passed && items.tests[**i as usize].property)
        .map(|(run, &i)| (items.tests[i as usize].name.as_str(), &run.said[..]));
    if let Some(line) = failures::keep(path, broken) {
        println!("{line}");
    }
    println!("hash seed {hash_seed} (`--hash-seed {hash_seed}` gives its maps the same order)");
    println!("{} passed, {failed} failed", tests.len() - failed);
    Ok(if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// How one test went, and what to print for it: its line, its reports, and what it wrote
/// itself to standard output (`out`) and to standard error (`said`).
struct TestRun {
    passed: bool,
    line: String,
    err: Vec<u8>,
    out: Vec<u8>,
    said: Vec<u8>,
}

/// `text`, each line after four spaces, with a line break at its end.
fn indented(text: &[u8]) -> String {
    let text = String::from_utf8_lossy(text);
    text.lines().map(|l| format!("    {l}\n")).collect()
}

impl TestRun {
    /// A test that did not pass, for a reason that is not its own.
    fn broken(name: &str, why: &str) -> TestRun {
        TestRun {
            passed: false,
            line: format!("test \"{name}\" ... {why}"),
            err: Vec::new(),
            out: Vec::new(),
            said: Vec::new(),
        }
    }

    /// Prints the test's line and reports, as `moddil test` does, and under its line what
    /// the test wrote to standard output and to standard error (`test.out.1`).
    fn show(&self) {
        println!("{}", self.line);
        if !self.out.is_empty() {
            print!("  standard output:\n{}", indented(&self.out));
        }
        if !self.said.is_empty() {
            print!("  standard error:\n{}", indented(&self.said));
        }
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
                Stopped::NotCompiled(_) => "not compiled",
                _ => "failed",
            }
            .to_string()
        }
    };
    TestRun {
        passed,
        line: format!("test \"{}\" ... {how}", t.name),
        err,
        out: Vec::new(),
        said: Vec::new(),
    }
}

/// Test `index` on the MIR interpreter, as `options` says.
fn interpreted(
    db: &dyn Db,
    program: Program,
    files: &[(String, String)],
    index: u32,
    options: moddil_interp::TestOptions,
) -> TestRun {
    let items = moddil_sema::item_tree(db, program);
    let mut observed = Vec::new();
    // A trap in a function C calls ends the process: it says which test it was in.
    moddil_interp::running(Some(format!(
        "test \"{}\"",
        items.tests[index as usize].name
    )));
    // What it writes is kept, to show with how it went: it runs on this thread.
    let (result, (out, said)) = moddil_os::capture(|| {
        let result =
            moddil_interp::run_test(db, program, index, options, &mut |file, range, value| {
                observed.push((file, range, value.render(items)));
            });
        (result, moddil_os::captured())
    });
    moddil_interp::running(None);
    let mut run = judged(
        files,
        &items.tests[index as usize],
        &observed,
        result.map_err(|stop| match (stop, options.timeout) {
            (moddil_interp::Stop::TimedOut, Some(limit)) => Stopped::Broken(timed_out(limit)),
            (stop, _) => Stopped::interpreted(stop, items),
        }),
        moddil_syntax::Runner::default(),
    );
    (run.out, run.said) = (out, said);
    run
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
        let seen: Vec<&str> = observed
            .iter()
            .filter(|(f, r, _)| *f == t.file && moddil_syntax::line_col(text, r.end).0 == line)
            .map(|(_, _, v)| v.as_str())
            .collect();
        wrong.extend(
            expected
                .wrong(&seen, runner)
                .into_iter()
                .map(|why| (range, why)),
        );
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
