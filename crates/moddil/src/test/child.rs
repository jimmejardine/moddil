//! Native tests run in a process of their own, so that a crash in compiled code fails a test,
//! not the run.
//!
//! `moddil test` starts this command again as `moddil __native-tests`, which checks the program
//! once, compiles the tests together and runs them, as many at once as there are cores. It
//! says on its standard output when each starts and how each went, a line each, marked so that
//! what is printed beside them passes through. What a test writes itself is kept, and sent
//! with how it went. If the process dies, the tests that had started
//! and not finished are each run again alone, which names the one that crashes, and the tests
//! that had not started run in a new process.
//!
//! With a time limit (`--timeout`), the process says when each test starts under each seed, and
//! one that runs past the limit is stopped by ending the process: it is reported as timed out,
//! and the others it had started run again, in processes of their own.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use moddil_backend::{Options, Threads};

use super::{TestRun, in_parallel, judged, timed_out, under_seeds, workers};
use crate::program::Checked;
use crate::report::Stopped;

/// What a line of the child's that is about a test starts with: nothing a test prints does.
const MARK: &str = "\u{1}moddil-test ";

/// `moddil __native-tests`: tests `indices` of the program, each under `seeds`, with `options`.
/// Each worker compiles its share of them together: code that runs on one thread is not shared
/// between workers.
pub(crate) fn serve(
    checked: &Checked,
    indices: &[u32],
    seeds: &[u64],
    options: Options,
) -> ExitCode {
    let (program, files) = (checked.program, &checked.files[..]);
    let runner = moddil_syntax::Runner {
        parallel: options.parallel,
        wasm32: false,
    };
    let workers = workers().min(indices.len());
    in_parallel(
        workers,
        || checked.db.clone(),
        |db, worker| {
            let share: Vec<u32> = indices
                .iter()
                .copied()
                .skip(worker)
                .step_by(workers)
                .collect();
            let items = moddil_sema::item_tree(db, program);
            let began = Instant::now();
            let compiled = moddil_native::Tests::compile_kept(db, program, &share, options.threads);
            // For `--timings`: where the code came from.
            if let Ok(tests) = &compiled {
                let from = if tests.kept() { "kept" } else { "made" };
                let took = crate::program::took(began.elapsed());
                say(&format!("code {from} {} {took}", share.len()));
                if let Some(line) = crate::program::code_parts(tests.parts()) {
                    say(&format!("parts {line}"));
                }
            }
            for (k, &index) in share.iter().enumerate() {
                let t = &items.tests[index as usize];
                let run = under_seeds(seeds, |seed| match &compiled {
                    Ok(tests) => {
                        // Under each seed: a time limit is each run's.
                        say(&format!("start {index} {seed}"));
                        // What it writes on this thread is kept, to show with how it went.
                        let ((observed, result), (out, said)) = moddil_os::capture(|| {
                            let ran = tests.run(k, Options { seed, ..options });
                            (ran, moddil_os::captured())
                        });
                        let result = result.map_err(|stop| Stopped::native(db, program, stop));
                        let mut run = judged(files, t, &observed, result, runner);
                        (run.out, run.said) = (out, said);
                        run
                    }
                    Err(why) => {
                        say(&format!("start {index} {seed}"));
                        let why = Stopped::native(db, program, why.clone());
                        judged(files, t, &[], Err(why), runner)
                    }
                });
                say(&format!(
                    "ran {index} {} {}\t{}\t{}\t{}",
                    u8::from(run.passed),
                    escaped(&run.line),
                    escaped(&String::from_utf8_lossy(&run.err)),
                    escaped(&String::from_utf8_lossy(&run.out)),
                    escaped(&String::from_utf8_lossy(&run.said))
                ));
            }
        },
    );
    say("done");
    ExitCode::SUCCESS
}

/// Writes a line about a test, whole: other tests' threads write theirs at the same time.
fn say(what: &str) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(format!("{MARK}{what}\n").as_bytes());
    let _ = out.flush();
}

/// `text` on one line, without tabs.
fn escaped(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t")
}

/// [`escaped`], undone.
fn unescaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        out.push(match c {
            '\\' => match chars.next() {
                Some('n') => '\n',
                Some('r') => '\r',
                Some('t') => '\t',
                Some(other) => other,
                None => break,
            },
            c => c,
        });
    }
    out
}

