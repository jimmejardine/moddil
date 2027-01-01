//! Standard output, standard error and standard input (`os.stdio.1` to `os.stdio.3`), as a
//! program's process has them: the program is `conformance/2027/main/stdio`, a case an
//! argument, run by `moddil run` on every runner, built, and built as WASM under Node: each way
//! a test of its own (`check::native`, `check::built_wasm`, …).

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use moddil_test_support::{fresh_dir, node, repo};

mod runtime;

/// How `moddil` runs the program: natively, on the MIR interpreter, as WASM, and natively
/// under the parallel runtime.
const HOWS: [&[&str]; 4] = [
    &["run"],
    &["run", "--interp"],
    &["run", "--wasm"],
    &["run", "--runtime", "parallel"],
];

fn project() -> PathBuf {
    repo().join("conformance/2027/main/stdio")
}

/// A directory of this file's own under the target directory.
fn tmp(name: &str) -> PathBuf {
    fresh_dir(
        Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("stdio")
            .join(name),
    )
}

/// What runs case `case` of the program: `moddil` as `how` says, or a program built from it.
enum Runs {
    Moddil(&'static [&'static str]),
    /// A built program.
    Exe(PathBuf),
    /// One built as WASM: Node, and its glue.
    Node(&'static str, PathBuf),
}

impl Runs {
    fn command(&self, case: &str) -> Command {
        match self {
            Runs::Moddil(how) => {
                let mut c = Command::new(env!("CARGO_BIN_EXE_moddil"));
                c.args(*how).arg(project()).arg("--").arg(case);
                c
            }
            Runs::Exe(exe) => {
                let mut c = Command::new(exe);
                c.arg(case);
                c
            }
            Runs::Node(node, glue) => {
                let mut c = Command::new(node);
                c.arg(glue).arg(case);
                c
            }
        }
    }

    fn name(&self) -> String {
        match self {
            Runs::Moddil(how) => how.join(" "),
            Runs::Exe(_) => "built".to_string(),
            Runs::Node(..) => "built as WASM".to_string(),
        }
    }

    /// Whether standard input is read only as the program takes it, so that what it does
    /// not take is left for whoever shares it: not by Node, which reads it ahead of a program
    /// built as WASM (`os.stdio.3`).
    fn reads_as_asked(&self) -> bool {
        !matches!(self, Runs::Node(..))
    }
}

/// Whether `moddil run --wasm` has a Node to run in.
fn wasm_runs() -> bool {
    node().is_some()
}

/// The way named `way` the program is run: `moddil run` on a runner, the program built, or built
/// as WASM, each where it can be. `test` names the test, which builds its own.
fn way(way: &str, test: &str) -> Option<Runs> {
    let how: &'static [&'static str] = match way {
        "native" => HOWS[0],
        "interp" => HOWS[1],
        "wasm" => HOWS[2],
        "parallel" => HOWS[3],
        "built" => return built(test),
        "built_wasm" => return built_wasm(test),
        _ => unreachable!("{way}"),
    };
    (!how.contains(&"--wasm") || wasm_runs()).then_some(Runs::Moddil(how))
}

/// `check` run the way named `way`, in a directory of its own: skipped where that way cannot
/// run.
fn on(way_: &str, test: &str, check: fn(&Runs, &Path)) {
    let Some(runs) = way(way_, &format!("{test}-{way_}")) else {
        eprintln!("skipped: {way_}");
        return;
    };
    check(&runs, &tmp(&format!("{test}-{way_}")));
}

/// A test of `check` for each way the program is run, side by side: each way checks the
/// program and its mods whole, and builds it, so one after another they took minutes.
macro_rules! everywhere {
    ($check:ident) => {
        mod $check {
            #[test]
            fn native() {
                super::on("native", stringify!($check), super::$check);
            }
            #[test]
            fn interp() {
                super::on("interp", stringify!($check), super::$check);
            }
            #[test]
            fn wasm() {
                super::on("wasm", stringify!($check), super::$check);
            }
            #[test]
            fn parallel() {
                super::on("parallel", stringify!($check), super::$check);
            }
            #[test]
            fn built() {
                super::on("built", stringify!($check), super::$check);
            }
            #[test]
            fn built_wasm() {
                super::on("built_wasm", stringify!($check), super::$check);
            }
        }
    };
}

