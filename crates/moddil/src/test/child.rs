//! Native tests run in a process of their own, so that a crash in compiled code fails a test,
//! not the run.
//!
//! `moddil test` starts this command again as `moddil __native-tests`, which checks the program
//! once, compiles the tests together and runs them, as many at once as there are cores. It
//! says on its standard output when each starts and how each went, a line each, marked so that
//! what a test prints itself passes through. If the process dies, the tests that had started
//! and not finished are each run again alone, which names the one that crashes, and the tests
//! that had not started run in a new process.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

use moddil_native::{Options, Threads};

use super::{TestRun, in_parallel, judged, under_seeds, workers};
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
            let compiled = moddil_native::Tests::compile(db, program, &share, options.threads);
            for (k, &index) in share.iter().enumerate() {
                let t = &items.tests[index as usize];
                say(&format!("start {index}"));
                let run = under_seeds(seeds, |seed| match &compiled {
                    Ok(tests) => {
                        let (observed, result) = tests.run(k, Options { seed, ..options });
                        judged(files, t, &observed, result.map_err(Stopped::native), runner)
                    }
                    Err(why) => judged(files, t, &[], Err(Stopped::native(why.clone())), runner),
                });
                say(&format!(
                    "ran {index} {} {}\t{}",
                    u8::from(run.passed),
                    escaped(&run.line),
                    escaped(&String::from_utf8_lossy(&run.err))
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

/// Runs tests `indices` of the program at `path` natively, in processes of their own: how each
/// went, in their order. `name` is a test's name.
pub(super) fn run(
    path: &Path,
    indices: &[u32],
    seeds: &[u64],
    options: Options,
    name: &dyn Fn(u32) -> String,
) -> Vec<TestRun> {
    let mut done = HashMap::new();
    let batch = Batch {
        path,
        seeds,
        options,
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
    name: &'a dyn Fn(u32) -> String,
}

impl Batch<'_> {
    /// Runs `indices` in one process, and what it did not finish in others.
    fn run(&self, indices: &[u32], done: &mut HashMap<u32, TestRun>) {
        let before = done.len();
        let (started, crash) = match self.process(indices, done) {
            Ok(None) => return,
            Ok(Some((started, crash))) => (started, crash),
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
        if unfinished.len() == 1 || (started.is_empty() && done.len() == before) {
            for i in unfinished {
                let mut run =
                    TestRun::broken(&(self.name)(i), "crashed (a bug in the native backend)");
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

    /// Starts a process for `indices` and records the tests it finishes in `done`. `None` if it
    /// finished them all; if it died first, the tests it had started and what it wrote to
    /// standard error.
    fn process(
        &self,
        indices: &[u32],
        done: &mut HashMap<u32, TestRun>,
    ) -> std::io::Result<Option<(HashSet<u32>, Vec<u8>)>> {
        let seeds: Vec<String> = self.seeds.iter().map(u64::to_string).collect();
        let mut child = Command::new(std::env::current_exe()?)
            .arg("__native-tests")
            .arg(self.path)
            .arg(format!("--seeds={}", seeds.join(",")))
            .arg(format!(
                "--hash-seed={}",
                self.options.hash_seed.unwrap_or(0)
            ))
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
        let mut started = HashSet::new();
        let mut finished = false;
        let mut lines = BufReader::new(child.stdout.take().expect("a pipe"));
        let mut line = Vec::new();
        while lines.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
            let text = String::from_utf8_lossy(&line);
            // What a test printed itself, before the mark if a line has one, goes on.
            let (own, said) = match text.split_once(MARK) {
                Some((own, said)) => (own, Some(said.trim_end())),
                None => (&*text, None),
            };
            print!("{own}");
            let words: Vec<&str> = said.map(|s| s.splitn(4, ' ').collect()).unwrap_or_default();
            match words[..] {
                ["start", i] => {
                    started.extend(i.parse::<u32>());
                }
                ["ran", i, passed, rest] => {
                    let (shown, err) = rest.split_once('\t').unwrap_or((rest, ""));
                    if let Ok(i) = i.parse() {
                        done.insert(
                            i,
                            TestRun {
                                passed: passed == "1",
                                line: unescaped(shown),
                                err: unescaped(err).into_bytes(),
                            },
                        );
                    }
                }
                ["done"] => finished = true,
                _ => {}
            }
            line.clear();
        }
        let _ = child.wait();
        let crash = crash.join().unwrap_or_default();
        Ok((!finished).then_some((started, crash)))
    }
}