/// Runs tests `indices` of the program at `path` natively, in processes of their own, each run
/// under a seed stopped after `timeout`: how each went, in their order. `name` is a test's name.
pub(super) fn run(
    path: &Path,
    indices: &[u32],
    seeds: &[u64],
    options: Options,
    cases: i64,
    timeout: Option<Duration>,
    name: &dyn Fn(u32) -> String,
) -> Vec<TestRun> {
    let mut done = HashMap::new();
    let batch = Batch {
        path,
        seeds,
        options,
        cases,
        timeout,
        name,
    };
    batch.run(indices, &mut done);
    indices
        .iter()
        .map(|i| done.remove(i).expect("every test ran"))
        .collect()
}

/// What every process of a run of tests is started with.
struct Batch<'a> {
    path: &'a Path,
    seeds: &'a [u64],
    options: Options,
    /// How many values each property is to hold for, or 0.
    cases: i64,
    timeout: Option<Duration>,
    name: &'a dyn Fn(u32) -> String,
}

/// How a process ended, when it did not finish its tests.
struct Ended {
    /// The tests it had started.
    started: HashSet<u32>,
    /// What it wrote to standard error.
    crash: Vec<u8>,
    /// Whether it was ended for a test that ran past its time limit: then the others it had not
    /// finished did not crash it.
    killed: bool,
}