/// The program built: `None` where there is no linker or runtime library to build with.
fn built(test: &str) -> Option<Runs> {
    runtime::ensure();
    let exe = tmp(&format!("built-{test}"))
        .join("stdio")
        .with_extension(std::env::consts::EXE_EXTENSION);
    let mut build = Command::new(env!("CARGO_BIN_EXE_moddil"));
    build.arg("build").arg(project()).arg("-o").arg(&exe);
    let (code, _, stderr) = finished(build, "moddil build");
    if stderr.contains("the runtime library") || stderr.contains("link.exe") {
        eprintln!("skipped the built program: {stderr}");
        return None;
    }
    assert_eq!(code, Some(0), "{stderr}");
    Some(Runs::Exe(exe))
}

/// The program built as WASM, for Node: `None` where there is no Node.
fn built_wasm(test: &str) -> Option<Runs> {
    let node = node()?;
    let glue = tmp(&format!("wasm-{test}")).join("stdio.mjs");
    let mut build = Command::new(env!("CARGO_BIN_EXE_moddil"));
    build
        .arg("build")
        .arg("--wasm")
        .arg(project())
        .arg("-o")
        .arg(&glue);
    let (code, _, stderr) = finished(build, "moddil build --wasm");
    assert_eq!(code, Some(0), "{stderr}");
    Some(Runs::Node(node, glue))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

/// How long a program started here may run: one that has not ended by then is ended, and
/// its test fails.
const LIMIT: Duration = Duration::from_secs(180);

/// A program started here, which is ended if it runs past [`LIMIT`] or its test is over: a
/// hang fails the test (the reads of its pipes end), and no process is left behind.
struct Kid {
    child: Arc<Mutex<Child>>,
    name: String,
    /// It ran past the limit, and was ended.
    late: Arc<AtomicBool>,
    /// The test has its exit code, or is over.
    done: Arc<AtomicBool>,
}

impl Kid {
    /// Starts `command`.
    fn start(mut command: Command, name: &str) -> Kid {
        let child = Arc::new(Mutex::new(command.spawn().expect("it runs")));
        let (late, done) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        let kid = Kid {
            child: Arc::clone(&child),
            name: name.to_string(),
            late: Arc::clone(&late),
            done: Arc::clone(&done),
        };
        std::thread::spawn(move || {
            let until = Instant::now() + LIMIT;
            while !done.load(Ordering::Acquire) {
                if Instant::now() > until {
                    late.store(true, Ordering::Release);
                    let _ = child.lock().unwrap_or_else(PoisonError::into_inner).kill();
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        kid
    }

    fn child(&self) -> std::sync::MutexGuard<'_, Child> {
        self.child.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Its pipes, as the command asked for them.
    fn pipes(&self) -> (Option<ChildStdin>, Option<ChildStdout>, Option<ChildStderr>) {
        let mut c = self.child();
        (c.stdin.take(), c.stdout.take(), c.stderr.take())
    }

    /// Its exit code, once it ends.
    ///
    /// # Panics
    ///
    /// If it ran past the limit.
    fn end(self) -> Option<i32> {
        loop {
            if let Some(status) = self.child().try_wait().expect("a child") {
                assert!(
                    !self.late.load(Ordering::Acquire),
                    "{}: the program did not end within {LIMIT:?}",
                    self.name
                );
                return status.code();
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Kid {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        let mut c = self.child();
        if matches!(c.try_wait(), Ok(None)) {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// All a pipe brings, read on a thread of its own.
fn all<R: Read + Send + 'static>(pipe: Option<R>) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut p) = pipe {
            let _ = p.read_to_end(&mut bytes);
        }
        text(&bytes)
    })
}

/// `command`, with no standard input, to its end: its exit code, and what it wrote to
/// standard output and to standard error.
fn finished(mut command: Command, name: &str) -> (Option<i32>, String, String) {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let kid = Kid::start(command, name);
    let (_, stdout, stderr) = kid.pipes();
    let (out, err) = (all(stdout), all(stderr));
    let code = kid.end();
    (code, out.join().expect("read"), err.join().expect("read"))
}

/// Case `case`, given `input` as its standard input: its exit code, and what it wrote to
/// standard output and to standard error.
fn run(runs: &Runs, case: &str, input: &[u8]) -> (Option<i32>, String, String) {
    let mut command = runs.command(case);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let kid = Kid::start(command, &runs.name());
    let (stdin, stdout, stderr) = kid.pipes();
    let input = input.to_vec();
    // Written on a thread of its own: a program that reads none of it does not hold this up.
    let typing = std::thread::spawn(move || {
        if let Some(mut stdin) = stdin {
            let _ = stdin.write_all(&input);
        }
    });
    let (out, err) = (all(stdout), all(stderr));
    let code = kid.end();
    let _ = typing.join();
    (code, out.join().expect("read"), err.join().expect("read"))
}

/// Case `case` with both streams written to one file: its exit code, and the file.
fn run_into_one(runs: &Runs, case: &str, dir: &Path) -> (Option<i32>, String) {
    let path = dir.join(format!("{case}.txt"));
    let file = std::fs::File::create(&path).expect("a file");
    let mut command = runs.command(case);
    command
        .stdin(Stdio::null())
        .stdout(file.try_clone().expect("a second handle"))
        .stderr(file);
    let code = Kid::start(command, &runs.name()).end();
    (code, text(&std::fs::read(&path).expect("it was written")))
}

/// The next line of `out`, without its line break.
fn line(out: &mut BufReader<ChildStdout>) -> String {
    let mut line = String::new();
    out.read_line(&mut line).expect("a line");
    line.trim_end().to_string()
}

/// Each stream has what was written to it, and no more; written to one file, the two are in
/// the order they were written, though standard output is held and standard error is not;
/// and what standard output holds when the program ends is written, with no line break too.
fn each_stream_has_what_was_written_to_it_in_order_everywhere(runs: &Runs, dir: &Path) {
    let name = runs.name();
    assert_eq!(
        run(runs, "order", b""),
        (
            Some(0),
            "ab\nc\nno line break".to_string(),
            "E1\nE2\n".to_string()
        ),
        "{name}"
    );
    assert_eq!(
        run_into_one(runs, "order", dir),
        (Some(0), "ab\nE1\nc\nE2\nno line break".to_string()),
        "{name}"
    );
    assert_eq!(
        run(runs, "exit", b""),
        (
            Some(3),
            "written before it exits with 3".to_string(),
            String::new()
        ),
        "{name}"
    );
}

everywhere!(each_stream_has_what_was_written_to_it_in_order_everywhere);

/// What a program wrote before it trapped is written, before the trap is reported.
fn a_trap_writes_what_standard_output_holds_first_everywhere(runs: &Runs, dir: &Path) {
    let name = runs.name();
    let (code, out, err) = run(runs, "trap", b"");
    assert_eq!(
        (code, out.as_str()),
        (Some(70), "before the trap\nand half a line"),
        "{name}: {err}"
    );
    assert!(err.contains("index out of bounds"), "{name}: {err}");
    let (code, both) = run_into_one(runs, "trap", dir);
    assert_eq!(code, Some(70), "{name}");
    let (before, after) = both
        .split_once("and half a line")
        .unwrap_or_else(|| panic!("{name}: {both}"));
    assert_eq!(before, "before the trap\n", "{name}");
    assert!(after.contains("index out of bounds"), "{name}: {both}");
}

everywhere!(a_trap_writes_what_standard_output_holds_first_everywhere);

/// More than standard output holds at once is all written, in order; and the lines of tasks
/// that write at the same time are each whole, a task's own in its order.
fn much_output_and_many_tasks_output_is_whole_everywhere(runs: &Runs, _: &Path) {
    let name = runs.name();
    let (code, out, err) = run(runs, "big", b"");
    assert_eq!((code, err.as_str()), (Some(0), ""), "{name}");
    let mut lines = 0;
    for (i, line) in out.lines().enumerate() {
        assert_eq!(
            line,
            format!("line {i} of the output, which is longer than one block"),
            "{name}"
        );
        lines += 1;
    }
    // Enough to fill what standard output holds (64 KiB) many times over.
    assert_eq!(lines, 20_000, "{name}");
    assert!(out.len() > 16 * moddil_os::BLOCK, "{name}");
    assert!(out.ends_with('\n'), "{name}");

    let (code, out, err) = run(runs, "tasks", b"");
    assert_eq!((code, err.as_str()), (Some(0), ""), "{name}");
    let mut next = [0usize; 8];
    for line in out.lines() {
        let words: Vec<&str> = line.split(' ').collect();
        let task: usize = words[1].parse().expect("a task");
        assert_eq!(
            line,
            format!(
                "task {task} writes its line {}, whole, whatever the others write meanwhile",
                next[task]
            ),
            "{name}"
        );
        next[task] += 1;
    }
    assert_eq!(next, [400; 8], "{name}");
}

everywhere!(much_output_and_many_tasks_output_is_whole_everywhere);

/// A program whose standard output's reader is gone ends, with 74 (`EX_IOERR`), saying
/// nothing, and at once: not when it has made the rest of its output for nobody, and not
/// never (the process that ends itself as its runtime's threads go on did not end).
fn a_program_whose_output_nobody_reads_ends_quietly_everywhere(runs: &Runs, _: &Path) {
    let name = runs.name();
    let mut command = runs.command("big");
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let kid = Kid::start(command, &name);
    let (_, stdout, stderr) = kid.pipes();
    let mut out = BufReader::new(stdout.expect("a pipe"));
    assert_eq!(
        line(&mut out),
        "line 0 of the output, which is longer than one block",
        "{name}"
    );
    // The reader goes, with most of the output unwritten.
    drop(out);
    let err = all(stderr);
    let gone = Instant::now();
    let code = kid.end();
    assert_eq!(
        (code, err.join().expect("read").as_str()),
        (Some(74), ""),
        "{name}"
    );
    assert!(gone.elapsed() < Duration::from_secs(30), "{name}");
}

everywhere!(a_program_whose_output_nobody_reads_ends_quietly_everywhere);

/// Standard input's lines: with a line feed or a carriage return and one, empty, not UTF-8
/// (passed over, and said), and the last with no line break; then its end. An input with
/// nothing has no line.
fn standard_input_is_read_a_line_at_a_time_everywhere(runs: &Runs, _: &Path) {
    let name = runs.name();
    assert_eq!(
        run(runs, "cat", b"one\r\ntwo\n\nthr\xffee\nlast"),
        (
            Some(0),
            "[one]\n[two]\n[]\n!6\n[last]\n".to_string(),
            "4 lines\n".to_string()
        ),
        "{name}"
    );
    assert_eq!(
        run(runs, "cat", b""),
        (Some(0), String::new(), "0 lines\n".to_string()),
        "{name}"
    );
    // More than a read brings, and than the connection holds at once.
    let many: String = (0..50_000).map(|i| format!("input line {i}\n")).collect();
    let (code, out, err) = run(runs, "cat", many.as_bytes());
    assert_eq!((code, err.as_str()), (Some(0), "50000 lines\n"), "{name}");
    let want: String = (0..50_000).map(|i| format!("[input line {i}]\n")).collect();
    assert!(out == want, "{name}: the lines differ");
}

everywhere!(standard_input_is_read_a_line_at_a_time_everywhere);

/// A task cancelled while it waits for a line leaves standard input as it was: half a line
/// that had arrived, and what arrives after, are the next read's, nothing twice. What was
/// written to standard output is there before a read waits, with no line break too.
fn a_cancelled_read_of_standard_input_loses_nothing_everywhere(runs: &Runs, _: &Path) {
    let name = runs.name();
    let mut command = runs.command("cancelled");
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let kid = Kid::start(command, &name);
    let (stdin, stdout, stderr) = kid.pipes();
    let mut stdin = stdin.expect("a pipe");
    let mut out = BufReader::new(stdout.expect("a pipe"));
    let err = all(stderr);
    // It waits for a line: what it wrote is written, and half a line arrives.
    assert_eq!(line(&mut out), "ready", "{name}");
    stdin.write_all(b"par").expect("it reads");
    stdin.flush().expect("it reads");
    // The task that waited is cancelled, and the program reads on.
    assert_eq!(line(&mut out), "? timed out", "{name}");
    stdin.write_all(b"tial\nnext\n").expect("it reads");
    drop(stdin);
    let mut rest = String::new();
    out.read_to_string(&mut rest).expect("text");
    assert_eq!(
        text(rest.as_bytes()),
        "? [partial]\n? [next]\n? <end>\n",
        "{name}"
    );
    let code = kid.end();
    assert_eq!(
        (code, err.join().expect("read").as_str()),
        (Some(0), ""),
        "{name}"
    );
}

everywhere!(a_cancelled_read_of_standard_input_loses_nothing_everywhere);

/// `lifecycle.md`'s `repl`: the next line is an arm of a `select` beside `stop_requested()`.
/// Each line is answered as it comes, to the end of the input; and a scope asked to stop
/// while the read waits ends at once, with standard input still open and nothing typed.
fn a_line_is_an_arm_of_a_select_and_a_stop_ends_its_wait_everywhere(runs: &Runs, _: &Path) {
    let name = runs.name();
    assert_eq!(
        run(runs, "repl", b"one\r\ntwo\nlast"),
        (
            Some(0),
            "= one\n= two\n= last\n<end>\n".to_string(),
            String::new()
        ),
        "{name}"
    );
    let mut command = runs.command("stop");
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let kid = Kid::start(command, &name);
    let (stdin, stdout, stderr) = kid.pipes();
    let mut stdin = stdin.expect("a pipe");
    let (out, err) = (all(stdout), all(stderr));
    stdin.write_all(b"one\n").expect("it reads");
    stdin.flush().expect("it reads");
    // Standard input stays open, with no more typed: the program ends for the stop.
    let code = kid.end();
    drop(stdin);
    assert_eq!(
        (
            code,
            out.join().expect("read").as_str(),
            err.join().expect("read").as_str()
        ),
        (Some(0), "= one\nstopped\n", ""),
        "{name}"
    );
}

everywhere!(a_line_is_an_arm_of_a_select_and_a_stop_ends_its_wait_everywhere);

/// Standard input has one reader at a time: a second while the first is open has nothing to
/// read, and when the first is given up the next reads on, with the line after its last.
fn standard_input_given_up_is_opened_again_everywhere(runs: &Runs, _: &Path) {
    let name = runs.name();
    assert_eq!(
        run(runs, "again", b"one\ntwo\nthree\n"),
        (
            Some(0),
            "a second reader: <end>\n[one]\n[two]\n".to_string(),
            String::new()
        ),
        "{name}"
    );
}

everywhere!(standard_input_given_up_is_opened_again_everywhere);

/// What `reader` brings within ten seconds, read on a thread of its own: nothing, if nothing
/// comes.
fn soon(mut reader: std::io::PipeReader, n: usize) -> String {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = vec![0u8; n];
        let got = reader.read(&mut bytes).unwrap_or(0);
        let _ = tx.send(text(&bytes[..got]));
    });
    rx.recv_timeout(Duration::from_secs(10)).unwrap_or_default()
}

/// Standard input is read as the program asks for it: what a program that shares its
/// standard input does not take is there for the next to read it. One that opens it and
/// reads nothing takes nothing; one that takes a line and gives standard input up takes no
/// more, though it runs on.
fn what_a_program_does_not_take_of_standard_input_is_left_everywhere(runs: &Runs, _: &Path) {
    if !runs.reads_as_asked() {
        return;
    }
    let name = runs.name();
    // Standard input is a pipe this test reads too.
    let (reader, mut writer) = std::io::pipe().expect("a pipe");
    writer.write_all(b"kept\n").expect("room");
    let mut command = runs.command("idle");
    command
        .stdin(reader.try_clone().expect("a second handle"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let kid = Kid::start(command, &name);
    let (_, stdout, stderr) = kid.pipes();
    let (out, err) = (all(stdout), all(stderr));
    assert_eq!(kid.end(), Some(0), "{name}: {}", err.join().expect("read"));
    assert_eq!(out.join().expect("read"), "idle\n", "{name}");
    assert_eq!(soon(reader, 64), "kept\n", "{name}");

    let (reader, mut writer) = std::io::pipe().expect("a pipe");
    writer.write_all(b"one\n").expect("room");
    let mut command = runs.command("first");
    command
        .stdin(reader.try_clone().expect("a second handle"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let kid = Kid::start(command, &name);
    let (_, stdout, stderr) = kid.pipes();
    let mut out = BufReader::new(stdout.expect("a pipe"));
    let err = all(stderr);
    assert_eq!(line(&mut out), "[one]", "{name}");
    assert_eq!(line(&mut out), "gave it up", "{name}");
    // The program runs on; what comes now is not its.
    writer.write_all(b"two\n").expect("room");
    assert_eq!(soon(reader, 64), "two\n", "{name}");
    assert_eq!(kid.end(), Some(0), "{name}: {}", err.join().expect("read"));
}

everywhere!(what_a_program_does_not_take_of_standard_input_is_left_everywhere);

/// A Windows console as standard input (`os.stdio.3`): each test runs again in a process with
/// a console of its own, which nobody sees, and types into it.
#[cfg(windows)]
#[allow(unsafe_code)]
mod console {
    use std::fs::File;
    use std::io::{BufReader, Read};
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::path::Path;
    use std::process::{Command, Stdio};

    use windows_sys::Win32::System::Console::{
        FOCUS_EVENT, FOCUS_EVENT_RECORD, INPUT_RECORD, INPUT_RECORD_0, KEY_EVENT, KEY_EVENT_RECORD,
        KEY_EVENT_RECORD_0, WriteConsoleInputW,
    };

    use super::{Kid, Runs, all, line, on, text};

    /// Set for the process that has the console.
    const HOST: &str = "MODDIL_TEST_CONSOLE";

    /// A console with no window (`CREATE_NO_WINDOW`).
    const NO_WINDOW: u32 = 0x0800_0000;

    /// `check` run the way named `way` by the test named `test`, in a process whose console
    /// is its own: this test again, alone, in one.
    pub(super) fn with_a_console(test: &str, way: &str, check: fn(&Runs, &Path)) {
        if std::env::var_os(HOST).is_some() {
            on(way, &test.replace("::", "-"), check);
            return;
        }
        let mut again = Command::new(std::env::current_exe().expect("this test"));
        again
            .args(["--exact", &format!("{test}::{way}"), "--nocapture"])
            .env(HOST, "1")
            .creation_flags(NO_WINDOW);
        // Not ended from here: each program it starts is ended at its own limit, and ending
        // this one first would leave them behind.
        let ran = again.stdin(Stdio::null()).output().expect("it runs");
        let (out, err) = (text(&ran.stdout), text(&ran.stderr));
        assert!(ran.status.success(), "{out}{err}");
        assert!(out.contains("1 passed"), "{out}{err}");
    }

    /// The input of this process's console.
    fn input() -> File {
        File::options()
            .read(true)
            .write(true)
            .open("CONIN$")
            .expect("a console")
    }

    fn write(console: &File, records: &[INPUT_RECORD]) {
        let mut n = 0u32;
        // SAFETY: the records are ours, as many as said, and the count written is ours.
        let ok = unsafe {
            WriteConsoleInputW(
                console.as_raw_handle(),
                records.as_ptr(),
                records.len() as u32,
                &raw mut n,
            )
        };
        assert!(
            ok != 0 && n as usize == records.len(),
            "the console takes it"
        );
    }

    /// A key, down or up: its virtual key code, and the character it types, if any.
    fn key(down: bool, code: u16, character: u16) -> INPUT_RECORD {
        INPUT_RECORD {
            EventType: KEY_EVENT as u16,
            Event: INPUT_RECORD_0 {
                KeyEvent: KEY_EVENT_RECORD {
                    bKeyDown: i32::from(down),
                    wRepeatCount: 1,
                    wVirtualKeyCode: code,
                    wVirtualScanCode: 0,
                    uChar: KEY_EVENT_RECORD_0 {
                        UnicodeChar: character,
                    },
                    dwControlKeyState: 0,
                },
            },
        }
    }

    /// Types `text`, a carriage return for Enter.
    fn types(console: &File, text: &str) {
        let keys: Vec<INPUT_RECORD> = text
            .encode_utf16()
            .flat_map(|c| {
                let code = if c == 13 { 0x0D } else { 0 };
                [key(true, code, c), key(false, code, c)]
            })
            .collect();
        write(console, &keys);
    }

    /// What a console brings that is no key of a line: the window's focus, and Shift alone.
    fn stirs(console: &File) {
        let focus = INPUT_RECORD {
            EventType: FOCUS_EVENT as u16,
            Event: INPUT_RECORD_0 {
                FocusEvent: FOCUS_EVENT_RECORD { bSetFocus: 1 },
            },
        };
        write(console, &[focus, key(true, 0x10, 0), key(false, 0x10, 0)]);
    }

    /// Case `case` with the console as its standard input.
    fn started(runs: &Runs, case: &str, console: &File) -> Kid {
        let mut command = runs.command(case);
        command
            .stdin(console.try_clone().expect("a second handle"))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        Kid::start(command, &runs.name())
    }

    /// A task cancelled while it waits for a line of a console ends with no key pressed,
    /// what is no key of a line is no line, and half a line typed before the cancellation is
    /// the next read's with its other half; Ctrl-Z at a line's start is the end.
    fn a_cancelled_read_of_a_console_loses_nothing(runs: &Runs, _: &Path) {
        let name = runs.name();
        let console = input();
        let kid = started(runs, "cancelled", &console);
        let (_, stdout, stderr) = kid.pipes();
        let mut out = BufReader::new(stdout.expect("a pipe"));
        let err = all(stderr);
        assert_eq!(line(&mut out), "ready", "{name}");
        stirs(&console);
        types(&console, "par");
        assert_eq!(line(&mut out), "? timed out", "{name}");
        stirs(&console);
        types(&console, "tial\rnext\r\u{1a}\r");
        let mut rest = String::new();
        out.read_to_string(&mut rest).expect("text");
        assert_eq!(
            text(rest.as_bytes()),
            "? [partial]\n? [next]\n? <end>\n",
            "{name}"
        );
        let code = kid.end();
        assert_eq!(
            (code, err.join().expect("read").as_str()),
            (Some(0), ""),
            "{name}"
        );
    }

    /// A console given up and opened again reads on with the line after the last taken, and
    /// a program that ends with a console open and nothing typed ends.
    fn a_console_given_up_is_opened_again(runs: &Runs, _: &Path) {
        let name = runs.name();
        let console = input();
        let kid = started(runs, "again", &console);
        let (_, stdout, stderr) = kid.pipes();
        let (out, err) = (all(stdout), all(stderr));
        types(&console, "one\rtwo\r");
        let code = kid.end();
        assert_eq!(
            (
                code,
                out.join().expect("read").as_str(),
                err.join().expect("read").as_str()
            ),
            (Some(0), "a second reader: <end>\n[one]\n[two]\n", ""),
            "{name}"
        );
        let kid = started(runs, "idle", &console);
        let (_, stdout, stderr) = kid.pipes();
        let (out, err) = (all(stdout), all(stderr));
        stirs(&console);
        let code = kid.end();
        assert_eq!(
            (
                code,
                out.join().expect("read").as_str(),
                err.join().expect("read").as_str()
            ),
            (Some(0), "idle\n", ""),
            "{name}"
        );
    }

    /// A test of `check` for each way the program reads a console itself: not built as WASM,
    /// where Node reads it.
    macro_rules! with_a_console {
        ($check:ident) => {
            mod $check {
                const TEST: &str = concat!("console::", stringify!($check));
                #[test]
                fn native() {
                    super::with_a_console(TEST, "native", super::$check);
                }
                #[test]
                fn interp() {
                    super::with_a_console(TEST, "interp", super::$check);
                }
                #[test]
                fn wasm() {
                    super::with_a_console(TEST, "wasm", super::$check);
                }
                #[test]
                fn parallel() {
                    super::with_a_console(TEST, "parallel", super::$check);
                }
                #[test]
                fn built() {
                    super::with_a_console(TEST, "built", super::$check);
                }
            }
        };
    }

    with_a_console!(a_cancelled_read_of_a_console_loses_nothing);
    with_a_console!(a_console_given_up_is_opened_again);
}

/// What a test that takes `Stdio` writes to standard output and to standard error is shown
/// under that test's result, on every runner (`test.out.1`), and nowhere else.
fn what_a_test_writes_is_shown_with_its_result_everywhere(how: &[&str]) {
    let mut test = Command::new(env!("CARGO_BIN_EXE_moddil"));
    test.args(how)
        .arg(repo().join("conformance/2027/items/test-out"));
    let (code, stdout, stderr) = finished(test, "moddil test");
    if stderr.contains("no Node") {
        return;
    }
    assert_eq!(code, Some(1), "{how:?}: {stdout}{stderr}");
    let stdout = text(stdout.as_bytes());
    for shown in [
        "test \"a test that takes `Stdio` writes to the run's standard output\" ... ok\n  \
         real capabilities: Stdio\n  \
         standard output:\n    printed by a test\n    in two lines\n  \
         standard error:\n    and said by it\n",
        "test \"another writes its own\" ... ok\n  \
         real capabilities: Stdio\n  \
         standard output:\n    the other's\n",
        "  standard output:\n    written before it failed\n",
        "test \"one that logs has its log under it, as standard error\" ... ok\n  \
         standard error:\n    [info] logged by a test\n",
        "test \"one that writes nothing has nothing under it\" ... ok\n",
    ] {
        assert!(stdout.contains(shown), "{how:?}: no {shown:?} in {stdout}");
    }
    for (once, where_) in [("printed by a test", &stdout), ("the other's", &stdout)] {
        assert_eq!(where_.matches(once).count(), 1, "{how:?}: {stdout}");
    }
    assert!(!stderr.contains("and said by it"), "{how:?}: {stderr}");
    assert!(!stderr.contains("logged by a test"), "{how:?}: {stderr}");
}

mod what_a_test_writes_is_shown_with_its_result_everywhere {
    #[test]
    fn native() {
        super::what_a_test_writes_is_shown_with_its_result_everywhere(&["test"]);
    }
    #[test]
    fn interp() {
        super::what_a_test_writes_is_shown_with_its_result_everywhere(&["test", "--interp"]);
    }
    #[test]
    fn wasm() {
        super::what_a_test_writes_is_shown_with_its_result_everywhere(&["test", "--wasm"]);
    }
    #[test]
    fn parallel() {
        super::what_a_test_writes_is_shown_with_its_result_everywhere(&[
            "test",
            "--runtime",
            "parallel",
        ]);
    }
}
