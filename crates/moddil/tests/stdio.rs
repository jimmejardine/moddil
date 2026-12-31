//! Standard output, standard error and standard input (`os.stdio.1` to `os.stdio.3`), as a
//! program's process has them: the program is `conformance/2027/main/stdio`, a case an
//! argument, run by `moddil run` on every runner, built, and built as WASM under Node: each way
//! a test of its own (`check::native`, `check::built_wasm`, …).

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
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

    /// Whether the program's standard input is the process's: not under `moddil run --wasm`,
    /// whose standard input is the runner's (`os.stdio.3`).
    fn has_stdin(&self) -> bool {
        !matches!(self, Runs::Moddil(how) if how.contains(&"--wasm"))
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
    let out = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .arg("build")
        .arg(project())
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("moddil runs");
    let stderr = String::from_utf8_lossy(&out.stderr);
    if stderr.contains("the runtime library") || stderr.contains("link.exe") {
        eprintln!("skipped the built program: {stderr}");
        return None;
    }
    assert!(out.status.success(), "{stderr}");
    Some(Runs::Exe(exe))
}

/// The program built as WASM, for Node: `None` where there is no Node.
fn built_wasm(test: &str) -> Option<Runs> {
    let node = node()?;
    let glue = tmp(&format!("wasm-{test}")).join("stdio.mjs");
    let out = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .arg("build")
        .arg("--wasm")
        .arg(project())
        .arg("-o")
        .arg(&glue)
        .output()
        .expect("moddil runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(Runs::Node(node, glue))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

/// Case `case`, given `input` as its standard input: its exit code, and what it wrote to
/// standard output and to standard error.
fn run(runs: &Runs, case: &str, input: &[u8]) -> (Option<i32>, String, String) {
    let mut child = runs
        .command(case)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("it runs");
    let mut stdin = child.stdin.take().expect("a pipe");
    let input = input.to_vec();
    // Written on a thread of its own: a program that reads none of it does not hold this up.
    let typing = std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let out = child.wait_with_output().expect("it ends");
    let _ = typing.join();
    (out.status.code(), text(&out.stdout), text(&out.stderr))
}

/// Case `case` with both streams written to one file: its exit code, and the file.
fn run_into_one(runs: &Runs, case: &str, dir: &Path) -> (Option<i32>, String) {
    let path = dir.join(format!("{case}.txt"));
    let file = std::fs::File::create(&path).expect("a file");
    let status = runs
        .command(case)
        .stdin(Stdio::null())
        .stdout(file.try_clone().expect("a second handle"))
        .stderr(file)
        .status()
        .expect("it runs");
    (
        status.code(),
        text(&std::fs::read(&path).expect("it was written")),
    )
}

/// The child's exit code, if it ends within a minute: it is killed otherwise.
fn ended(child: &mut Child) -> Option<i32> {
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(status) = child.try_wait().expect("a child") {
            return status.code();
        }
        if Instant::now() > until {
            let _ = child.kill();
            panic!("the program did not end");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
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
    assert_eq!(lines, 200_000, "{name}");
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
/// nothing.
fn a_program_whose_output_nobody_reads_ends_quietly_everywhere(runs: &Runs, _: &Path) {
    let name = runs.name();
    let mut child = runs
        .command("big")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("it runs");
    let mut out = BufReader::new(child.stdout.take().expect("a pipe"));
    let mut line = String::new();
    out.read_line(&mut line).expect("a line");
    assert_eq!(
        line.trim_end(),
        "line 0 of the output, which is longer than one block",
        "{name}"
    );
    // The reader goes, with most of the output unwritten.
    drop(out);
    let code = ended(&mut child);
    let mut err = String::new();
    child
        .stderr
        .take()
        .expect("a pipe")
        .read_to_string(&mut err)
        .expect("text");
    assert_eq!((code, err.as_str()), (Some(74), ""), "{name}");
}

everywhere!(a_program_whose_output_nobody_reads_ends_quietly_everywhere);

/// Standard input's lines: with a line feed or a carriage return and one, empty, not UTF-8
/// (passed over, and said), and the last with no line break; then its end. An input with
/// nothing has no line.
fn standard_input_is_read_a_line_at_a_time_everywhere(runs: &Runs, _: &Path) {
    let name = runs.name();
    if !runs.has_stdin() {
        // The runner's standard input is not the program's: it has ended.
        assert_eq!(
            run(runs, "cat", b"one\n"),
            (Some(0), String::new(), "0 lines\n".to_string()),
            "{name}"
        );
        return;
    }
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
    if !runs.has_stdin() {
        return;
    }
    let name = runs.name();
    let mut child = runs
        .command("cancelled")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("it runs");
    let mut stdin = child.stdin.take().expect("a pipe");
    let mut out = BufReader::new(child.stdout.take().expect("a pipe"));
    let mut line = String::new();
    // It waits for a line: what it wrote is written, and half a line arrives.
    out.read_line(&mut line).expect("a line");
    assert_eq!(line.trim_end(), "ready", "{name}");
    stdin.write_all(b"par").expect("it reads");
    stdin.flush().expect("it reads");
    // The task that waited is cancelled, and the program reads on.
    line.clear();
    out.read_line(&mut line).expect("a line");
    assert_eq!(line.trim_end(), "? timed out", "{name}");
    stdin.write_all(b"tial\nnext\n").expect("it reads");
    drop(stdin);
    let mut rest = String::new();
    out.read_to_string(&mut rest).expect("text");
    assert_eq!(
        text(rest.as_bytes()),
        "? [partial]\n? [next]\n? <end>\n",
        "{name}"
    );
    let code = ended(&mut child);
    let mut err = String::new();
    child
        .stderr
        .take()
        .expect("a pipe")
        .read_to_string(&mut err)
        .expect("text");
    assert_eq!((code, err.as_str()), (Some(0), ""), "{name}");
}

everywhere!(a_cancelled_read_of_standard_input_loses_nothing_everywhere);

/// A test that takes `Stdio` writes to `moddil test`'s standard output and standard error,
/// on every runner (`test.cap.1`).
fn a_test_writes_to_the_run_s_streams_everywhere(how: &[&str]) {
    let out = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .args(how)
        .arg(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/stdio"))
        .output()
        .expect("moddil runs");
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    if stderr.contains("no Node") {
        return;
    }
    assert!(out.status.success(), "{how:?}: {stdout}{stderr}");
    assert!(stdout.contains("printed by a test\n"), "{how:?}: {stdout}");
    assert!(
        stdout.contains("real capabilities: Stdio"),
        "{how:?}: {stdout}"
    );
    assert!(stderr.contains("and said by it\n"), "{how:?}: {stderr}");
}

mod a_test_writes_to_the_run_s_streams_everywhere {
    #[test]
    fn native() {
        super::a_test_writes_to_the_run_s_streams_everywhere(&["test"]);
    }
    #[test]
    fn interp() {
        super::a_test_writes_to_the_run_s_streams_everywhere(&["test", "--interp"]);
    }
    #[test]
    fn wasm() {
        super::a_test_writes_to_the_run_s_streams_everywhere(&["test", "--wasm"]);
    }
}