impl Batch<'_> {
    /// Runs `indices` in one process, and what it did not finish in others.
    fn run(&self, indices: &[u32], done: &mut HashMap<u32, TestRun>) {
        let before = done.len();
        let Ended {
            started,
            crash,
            killed,
        } = match self.process(indices, done) {
            Ok(None) => return,
            Ok(Some(ended)) => ended,
            Err(e) => {
                let why = format!("could not start a process to run it in: {e}");
                for &i in indices {
                    done.insert(i, TestRun::broken(&(self.name)(i), &why));
                }
                return;
            }
        };
        let unfinished: Vec<u32> = indices
            .iter()
            .copied()
            .filter(|i| !done.contains_key(i))
            .collect();
        // Alone, or with nothing to show for the process: the crash is theirs.
        if !killed && (unfinished.len() == 1 || (started.is_empty() && done.len() == before)) {
            // A trap in a Moddil function C called ends the process (`type.fnptr.1`): the test's
            // own doing, not a crash.
            let from_c = String::from_utf8_lossy(&crash)
                .contains("a trap in a Moddil function called from C; the process ends");
            let why = if from_c {
                "trapped in a function C called"
            } else {
                "crashed (a bug in the native backend)"
            };
            for i in unfinished {
                let mut run = TestRun::broken(&(self.name)(i), why);
                run.err.clone_from(&crash);
                done.insert(i, run);
            }
            return;
        }
        let (flying, waiting): (Vec<u32>, Vec<u32>) =
            unfinished.into_iter().partition(|i| started.contains(i));
        for i in flying {
            self.run(&[i], done);
        }
        if !waiting.is_empty() {
            self.run(&waiting, done);
        }
    }

    /// Starts a process for `indices` and records the tests it finishes in `done`, and those
    /// that run past the time limit. `None` if it finished them all; how it ended if not.
    fn process(
        &self,
        indices: &[u32],
        done: &mut HashMap<u32, TestRun>,
    ) -> std::io::Result<Option<Ended>> {
        let seeds: Vec<String> = self.seeds.iter().map(u64::to_string).collect();
        let mut child = Command::new(std::env::current_exe()?)
            .arg("__native-tests")
            .arg(self.path)
            // The configuration this command is for, which the process reads the program in.
            .args(crate::program::configuration_arg())
            .arg(format!("--seeds={}", seeds.join(",")))
            .arg(format!(
                "--hash-seed={}",
                self.options.hash_seed.unwrap_or(0)
            ))
            .arg(format!("--cases={}", self.cases))
            .arg(format!(
                "--threads={}",
                match self.options.threads {
                    Threads::One => "one",
                    Threads::Many => "many",
                }
            ))
            .arg(format!(
                "--runtime={}",
                if self.options.parallel {
                    "parallel"
                } else {
                    "sim"
                }
            ))
            .args(indices.iter().map(u32::to_string))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        // Read as it comes, so that a process that says much there does not wait for a reader.
        let mut stderr = child.stderr.take().expect("a pipe");
        let crash = std::thread::spawn(move || {
            let mut all = Vec::new();
            let _ = stderr.read_to_end(&mut all);
            all
        });
        // Its lines, read on a thread of their own, so that the clock is watched meanwhile.
        let (lines_tx, lines) = mpsc::channel::<Vec<u8>>();
        let mut out = BufReader::new(child.stdout.take().expect("a pipe"));
        let reader = std::thread::spawn(move || {
            let mut line = Vec::new();
            while out.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
                if lines_tx.send(std::mem::take(&mut line)).is_err() {
                    return;
                }
            }
        });
        let mut started = HashSet::new();
        // The tests running, and when each started under its seed.
        let mut running: HashMap<u32, (Instant, u64)> = HashMap::new();
        let mut finished = false;
        let mut killed = false;
        loop {
            // The first of the running tests to run out of time, and when.
            let first = self.timeout.and_then(|limit| {
                running
                    .iter()
                    .map(|(&i, &(at, seed))| (i, seed, at + limit))
                    .min_by_key(|&(_, _, at)| at)
            });
            let line = match first {
                None => match lines.recv() {
                    Ok(line) => line,
                    Err(_) => break,
                },
                Some((i, seed, at)) => {
                    match lines.recv_timeout(at.saturating_duration_since(Instant::now())) {
                        Ok(line) => line,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            let _ = child.kill();
                            killed = true;
                            let limit = self.timeout.expect("a time limit");
                            let mut why = timed_out(limit);
                            // As a failure under one of `--seeds` is named (`under_seeds`).
                            if seed != 0 {
                                why.push_str(&format!(" with seed {seed} (`--seed {seed}`)"));
                            }
                            done.insert(i, TestRun::broken(&(self.name)(i), &why));
                            break;
                        }
                    }
                }
            };
            let text = String::from_utf8_lossy(&line);
            // What a test printed itself, before the mark if a line has one, goes on.
            let (own, said) = match text.split_once(MARK) {
                Some((own, said)) => (own, Some(said.trim_end())),
                None => (&*text, None),
            };
            print!("{own}");
            let words: Vec<&str> = said.map(|s| s.splitn(4, ' ').collect()).unwrap_or_default();
            match words[..] {
                ["code", from, tests, took] if crate::program::TIMINGS.get() == Some(&true) => {
                    let how = match from {
                        "kept" => "from the cache, read",
                        _ => "generated",
                    };
                    eprintln!("timings: the code of {tests} tests {how} in {took}");
                }
                ["parts", ..] if crate::program::TIMINGS.get() == Some(&true) => {
                    let line = said
                        .and_then(|s| s.strip_prefix("parts "))
                        .unwrap_or_default();
                    eprintln!("timings: {line}");
                }
                ["start", i, seed] => {
                    if let (Ok(i), Ok(seed)) = (i.parse::<u32>(), seed.parse::<u64>()) {
                        started.insert(i);
                        running.insert(i, (Instant::now(), seed));
                    }
                }
                ["ran", i, passed, rest] => {
                    let mut parts = rest.split('\t').map(unescaped);
                    let mut part = || parts.next().unwrap_or_default();
                    if let Ok(i) = i.parse() {
                        running.remove(&i);
                        done.insert(
                            i,
                            TestRun {
                                passed: passed == "1",
                                line: part(),
                                err: part().into_bytes(),
                                out: part().into_bytes(),
                                said: part().into_bytes(),
                            },
                        );
                    }
                }
                ["done"] => finished = true,
                _ => {}
            }
        }
        drop(lines);
        let _ = reader.join();
        let _ = child.wait();
        let crash = crash.join().unwrap_or_default();
        // What the tests of a process that finished wrote to standard error themselves
        // (`Stdio`'s `err`, the log) is theirs to say, as on the other runners.
        if finished {
            let _ = std::io::stderr().write_all(&crash);
        }
        Ok((!finished).then_some(Ended {
            started,
            crash,
            killed,
        }))
    }
}
