//! Runs the `moddil` binary on small files: `check`, `run` and `test`, with their exit codes.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use moddil_test_support::{fresh_dir, node, repo, write};

mod runtime;

/// Writes `text` to a file named `name` in the tests' directory under the target directory.
fn file(name: &str, text: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("cli")
        .join(name);
    write(&path, text);
    path
}

fn moddil(args: &[&str], path: &PathBuf) -> Output {
    Command::new(env!("CARGO_BIN_EXE_moddil"))
        .args(args)
        .arg(path)
        .output()
        .expect("moddil runs")
}

/// A test for each way a check runs, side by side: `each_way!(check: native => &["run"], …)`
/// makes `check::native` and the rest, each calling `check(&["run"], "native")`. Its short
/// forms are each runner of `moddil run` (with the parallel runtime or not) and of `moddil test`.
/// Each way is a `moddil` process that checks the program and its mods whole, so the ways are
/// tests of their own: run one after another, a check took minutes.
macro_rules! each_way {
    ($check:ident: $($way:ident => $how:expr),+ $(,)?) => {
        mod $check {
            $(
                #[test]
                fn $way() {
                    super::$check($how, stringify!($way));
                }
            )+
        }
    };
    ($check:ident, run) => {
        each_way!($check:
            native => &["run"],
            interp => &["run", "--interp"],
            wasm => &["run", "--wasm"],
        );
    };
    ($check:ident, run_and_parallel) => {
        each_way!($check:
            native => &["run"],
            parallel => &["run", "--runtime", "parallel"],
            interp => &["run", "--interp"],
            wasm => &["run", "--wasm"],
        );
    };
    ($check:ident, test) => {
        each_way!($check:
            native => &["test"],
            interp => &["test", "--interp"],
            wasm => &["test", "--wasm"],
        );
    };
}

const PROGRAM: &str = "\
fn fib(n: int) -> int { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }
fn main() -> int { fib(20) }
test \"fib\" { fib(10) }
";

#[test]
fn runs_main_and_prints_its_result() {
    let out = moddil(&["run"], &file("fib.moddil", PROGRAM));
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "6765");
}

#[test]
fn runs_tests() {
    let out = moddil(&["test"], &file("fib-test.moddil", PROGRAM));
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("test \"fib\" ... ok"), "{stdout}");
}

#[test]
fn reports_errors_with_codes() {
    let out = moddil(
        &["check"],
        &file("bad.moddil", "fn main() -> int { true }\n"),
    );
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("E0201"), "{stderr}");
}

/// The passes follow a program's nesting by calling themselves, on a stack large enough for a
/// chain of a thousand `else if`s and for two hundred `if`s each in the last.
#[test]
fn checks_a_deeply_nested_program() {
    let mut chain = String::from("fn pick(n: int) -> int {\n    if n == 0 {\n        0\n    }");
    for i in 1..1000 {
        chain += &format!(" else if n == {i} {{\n        {i}\n    }}");
    }
    chain += " else {\n        -1\n    }\n}\n";
    let mut nest = String::from("fn deep(n: int) -> int {\n    let mut k = 0;\n");
    for _ in 0..200 {
        nest += "if n > k {\nk += 1;\n";
    }
    nest += &"}\n".repeat(200);
    nest += "    k\n}\n";
    let text = format!("{chain}{nest}fn main() -> int {{ pick(7) + deep(3) }}\n");
    let out = moddil(&["check"], &file("cli_deep.moddil", &text));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    let out = moddil(&["run", "--interp"], &file("cli_deep_run.moddil", &text));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "10");
}

#[test]
fn a_trap_exits_with_70() {
    let path = file(
        "trap.moddil",
        "fn most() -> int { 9223372036854775807 }\nfn main() -> int { most() + 1 }\n",
    );
    let out = moddil(&["run"], &path);
    assert_eq!(out.status.code(), Some(70));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("trap: overflow"), "{stderr}");
}

#[test]
fn a_failed_assert_shows_its_parts() {
    let text = "fn fee(a: int) -> int { a / 10 }\n\
                test \"fees\" { let amount = 250; assert(fee(amount) + amount == 260); }\n";
    let out = moddil(&["test"], &file("assert.moddil", text));
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("trap: assertion failed"), "{stderr}");
    assert!(stderr.contains("fee(amount) + amount"), "{stderr}");
    assert!(stderr.contains("= 275"), "{stderr}");
}

/// A failed `assert` in `main` shows its parts and exits with 70 (`main.trap.1`) on every runtime:
/// natively, on the interpreter, and as WASM, whose host answers the parts' reads while `main`
/// reads its input without blocking.
#[test]
fn a_failed_assert_in_main_shows_its_parts_everywhere() {
    let text = "fn fee(a: int) -> int { a / 10 }
                fn main() { let amount = 250; assert(fee(amount) + amount == 260); }
";
    let path = file("assert_main.moddil", text);
    for how in [&["run"][..], &["run", "--interp"], &["run", "--wasm"]] {
        let out = moddil(how, &path);
        let stderr = String::from_utf8_lossy(&out.stderr);
        if stderr.contains("no Node") {
            eprintln!("skipped {how:?}: {stderr}");
            continue;
        }
        assert_eq!(out.status.code(), Some(70), "{how:?}: {stderr}");
        assert!(
            stderr.contains("trap: assertion failed"),
            "{how:?}: {stderr}"
        );
        assert!(stderr.contains("fee(amount) + amount"), "{how:?}: {stderr}");
        assert!(stderr.contains("= 275"), "{how:?}: {stderr}");
    }
}

/// A trap written with a reason reports it (`trap.1`, `err.bang.1`) on every runtime: an error
/// `?!` said cannot happen, a reached `unreachable` and a `todo`, in a function and in a closure.
#[test]
fn a_trap_s_reason_is_reported_everywhere() {
    let cases = [
        (
            "type Pos = int where self > 0;
             fn main() -> int { let p = Pos::new(0) ?! \"it is positive\"; p }\n",
            "trap: unexpected error: it is positive",
        ),
        (
            "fn main() -> int { let none: Option<int> = None;
             let f = || none ?! \"in a closure\"; f() }\n",
            "trap: unexpected error: in a closure",
        ),
        (
            "fn main() -> int { unreachable(\"never here\") }\n",
            "trap: unreachable: never here",
        ),
        (
            "fn main() -> int { todo(\"later\") }\n",
            "trap: not implemented yet: later",
        ),
    ];
    for (k, (text, expected)) in cases.iter().enumerate() {
        let path = file(&format!("reason{k}.moddil"), text);
        for how in [&["run"][..], &["run", "--interp"], &["run", "--wasm"]] {
            let out = moddil(how, &path);
            let stderr = String::from_utf8_lossy(&out.stderr);
            if stderr.contains("no Node") {
                eprintln!("skipped {how:?}: {stderr}");
                continue;
            }
            assert_eq!(out.status.code(), Some(70), "{how:?}: {stderr}");
            assert!(stderr.contains(expected), "{how:?}: {stderr}");
        }
    }
}

/// A `// =>` line is an expected value (`testing.md`: Examples are tests): a test fails where the
/// value is another, or the line never runs, alike everywhere.
#[test]
fn a_test_checks_its_expected_values_everywhere() {
    let text = "test \"right\" { 1 + 2 // => 3\n}\n\
                test \"wrong\" { 1 + 2 // => 4\n}\n\
                test \"never\" { if false { 5 // => 5\n ; } }\n";
    let path = file("expected-values.moddil", text);
    for how in [&["test"][..], &["test", "--interp"], &["test", "--wasm"]] {
        let out = moddil(how, &path);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        if how.contains(&"--wasm") && stderr.contains("no Node") {
            continue;
        }
        assert_eq!(out.status.code(), Some(1), "{how:?}: {stdout}{stderr}");
        assert!(
            stdout.contains("test \"right\" ... ok"),
            "{how:?}: {stdout}"
        );
        assert!(
            stdout.contains("test \"wrong\" ... failed"),
            "{how:?}: {stdout}"
        );
        assert!(
            stdout.contains("test \"never\" ... failed"),
            "{how:?}: {stdout}"
        );
        assert!(stdout.contains("1 passed, 2 failed"), "{how:?}: {stdout}");
        assert!(stderr.contains("expected 4, found 3"), "{how:?}: {stderr}");
        assert!(
            stderr.contains("expected 5, but the line never ran"),
            "{how:?}: {stderr}"
        );
    }
}

/// A part borrowed where it lives (a method's receiver, and what it is a field of) is shown from
/// there, and one the condition moves away later is not shown, alike everywhere.
#[test]
fn a_failed_assert_shows_borrowed_parts_everywhere() {
    let text = "fn has(v: Vec<int>, n: int) -> bool { v.len() == n }\n\
                struct Bag { items: Vec<int> }\n\
                test \"borrowed\" { let b = Bag { items: [7] }; assert(b.items.len() == 2); }\n\
                test \"moved\" { let v: Vec<int> = [1, 2]; assert(v.len() == 2 && has(v, 9)); }\n";
    let path = file("assert-borrowed.moddil", text);
    for how in [&["test"][..], &["test", "--interp"], &["test", "--wasm"]] {
        let out = moddil(how, &path);
        let stderr = String::from_utf8_lossy(&out.stderr);
        if how.contains(&"--wasm") && stderr.contains("no Node") {
            continue;
        }
        assert_eq!(out.status.code(), Some(1), "{how:?}: {stderr}");
        assert!(!stderr.contains("not evaluated"), "{how:?}: {stderr}");
        assert!(
            stderr.contains("b.items            = [7]"),
            "{how:?}: {stderr}"
        );
        assert!(
            stderr.contains("b                  = Bag { items: [7] }"),
            "{how:?}: {stderr}"
        );
        // `v` was moved to `has` after `v.len()` borrowed it: not there to show.
        assert!(!stderr.contains("v      "), "{how:?}: {stderr}");
        assert!(
            stderr.contains("has(v, 9)                 = false"),
            "{how:?}: {stderr}"
        );
    }
}

#[test]
fn runs_as_wasm_when_asked() {
    let out = moddil(&["run", "--wasm"], &file("fib-wasm.moddil", PROGRAM));
    let stderr = String::from_utf8_lossy(&out.stderr);
    if stderr.contains("no Node") {
        return;
    }
    assert!(out.status.success(), "{stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "6765");
    let out = moddil(&["test", "--wasm"], &file("fib-wasm-test.moddil", PROGRAM));
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("test \"fib\" ... ok"));
}

#[test]
fn runs_on_the_interpreter_when_asked() {
    let out = moddil(&["run", "--interp"], &file("fib-interp.moddil", PROGRAM));
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "6765");
}

/// Builds `text` into an executable and runs it, if the runtime library is there to link with
/// (`cargo build -p moddil-rt-main`): its output, or `None`.
fn built(name: &str, text: &str) -> Option<Output> {
    runtime::ensure();
    let path = file(&format!("{name}.moddil"), text);
    let exe = path.with_extension(std::env::consts::EXE_EXTENSION);
    let out = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .arg("build")
        .arg(&path)
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("moddil runs");
    let stderr = String::from_utf8_lossy(&out.stderr);
    if stderr.contains("the runtime library") || stderr.contains("link.exe") {
        eprintln!("skipped: {stderr}");
        return None;
    }
    assert!(out.status.success(), "{stderr}");
    Some(Command::new(&exe).output().expect("the built program runs"))
}

#[test]
fn a_built_program_exits_with_its_exit_code() {
    let text = "fn fib(n: int) -> int { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }
        fn main() -> ExitCode { if fib(20) == 6765 { ExitCode::Config } else { ExitCode::Ok } }\n";
    if let Some(out) = built("exit", text) {
        assert_eq!(out.status.code(), Some(78));
    }
}

/// A built program's `main` may give any type: it prints it as `moddil run` does, and exits 0.
#[test]
fn a_built_program_prints_its_result_as_run_does() {
    let text = "struct Node { value: int, next: Option<Box<Node>> }
enum Shape { Dot, Circle(f64), Box { w: int } }

fn main() -> (Vec<Shape>, Node, Option<&str>, u128, String) {
    let shapes: Vec<Shape> = [Shape::Dot, Shape::Circle(1.5), Shape::Box { w: 3 }];
    let list = Node { value: 1, next: Some(Box::new(Node { value: 2, next: None })) };
    let big: u128 = 340282366920938463463374607431768211455;
    (shapes, list, Some(\"s\"), big, \"text longer than twenty-three bytes\".to_string())
}
";
    let Some(out) = built("shown", text) else {
        return;
    };
    assert_eq!(out.status.code(), Some(0));
    let run = moddil(&["run"], &file("shown.moddil", text));
    let (built, ran) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&run.stdout),
    );
    assert_eq!(built, ran);
    assert!(
        built.contains("Node { value: 1, next: Some(Box { "),
        "{built}"
    );
    // `()` is not printed.
    if let Some(out) = built_unit() {
        assert!(out.stdout.is_empty() && out.status.success());
    }
}

/// A built `main` giving `()`.
fn built_unit() -> Option<Output> {
    built(
        "unit",
        "fn main() { let x = 1; }
",
    )
}

#[test]
fn a_built_program_reports_a_trap_and_exits_with_70() {
    let text = "fn main() { let v = Vec::from_array([1, 2]); let i = 5; let x = v[i]; }\n";
    if let Some(out) = built("boom", text) {
        assert_eq!(out.status.code(), Some(70));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("trap: index out of bounds"), "{stderr}");
        assert!(stderr.contains("boom.moddil:1:"), "{stderr}");
    }
}

/// A program whose tasks all wait: one receives on a channel whose sender is kept.
const DEADLOCK: &str = "fn main() {
    let (tx, rx) = channel::<int>(0);
    scope(|s| {
        s.spawn(|| rx.recv());
        s.spawn(|| yield_now());
    });
    tx.send(1) ?! \"kept\";
}
";

/// A deadlock says what each task waits for (`observability.md`: Deadlock reports), on every
/// runner.
#[test]
fn a_deadlock_says_what_each_task_waits_for_everywhere() {
    let path = file("deadlock.moddil", DEADLOCK);
    for how in [
        &["run"][..],
        &["run", "--interp"],
        &["run", "--wasm"],
        &["run", "--runtime", "parallel"],
    ] {
        let out = moddil(how, &path);
        let stderr = String::from_utf8_lossy(&out.stderr);
        if stderr.contains("no Node") {
            eprintln!("skipped {how:?}: {stderr}");
            continue;
        }
        assert_eq!(out.status.code(), Some(70), "{how:?}: {stderr}");
        for want in [
            "trap: deadlock",
            "every task waits:",
            "task 0 (the run's own, executor 0): waits for scope 0's tasks",
            "task 2 (in scope 0 of task 0, executor 0): receives on channel 0",
        ] {
            assert!(stderr.contains(want), "{how:?}: no `{want}` in {stderr}");
        }
    }
}

/// A program whose two tasks each wait for room in a channel the other receives from, having
/// received from its own.
const RING: &str = "fn main() {
    let (to_a, at_a) = channel::<int>(1);
    let (to_b, at_b) = channel::<int>(1);
    to_a.send(1) ?! \"open\";
    to_b.send(1) ?! \"open\";
    scope(|s| {
        s.spawn(|| {
            at_a.recv();
            to_b.send(2) ?! \"open\";
            to_b.send(3) ?! \"open\";
        });
        s.spawn(|| {
            at_b.recv();
            to_a.send(2) ?! \"open\";
            to_a.send(3) ?! \"open\";
        });
    });
}
";

/// A deadlock's report names the tasks waiting for each other through channels, each for
/// room in one the other has received from, on every runner.
#[test]
fn a_deadlock_names_a_ring_through_channels_everywhere() {
    let path = file("ring.moddil", RING);
    for how in [
        &["run"][..],
        &["run", "--interp"],
        &["run", "--wasm"],
        &["run", "--runtime", "parallel"],
    ] {
        let out = moddil(how, &path);
        let stderr = String::from_utf8_lossy(&out.stderr);
        if stderr.contains("no Node") {
            eprintln!("skipped {how:?}: {stderr}");
            continue;
        }
        assert_eq!(out.status.code(), Some(70), "{how:?}: {stderr}");
        for want in [
            "trap: deadlock",
            "tasks waiting for each other: task 2, which waits for task 3, which waits for task 2",
            "task 2 (in scope 0 of task 0, executor 0): sends on channel 1",
            "task 3 (in scope 0 of task 0, executor 0): sends on channel 0",
        ] {
            assert!(stderr.contains(want), "{how:?}: no `{want}` in {stderr}");
        }
    }
}

/// Two tasks that each receive first, from a channel whose sender the other holds and has
/// not used: the ends borrowed from the task that made them, moved to each task in a struct,
/// and one of them received in a message.
const UNUSED_ENDS: [(&str, &str); 6] = [
    (
        "ring-borrowed.moddil",
        "fn main() {
    let (to_a, at_a) = channel::<int>(0);
    let (to_b, at_b) = channel::<int>(0);
    scope(|s| {
        s.spawn(|| {
            at_a.recv();
            to_b.send(2) ?! \"open\";
        });
        s.spawn(|| {
            at_b.recv();
            to_a.send(2) ?! \"open\";
        });
    });
}
",
    ),
    (
        "ring-moved.moddil",
        "struct Ends {
    from: Receiver<int>,
    to: Sender<int>,
}

fn serve(ends: Ends) {
    ends.from.recv();
    ends.to.send(2) ?! \"open\";
}

fn main() {
    let (to_a, at_a) = channel::<int>(0);
    let (to_b, at_b) = channel::<int>(0);
    let a = Ends { from: at_a, to: to_b };
    let b = Ends { from: at_b, to: to_a };
    scope(|s| {
        s.spawn(|| serve(a));
        s.spawn(|| serve(b));
    });
}
",
    ),
    (
        "ring-sent.moddil",
        "fn main() {
    let (to_a, at_a) = channel::<int>(0);
    let (to_b, at_b) = channel::<int>(0);
    let (ends, got) = channel::<Sender<int>>(1);
    ends.send(to_a) ?! \"open\";
    scope(|s| {
        s.spawn(|| {
            at_a.recv();
            to_b.send(1) ?! \"open\";
        });
        s.spawn(|| {
            let to_a = got.recv() ?! \"sent\";
            at_b.recv();
            to_a.send(1) ?! \"open\";
        });
    });
}
",
    ),
    (
        "ring-boxed.moddil",
        "trait Work {
    fn run(&self) with suspend;
}

struct Relay {
    from: Receiver<int>,
    to: Sender<int>,
}

impl Work for Relay {
    fn run(&self) with suspend {
        self.from.recv();
        self.to.send(2) ?! \"open\";
    }
}

fn main() {
    let (to_a, at_a) = channel::<int>(0);
    let (to_b, at_b) = channel::<int>(0);
    let a: Box<dyn Work> = Box::new(Relay { from: at_a, to: to_b });
    let b: Box<dyn Work> = Box::new(Relay { from: at_b, to: to_a });
    scope(|s| {
        s.spawn(|| {
            let mine = a;
            mine.run();
        });
        s.spawn(|| {
            let mine = b;
            mine.run();
        });
    });
}
",
    ),
    (
        "ring-shared.moddil",
        "struct Relay {
    from: Receiver<int>,
    to: Sender<int>,
}

fn main() {
    let (to_a, at_a) = channel::<int>(0);
    let (to_b, at_b) = channel::<int>(0);
    let a = Relay { from: at_a, to: to_b }.to_rc();
    let b = Relay { from: at_b, to: to_a }.to_rc();
    scope(|s| {
        s.spawn(|| {
            let mine = a;
            mine.from.recv();
            mine.to.send(1) ?! \"open\";
        });
        s.spawn(|| {
            let mine = b;
            mine.from.recv();
            mine.to.send(2) ?! \"open\";
        });
    });
}
",
    ),
    (
        "ring-mailed.moddil",
        "fn main() {
    let (to_a, at_a) = channel::<int>(0);
    let (to_b, at_b) = channel::<int>(0);
    let (mail_a, box_a) = channel::<Sender<int>>(1);
    let (mail_b, box_b) = channel::<Sender<int>>(1);
    scope(|s| {
        s.spawn(|| {
            let to = box_a.recv();
            at_a.recv();
            if let Some(to) = to {
                to.send(1) ?! \"open\";
            }
        });
        s.spawn(|| {
            let to = box_b.recv();
            at_b.recv();
            if let Some(to) = to {
                to.send(2) ?! \"open\";
            }
        });
        mail_a.send(to_b) ?! \"open\";
        mail_b.send(to_a) ?! \"open\";
    });
}
",
    ),
];

/// A deadlock's report names the ring of tasks waiting on channels whose other end each
/// other holds and has not used, on every runner.
#[test]
fn a_deadlock_names_a_ring_through_unused_ends_everywhere() {
    for (name, source) in UNUSED_ENDS {
        let path = file(name, source);
        for how in [
            &["run"][..],
            &["run", "--interp"],
            &["run", "--wasm"],
            &["run", "--runtime", "parallel"],
        ] {
            let out = moddil(how, &path);
            let stderr = String::from_utf8_lossy(&out.stderr);
            if stderr.contains("no Node") {
                eprintln!("skipped {how:?}: {stderr}");
                continue;
            }
            assert_eq!(out.status.code(), Some(70), "{name} {how:?}: {stderr}");
            let want = "tasks waiting for each other: task 2, which waits for task 3, which \
                        waits for task 2";
            assert!(stderr.contains(want), "{name} {how:?}: {stderr}");
        }
    }
}

#[test]
fn a_built_program_says_what_each_task_of_a_deadlock_waits_for() {
    if let Some(out) = built("deadlocked", DEADLOCK) {
        assert_eq!(out.status.code(), Some(70));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("trap: deadlock"), "{stderr}");
        assert!(
            stderr.contains("  task 2 (in scope 0 of task 0, executor 0): receives on channel 0"),
            "{stderr}"
        );
    }
}

#[test]
fn run_exits_with_mains_exit_code() {
    let path = file(
        "code.moddil",
        "fn main() -> ExitCode { ExitCode::new(42) }\n",
    );
    assert_eq!(moddil(&["run"], &path).status.code(), Some(42));
    assert_eq!(moddil(&["run", "--interp"], &path).status.code(), Some(42));
}

/// Its `main` reads the real time through `Clock`, so exiting with 0 says the clock is the
/// system's, in each runner (`os.clock.1`).
fn a_main_with_root_capabilities_runs(how: &[&str], _: &str) {
    runtime::ensure();
    let out = moddil(how, &repo().join("conformance/2027/main/roots"));
    assert!(
        out.status.success(),
        "{how:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

each_way!(a_main_with_root_capabilities_runs, run);

/// Built, it does as it does run (`os.clock.1`).
#[test]
fn a_main_with_root_capabilities_builds() {
    runtime::ensure();
    let dir = repo().join("conformance/2027/main/roots");
    let exe = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("cli")
        .join("roots")
        .with_extension(std::env::consts::EXE_EXTENSION);
    let built = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .arg("build")
        .arg(&dir)
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("moddil runs");
    let stderr = String::from_utf8_lossy(&built.stderr);
    if stderr.contains("the runtime library") || stderr.contains("link.exe") {
        return;
    }
    assert!(built.status.success(), "{stderr}");
    assert_eq!(
        Command::new(&exe).status().expect("it runs").code(),
        Some(0)
    );
}

/// Its `main` makes, reads, lists, renames and removes files through `FsRoot`, narrowed to
/// `out`, and checks the errors; it leaves `out/done.txt`. Each runner works in a directory of
/// its own (`os.file.1`).
fn a_main_reads_and_writes_files_through_fs_root(how: &[&str], way: &str) {
    let project = repo().join("conformance/2027/main/files");
    if how.contains(&"--wasm") && node().is_none() {
        eprintln!("skipped: no Node");
        return;
    }
    let dir = fresh_dir(
        Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("cli")
            .join(format!("files-{way}")),
    );
    std::fs::create_dir_all(dir.join("out")).expect("a temporary directory");
    let out = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .args(how)
        .arg(&project)
        .current_dir(&dir)
        .output()
        .expect("moddil runs");
    assert!(
        out.status.success(),
        "{how:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let left: Vec<String> = std::fs::read_dir(dir.join("out"))
        .expect("the directory is there")
        .map(|e| {
            e.expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(left, ["done.txt"], "{how:?}");
    assert_eq!(
        std::fs::read_to_string(dir.join("out/done.txt")).expect("it was written"),
        "done"
    );
}

each_way!(a_main_reads_and_writes_files_through_fs_root, run);

/// A task that writes to a connection whose other end does not read waits, once the connection
/// holds its bound unsent (`os.net.1`): the program writes 64 MiB to a peer that reads nothing
/// until the program says, half a second on, and exits with 0 only if its writer had not
/// finished by then. Then the peer reads it all, the end of it more slowly than the program
/// ends: what a connection closed still held is sent before the run is over.
fn a_task_writing_faster_than_its_peer_reads_waits_everywhere(how: &[&str], _: &str) {
    use std::io::{BufRead, Read};
    runtime::ensure();
    let project = repo().join("conformance/2027/main/unsent");
    if how.contains(&"--wasm") && node().is_none() {
        return;
    }
    let port = free_port();
    let mut child = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .args(how)
        .arg(&project)
        .args(["--", "--port", &port.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("moddil runs");
    let start = std::time::Instant::now();
    let mut peer = loop {
        match std::net::TcpStream::connect(("127.0.0.1", port)) {
            Ok(s) => break s,
            Err(_) => {
                assert!(
                    start.elapsed() < std::time::Duration::from_secs(120)
                        && child.try_wait().expect("its state").is_none(),
                    "{how:?}: the program did not listen"
                );
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    };
    let mut said = std::io::BufReader::new(child.stderr.take().expect("its standard error"));
    let mut line = String::new();
    said.read_line(&mut line).expect("a line");
    assert_eq!(line.trim(), "read", "{how:?}");
    let mut got = 0usize;
    let mut buf = vec![0u8; 1 << 16];
    while got < 64 << 20 {
        match peer.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                assert!(
                    buf[..n]
                        .iter()
                        .enumerate()
                        .all(|(i, b)| *b == b"0123456789abcdef"[(got + i) % 16]),
                    "{how:?}: the bytes arrived changed"
                );
                got += n;
                // The last of it is read slowly, so the program has closed the connection
                // and ended with bytes still unsent: they arrive all the same.
                if got > 56 << 20 {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
        }
    }
    let mut rest = String::new();
    let _ = said.read_to_string(&mut rest);
    let status = child.wait().expect("it ends");
    assert_eq!(got, 64 << 20, "{how:?}: not all arrived");
    assert_eq!(status.code(), Some(0), "{how:?}: {rest}");
}

each_way!(
    a_task_writing_faster_than_its_peer_reads_waits_everywhere,
    run_and_parallel
);

/// A pipe nothing has written to, by its path, and the end of it this test writes to: a FIFO,
/// open to read and write so that its opening for reading does not wait, or on Windows a named
/// pipe's server.
struct Pipe {
    path: String,
    far: std::fs::File,
}

#[cfg(unix)]
fn pipe(dir: &Path, name: &str) -> Pipe {
    let path = dir.join(name);
    let made = Command::new("mkfifo").arg(&path).status();
    assert!(made.is_ok_and(|s| s.success()), "mkfifo");
    let far = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .expect("the pipe's far end");
    Pipe {
        path: path.to_string_lossy().into_owned(),
        far,
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn pipe(_: &Path, name: &str) -> Pipe {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_OUTBOUND;
    use windows_sys::Win32::System::Pipes::CreateNamedPipeW;
    let path = format!(r"\\.\pipe\moddil-cli-{}-{name}", std::process::id());
    let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
    // SAFETY: a new pipe's server end, with one instance, which `far` owns.
    let h = unsafe {
        CreateNamedPipeW(
            wide.as_ptr(),
            PIPE_ACCESS_OUTBOUND,
            0,
            1,
            4096,
            4096,
            0,
            std::ptr::null(),
        )
    };
    assert!(h as isize != -1, "a pipe");
    // SAFETY: the server's handle, just made.
    let far = unsafe { std::fs::File::from_raw_handle(h as _) };
    Pipe { path, far }
}

/// A task that is cancelled ends at its next file function (`os.file.cancel.1`), on each
/// runner: its `main` checks what a task cancelled before it ran is given, and exits with 0.
/// Under the parallel runtime its tasks also wait for a read of a pipe nothing has written to,
/// and are cancelled there by `timeout`, a lost `race` and their scope's failure
/// (`os.file.cancel.2`), one after its file's number was closed (`os.file.cancel.3`): were one
/// not, its scope would wait for it for ever, and the program is stopped after two minutes.
/// Then, told to on standard error, this writes to the pipe what the program's next read is
/// given: the cancelled reads took nothing. The parallel runtime runs twice: with the OS
/// doing the file I/O itself where it does (`io_uring`, a completion port), its operation
/// cancelled there, and with the blocking executor doing it (`MODDIL_FILE_IO=threads`), as
/// where the OS has none of its own, the call of its thread interrupted.
fn a_cancelled_task_ends_its_file_operation_everywhere(how: &[&str], way: &str) {
    use std::io::{BufRead, Read, Write};
    use std::sync::{Arc, Mutex, mpsc};
    runtime::ensure();
    let project = repo().join("conformance/2027/main/cancelled");
    eprintln!("file I/O: {}", moddil_os::aio::backend());
    let parallel = &["run", "--runtime", "parallel"][..];
    let threads = way == "parallel_threads";
    if how.contains(&"--wasm") && node().is_none() {
        eprintln!("skipped: no Node");
        return;
    }
    let dir = fresh_dir(
        Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("cli")
            .join(format!("cancelled-{way}")),
    );
    std::fs::create_dir_all(dir.join("out")).expect("a temporary directory");
    let waits = how == parallel;
    let mut read = waits.then(|| pipe(&dir, "cancelled"));
    let closed = waits.then(|| pipe(&dir, "closed"));
    let mut run = Command::new(env!("CARGO_BIN_EXE_moddil"));
    run.args(how).arg(&project).current_dir(&dir);
    if threads {
        run.env("MODDIL_FILE_IO", "threads");
    }
    if let (Some(p), Some(o)) = (&read, &closed) {
        run.args(["--", "--pipe", &p.path, "--other", &o.path]);
    }
    let mut child = run
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("moddil runs");
    let mut said = std::io::BufReader::new(child.stderr.take().expect("its standard error"));
    // A program whose task was not cancelled waits for ever: stopped, it fails the test.
    let child = Arc::new(Mutex::new(child));
    let (ended, watched) = mpsc::channel::<()>();
    let stopper = {
        let child = child.clone();
        std::thread::spawn(move || {
            if watched.recv_timeout(std::time::Duration::from_secs(120))
                == Err(mpsc::RecvTimeoutError::Timeout)
            {
                let _ = child.lock().expect("the program").kill();
            }
        })
    };
    if let Some(p) = &mut read {
        let mut line = String::new();
        said.read_line(&mut line).expect("a line");
        assert_eq!(
            line.trim(),
            "write",
            "{how:?}: a task waiting for the pipe was not cancelled"
        );
        p.far.write_all(b"pipe").expect("written");
    }
    let mut rest = String::new();
    let _ = said.read_to_string(&mut rest);
    let status = child.lock().expect("the program").wait().expect("it ends");
    let _ = ended.send(());
    stopper.join().expect("the stopper");
    assert_eq!(status.code(), Some(0), "{how:?}: {rest}");
    drop(closed);
    let left = std::fs::read_dir(dir.join("out"))
        .expect("the directory is there")
        .count();
    assert_eq!(left, 0, "{how:?}: a cancelled task's files were made");
}

each_way!(a_cancelled_task_ends_its_file_operation_everywhere:
    native => &["run"],
    parallel => &["run", "--runtime", "parallel"],
    parallel_threads => &["run", "--runtime", "parallel"],
    interp => &["run", "--interp"],
    wasm => &["run", "--wasm"],
);

/// A trap ends a run one of whose tasks waits for a read of a pipe nothing writes to
/// (`os.file.5`): the run ends, trapped, and does not wait for the read, whether the OS does
/// the file I/O itself or the blocking executor does. Were the read not ended, the program
/// would be stopped after two minutes.
fn a_trap_ends_a_run_whose_task_waits_for_a_read(how: &[&str], way: &str) {
    use std::sync::{Arc, Mutex, mpsc};
    runtime::ensure();
    let project = repo().join("conformance/2027/main/cancelled");
    let dir = fresh_dir(
        Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("cli")
            .join(format!("trapped-{way}")),
    );
    std::fs::create_dir_all(dir.join("out")).expect("a temporary directory");
    let p = pipe(&dir, &format!("trapped-{way}"));
    let mut run = Command::new(env!("CARGO_BIN_EXE_moddil"));
    run.args(how).arg(&project).current_dir(&dir);
    if way == "threads" {
        run.env("MODDIL_FILE_IO", "threads");
    }
    let child = run
        .args(["--", "--trap", &p.path])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("moddil runs");
    let child = Arc::new(Mutex::new(Some(child)));
    let (ended, watched) = mpsc::channel::<()>();
    let stopper = {
        let child = child.clone();
        std::thread::spawn(move || {
            if watched.recv_timeout(std::time::Duration::from_secs(120))
                == Err(mpsc::RecvTimeoutError::Timeout)
                && let Some(c) = child.lock().expect("the program").as_mut()
            {
                let _ = c.kill();
            }
        })
    };
    let mut stderr = {
        let mut c = child.lock().expect("the program");
        c.as_mut().and_then(|c| c.stderr.take()).expect("a pipe")
    };
    let mut said = String::new();
    let _ = std::io::Read::read_to_string(&mut stderr, &mut said);
    let status = {
        let mut c = child.lock().expect("the program");
        c.as_mut().expect("the program").wait().expect("it ends")
    };
    let _ = ended.send(());
    stopper.join().expect("the stopper");
    assert_eq!(status.code(), Some(70), "{how:?}: {said}");
    assert!(said.contains("assertion failed"), "{said}");
}

each_way!(a_trap_ends_a_run_whose_task_waits_for_a_read:
    by_os => &["run", "--runtime", "parallel"],
    threads => &["run", "--runtime", "parallel"],
);

/// A program a test runs, stopped if the test fails before it ends.
struct Stopped(std::process::Child);

impl Drop for Stopped {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A connection the program takes nothing from is left unread once it holds its bound
/// (`os.net.2`), so its peer finds no room to write: the program takes nothing from its first
/// connection until its second says to, and the peer, writing 32 MiB, is stopped before it has
/// written half. Told to, the program takes it all. Under the parallel runtime the connection
/// is a worker's reactor's: on Linux, an `io_uring`'s.
fn a_peer_writing_faster_than_a_program_reads_is_slowed_everywhere(how: &[&str], _: &str) {
    use std::io::{ErrorKind, Write};
    use std::time::{Duration, Instant};
    runtime::ensure();
    let project = repo().join("conformance/2027/main/unread");
    // More than twice what Linux keeps for a connection nothing is taken from: some 5 MiB, in
    // the two sockets' buffers and the program's megabyte.
    const ALL: usize = 32 << 20;
    let chunk = vec![7u8; 1 << 16];
    if how.contains(&"--wasm") && node().is_none() {
        return;
    }
    let port = free_port();
    let kib = ALL >> 10;
    let mut child = Stopped(
        Command::new(env!("CARGO_BIN_EXE_moddil"))
            .args(how)
            .arg(&project)
            .args(["--", "--port", &port.to_string()])
            .args(["--kib", &kib.to_string()])
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("moddil runs"),
    );
    let child = &mut child.0;
    let start = Instant::now();
    let mut data = loop {
        match std::net::TcpStream::connect(("127.0.0.1", port)) {
            Ok(s) => break s,
            Err(_) => {
                assert!(
                    start.elapsed() < Duration::from_secs(120)
                        && child.try_wait().expect("its state").is_none(),
                    "{how:?}: the program did not listen"
                );
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    };
    let mut word = std::net::TcpStream::connect(("127.0.0.1", port)).expect("a second");
    data.set_nonblocking(true)
        .expect("a socket that does not wait");
    // Written until there is no room for half a second: then the program is told to read.
    let (mut written, mut told, mut full) = (0, false, None::<Instant>);
    let began = Instant::now();
    while written < ALL {
        assert!(began.elapsed() < Duration::from_secs(120), "{how:?}: stuck");
        match data.write(&chunk[..chunk.len().min(ALL - written)]) {
            Ok(n) => {
                written += n;
                full = None;
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                let since = *full.get_or_insert_with(Instant::now);
                if !told && since.elapsed() > Duration::from_millis(500) {
                    assert!(written < ALL / 2, "{how:?}: {written} bytes were taken");
                    word.write_all(b"read").expect("the word");
                    told = true;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(e) => panic!("{how:?}: {e}"),
        }
    }
    assert!(told, "{how:?}: the peer was never slowed");
    drop(data);
    assert_eq!(child.wait().expect("it ends").code(), Some(0), "{how:?}");
}

each_way!(
    a_peer_writing_faster_than_a_program_reads_is_slowed_everywhere,
    run_and_parallel
);

/// Connections served by tasks on executors of their own (a pinned one that polls, an affine
/// one, a pool) answer everywhere: each echoes many round trips. Under the parallel runtime
/// those executors' workers have reactors, which each connection follows its task to.
fn connections_are_served_on_executors_of_their_own_everywhere(how: &[&str], _: &str) {
    use std::io::{Read, Write};
    use std::time::{Duration, Instant};
    runtime::ensure();
    let project = repo().join("conformance/2027/main/placed");
    if how.contains(&"--wasm") && node().is_none() {
        return;
    }
    let port = free_port();
    let mut child = Stopped(
        Command::new(env!("CARGO_BIN_EXE_moddil"))
            .args(how)
            .arg(&project)
            .args(["--", "--port", &port.to_string()])
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("moddil runs"),
    );
    let child = &mut child.0;
    let start = Instant::now();
    let first = loop {
        match std::net::TcpStream::connect(("127.0.0.1", port)) {
            Ok(s) => break s,
            Err(_) => {
                assert!(
                    start.elapsed() < Duration::from_secs(120)
                        && child.try_wait().expect("its state").is_none(),
                    "{how:?}: the program did not listen"
                );
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    };
    let mut conns = vec![first];
    for _ in 0..2 {
        conns.push(std::net::TcpStream::connect(("127.0.0.1", port)).expect("another"));
    }
    for c in &conns {
        c.set_read_timeout(Some(Duration::from_secs(60)))
            .expect("a time limit");
    }
    for round in 0..200u32 {
        for (i, c) in conns.iter_mut().enumerate() {
            let sent = format!("{i}:{round:04}");
            c.write_all(sent.as_bytes()).expect("it takes them");
            let mut got = vec![0u8; sent.len()];
            c.read_exact(&mut got)
                .unwrap_or_else(|e| panic!("{how:?}: connection {i}, round {round}: {e}"));
            assert_eq!(got, sent.as_bytes(), "{how:?}");
        }
    }
    drop(conns);
    assert_eq!(child.wait().expect("it ends").code(), Some(0), "{how:?}");
}

each_way!(
    connections_are_served_on_executors_of_their_own_everywhere,
    run_and_parallel
);

/// An `http::Client`'s requests to an HTTPS server are answered on every runner: over TLS of
/// its own natively and on the MIR interpreter, and through the host's `fetch` as WASM
/// (`os.web.2`), where Node is told to trust the test CA. The server runs natively.
fn an_https_server_answers_a_client_on_every_runner(how: &[&str], _: &str) {
    use std::time::{Duration, Instant};
    runtime::ensure();
    let project = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/https");
    let port = free_port().to_string();
    let mut server = Stopped(
        Command::new(env!("CARGO_BIN_EXE_moddil"))
            .arg("run")
            .arg(&project)
            .args(["--", "--port", &port])
            .spawn()
            .expect("moddil runs"),
    );
    let start = Instant::now();
    while std::net::TcpStream::connect(("127.0.0.1", port.parse().expect("a port"))).is_err() {
        assert!(
            start.elapsed() < Duration::from_secs(300)
                && server.0.try_wait().expect("its state").is_none(),
            "the server did not listen"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    if how.contains(&"--wasm") && node().is_none() {
        return;
    }
    let out = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .args(how)
        .arg(&project)
        .args(["--", "--port", &port, "--ask", "yes"])
        .env("NODE_EXTRA_CA_CERTS", project.join("ca.pem"))
        .output()
        .expect("moddil runs");
    assert_eq!(
        out.status.code(),
        Some(0),
        "{how:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

each_way!(an_https_server_answers_a_client_on_every_runner, run);

/// A test that crashes native code fails alone: the tests run with it are run again, and the
/// crash is reported as the one test's.
#[test]
fn a_crash_in_a_native_test_fails_that_test_only() {
    let project = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/crash");
    let out = moddil(&["test"], &project);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    for line in [
        "test \"one passes\" ... ok",
        "test \"one reads through a null pointer\" ... crashed (a bug in the native backend)",
        "test \"another passes\" ... ok",
        "test \"one fails\" ... trapped",
        "2 passed, 2 failed",
    ] {
        assert!(stdout.contains(line), "{line}: {stdout}");
    }
}

/// A copy of the project `tests/<name>` in a directory of its own, as `how` names it, for a
/// run that writes beside its manifest. It reads the mod `prop` where it is.
fn project_copy(name: &str, how: &str) -> PathBuf {
    let here = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let from = here.join("tests").join(name);
    let dir = fresh_dir(
        Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("cli")
            .join(format!("{name}-{how}")),
    );
    std::fs::create_dir_all(dir.join("src")).expect("a temporary directory");
    std::fs::copy(from.join("src/lib.moddil"), dir.join("src/lib.moddil")).expect("a copy");
    let manifest = std::fs::read_to_string(from.join("moddil.toml")).expect("a manifest");
    let mods = here.join("../../mods").canonicalize().expect("the mods");
    // As a manifest writes a path: `/`, and without Windows' `\\?\`.
    let mods = mods.to_string_lossy().replace('\\', "/");
    let mods = mods.trim_start_matches("//?/");
    let manifest = manifest.replace("../../../../mods", mods);
    std::fs::write(dir.join("moddil.toml"), manifest).expect("a manifest");
    dir
}

/// A property that does not hold is told of with the smallest value found, and its test ends
/// with the trap itself; what the value was drawn with is kept, and tried first by the next
/// run, which holds for as many values as it is told (`test.property.1`, `test.property.4`,
/// `test.property.5`, `test.property.6`).
fn a_failing_value_is_kept(how: &[&str], way: &str) {
    let project = project_copy("property", way);
    let run = |more: &[&str]| {
        let out = moddil(&[how, more].concat(), &project);
        let text = [out.stdout, out.stderr].concat();
        (
            out.status.success(),
            String::from_utf8_lossy(&text).into_owned(),
        )
    };
    let (passed, first) = run(&["--hash-seed", "7"]);
    if first.contains("no Node") {
        return;
    }
    assert!(!passed, "{first}");
    for line in [
        "test \"halves add up\" ... trapped",
        "property \"halves add up\" does not hold for 1: postcondition broken at ",
        "Error: trap: postcondition broken",
        "test \"a double is even\" ... ok",
        "1 failing value kept in ",
        "1 passed, 1 failed",
    ] {
        assert!(first.contains(line), "{line}: {first}");
    }
    let kept = project.join("moddil.failures");
    let text = std::fs::read_to_string(&kept).expect("the values kept");
    assert!(
        text.contains("\"halves add up\"  # 1: postcondition broken"),
        "{text}"
    );
    // It is the first value tried, whatever the seed, and is kept once.
    let (_, second) = run(&["--hash-seed", "8", "--cases", "1"]);
    assert!(second.contains("(0 held before it"), "{second}");
    assert!(!second.contains("kept in"), "{second}");
    assert_eq!(std::fs::read_to_string(&kept).expect("kept"), text);
}

each_way!(a_failing_value_is_kept:
    native => &["test"], interp => &["test", "--interp"], wasm => &["test", "--wasm"]);

/// A mod with `contracts = "tested"` has each of its functions with contracts tested that can
/// be, and its pages say which (`test.property.8`).
#[test]
fn contracts_are_tested_unasked() {
    let project = project_copy("contracts-tested", "interp");
    let out = moddil(&["test", "--interp"], &project);
    let stdout = String::from_utf8_lossy(&out.stdout);
    for line in [
        "test \"`clamp` keeps its contract\" ... ok",
        "test \"`split` keeps its contract\" ... trapped",
        "test \"`few` keeps its contract\" ... ok",
        "test \"`Basket::add` keeps its contract\" ... ok",
        "test \"`Basket::named` keeps its contract\" ... ok",
        "property \"`picky` keeps its contract\" is not tested: only 0 of 1000 values",
        "test \"halving is written\" ... ok",
        "6 passed, 1 failed",
    ] {
        assert!(stdout.contains(line), "{line}: {stdout}");
    }
    let pages = project.join("pages");
    let run = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .args(["doc", "-o"])
        .arg(&pages)
        .arg(&project)
        .output()
        .expect("moddil runs");
    assert!(run.status.success(), "{run:?}");
    let page = std::fs::read_to_string(pages.join("contracts-tested").join("index.md"));
    let page = page.expect("a page");
    let of = |name: &str| {
        let (_, rest) = page
            .split_once(&format!("# `{name}`\n"))
            .expect("its section");
        rest.split("\n#").next().unwrap_or(rest).to_string()
    };
    for (name, tested) in [("clamp", true), ("halve", true), ("skipped", false)] {
        assert_eq!(
            of(name).contains("**Contracts tested**"),
            tested,
            "{name}: {page}"
        );
    }
}

/// A test that takes a root capability runs with the real file system, on every runner, and
/// says so (`test.cap.1`).
fn a_test_takes_a_root_capability(how: &[&str], way: &str) {
    let project = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/caps");
    let dir = fresh_dir(
        Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("cli")
            .join(format!("caps-{way}")),
    );
    std::fs::create_dir_all(dir.join("data")).expect("a temporary directory");
    let out = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .args(how)
        .arg(&project)
        .current_dir(&dir)
        .output()
        .expect("moddil runs");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if stderr.contains("no Node") {
        return;
    }
    assert!(out.status.success(), "{how:?}: {stdout}{stderr}");
    assert!(
        stdout.contains("real capabilities: FsRoot"),
        "{how:?}: {stdout}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("data/note.txt")).expect("it was written"),
        "hello",
        "{how:?}"
    );
}

each_way!(a_test_takes_a_root_capability, test);

#[test]
fn a_release_build_runs_and_splits_its_line_tables() {
    runtime::ensure();
    let path = file(
        "release.moddil",
        "fn fib(n: int) -> int { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }
        fn main() -> ExitCode { if fib(20) == 6765 { ExitCode::Config } else { ExitCode::Ok } }\n",
    );
    let exe = path.with_extension(std::env::consts::EXE_EXTENSION);
    let out = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .args(["build", "--release", "--backend", "cranelift"])
        .arg(&path)
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("moddil runs");
    let stderr = String::from_utf8_lossy(&out.stderr);
    if stderr.contains("the runtime library")
        || stderr.contains("link.exe")
        || stderr.contains("rust-lld is not in")
    {
        eprintln!("skipped: {stderr}");
        return;
    }
    assert!(out.status.success(), "{stderr}");
    assert_eq!(
        Command::new(&exe).status().expect("it runs").code(),
        Some(78)
    );
    if cfg!(target_os = "linux") {
        assert!(
            exe.with_extension("debug").exists(),
            "the line tables split off"
        );
    }
}

/// A release build's code is LLVM's, or Cranelift's where `--backend` asks for it: either
/// way a program that does the same, tasks, an isolated scope's trap and its cleanup
/// included. Where no LLVM is to be used, the build fails, and says `--backend cranelift`
/// builds it.
#[test]
fn a_release_build_is_llvms_or_cranelifts() {
    runtime::ensure();
    let path = file(
        "backends.moddil",
        "fn overflow(x: int) -> int { x * 9223372036854775807 }
fn main() -> (bool, bool, int) {
    let mut cleaned = false;
    let r = try {
        scope(|s| {
            s.spawn(|| {
                defer { cleaned = true; }
                yield_now();
            });
            s.spawn(|| overflow(2));
            0
        }, isolate: true)?
    };
    let (tx, rx) = channel::<int>(1);
    let sum = scope(|s| {
        s.spawn(|| { tx.send(20) ?! \"open\"; tx.send(22) ?! \"open\"; });
        rx.recv().unwrap_or(0) + rx.recv().unwrap_or(0)
    });
    (r.is_err(), cleaned, sum)
}\n",
    );
    let build = |name: &str, more: &[&str], llvm_dir: Option<&str>| {
        let exe = path
            .with_file_name(name)
            .with_extension(std::env::consts::EXE_EXTENSION);
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_moddil"));
        cmd.args(["build", "--release"])
            .args(more)
            .arg(&path)
            .arg("-o")
            .arg(&exe);
        if let Some(dir) = llvm_dir {
            cmd.env("MODDIL_LLVM_DIR", dir);
        }
        let out = cmd.output().expect("moddil runs");
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        (out.status.success(), stderr, exe)
    };
    let ran = |exe: &Path| {
        let out = Command::new(exe).output().expect("the built program runs");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let (ok, stderr, exe) = build("by-cranelift", &["--backend", "cranelift"], None);
    if stderr.contains("the runtime library")
        || stderr.contains("link.exe")
        || stderr.contains("rust-lld is not in")
    {
        eprintln!("skipped: {stderr}");
        return;
    }
    assert!(ok, "{stderr}");
    assert!(!stderr.contains("Cranelift"), "{stderr}");
    assert_eq!(ran(&exe), "(true, true, 42)");
    // With no LLVM a release build fails, and says how Cranelift builds it; by name, LLVM
    // is refused without that.
    let (ok, stderr, exe) = build("without", &[], Some("none"));
    assert!(!ok && !exe.exists(), "{stderr}");
    assert!(stderr.contains("MODDIL_LLVM_DIR"), "{stderr}");
    assert!(stderr.contains("`--backend cranelift`"), "{stderr}");
    let (ok, stderr, _) = build("refused", &["--backend", "llvm"], Some("none"));
    assert!(!ok && stderr.contains("MODDIL_LLVM_DIR"), "{stderr}");
    assert!(!stderr.contains("cranelift"), "{stderr}");
    // By LLVM, where there is one: by name, and by default, without a word.
    let (ok, stderr, exe) = build("by-llvm", &["--backend", "llvm"], None);
    if !ok && stderr.contains("no LLVM") {
        eprintln!("skipped: {stderr}");
        return;
    }
    assert!(ok, "{stderr}");
    assert_eq!(ran(&exe), "(true, true, 42)");
    let (ok, stderr, exe) = build("by-default", &[], None);
    assert!(ok && stderr.is_empty(), "{stderr}");
    assert_eq!(ran(&exe), "(true, true, 42)");
    // A backend is a release build's to choose.
    let out = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .args(["build", "--backend", "llvm"])
        .arg(&path)
        .output()
        .expect("moddil runs");
    assert!(!out.status.success());
}

/// A debugger stopped where a release build records a trap shows the statement that failed,
/// in a function with checks of one class at several lines: `gdb`'s frame for the function
/// that trapped (on Linux, where `gdb` is installed: a build's line tables are DWARF). By
/// Cranelift's code: LLVM's has no line tables yet.
#[cfg(target_os = "linux")]
#[test]
fn a_debugger_shows_the_line_of_the_statement_that_trapped() {
    runtime::ensure();
    if Command::new("gdb").arg("--version").output().is_err() {
        eprintln!("skipped: no gdb");
        return;
    }
    // Three overflow checks at lines 2 to 4, and the second fails.
    let path = file(
        "debugged.moddil",
        "fn pick(a: int, b: int) -> int {
    let x = a - b;
    let y = a * b;
    x + y
}
fn main() -> ExitCode {
    if pick(4000000000, 4000000000) == 0 { ExitCode::Config } else { ExitCode::Ok }
}\n",
    );
    let exe = path.with_extension("debugged");
    let out = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .args(["build", "--release", "--backend", "cranelift"])
        .arg(&path)
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("moddil runs");
    let stderr = String::from_utf8_lossy(&out.stderr);
    if stderr.contains("the runtime library") || stderr.contains("rust-lld is not in") {
        eprintln!("skipped: {stderr}");
        return;
    }
    assert!(out.status.success(), "{stderr}");
    let out = Command::new("gdb")
        .args(["-nx", "-batch"])
        .args([
            "-ex",
            "break moddil_rt_trap",
            "-ex",
            "run",
            "-ex",
            "backtrace 3",
        ])
        .arg(&exe)
        .output()
        .expect("gdb runs");
    let shown = String::from_utf8_lossy(&out.stdout);
    let frame = shown
        .lines()
        .find(|l| l.starts_with("#1 "))
        .unwrap_or_else(|| panic!("no frame of the caller: {shown}"));
    assert!(
        frame.contains("pick ()") && frame.ends_with("debugged.moddil:3"),
        "{shown}"
    );
    // Where the trap is thrown, after it is recorded, the function is at that line too.
    let out = Command::new("gdb")
        .args(["-nx", "-batch"])
        .args([
            "-ex",
            "break moddil_rt_throw",
            "-ex",
            "run",
            "-ex",
            "backtrace 24",
        ])
        .arg(&exe)
        .output()
        .expect("gdb runs");
    let shown = String::from_utf8_lossy(&out.stdout);
    let frame = shown
        .lines()
        .find(|l| l.contains(" pick ()"))
        .unwrap_or_else(|| panic!("no frame of the function that threw: {shown}"));
    assert!(frame.ends_with("debugged.moddil:3"), "{shown}");
}

/// Sends `request` to `port` on this machine, and gives the whole response.
fn exchange(port: u16, request: &str) -> String {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).expect("the server answers");
    s.set_read_timeout(Some(std::time::Duration::from_secs(30)))
        .expect("a timeout");
    s.write_all(request.as_bytes()).expect("the request goes");
    let mut out = String::new();
    s.read_to_string(&mut out).expect("a response");
    out
}

/// A port nothing listens on, for now.
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .expect("a free port")
        .port()
}

/// The tour serves HTTP for real (`os.1`, M2d's gate): it runs, creates a link, follows it,
/// and stops at a `stop` line on standard input, exiting with 0.
fn the_tour_serves(how: &[&str]) {
    use std::io::Write;
    let dir = repo().join("tour/shorty");
    let port = free_port();
    let mut child = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .arg("run")
        .args(how)
        .arg(&dir)
        .args(["--", "--port", &port.to_string()])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("moddil runs");
    // Ready once it accepts a connection.
    let start = std::time::Instant::now();
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(
            start.elapsed() < std::time::Duration::from_secs(120),
            "{how:?}: the server did not start"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let body = r#"{"url": "https://moddil.com"}"#;
    let created = exchange(
        port,
        &format!(
            "POST /links HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ),
    );
    assert!(created.starts_with("HTTP/1.1 201"), "{how:?}: {created}");
    let code = created
        .split("\"code\":\"")
        .nth(1)
        .and_then(|r| r.split('"').next())
        .expect("a code");
    let followed = exchange(
        port,
        &format!("GET /{code} HTTP/1.1\r\nHost: localhost\r\n\r\n"),
    );
    assert!(followed.starts_with("HTTP/1.1 308"), "{how:?}: {followed}");
    assert!(
        followed.contains("Location: https://moddil.com"),
        "{how:?}: {followed}"
    );
    let plain = r#"{"url": "http://moddil.com"}"#;
    let refused = exchange(
        port,
        &format!(
            "POST /links HTTP/1.1\r\nContent-Length: {}\r\n\r\n{plain}",
            plain.len()
        ),
    );
    assert!(refused.starts_with("HTTP/1.1 400"), "{how:?}: {refused}");
    let mut stdin = child.stdin.take().expect("a pipe");
    writeln!(stdin, "stop").expect("the stop goes");
    let out = child.wait_with_output().expect("it stops");
    assert!(
        out.status.success(),
        "{how:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("on the interpreter"),
        "{how:?}: it fell back to the interpreter"
    );
}

#[test]
fn the_tour_serves_natively() {
    the_tour_serves(&[]);
}

/// Under the parallel runtime its reactor brings the connections in while tasks run.
#[test]
fn the_tour_serves_in_parallel() {
    the_tour_serves(&["--runtime", "parallel"]);
}

#[test]
fn the_tour_serves_on_the_interpreter() {
    the_tour_serves(&["--interp"]);
}

#[test]
fn the_tour_serves_as_wasm() {
    if node().is_some() {
        the_tour_serves(&["--wasm"]);
    }
}

#[test]
fn fmt_check_passes_formatted_source_and_fails_the_rest() {
    let formatted = file(
        "fmt-ok.moddil",
        "fn add(a: int, b: int) -> int {\n    a + b\n}\n",
    );
    let out = moddil(&["fmt", "--check"], &formatted);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let messy = file("fmt-messy.moddil", "fn add(a:int,b:int)->int{a+b}\n");
    let out = moddil(&["fmt", "--check"], &messy);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stdout).contains("fmt-messy.moddil"));
    // --check rewrites nothing.
    assert_eq!(
        std::fs::read_to_string(&messy).unwrap(),
        "fn add(a:int,b:int)->int{a+b}\n"
    );
}

#[test]
fn fmt_rewrites_a_file_in_canonical_format() {
    let path = file("fmt-rewrite.moddil", "fn add(a:int,b:int)->int{a+b}\n");
    let out = moddil(&["fmt"], &path);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "fn add(a: int, b: int) -> int {\n    a + b\n}\n"
    );
    let again = moddil(&["fmt", "--check"], &path);
    assert!(again.status.success());
}

#[test]
fn fmt_refuses_a_named_file_that_does_not_parse() {
    let path = file("fmt-broken.moddil", "fn broken( {\n");
    let out = moddil(&["fmt"], &path);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("does not parse"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "fn broken( {\n");
}

/// Tasks whose values arrive in the order they run.
const ORDER: &str = "\
test \"in turn\" {
    let (tx, rx) = channel::<int>(3);
    scope(|s| {
        s.spawn(|| tx.send(1) ?! \"open\");
        s.spawn(|| tx.send(2) ?! \"open\");
        s.spawn(|| tx.send(3) ?! \"open\");
    });
    (rx.recv(), rx.recv(), rx.recv())  // => (Some(1), Some(2), Some(3))
}
";

#[test]
fn seeds_reorder_tasks_and_a_failure_names_its_seed() {
    let path = file("order.moddil", ORDER);
    for runner in [&[][..], &["--interp"][..], &["--wasm"][..]] {
        let args = [&["test"][..], runner].concat();
        assert!(moddil(&args, &path).status.success());
        let args = [&["test", "--seeds", "10"][..], runner].concat();
        let out = moddil(&args, &path);
        assert!(!out.status.success());
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("failed with seed 1 (`--seed 1`)"),
            "{stdout}"
        );
        // The seed it names gives that order again, and another seed another.
        for (seed, found) in [
            ("1", "found (Some(3), Some(2), Some(1))"),
            ("2", "found (Some(2), Some(1), Some(3))"),
        ] {
            let args = [&["test", "--seed", seed][..], runner].concat();
            let out = moddil(&args, &path);
            let said = String::from_utf8_lossy(&out.stderr);
            assert!(said.contains(found), "{runner:?}, seed {seed}: {said}");
        }
    }
}

#[test]
fn a_command_names_the_configuration_it_is_for() {
    // The conformance suite's project, whose tests state its defaults (`comptime.config.1`).
    let project = repo().join("conformance/2027/comptime/config");
    for runner in [&[][..], &["--interp"][..], &["--wasm"][..]] {
        let args = [&["test"][..], runner].concat();
        assert!(moddil(&args, &project).status.success(), "{runner:?}");
        // Under another configuration, the first test finds other values.
        let args = [&["test", "--configuration", "traced"][..], runner].concat();
        let out = moddil(&args, &project);
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!out.status.success(), "{runner:?}: {said}");
        assert!(said.contains("found (true, 3)"), "{runner:?}: {said}");
        // The dependency's configuration is not the command's to change.
        assert!(
            said.contains("its dependency's configuration\" ... ok"),
            "{runner:?}: {said}"
        );
    }
    let out = moddil(&["check", "--configuration", "fast"], &project);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("there is no configuration `fast`") && stderr.contains("`traced`"),
        "{stderr}"
    );
}

#[test]
fn a_diagnostic_only_some_settings_have_names_them() {
    // Types `if const` chooses, wrong in one configuration or for one target
    // (`comptime.config.check.1`).
    let project = repo().join("conformance/2027/comptime/config-types-errors");
    let out = moddil(&["check"], &project);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    for said in [
        "expected `f64`, found `bool` (in the default configuration)",
        "found `f64` (in configuration `double`)",
        "expected `u64`, found `bool` (for `Os::Browser` on `Arch::Wasm32`)",
        // Every setting has it: none is named.
        "its manifest's `[config]` declares its values\n",
    ] {
        assert!(stderr.contains(said), "{said}: {stderr}");
    }
}

/// A test that never ends, between two that pass (`--timeout`).
const LOOPS: &str = "test \"before\" {
    1 + 1  // => 2
}

test \"loops\" {
    let mut i = 0;
    loop {
        i += 1;
    }
}

test \"after\" {
    2 * 3  // => 6
}
";

#[test]
fn a_test_past_its_time_limit_is_stopped_and_the_rest_run() {
    let path = file("loops.moddil", LOOPS);
    // Each runtime on a thread of its own: each waits out the limit.
    std::thread::scope(|s| {
        for runner in [
            &[][..],
            &["--runtime=parallel"][..],
            &["--interp"][..],
            &["--wasm"][..],
        ] {
            let path = &path;
            s.spawn(move || {
                let args = [&["test", "--timeout", "500ms"][..], runner].concat();
                let out = moddil(&args, path);
                let stdout = String::from_utf8_lossy(&out.stdout);
                assert!(!out.status.success(), "{runner:?}: {stdout}");
                for line in [
                    "test \"before\" ... ok",
                    "test \"loops\" ... timed out after 500ms",
                    "test \"after\" ... ok",
                    "2 passed, 1 failed",
                ] {
                    assert!(stdout.contains(line), "{runner:?}: {stdout}");
                }
            });
        }
    });
}

#[test]
fn a_time_limit_needs_a_number_and_a_unit_of_time() {
    let path = file("loops-unit.moddil", LOOPS);
    for bad in ["5h", "fast", "0s"] {
        let out = moddil(&["test", "--timeout", bad], &path);
        assert!(!out.status.success(), "{bad}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("--timeout"),
            "{bad}"
        );
    }
}

/// A set's values in the order it iterates them, as digits.
const HASH_ORDER: &str = "use core::collections::HashSet;

test \"order\" {
    let s: HashSet<int> = [1, 2, 3, 4, 5, 6, 7, 8];
    let mut out = 0;
    for x in &s {
        out = out * 10 + *x;
    }
    out  // => 0
}
";

/// What the test above found the order to be, and the hash seed `moddil test` printed.
fn hash_order(args: &[&str], path: &PathBuf) -> (String, String) {
    let out = moddil(args, path);
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let found = stderr
        .split("found ")
        .nth(1)
        .and_then(|s| s.split_whitespace().next())
        .unwrap_or_else(|| panic!("an order: {stderr}"))
        .to_string();
    let seed = stdout
        .lines()
        .find_map(|l| l.strip_prefix("hash seed "))
        .and_then(|s| s.split_whitespace().next())
        .unwrap_or_else(|| panic!("a hash seed: {stdout}"))
        .to_string();
    (found, seed)
}

#[test]
fn a_test_run_prints_its_hash_seed_and_the_seed_fixes_map_order() {
    let path = file("hash-order.moddil", HASH_ORDER);
    // Each runtime on a thread of its own: its runs are processes, one after another.
    let orders: Vec<(String, String)> = std::thread::scope(|s| {
        let runs: Vec<_> = [&[][..], &["--interp"][..], &["--wasm"][..]]
            .into_iter()
            .map(|runner| {
                let path = &path;
                s.spawn(move || {
                    let fixed = |seed: &str| {
                        hash_order(&[&["test", "--hash-seed", seed][..], runner].concat(), path)
                    };
                    let (a, seed) = fixed("5");
                    assert_eq!(seed, "5");
                    let b = fixed("9").0;
                    // A fresh seed each run, which repeats its order when given back.
                    let (order, seed) = hash_order(&[&["test"][..], runner].concat(), path);
                    assert_eq!(fixed(&seed).0, order, "{runner:?}");
                    (a, b)
                })
            })
            .collect();
        runs.into_iter()
            .map(|r| r.join().expect("a runtime's runs"))
            .collect()
    });
    // Each seed gives every runtime, each in its own process, the same order (so one seed is
    // one order), and the two seeds different ones.
    assert!(orders.iter().all(|o| *o == orders[0]), "{orders:?}");
    assert_ne!(orders[0].0, orders[0].1);
}

/// A program whose map order comes from the deterministic runtime it installs.
const SEEDED_ORDER: &str = "use core::collections::HashSet;

fn main() -> int {
    with Runtime = Runtime::seeded(7) {
        let s: HashSet<int> = [1, 2, 3, 4, 5, 6, 7, 8];
        let mut out = 0;
        for x in &s {
            out = out * 10 + *x;
        }
        out
    }
}
";

#[test]
fn the_deterministic_runtimes_seed_is_its_hash_seed() {
    let path = file("seeded-order.moddil", SEEDED_ORDER);
    let run = |runner: &[&str]| {
        let out = moddil(&[&["run"][..], runner].concat(), &path);
        assert!(out.status.success(), "{out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let order = run(&[]);
    assert_eq!(order.len(), 8, "{order}");
    assert_eq!(run(&[]), order);
    assert_eq!(run(&["--interp"]), order);
}

#[test]
fn the_parallel_runtime_runs_tasks_at_once_natively() {
    let out = moddil(
        &["run", "--runtime", "parallel"],
        &file("par.moddil", PROGRAM),
    );
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "6765");
    let out = moddil(
        &["test", "--runtime", "parallel"],
        &file("par-order.moddil", ORDER),
    );
    // The order its tasks send in is the machine's: the test may see another.
    assert!(String::from_utf8_lossy(&out.stdout).contains("test \"in turn\""));
    let out = moddil(
        &["run", "--interp", "--runtime", "parallel"],
        &file("par-i.moddil", PROGRAM),
    );
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("runs native code"), "{stderr}");
}

#[test]
fn a_one_thread_build_runs_as_the_threaded_one_does() {
    let path = file("order-one.moddil", ORDER);
    let out = moddil(&["test", "--threads", "one"], &path);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let out = moddil(
        &["run", "--threads", "one"],
        &file("fib-one.moddil", PROGRAM),
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "6765");
    let out = moddil(&["test", "--threads", "two"], &path);
    assert!(!out.status.success());
}

#[test]
fn the_manifest_chooses_the_runtime_and_threads() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("cli-exe");
    std::fs::create_dir_all(dir.join("src")).expect("a directory");
    std::fs::write(dir.join("src/main.moddil"), "fn main() -> int { 1 }\n").expect("written");
    let manifest = |exe: &str| {
        let text = format!(
            "[mod]\nname = \"exe\"\nedition = \"2027\"\ncapabilities = [\"runtime\"]\n\n[[exe]]\nmain = \"src/main.moddil\"\n{exe}\n"
        );
        std::fs::write(dir.join("moddil.toml"), text).expect("written");
    };
    manifest("threads = \"one\"");
    assert!(moddil(&["run"], &dir).status.success());
    manifest("runtime = \"parallel\"");
    assert!(moddil(&["run"], &dir).status.success());
    let out = moddil(&["run", "--threads", "one"], &dir);
    assert!(!out.status.success());
    manifest("threads = \"eight\"");
    let out = moddil(&["run"], &dir);
    assert!(String::from_utf8_lossy(&out.stderr).contains("E0704"));
}

/// A built executable runs on the runtime its manifest's `[[exe]]` says, with its `cores`.
#[test]
fn a_built_program_runs_on_the_manifests_runtime() {
    runtime::ensure();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("cli-built-exe");
    std::fs::create_dir_all(dir.join("src")).expect("a directory");
    std::fs::write(
        dir.join("src/main.moddil"),
        "fn main() -> bool { __parallel() }\n",
    )
    .expect("written");
    let exe = dir
        .join("main")
        .with_extension(std::env::consts::EXE_EXTENSION);
    let build = |exe_lines: &str| {
        let text = format!(
            "[mod]\nname = \"exe\"\nedition = \"2027\"\ncapabilities = [\"runtime\"]\n\n[[exe]]\nmain = \"src/main.moddil\"\n{exe_lines}\n"
        );
        std::fs::write(dir.join("moddil.toml"), text).expect("written");
        Command::new(env!("CARGO_BIN_EXE_moddil"))
            .arg("build")
            .arg(&dir)
            .arg("-o")
            .arg(&exe)
            .output()
            .expect("moddil runs")
    };
    let ran = |built: Output| {
        let stderr = String::from_utf8_lossy(&built.stderr);
        if stderr.contains("the runtime library") || stderr.contains("link.exe") {
            eprintln!("skipped: {stderr}");
            return None;
        }
        assert!(built.status.success(), "{stderr}");
        let out = Command::new(&exe).output().expect("the built program runs");
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let Some(parallel) = ran(build("runtime = \"parallel\"\ncores = 3")) else {
        return;
    };
    assert_eq!(parallel, "true");
    assert_eq!(ran(build("cores = 3")).as_deref(), Some("false"));
    let refused = build("runtime = \"parallel\"\nthreads = \"one\"");
    assert!(!refused.status.success());
}

#[test]
fn doc_writes_a_page_for_each_module() {
    let path = file(
        "documented.moddil",
        "//! A documented file.

/// Doubles `x`.
pub fn twice(x: int) -> int {
    x * 2
}

fn hidden() {}
",
    );
    let out = fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("cli-doc"));
    let run = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .args(["doc", "-o"])
        .arg(&out)
        .arg(&path)
        .output()
        .expect("moddil runs");
    assert!(run.status.success(), "{run:?}");
    let page = std::fs::read_to_string(out.join("main").join("index.md")).expect("a page");
    assert!(page.contains("pub fn twice(x: int) -> int"), "{page}");
    assert!(page.contains("Doubles `x`."), "{page}");
    assert!(page.contains("A documented file."), "{page}");
    assert!(!page.contains("hidden"), "{page}");
}

/// `moddil explain` prints what the compiler writes for an item: a wrapped function's hidden
/// items and its body as the wrapper call it is, and a derive's impl, each under where it comes
/// from (`toolchain.md`).
#[test]
fn explain_prints_an_items_expansion() {
    let text = "fn plain<A, R>(f: &FnInfo, args: A, inner: impl FnOnce(A) -> R) -> R { inner(args) }\n\
                #[around(plain)]\n\
                fn add(a: int, b: int) -> int { a + b }\n\
                #[derive(Clone)]\n\
                struct P { x: int }\n";
    let path = file("explain.moddil", text);
    let out = moddil(&["explain"], &path);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}");
    // With the line its attribute is on, counted from 1.
    assert!(
        stdout.contains("// add: #[around(plain)] (") && stdout.contains("explain.moddil:2)"),
        "{stdout}"
    );
    assert!(stdout.contains("struct __Args_add<P0, P1> {"), "{stdout}");
    assert!(
        stdout.contains("plain(&__INFO_add, add::Args { a, b }, |add::Args { a, b }| { a + b })"),
        "{stdout}"
    );
    assert!(
        stdout.contains("impl __prelude::Clone for P {}"),
        "{stdout}"
    );
    assert!(
        stdout.contains("the template of `derive_clone`"),
        "{stdout}"
    );
    let only = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .arg("explain")
        .arg(&path)
        .arg("P")
        .output()
        .expect("moddil runs");
    let only = String::from_utf8_lossy(&only.stdout);
    assert!(only.contains("impl __prelude::Clone for P"), "{only}");
    assert!(!only.contains("__Args_add"), "{only}");
}

/// `moddil contracts` records each component's contract; a change that breaks it is E0709 on
/// `check`, until `moddil contracts` records it again (`dist.contract.1`).
#[test]
fn contracts_are_recorded_and_checked() {
    let dir = fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("cli-contracts"));
    std::fs::create_dir_all(dir.join("src")).expect("a directory");
    let mods = repo().join("mods");
    let mods = mods.display().to_string().replace('\\', "/");
    std::fs::write(
        dir.join("moddil.toml"),
        format!(
            "[mod]\nname = \"shop\"\nedition = \"2027\"\n\n[dependencies]\n\
             remote = {{ path = \"{mods}/remote\" }}\nserde = {{ path = \"{mods}/serde\" }}\n"
        ),
    )
    .expect("written");
    std::fs::write(dir.join("src/lib.moddil"), "").expect("written");
    let api = |body: &str| {
        std::fs::write(
            dir.join("src/api.moddil"),
            format!("#![component(server)]\n\n{body}\n"),
        )
        .expect("written");
    };
    api("pub fn price(id: int) -> int { id * 100 }");
    let out = moddil(&["contracts"], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let recorded = std::fs::read_to_string(dir.join("contracts/api.json")).expect("recorded");
    assert!(recorded.contains("\"price\""), "{recorded}");
    // Recorded again unchanged: nothing written.
    let out = moddil(&["contracts"], &dir);
    assert!(
        out.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    // An added operation keeps the contract; a changed result breaks it.
    api("pub fn price(id: int) -> int { id * 100 }\npub fn stock(id: int) -> int { id }");
    assert!(moddil(&["check"], &dir).status.success());
    api("pub fn price(id: int) -> bool { id > 0 }");
    let out = moddil(&["check"], &dir);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("E0709"), "{stderr}");
    assert!(
        stderr.contains("`price` gives `bool`, not `int`"),
        "{stderr}"
    );
    let out = moddil(&["contracts"], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(moddil(&["check"], &dir).status.success());
}

/// What `serde`'s derives refuse (`comptime.derive.reads.1`): a `#[serde(…)]` with a key it does
/// not have, a value that is not of the key's type or a path that names no function, each where
/// it is written, and an attribute that cannot apply to what it is on, by the template.
#[test]
fn serde_refuses_attributes_it_cannot_apply() {
    let dir = fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("cli-serde-refusals"));
    std::fs::create_dir_all(dir.join("src")).expect("a directory");
    let mods = repo().join("mods");
    let mods = mods.display().to_string().replace('\\', "/");
    std::fs::write(
        dir.join("moddil.toml"),
        format!(
            "[mod]\nname = \"refusals\"\nedition = \"2027\"\n\n[dependencies]\n\
             serde = {{ path = \"{mods}/serde\" }}\n"
        ),
    )
    .expect("written");
    std::fs::write(
        dir.join("src/lib.moddil"),
        include_str!("serde-refusals/lib.moddil"),
    )
    .expect("written");
    let out = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .arg("check")
        .arg(&dir)
        .output()
        .expect("moddil runs");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    for said in [
        "[E1013] Error: the value of `rename` is a string, and this is an integer",
        "[E1013] Error: the value of `default` is the path of a function: `nowhere` names none",
        "[E1013] Error: `#[serde(…)]` has no key `nonsense`",
        "[E1013] Error: the value of `skip` is nothing: the key is written alone",
        "[E1013] Error: `Styled`: `rename_all` is `camelCase`",
        "[E1013] Error: `tag` is a key of `#[serde(…)]` on an enum, and this is a struct",
        "[E1013] Error: the variant `One` of `Positional`: a variant with positional fields has \
         no names for them beside the `tag`",
        "[E1013] Error: `Both`: an `untagged` enum has no `tag` and no `content`",
        "[E1013] Error: `Alone`: `content` is written beside a `tag`",
        "[E1013] Error: the field `0` of `Placed`: a positional field is written by its place",
        "[E1013] Error: the variant `One` of `Styled2`: `rename_all` is `camelCase`",
        "[E1013] Error: the field `a` of `Fields`: `#[serde(omit_none)]` is for an `Option`",
        // A `default` function that does not give the field's type.
        "[E1013] Error: the value of `default` is a function `fn() -> String`: `standard_port` \
         is `fn() -> int`",
    ] {
        assert!(stderr.contains(said), "no {said:?} in:\n{stderr}");
    }
    assert!(stderr.contains("moddil: 13 errors"), "{stderr}");
}

/// What `cli`'s derive refuses (`mods/cli`): a field whose type is no argument's, an
/// `#[arg(…)]` that cannot apply to what it is on, and a key or a value it does not have, each
/// once, with no error after it in the impl that is not made.
#[test]
fn cli_refuses_fields_it_cannot_take() {
    let dir = fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("cli-args-refusals"));
    std::fs::create_dir_all(dir.join("src")).expect("a directory");
    let mods = repo().join("mods");
    let mods = mods.display().to_string().replace('\\', "/");
    std::fs::write(
        dir.join("moddil.toml"),
        format!(
            "[mod]\nname = \"refusals\"\nedition = \"2027\"\n\n[dependencies]\n\
             cli = {{ path = \"{mods}/cli\" }}\n"
        ),
    )
    .expect("written");
    std::fs::write(
        dir.join("src/lib.moddil"),
        include_str!("cli-args/refusals.moddil"),
    )
    .expect("written");
    let out = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .arg("check")
        .arg(&dir)
        .output()
        .expect("moddil runs");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    for said in [
        "[E1013] Error: the field `colour` of `Fields`: its type is no argument's: one is a \
         `bool`, a type read from text (`FromStr`), an `Option` or a `Vec` of one, or a type \
         that derives `Cli`",
        "[E1013] Error: the field `verbose` of `Fields`: a `bool` is a switch",
        "[E1013] Error: the field `out` of `Fields`: an `Option` has no default",
        "[E1013] Error: the field `sizes` of `Fields`: a `Vec` has no default",
        "[E1013] Error: the field `name` of `Fields`: a position has no name",
        "[E1013] Error: the field `port` of `Fields`: a refinement has no default of its own",
        "[E1013] Error: the field `action` of `Fields`: `#[arg(command)]` is written alone, on \
         an `Option` of a type that derives `Cli`",
        "[E1013] Error: the field `remote` of `Fields`: a field of a type that derives `Cli` \
         brings that type's arguments",
        "[E1013] Error: the value of `short` is a character, and this is a string",
        "[E1013] Error: `#[arg(…)]` has no key `help`",
        "[E1013] Error: `positional` is a key of `#[arg(…)]` on a field, and this is a variant",
        "[E1013] Error: the field `0` of `Action`: a variant's positional field is of a type \
         that derives `Cli`",
        "[E1013] Error: `Placed`: a struct with positional fields has no names for its arguments",
    ] {
        assert!(stderr.contains(said), "no {said:?} in:\n{stderr}");
    }
    assert!(stderr.contains("moddil: 13 errors"), "{stderr}");
}

/// A program whose arguments are a struct (`mods/cli`, `Args::parsed_env`), on every runner: it
/// runs with them, its greetings on standard output; `--help` writes the help made from the
/// doc comments there too and exits with 0; and arguments that are not the struct's write the
/// error and the usage line to standard error and exit with `ExitCode::Usage`, 64.
fn a_programs_arguments_are_a_struct_everywhere(how: &[&str], way: &str) {
    let dir = fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("cli-args-{way}")));
    std::fs::create_dir_all(dir.join("src")).expect("a directory");
    let mods = repo().join("mods");
    let mods = mods.display().to_string().replace('\\', "/");
    std::fs::write(
        dir.join("moddil.toml"),
        format!(
            "[mod]\nname = \"greet\"\nedition = \"2027\"\n\n[[exe]]\nname = \"greet\"\n\
             main = \"src/main.moddil\"\n\n[dependencies]\n\
             moddil = {{ path = \"{mods}/moddil\" }}\n"
        ),
    )
    .expect("written");
    std::fs::write(
        dir.join("src/main.moddil"),
        include_str!("cli-args/main.moddil"),
    )
    .expect("written");
    const HELP: &str = "Usage: greet [OPTIONS] <NAME>\n\nGreets someone.\n\nArguments:\n  \
        <NAME>  Who to greet.\n\nOptions:\n  -c, --count <COUNT>  How many times. [default: 1] \
        [env: GREET_COUNT]\n      --loud           Say it loudly.\n  -h, --help           Print this help.\n";
    let run_in = |args: &[&str], count: Option<&str>| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_moddil"));
        cmd.args(how).arg(&dir).arg("--").args(args);
        cmd.env_remove("GREET_COUNT");
        if let Some(n) = count {
            cmd.env("GREET_COUNT", n);
        }
        let out = cmd.output().expect("moddil runs");
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).replace("\r\n", "\n");
        (out.status.code(), text(&out.stdout), text(&out.stderr))
    };
    let run = |args: &[&str]| run_in(args, None);
    // What it wrote to standard output, and to standard error.
    let wrote = |text: &str| (Some(0), text.to_string(), String::new());
    let refused = |text: &str| (Some(64), String::new(), text.to_string());
    let (code, out, err) = run(&["ada", "-c", "2", "--loud"]);
    if err.contains("no Node") {
        eprintln!("skipped {how:?}: {err}");
        return;
    }
    assert_eq!(
        (code, out, err),
        wrote("HELLO, ADA!\nHELLO, ADA!\n"),
        "{how:?}"
    );
    assert_eq!(run(&["--help"]), wrote(HELP), "{how:?}");
    // An argument not given is what the environment says (`os.env.1`): over the default,
    // under the command line, and checked as the argument is.
    assert_eq!(
        run_in(&["ada"], Some("3")),
        wrote(&"hello, ada\n".repeat(3)),
        "{how:?}"
    );
    assert_eq!(
        run_in(&["ada", "-c", "1"], Some("3")),
        wrote("hello, ada\n"),
        "{how:?}"
    );
    assert_eq!(
        run_in(&["ada"], Some("many")),
        refused(
            "error: `--count`: `many` is no `int`\n\n\
             Usage: greet [OPTIONS] <NAME>\n\nFor more, try `--help`.\n"
        ),
        "{how:?}"
    );
    assert_eq!(
        run(&["ada", "--cuont", "2"]),
        refused(
            "error: unknown flag `--cuont`: did you mean `--count`?\n\n\
             Usage: greet [OPTIONS] <NAME>\n\nFor more, try `--help`.\n"
        ),
        "{how:?}"
    );
}

each_way!(a_programs_arguments_are_a_struct_everywhere, run);

/// The program `tests/split`, written to a directory of its own, `name`, with a topology of
/// each mode.
fn split_project(name: &str) -> PathBuf {
    let dir = fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join(name));
    std::fs::create_dir_all(dir.join("src")).expect("a directory");
    let mods = repo().join("mods");
    let mods = mods.display().to_string().replace('\\', "/");
    let write = |name: &str, text: &str| std::fs::write(dir.join(name), text).expect("written");
    write(
        "moddil.toml",
        &format!(
            "[mod]\nname = \"split\"\nedition = \"2027\"\n\n[[exe]]\nname = \"split\"\n\
             main = \"src/main.moddil\"\n\n[dependencies]\n\
             moddil = {{ path = \"{mods}/moddil\" }}\nremote = {{ path = \"{mods}/remote\" }}\n\
             serde = {{ path = \"{mods}/serde\" }}\n"
        ),
    );
    write("src/lib.moddil", include_str!("split/src/lib.moddil"));
    write("src/api.moddil", include_str!("split/src/api.moddil"));
    write("src/main.moddil", include_str!("split/src/main.moddil"));
    let port = free_port();
    write(
        "topology.toml",
        &format!(
            "[topology.dev]\nmode = \"single-process\"\napi = {{ retries = \"2\" }}\n\n\
             [topology.sim]\nmode = \"sim\"\nseed = \"3\"\napi = {{ deadline = \"5s\" }}\n\n\
             [topology.local]\nmode = \"processes\"\n\
             api = {{ address = \"127.0.0.1:{port}\", deadline = \"30s\", retries = \"1\" }}\n"
        ),
    );
    dir
}

/// `moddil run --topology` (`dist.topology.1`): a component and the rest of the program, in one
/// process and in two, the second calling the first over HTTP. The program is `tests/split`.
fn a_topology_runs_components_in_processes(topology: &str, _: &str) {
    let dir = split_project(&format!("cli-topology-{topology}"));
    let out = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .args(["run", "--topology", topology])
        .arg(&dir)
        .output()
        .expect("moddil runs");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{topology}: {stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(stdout.trim(), "42", "{topology}");
}

each_way!(a_topology_runs_components_in_processes: dev => "dev", sim => "sim", local => "local");

/// A component whose peer is not there: told of it, the call goes over the network, and fails.
#[test]
fn a_component_whose_peer_is_not_there_fails() {
    let dir = split_project("cli-topology-peer");
    let out = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .arg("run")
        .arg(&dir)
        .args([
            "--",
            "--moddil-peers",
            &format!("api=127.0.0.1:{}", free_port()),
        ])
        .output()
        .expect("moddil runs");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "1");
}

/// `moddil lock` records each mod's capabilities and C code, and `moddil audit` flags a
/// dependency that now uses `ffi` and has C code, until the lock records it (`mod.caps.2`).
#[test]
fn audit_flags_a_dependency_that_now_uses_ffi() {
    let root = fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("cli-audit"));
    let (app, lib) = (root.join("app"), root.join("lib"));
    for d in [&app, &lib] {
        std::fs::create_dir_all(d.join("src")).expect("a directory");
    }
    std::fs::write(
        app.join("moddil.toml"),
        "[mod]\nname = \"app\"\nedition = \"2027\"\n\n[dependencies]\nlib = { path = \"../lib\" }\n",
    )
    .expect("written");
    std::fs::write(
        app.join("src/lib.moddil"),
        "pub fn two() -> int { lib::one() + 1 }\n",
    )
    .expect("written");
    let lib_manifest = |extra: &str| {
        std::fs::write(
            lib.join("moddil.toml"),
            format!("[mod]\nname = \"lib\"\nedition = \"2027\"\nversion = \"1.0.0\"\n{extra}"),
        )
        .expect("written");
    };
    lib_manifest("");
    std::fs::write(lib.join("src/lib.moddil"), "pub fn one() -> int { 1 }\n").expect("written");
    let lock = moddil(&["lock"], &app);
    assert!(
        lock.status.success(),
        "{}",
        String::from_utf8_lossy(&lock.stderr)
    );
    let text = std::fs::read_to_string(app.join("moddil.lock")).expect("a lockfile");
    assert!(
        text.contains("name = \"lib\"") && text.contains("capabilities = []"),
        "{text}"
    );
    let same = moddil(&["audit"], &app);
    assert!(same.status.success());
    assert!(String::from_utf8_lossy(&same.stdout).contains("as moddil.lock records"));
    // The dependency's next version uses foreign code.
    std::fs::create_dir_all(lib.join("c")).expect("a directory");
    std::fs::write(lib.join("c/one.c"), "int one(void) { return 1; }\n").expect("written");
    lib_manifest(
        "capabilities = [\"ffi\", \"unsafe\"]\n\n[[c]]\nname = \"one\"\nsources = [\"c/one.c\"]\n",
    );
    let changed = moddil(&["audit"], &app);
    let out = String::from_utf8_lossy(&changed.stdout);
    assert!(!changed.status.success(), "{out}");
    assert!(
        out.contains("! `lib` 1.0.0 now uses `ffi` and `unsafe`"),
        "{out}"
    );
    assert!(out.contains("! `lib` 1.0.0 has new C code `one`"), "{out}");
    // Recorded, it passes again.
    assert!(moddil(&["lock"], &app).status.success());
    assert!(moddil(&["audit"], &app).status.success());
    let _ = std::fs::remove_dir_all(&root);
}

const CHECKED: &str = "\
fn total(v: &Vec<int>) -> int {
    let mut sum = 0;
    let mut i = 0;
    while i < v.len() {
        sum += v[i];
        i += 1;
    }
    sum
}

fn at(xs: &[int], i: int) -> int {
    if i < xs.len() { xs[i] } else { 0 }
}

fn first(xs: &[int]) -> int {
    if 0 < xs.len() { xs[0] } else { 0 }
}

fn main() -> int {
    let v: Vec<int> = [1, 2, 3];
    total(&v) +% at(v.as_slice(), 1) +% first(v.as_slice())
}

fn unused(xs: &[int]) -> int {
    xs[0]
}

fn generic<T: Copy>(xs: &[T]) -> T {
    xs[0]
}
";

const ENSURED: &str = "\
fn find(xs: &[int], x: int) -> int
    ensures 0 <= result
    ensures result <= xs.len()
{
    let mut i = 0;
    while i < xs.len() {
        if xs[i] == x {
            return i;
        }
        i += 1;
    }
    xs.len()
}

fn at(xs: &[int], x: int) -> int {
    let i = find(xs, x);
    if i < xs.len() { xs[i] } else { 0 }
}

fn main() -> int {
    let v: Vec<int> = [1, 2, 3];
    at(v.as_slice(), 2)
}
";

/// `moddil perf checks` lists a check removed because of what a function called ensures,
/// with the `ensures` that proves it: the index in `at`, which `find`'s result is, is not
/// negative by `find`'s first clause.
#[test]
fn perf_checks_names_the_ensures_that_proved_a_check() {
    let path = file("perf-checks-ensured.moddil", ENSURED);
    let out = moddil(&["perf", "checks"], &path);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout).replace('\\', "/");
    let name = path.display().to_string().replace('\\', "/");
    let want = format!(
        "at:\n  \
         {name}:17:23: index out of bounds: `xs[i]`: \
         removed: `ensures 0 <= result` of `find` proves it\n\
         no checks left\n\
         1 check removed by an `ensures` of a function called\n"
    );
    assert_eq!(stdout.replace("\r\n", "\n"), want);
}

/// A divisor found to be of a refinement that is never zero, and an index found to be of one
/// below the array's length; and an index of that type nothing here found to be of it.
const REFINED: &str = "type NonZero = int where self != 0;
type Index = int where 0 <= self && self < 4;

fn share(n: int, d: int) -> int with fail(RefinementError) {
    let by = NonZero::new(d)?;
    n % by
}

fn pick(a: &[int; 4], n: int) -> int {
    match n {
        i: Index => a[i],
        _ => 0,
    }
}

fn given(a: &[int; 4], i: Index) -> int {
    a[i]
}

fn main() -> int {
    let a = [1, 2, 3, 4];
    share(7, 2) ?! \"not zero\" +% pick(&a, 3) +% given(&a, 2)
}
";

/// `moddil perf checks` lists a check removed because of a refinement's predicate, with the
/// refinement: the remainder by a `NonZero` just made, and the index a pattern of `Index`
/// matched. The index that is only a parameter of the type is left, as a refined value is
/// not known to be within its predicate by its type.
#[test]
fn perf_checks_names_the_refinement_that_proved_a_check() {
    let path = file("perf-checks-refined.moddil", REFINED);
    let out = moddil(&["perf", "checks"], &path);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout).replace('\\', "/");
    let name = path.display().to_string().replace('\\', "/");
    let want = format!(
        "share:\n  \
         {name}:6:5: division by zero: `n % by`: \
         removed: `where self != 0` of `NonZero` proves it\n\
         pick:\n  \
         {name}:11:21: index out of bounds: `a[i]`: \
         removed: `where 0 <= self && self < 4` of `Index` proves it\n\
         given:\n  \
         {name}:17:5: index out of bounds: `a[i]`: nothing before it bounds the index\n\
         1 check left in 1 function\n\
         2 checks removed by a refinement's predicate\n"
    );
    assert_eq!(stdout.replace("\r\n", "\n"), want);
}

/// `moddil perf checks` lists each check left in the mod's functions with its place and why:
/// the sum's overflow in `total` (not the index under the comparison with `len`, nor the
/// counter's step), the index that may be negative in `at`, and nothing of `first`. A
/// function nothing reaches is listed if it has no type parameter (`unused`, not `generic`).
#[test]
fn perf_checks_lists_the_checks_left_and_why() {
    let path = file("perf-checks.moddil", CHECKED);
    let out = moddil(&["perf", "checks"], &path);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout).replace('\\', "/");
    let name = path.display().to_string().replace('\\', "/");
    let want = format!(
        "total:\n  \
         {name}:5:9: overflow: `sum += v[i]`: nothing before it bounds the operands enough\n\
         at:\n  \
         {name}:12:23: index out of bounds: `xs[i]`: \
         nothing before it shows the index is not negative\n\
         unused:\n  \
         {name}:25:5: index out of bounds: `xs[0]`: \
         nothing before it shows the index is below the length\n\
         3 checks left in 3 functions\n"
    );
    assert_eq!(stdout.replace("\r\n", "\n"), want);

    let of = |function: &str| {
        Command::new(env!("CARGO_BIN_EXE_moddil"))
            .args(["perf", "checks"])
            .arg(&path)
            .arg(function)
            .output()
            .expect("moddil runs")
    };
    let out = of("first");
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "no checks left"
    );

    let out = of("missing");
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("`missing` is not a function"), "{stderr}");
}

/// What `program` (a `moddil` or a Node command) writes to standard output when given `input`
/// on standard input, which is then closed, and its exit code.
fn piped(mut program: Command, input: &str) -> (String, Option<i32>) {
    use std::io::Write;
    let mut child = program
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("it runs");
    let mut stdin = child.stdin.take().expect("a pipe");
    stdin.write_all(input.as_bytes()).expect("the input goes");
    drop(stdin);
    let out = child.wait_with_output().expect("it ends");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        out.status.code(),
    )
}

/// The terminal is a connection (`os.term.1`), on each runner: what standard input brings
/// arrives on it and what is sent to it goes to standard output, in order; a pipe has no size
/// and no raw mode; and standard input ending ends the connection's arrivals. As WASM the
/// program is a built package run by Node, whose standard input is the program's.
#[test]
fn a_program_reads_and_writes_its_terminal() {
    let project = repo().join("conformance/2027/main/terminal");
    let runners: [&[&str]; 3] = [&[], &["--interp"], &["--runtime", "parallel"]];
    for how in runners {
        let run = || {
            let mut c = Command::new(env!("CARGO_BIN_EXE_moddil"));
            c.arg("run").args(how).arg(&project);
            c
        };
        let (out, code) = piped(run(), "hi!q zz");
        assert_eq!(
            (out.as_str(), code),
            ("raw -1 size 0\nHI!\n3 written\n", Some(0)),
            "{how:?}"
        );
        let (out, code) = piped(run(), "abc");
        assert_eq!(
            (out.as_str(), code),
            ("raw -1 size 0\nABC", Some(70)),
            "{how:?}"
        );
    }
    let Some(node) = node() else {
        return;
    };
    let dir = fresh_dir(PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("terminal"));
    let built = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .args(["build", "--wasm"])
        .arg(&project)
        .arg("-o")
        .arg(dir.join("terminal.mjs"))
        .output()
        .expect("moddil runs");
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let mut run = Command::new(node);
    run.arg(dir.join("terminal.mjs"));
    let (out, code) = piped(run, "hi!q zz");
    assert_eq!(
        (out.as_str(), code),
        ("raw -1 size 0\nHI!\n3 written\n", Some(0)),
        "as WASM"
    );
}

/// `moddil events` lists the log's interned events of a program's mods (`obs.log.3`): each
/// once, with its number, its level, its mod and its text, and `out` after one the mod's
/// `LOG_LEVEL` compiles out (`obs.log.4`). An event of a text that is no literal is not one.
#[test]
fn events_lists_the_interned_events() {
    let project = repo().join("conformance/2027/prelude/log-events");
    let out = moddil(&["events"], &project);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}");
    let lines: Vec<&str> = stdout.lines().collect();
    let numbered = |rest: &str| {
        lines
            .iter()
            .filter(|l| {
                l.split_once(' ').is_some_and(|(id, r)| {
                    id.len() == 16 && id.chars().all(|c| c.is_ascii_hexdigit()) && r == rest
                })
            })
            .count()
    };
    assert_eq!(
        numbered(r#"debug log-events "never {}" out"#),
        1,
        "{stdout}"
    );
    // Logged in three places, listed once; the same text at another level is another event.
    assert_eq!(numbered(r#"info log-events "order {}""#), 1, "{stdout}");
    assert_eq!(numbered(r#"warn log-events "order {}""#), 1, "{stdout}");
    assert_eq!(
        numbered(r#"info log-events "order {} at {} {{ok}} {} for {}""#),
        1,
        "{stdout}"
    );
    assert!(!stdout.contains("made"), "{stdout}");
}

/// The generic code of a mod checked before is checked for the types a program gives it: the
/// walk of the program's instances goes through that mod's generic functions, and leaves
/// alone only those with no type parameters, which were walked with the mod.
#[test]
fn generic_code_of_a_mod_checked_before_is_checked_for_the_program() {
    let root = fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("cli-kept-generic"));
    let (app, lib) = (root.join("app"), root.join("lib"));
    for d in [&app, &lib] {
        std::fs::create_dir_all(d.join("src")).expect("a directory");
    }
    write(
        app.join("moddil.toml"),
        "[mod]\nname = \"app\"\nedition = \"2027\"\n\n[dependencies]\nlib = { path = \"../lib\" }\n",
    );
    write(
        lib.join("moddil.toml"),
        "[mod]\nname = \"lib\"\nedition = \"2027\"\n",
    );
    write(
        lib.join("src/lib.moddil"),
        "pub fn plain() -> int { through(1) }\n\nfn through(n: int) -> int { n }\n\n\
         pub fn grow<T>(n: int, x: T) -> int {\n    \
         if n == 0 { 0 } else { grow::<Option<T>>(n - 1, Some(x)) }\n}\n",
    );
    let check = |text: &str| {
        write(app.join("src/lib.moddil"), text);
        let out = Command::new(env!("CARGO_BIN_EXE_moddil"))
            .arg("check")
            .arg(&app)
            .env("MODDIL_CACHE", root.join("cache"))
            .output()
            .expect("moddil runs");
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    };
    // `lib` is checked here, with nothing that reaches `grow`.
    let (ok, stderr) = check("pub fn f() -> int { lib::plain() }\n");
    assert!(ok, "{stderr}");
    let (ok, stderr) = check("pub fn f() -> int { lib::plain() + 1 }\n");
    assert!(ok, "{stderr}");
    // And here it is trusted, and `grow` is reached with types that have no end.
    let (ok, stderr) = check("pub fn f() -> int { lib::plain() + lib::grow(3, 1) }\n");
    assert!(!ok && stderr.contains("E0211"), "{stderr}");
}

/// A run's and a test's code is kept a mod at a time: after a change to the program's own
/// mod, the code of the mod it depends on and the prelude's are read from the cache and its
/// own is generated; after a change to the mod it depends on, that mod's is generated and
/// its own read. Each time a trap is reported where it is now, in the code that was
/// generated and in the code that was read: a trap of a mod's own, and one of the prelude's
/// reported where the mod calls it, whose sites' numbers and lines the change moved.
#[test]
fn a_mods_code_is_kept_until_what_it_is_made_from_changes() {
    if !cfg!(all(
        target_arch = "x86_64",
        any(windows, target_os = "linux")
    )) {
        return;
    }
    let root = fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("cli-code-parts"));
    let (app, lib) = (root.join("app"), root.join("lib"));
    std::fs::create_dir_all(app.join("src")).expect("a directory");
    std::fs::create_dir_all(lib.join("src")).expect("a directory");
    write(
        app.join("moddil.toml"),
        "[mod]\nname = \"app\"\nedition = \"2027\"\n\n[[exe]]\nmain = \"src/main.moddil\"\n\n\
         [dependencies]\nlib = { path = \"../lib\" }\n",
    );
    write(
        lib.join("moddil.toml"),
        "[mod]\nname = \"lib\"\nedition = \"2027\"\n",
    );
    // `lib`: a trap of its own (line 2), and one of the prelude's reported where it calls
    // (line 11). `before` is lines put before them, and `halved` what `halved` gives.
    let lib_text = |before: &str, halved: &str| {
        format!(
            "{before}pub fn halved(n: int, by: int) -> int {{\n    {halved}\n}}\n\n\
             pub fn through(n: int) -> int {{\n    let a = halved(n, 2);\n    halved(a, n - 4)\n}}\n\n\
             pub fn past(xs: &Vec<int>) -> int {{\n    xs[xs.len()]\n}}\n\n\
             pub fn apply<F: Fn(int) -> int>(f: F, n: int) -> int {{\n    f(n) + 1\n}}\n"
        )
    };
    // `app`: each test calls `first`, whose checks are the sites before its own; a trap of
    // its own (line 7), and one of the prelude's reported where it calls (line 35).
    let app_text = |before: &str, first: &str| {
        format!(
            "{before}fn first(n: int) -> int {{\n    {first}\n}}\n\n\
             fn own(n: int) -> int {{\n    let xs = [1, 2, 3];\n    xs[n]\n}}\n\n\
             fn main() -> int {{\n    first(1) + lib::through(4)\n}}\n\n\
             test \"in lib\" {{\n    first(1);\n    lib::through(4);\n}}\n\n\
             test \"in app, called by lib\" {{\n    first(1);\n    lib::apply(|k: int| own(k), 7);\n}}\n\n\
             test \"in the prelude, called by lib\" {{\n    first(1);\n    \
             let mut xs: Vec<int> = Vec::new();\n    xs.push(1);\n    lib::past(&xs);\n}}\n\n\
             test \"in the prelude, called by app\" {{\n    first(1);\n    \
             let mut xs: Vec<int> = Vec::new();\n    xs.push(1);\n    xs[3];\n}}\n\n\
             test \"observed\" {{\n    lib::apply(|k: int| k * 2, first(1)) // => 5\n}}\n"
        )
    };
    // What a command says: where each trap is reported (a file's name and a line), and for
    // each part of the code, the mods whose code was generated and those whose was read.
    let moddil = |command: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_moddil"))
            .args(["--timings", command])
            .arg(&app)
            .env("MODDIL_CACHE", root.join("cache"))
            .output()
            .expect("moddil runs");
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        let mut traps: Vec<String> = (stdout.lines().chain(stderr.lines()))
            .filter_map(|l| l.trim().strip_prefix("╭─[ ")?.strip_suffix(" ]"))
            .map(|at| {
                let mut parts = at.rsplitn(3, ':');
                let (_, line, file) = (parts.next(), parts.next(), parts.next());
                let file = file
                    .unwrap_or_default()
                    .rsplit('/')
                    .next()
                    .unwrap_or_default();
                format!("{file}:{}", line.unwrap_or_default())
            })
            .collect();
        traps.sort();
        let mods = |part: &str| -> Vec<String> {
            let inside = part.split_once('(').map_or("", |(_, rest)| rest);
            let names = inside.split_once(':').map_or("", |(names, _)| names);
            names
                .split(", ")
                .filter(|n| !n.is_empty())
                .map(str::to_string)
                .collect()
        };
        let (mut generated, mut read) = (Vec::new(), Vec::new());
        for line in stderr.lines() {
            if let Some(parts) = line.strip_prefix("timings: the code of ")
                && let Some((made, kept)) = parts.split_once(" generated, of ")
            {
                generated.extend(mods(made));
                read.extend(mods(kept));
            }
        }
        for names in [&mut generated, &mut read] {
            names.sort();
            names.dedup();
        }
        (traps, generated, read, format!("{stdout}\n{stderr}"))
    };
    let names = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
    write(lib.join("src/lib.moddil"), &lib_text("", "n / by"));
    write(app.join("src/main.moddil"), &app_text("", "n + 1"));
    let (traps, generated, read, said) = moddil("test");
    assert_eq!(
        traps,
        names(&[
            "lib.moddil:11",
            "lib.moddil:2",
            "main.moddil:35",
            "main.moddil:7"
        ]),
        "{said}"
    );
    assert_eq!(generated, names(&["app", "lib", "the prelude"]), "{said}");
    assert!(said.contains("1 passed, 4 failed"), "{said}");
    let _ = read;
    // The program's own mod changed: three lines before, and `first` with checks of its
    // own, so its sites are more and its lines later. Its code alone is generated.
    write(
        app.join("src/main.moddil"),
        &app_text(
            "// One,\n// two,\n// three.\n",
            "let xs = [n, n]; xs[n] / n + 1",
        ),
    );
    let (traps, generated, read, said) = moddil("test");
    assert_eq!(
        traps,
        names(&[
            "lib.moddil:11",
            "lib.moddil:2",
            "main.moddil:10",
            "main.moddil:38"
        ]),
        "{said}"
    );
    assert_eq!(generated, names(&["app"]), "{said}");
    assert_eq!(read, names(&["lib", "the prelude"]), "{said}");
    assert!(said.contains("1 passed, 4 failed"), "{said}");
    // The mod it depends on changed: two lines before, and `halved` as other code. That
    // mod's code is generated, and the program's own is read.
    write(
        lib.join("src/lib.moddil"),
        &lib_text("// One,\n// two.\n", "let m = n + 1; (m - 1) / by"),
    );
    let (traps, generated, read, said) = moddil("test");
    assert_eq!(
        traps,
        names(&[
            "lib.moddil:13",
            "lib.moddil:4",
            "main.moddil:10",
            "main.moddil:38"
        ]),
        "{said}"
    );
    assert_eq!(generated, names(&["lib"]), "{said}");
    // (And the other mod's own, for the test that reaches only a function of it whose
    // lines moved and no more: where a site is goes with the program, not with the code.)
    assert_eq!(read, names(&["app", "lib", "the prelude"]), "{said}");
    assert!(said.contains("1 passed, 4 failed"), "{said}");
    // A run: what it reaches of the same mods, its own entry. A second reads the program
    // whole; and after its own mod's lines moved and no more, all its code is read: where
    // a site is goes with the program, not with the code.
    let (traps, _, _, said) = moddil("run");
    assert_eq!(traps, names(&["lib.moddil:4"]), "{said}");
    let (traps, generated, read, said) = moddil("run");
    assert_eq!(traps, names(&["lib.moddil:4"]), "{said}");
    assert!(generated.is_empty() && read.is_empty(), "{said}");
    assert!(
        said.contains("timings: the code from the cache, read in "),
        "{said}"
    );
    write(
        app.join("src/main.moddil"),
        &app_text("// One.\n", "let xs = [n, n]; xs[n] / n + 1"),
    );
    let (traps, generated, read, said) = moddil("run");
    assert_eq!(traps, names(&["lib.moddil:4"]), "{said}");
    assert!(generated.is_empty(), "{said}");
    assert_eq!(read, names(&["app", "lib"]), "{said}");
}

/// The two mods of the tests of code kept a mod at a time, in `root`: `app`, whose `main` is
/// `main`, with `before` written before its code, and `lib`, with `lib_before` before its
/// own and `halved` what its `halved` gives. `lib` traps in `halved` (its line 2 where
/// nothing is before), and has a trap of the prelude's reported where it calls (line 11);
/// `app` has one of its own (`own`, line 3) and one of the prelude's where it calls.
fn two_mods(root: &Path, before: &str, main: &str, lib_before: &str, halved: &str) -> PathBuf {
    let (app, lib) = (root.join("app"), root.join("lib"));
    std::fs::create_dir_all(app.join("src")).expect("a directory");
    std::fs::create_dir_all(lib.join("src")).expect("a directory");
    write(
        app.join("moddil.toml"),
        "[mod]\nname = \"app\"\nedition = \"2027\"\n\n[[exe]]\nmain = \"src/main.moddil\"\n\n\
         [dependencies]\nlib = { path = \"../lib\" }\n",
    );
    write(
        lib.join("moddil.toml"),
        "[mod]\nname = \"lib\"\nedition = \"2027\"\n",
    );
    write(
        lib.join("src/lib.moddil"),
        &format!(
            "{lib_before}pub fn halved(n: int, by: int) -> int {{\n    {halved}\n}}\n\n\
             pub fn through(n: int) -> int {{\n    let a = halved(n, 2);\n    halved(a, n - 4)\n}}\n\n\
             pub fn past(xs: &Vec<int>) -> int {{\n    xs[xs.len()]\n}}\n\n\
             pub fn apply<F: Fn(int) -> int>(f: F, n: int) -> int {{\n    f(n) + 1\n}}\n"
        ),
    );
    write(
        app.join("src/main.moddil"),
        &format!(
            "{before}fn own(n: int) -> int {{\n    let xs = [1, 2, 3];\n    xs[n]\n}}\n\n\
             fn one() -> Vec<int> {{\n    let mut xs: Vec<int> = Vec::new();\n    xs.push(1);\n    xs\n}}\n\n\
             fn main() {{\n    {main}\n}}\n"
        ),
    );
    app
}

/// What a command said of where a trap was (each a file's name and a line), and of the mods
/// whose code it generated and those whose code it read (`--timings`).
fn traps_and_parts(stdout: &str, stderr: &str) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut traps: Vec<String> = (stdout.lines().chain(stderr.lines()))
        .filter_map(|l| {
            // As a command reports it, or as a built program does.
            let l = l.trim();
            (l.strip_prefix("╭─[ ").and_then(|l| l.strip_suffix(" ]"))).or(l.strip_prefix("at "))
        })
        .map(|at| {
            let mut parts = at.rsplitn(3, ':');
            let (_, line, file) = (parts.next(), parts.next(), parts.next());
            let file = file.unwrap_or_default();
            let file = file.rsplit(['/', '\\']).next().unwrap_or_default();
            format!("{file}:{}", line.unwrap_or_default())
        })
        .collect();
    traps.sort();
    let mods = |part: &str| -> Vec<String> {
        let inside = part.split_once('(').map_or("", |(_, rest)| rest);
        let names = inside.split_once(':').map_or("", |(names, _)| names);
        (names.split(", ").filter(|n| !n.is_empty()))
            .map(str::to_string)
            .collect()
    };
    let (mut generated, mut read) = (Vec::new(), Vec::new());
    for line in stderr.lines() {
        if let Some(parts) = line.strip_prefix("timings: the code of ")
            && let Some((made, kept)) = parts.split_once(" generated, of ")
        {
            generated.extend(mods(made));
            read.extend(mods(kept));
        }
    }
    for names in [&mut generated, &mut read] {
        names.sort();
        names.dedup();
    }
    (traps, generated, read)
}

/// A debug build's code is kept a mod at a time, as a run's is: after a change to the
/// program's own mod its object alone is compiled, and after a change to the mod it depends
/// on, that one's; the objects are linked with the program's tables. The program built
/// traps where one built as one object does (`MODDIL_CODE_PARTS=off`), in each mod's code
/// and in the prelude's called from each, whatever lines and sites the change moved.
#[test]
fn a_builds_code_is_kept_a_mod_at_a_time() {
    if cfg!(all(
        target_arch = "x86_64",
        any(windows, target_os = "linux")
    )) {
        builds_keep_a_mod_at_a_time(false);
    }
}

/// A release build's is too, by LLVM (where one is installed): an object for each mod, and
/// a small function of another mod copied into a mod's module for LLVM to inline, so the
/// mod's object is made again when that function changes, and the program built does what
/// the function does now.
#[test]
fn a_release_builds_code_is_kept_a_mod_at_a_time() {
    let here = cfg!(all(
        target_arch = "x86_64",
        any(windows, target_os = "linux")
    ));
    if here && moddil_llvm::version().is_some() {
        builds_keep_a_mod_at_a_time(true);
    }
}

fn builds_keep_a_mod_at_a_time(release: bool) {
    let dir = if release {
        "cli-release-parts"
    } else {
        "cli-build-parts"
    };
    let root = fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join(dir));
    let exe = |name: &str| root.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    // The program built from parts and as one object, and run: where it trapped, which
    // mods' code was generated and which read, and that both say and exit the same.
    let build = |app: &Path| {
        let mut ran = Vec::new();
        let mut said = (Vec::new(), Vec::new());
        for (name, whole) in [("parts", false), ("whole", true)] {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_moddil"));
            cmd.args(["--timings", "build"])
                .arg(app)
                .arg("-o")
                .arg(exe(name))
                .env("MODDIL_CACHE", root.join("cache"));
            if release {
                cmd.arg("--release");
            }
            if whole {
                cmd.env("MODDIL_CODE_PARTS", "off");
            }
            let out = cmd.output().expect("moddil runs");
            let stderr = String::from_utf8_lossy(&out.stderr).to_string();
            assert!(out.status.success(), "{stderr}");
            if !whole {
                let (_, generated, read) = traps_and_parts("", &stderr);
                said = (generated, read);
            }
            let out = Command::new(exe(name)).output().expect("it runs");
            let (stdout, stderr) = (
                String::from_utf8_lossy(&out.stdout).to_string(),
                String::from_utf8_lossy(&out.stderr).to_string(),
            );
            let (traps, ..) = traps_and_parts(&stdout, &stderr);
            ran.push((traps, format!("{stdout}\n{stderr}"), out.status.code()));
        }
        assert_eq!(ran[0], ran[1], "parts, then whole");
        assert_eq!(ran[0].2, Some(70), "{ran:?}");
        (ran.remove(0).0, said.0, said.1)
    };
    let names = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
    let has = |names: &[String], name: &str| names.iter().any(|n| n == name);
    // A trap in the other mod's code.
    let in_lib = "lib::through(4); let xs = one(); own(xs[0]);";
    let app = two_mods(&root, "", in_lib, "", "n / by");
    let (traps, generated, _) = build(&app);
    assert_eq!(traps, names(&["lib.moddil:2"]));
    assert!(
        has(&generated, "app") && has(&generated, "lib"),
        "{generated:?}"
    );
    // The same, built again: found whole, nothing said of the parts.
    let (traps, generated, read) = build(&app);
    assert_eq!(traps, names(&["lib.moddil:2"]));
    assert!(generated.is_empty() && read.is_empty());
    // The program's own mod changed, its lines and its sites moved: a trap in its own code,
    // called from the other's, whose code is read.
    let in_app = "let xs = one(); own(xs[0] - 1); lib::apply(|k: int| own(k), 7); lib::through(4);";
    let app = two_mods(&root, "// One,\n// two.\n", in_app, "", "n / by");
    let (traps, generated, read) = build(&app);
    assert_eq!(traps, names(&["main.moddil:5"]));
    assert!(
        has(&generated, "app") && !has(&generated, "lib"),
        "{generated:?}"
    );
    assert!(has(&read, "lib"), "{read:?}");
    // The mod it depends on changed: its own code is read, and the trap in the other's is
    // where it is now.
    let in_lib = "let xs = one(); own(xs[0] - 1); lib::apply(|k: int| k, 7); lib::through(4);";
    let app = two_mods(&root, "// One,\n// two.\n", in_lib, "", "n / by");
    build(&app);
    let app = two_mods(
        &root,
        "// One,\n// two.\n",
        in_lib,
        "// One.\n",
        "let m = n + 1; (m - 1) / by",
    );
    let (traps, generated, read) = build(&app);
    assert_eq!(traps, names(&["lib.moddil:3"]));
    assert!(has(&generated, "lib"), "{generated:?}");
    // (A release build's own object has the other's small functions copied in, so it is
    // made again too.)
    if !release {
        assert!(!has(&generated, "app"), "{generated:?}");
        assert!(has(&read, "app"), "{read:?}");
    }
    // The prelude's traps, reported where each mod calls: in the other mod, then in its own.
    let past = "let xs = one(); lib::past(&xs);";
    let app = two_mods(&root, "// One.\n", past, "// One.\n", "n / by");
    let (traps, ..) = build(&app);
    assert_eq!(traps, names(&["lib.moddil:12"]));
    let past = "let xs = one(); lib::through(6); xs[3];";
    let app = two_mods(&root, "// One.\n", past, "// One.\n", "n / by");
    let (traps, generated, read) = build(&app);
    assert_eq!(traps, names(&["main.moddil:14"]));
    assert!(
        has(&generated, "app") && !has(&generated, "lib"),
        "{generated:?}"
    );
    assert!(has(&read, "lib"), "{read:?}");
    // A small function of the other mod, which a release build inlines where the program's
    // own mod calls it: once it changes, the program does what it does now.
    let asks = "let xs = one(); if lib::halved(8, 4) == 2 { xs[5]; } lib::through(4);";
    let app = two_mods(&root, "// One.\n", asks, "// One.\n", "n / by");
    let (traps, ..) = build(&app);
    assert_eq!(traps, names(&["main.moddil:14"]));
    let app = two_mods(&root, "// One.\n", asks, "// One.\n", "n / by + 1");
    let (traps, generated, _) = build(&app);
    assert_eq!(traps, names(&["lib.moddil:3"]));
    assert!(has(&generated, "lib"), "{generated:?}");
}

/// A mod checked before, the same to its last byte with the same dependencies, is not checked
/// again: what was found in it is kept in the cache of checked mods, whatever directory it is
/// read from, and shown as a check shows it. One that changed, or that depends on one that
/// did, is checked.
/// A program kept whole (its items, its effects and what its check found) tests as one that
/// is collected and checked: the functions it reaches are checked from the kept items.
#[test]
fn a_program_kept_whole_tests_as_it_did() {
    let root = fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("cli-kept"));
    let (app, lib) = (root.join("app"), root.join("lib"));
    for d in [&app, &lib] {
        std::fs::create_dir_all(d.join("src")).expect("a directory");
    }
    write(
        app.join("moddil.toml"),
        "[mod]\nname = \"app\"\nedition = \"2027\"\n\n[dependencies]\nlib = { path = \"../lib\" }\n",
    );
    // `double`'s effects are inferred: its body is checked when the test reaches it.
    write(
        app.join("src/lib.moddil"),
        "pub fn two() -> int { lib::one() + 1 }\n\nfn double(n: int) -> int { n * 2 }\n\n\
         test \"two doubled is four\" {\n    assert(double(two()) == 4);\n}\n",
    );
    write(
        lib.join("moddil.toml"),
        "[mod]\nname = \"lib\"\nedition = \"2027\"\ncapabilities = [\"unsafe\"]\n",
    );
    // `one` is 1 if what it makes comes from the allocator it installs: that a program
    // installs one is found in the bodies of the mod beneath, and kept with it.
    write(
        lib.join("src/lib.moddil"),
        "use core::atomic::{self, Ordering};\nuse core::cell::UnsafeCell;\n\n\
         struct Counting {\n    n: UnsafeCell<int>,\n}\n\n\
         impl Alloc for Counting {\n    \
         fn alloc(&self, size: int, align: int) -> *mut u8 with fail(OutOfMemory) {\n        \
         unsafe(\"the count is this allocator's\") {\n            \
         atomic::fetch_add(self.n.get(), 1, Ordering::SeqCst);\n        }\n        \
         System.alloc(size, align)?\n    }\n\n    \
         fn free(&self, p: *mut u8, size: int, align: int) {\n        \
         System.free(p, size, align)\n    }\n}\n\n\
         pub fn one() -> int {\n    let c = Counting { n: UnsafeCell::new(0) };\n    \
         with Alloc = &c {\n        let mut v: Vec<int> = Vec::new();\n        v.push(1);\n    }\n    \
         if c.n.into_inner() > 0 { 1 } else { 0 }\n}\n",
    );
    let test = |off: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_moddil"));
        cmd.args(["--timings", "test"])
            .arg(&app)
            .env("MODDIL_CACHE", root.join("cache"));
        if off {
            cmd.env("MODDIL_CACHE_CHECKED", "off");
        }
        let out = cmd.output().expect("moddil runs");
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        let kept = stderr.lines().any(|l| l.ends_with(", 0 checked"));
        // A test's line without how long it took.
        let lines: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| !l.starts_with("hash seed "))
            .map(|l| l.split(" (").next().unwrap_or(l).to_string())
            .collect();
        (out.status.success(), lines, kept, stderr)
    };
    let (ok, checked, _, stderr) = test(true);
    assert!(ok, "{checked:?}\n{stderr}");
    assert!(
        checked.iter().any(|l| l.contains("1 passed")),
        "{checked:?}"
    );
    // Kept by the first, read by the second.
    test(false);
    let (ok, again, kept, stderr) = test(false);
    assert!(ok && kept, "{again:?}\n{stderr}");
    assert_eq!(again, checked);
    // Found whole, and run where none of its code is kept: the bodies the test reaches are
    // read from what was kept of the mod beneath, which is read then.
    let out = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .args(["--timings", "test", "--interp"])
        .arg(&app)
        .env("MODDIL_CACHE", root.join("cache"))
        .output()
        .expect("moddil runs");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(
        stderr.lines().any(|l| l.ends_with(", 0 checked")),
        "{stderr}"
    );
    assert!(stdout.contains("1 passed"), "{stdout}");
    // The mod changed: it is collected on what was kept of the mod it depends on, whose
    // items it names, and what it now says is found.
    write(
        app.join("src/lib.moddil"),
        "pub fn two() -> int { lib::one() + 1 }\n\nfn double(n: int) -> int { n * 2 }\n\n\
         test \"two doubled is five\" {\n    assert(double(two()) == 5);\n}\n",
    );
    let (ok, changed, kept, stderr) = test(false);
    assert!(!ok && !kept, "{changed:?}\n{stderr}");
    assert!(
        changed.iter().any(|l| l.contains("0 passed, 1 failed")),
        "{changed:?}"
    );
    write(
        app.join("src/lib.moddil"),
        "pub fn two() -> int { lib::one() + true }\n",
    );
    let (ok, _, _, stderr) = test(false);
    assert!(!ok && stderr.contains("E0201"), "{stderr}");
}

/// The code a build generated is kept: a second build of the program as it is links it, and
/// one of the program changed generates its own.
#[test]
fn a_second_build_links_the_code_the_first_generated() {
    let dir = fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("cli-made"));
    std::fs::create_dir_all(dir.join("src")).expect("a directory");
    write(
        dir.join("moddil.toml"),
        "[mod]\nname = \"exe\"\nedition = \"2027\"\n\n[[exe]]\nmain = \"src/main.moddil\"\n",
    );
    let exe = dir.join(format!("made{}", std::env::consts::EXE_SUFFIX));
    // Whether the build's code was the cache's, and what the program built exits with.
    let build = |main: &str, off: bool| {
        write(dir.join("src/main.moddil"), main);
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_moddil"));
        cmd.args(["--timings", "build"])
            .arg(&dir)
            .arg("-o")
            .arg(&exe)
            .env("MODDIL_CACHE", dir.join("cache"));
        if off {
            cmd.env("MODDIL_CACHE_CHECKED", "off");
        }
        let out = cmd.output().expect("moddil runs");
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        assert!(out.status.success(), "{stderr}");
        let kept = stderr.contains("timings: the code from the cache");
        assert!(kept || stderr.contains("timings: the code generated in "));
        let ran = Command::new(&exe).output().expect("it runs");
        (
            kept,
            String::from_utf8_lossy(&ran.stdout).trim().to_string(),
        )
    };
    let s = str::to_string;
    assert_eq!(build("fn main() -> int { 3 }\n", false), (false, s("3")));
    assert_eq!(build("fn main() -> int { 3 }\n", false), (true, s("3")));
    assert_eq!(build("fn main() -> int { 4 }\n", false), (false, s("4")));
    // The first again: one of the states kept.
    assert_eq!(build("fn main() -> int { 3 }\n", false), (true, s("3")));
    // With the cache off, none is read.
    assert_eq!(build("fn main() -> int { 3 }\n", true), (false, s("3")));
    // A build for WebAssembly keeps its module the same way: whether it was the cache's, and
    // the module written.
    let wasm = |main: &str| {
        write(dir.join("src/main.moddil"), main);
        let out = Command::new(env!("CARGO_BIN_EXE_moddil"))
            .args(["--timings", "build", "--wasm"])
            .arg(&dir)
            .arg("-o")
            .arg(dir.join("made.mjs"))
            .env("MODDIL_CACHE", dir.join("cache"))
            .output()
            .expect("moddil runs");
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        assert!(out.status.success(), "{stderr}");
        let kept = stderr.contains("timings: the code from the cache");
        assert!(kept || stderr.contains("timings: the code generated in "));
        let module = std::fs::read(dir.join("made.wasm")).expect("the module");
        (kept, module)
    };
    let (kept, first) = wasm("fn main() -> int { 3 }\n");
    assert!(!kept);
    assert_eq!(wasm("fn main() -> int { 3 }\n"), (true, first.clone()));
    let (kept, other) = wasm("fn main() -> int { 4 }\n");
    assert!(!kept && other != first);
}

/// The code a run and a test generated is kept: the next of the program as it is loads it,
/// and does as the first did.
#[test]
fn a_second_run_loads_the_code_the_first_generated() {
    let dir = fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("cli-ran"));
    std::fs::create_dir_all(dir.join("src")).expect("a directory");
    write(
        dir.join("moddil.toml"),
        "[mod]\nname = \"exe\"\nedition = \"2027\"\n\n[[exe]]\nmain = \"src/main.moddil\"\n",
    );
    // Whether the command's code was the cache's, whether it passed, and what it printed.
    let moddil = |command: &[&str], main: &str, off: bool| {
        write(dir.join("src/main.moddil"), main);
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_moddil"));
        cmd.arg("--timings")
            .args(command)
            .arg(&dir)
            .env("MODDIL_CACHE", dir.join("cache"));
        if off {
            cmd.env("MODDIL_CACHE_CHECKED", "off");
        }
        let out = cmd.output().expect("moddil runs");
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        if stderr.contains("no Node") {
            return None;
        }
        let kept = stderr.contains(" from the cache, read in ");
        assert!(kept || stderr.contains(" generated in "), "{stderr}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let said: Vec<&str> = stdout
            .lines()
            .filter(|l| !l.starts_with("hash seed"))
            .collect();
        Some((kept, out.status.success(), said.join("\n"), stderr))
    };
    let main = |n: u32| {
        format!(
            "fn half(n: int) -> int {{ n / (n - {n}) }}\n\nfn main() -> int {{ half(4) }}\n\n\
             test \"halves\" {{\n    half(4) // => 4\n}}\n"
        )
    };
    let loads = cfg!(all(
        target_arch = "x86_64",
        any(windows, target_os = "linux")
    ));
    // A WebAssembly module is kept wherever it runs; native code where objects load.
    let ways: [(&[&str], bool); 4] = [
        (&["run"], loads),
        (&["test"], loads),
        (&["run", "--wasm"], true),
        (&["test", "--wasm"], true),
    ];
    for (command, loads) in ways {
        let moddil = |main: &str, off: bool| moddil(command, main, off);
        let Some(first) = moddil(&main(3), false) else {
            eprintln!("skipped: no Node");
            continue;
        };
        let moddil = |main: &str, off: bool| moddil(main, off).expect("Node, as before");
        assert!(!first.0 && first.1, "{first:?}");
        let again = moddil(&main(3), false);
        assert_eq!((again.0, again.1, &again.2), (loads, true, &first.2));
        // A program that traps does so from the code kept, at the place it says.
        let traps = moddil(&main(4), false);
        assert!(!traps.0 && !traps.1, "{traps:?}");
        let again = moddil(&main(4), false);
        assert_eq!((again.0, again.1, &again.2), (loads, false, &traps.2));
        assert!(again.3.contains("src/main.moddil:1:"), "{}", again.3);
        // The first again: one of the states kept. With the cache off, none is read.
        assert_eq!(moddil(&main(3), false).0, loads);
        assert!(!moddil(&main(3), true).0);
    }
}

#[test]
fn a_mod_checked_before_is_not_checked_again() {
    let root = fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("cli-checked"));
    let cache = root.join("cache");
    let tree = |at: &str| {
        let (app, lib) = (root.join(at).join("app"), root.join(at).join("lib"));
        for d in [&app, &lib] {
            std::fs::create_dir_all(d.join("src")).expect("a directory");
        }
        write(
            app.join("moddil.toml"),
            "[mod]\nname = \"app\"\nedition = \"2027\"\n\n[dependencies]\nlib = { path = \"../lib\" }\n",
        );
        write(
            app.join("src/lib.moddil"),
            "pub fn two() -> int { lib::one(true) + 1 }\n",
        );
        write(
            lib.join("moddil.toml"),
            "[mod]\nname = \"lib\"\nedition = \"2027\"\n",
        );
        // Its second arm is one no value reaches: a warning.
        write(
            lib.join("src/lib.moddil"),
            "pub fn one(b: bool) -> int {\n    match b {\n        _ => 1,\n        true => 2,\n    }\n}\n",
        );
        (app, lib)
    };
    // What a check says: whether it passed, its diagnostics, and what `--timings` says of the
    // cache.
    let check = |app: &Path, off: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_moddil"));
        cmd.args(["--timings", "check"])
            .arg(app)
            .env("MODDIL_CACHE", &cache);
        if off {
            cmd.env("MODDIL_CACHE_CHECKED", "off");
        }
        let out = cmd.output().expect("moddil runs");
        let stderr = String::from_utf8_lossy(&out.stderr).replace('\\', "/");
        let (timings, shown): (Vec<&str>, Vec<&str>) =
            stderr.lines().partition(|l| l.starts_with("timings: "));
        let cached = timings
            .iter()
            .find(|l| l.contains("from the cache"))
            .map(|l| l.trim_start_matches("timings: ").to_string())
            .unwrap_or_default();
        (out.status.success(), shown.join("\n"), cached)
    };
    let (app, lib) = tree("one");
    let (ok, first, cached) = check(&app, false);
    assert!(ok && first.contains("W0201"), "{first}");
    assert_eq!(
        cached,
        "0 mods from the cache of checked mods, 2 checked: app (not checked before by this compiler), lib \
         (not checked before by this compiler)"
    );
    let (ok, again, cached) = check(&app, false);
    assert!(ok);
    assert_eq!(again, first);
    assert_eq!(cached, "2 mods from the cache of checked mods, 0 checked");
    // The same mods in another directory: the same entries.
    let (elsewhere, _) = tree("two");
    let (ok, there, cached) = check(&elsewhere, false);
    assert!(ok);
    assert_eq!(there.replace("/two/", "/one/"), first);
    assert_eq!(cached, "2 mods from the cache of checked mods, 0 checked");
    // With the cache off, none is read.
    let (ok, off, cached) = check(&app, true);
    assert!(ok);
    assert_eq!(off, first);
    assert_eq!(
        cached,
        "0 mods from the cache of checked mods, 2 checked: app, lib"
    );
    // A change to the mod that uses the other checks that one alone.
    write(
        app.join("src/lib.moddil"),
        "pub fn two() -> int { lib::one(false) + 1 }\n",
    );
    let (ok, changed, cached) = check(&app, false);
    assert!(ok);
    assert_eq!(changed, first);
    assert_eq!(
        cached,
        "1 mod from the cache of checked mods, 1 checked: app (its root module changed)"
    );
    // The cache shown, and cleaned: its mods are checked again.
    let cache_command = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_moddil"))
            .arg("cache")
            .args(args)
            .env("MODDIL_CACHE", &cache)
            .output()
            .expect("moddil runs");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let shown = cache_command(&["show"]);
    assert!(
        shown.contains("checked  checked mods: 3 mods of 1 compiler"),
        "{shown}"
    );
    // What of it is the mods, the programs kept whole and the built code.
    assert!(
        shown.contains("\n         of it: the mods ") && shown.contains(" of built code "),
        "{shown}"
    );
    assert!(
        shown.contains("src      fetched sources: 0 entries, 0 B\n"),
        "{shown}"
    );
    let cleaned = cache_command(&["clean", "checked", "--older-than", "1"]);
    assert!(cleaned.contains("removed 0 entries"), "{cleaned}");
    let cleaned = cache_command(&["clean"]);
    assert!(!cleaned.contains("removed 0 entries"), "{cleaned}");
    let shown = cache_command(&["show"]);
    assert!(
        shown.contains("checked  checked mods: 0 mods of 0 compilers"),
        "{shown}"
    );
    let (ok, _, cached) = check(&app, false);
    assert!(
        ok && cached.starts_with("0 mods from the cache"),
        "{cached}"
    );
    assert_eq!(
        check(&app, false).2,
        "2 mods from the cache of checked mods, 0 checked"
    );
    // A change to the mod that is used checks both, and its error is found; nothing is kept
    // of a program with errors.
    write(
        lib.join("src/lib.moddil"),
        "pub fn one(b: bool) -> int { if b { 1 } else { \"two\" } }\n",
    );
    for _ in 0..2 {
        let (ok, wrong, cached) = check(&app, false);
        assert!(!ok && wrong.contains("Error"), "{wrong}");
        assert_eq!(
            cached,
            "0 mods from the cache of checked mods, 2 checked: app (it depends on `lib`, which \
             changed), lib (its root module changed)"
        );
    }
}

/// `moddil check` asks a cache process that runs, and shows what it would have shown by itself: of a
/// program the cache process knows, of one whose file changed since, and of one with an error. The
/// cache process runs from `cache start` until `cache stop`, or until it was idle too long.
#[test]
fn a_daemon_checks_as_the_command_does() {
    let root = fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("cli-cache-process"));
    let (app, lib) = (root.join("app"), root.join("lib"));
    for d in [&app, &lib] {
        std::fs::create_dir_all(d.join("src")).expect("a directory");
    }
    write(
        app.join("moddil.toml"),
        "[mod]\nname = \"app\"\nedition = \"2027\"\n\n[dependencies]\nlib = { path = \"../lib\" }\n",
    );
    write(
        app.join("src/lib.moddil"),
        "pub fn two() -> int { lib::one(true) + 1 }\n",
    );
    write(
        lib.join("moddil.toml"),
        "[mod]\nname = \"lib\"\nedition = \"2027\"\n",
    );
    let good = "pub fn one(b: bool) -> int {\n    match b {\n        _ => 1,\n        true => 2,\n    }\n}\n";
    write(lib.join("src/lib.moddil"), good);
    // A cache of its own, so a cache process of its own; one that a failure here leaves behind
    // ends by itself.
    let moddil = |args: &[&str], idle: &str, cache_process: bool| {
        let out = Command::new(env!("CARGO_BIN_EXE_moddil"))
            .args(args)
            .current_dir(&root)
            .env("MODDIL_CACHE", root.join("cache"))
            .env("MODDIL_CACHE_DAEMON_IDLE", idle)
            .env(
                "MODDIL_CACHE_DAEMON",
                if cache_process { "on" } else { "off" },
            )
            .output()
            .expect("moddil runs");
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        (out.status.code(), text(&out.stdout), text(&out.stderr))
    };
    // A check's diagnostics, and whether `--timings` says the cache process made it, knowing the
    // program or not.
    let check = |cache_process: bool| {
        let (code, _, stderr) = moddil(&["--timings", "check", "app"], "60", cache_process);
        let (timings, shown): (Vec<&str>, Vec<&str>) =
            stderr.lines().partition(|l| l.starts_with("timings: "));
        let by = timings
            .iter()
            .find_map(|l| l.strip_prefix("timings: by the cache process, which "))
            .map(str::to_string);
        (code, shown.join("\n"), by)
    };
    let (_, said, _) = moddil(&["cache", "status"], "60", true);
    assert_eq!(said.trim(), "moddil: no cache process runs");
    let (code, alone, by) = check(true);
    assert!(
        code == Some(0) && alone.contains("W0201") && by.is_none(),
        "{alone}"
    );

    let (code, said, stderr) = moddil(&["cache", "start"], "60", true);
    assert!(
        code == Some(0) && said.contains("the cache process runs"),
        "{said}{stderr}"
    );
    let (code, first, by) = check(true);
    assert_eq!((code, first.as_str()), (Some(0), alone.as_str()));
    assert_eq!(by.as_deref(), Some("did not know the program"));
    let (code, again, by) = check(true);
    assert_eq!((code, again.as_str()), (Some(0), alone.as_str()));
    assert_eq!(by.as_deref(), Some("knew the program"));
    // A file that changed is read again, and its error is the command's own.
    write(
        lib.join("src/lib.moddil"),
        "pub fn one(b: bool) -> int { if b { 1 } else { \"two\" } }\n",
    );
    let (code, wrong, by) = check(true);
    let (code_alone, wrong_alone, _) = check(false);
    assert_eq!(by.as_deref(), Some("knew the program"));
    assert!(
        code == Some(1) && wrong.contains("moddil: 1 error"),
        "{wrong}"
    );
    assert_eq!((code, wrong), (code_alone, wrong_alone));
    write(lib.join("src/lib.moddil"), good);
    let (code, mended, _) = check(true);
    assert_eq!((code, mended.as_str()), (Some(0), alone.as_str()));
    let (_, said, _) = moddil(&["cache", "status"], "60", true);
    assert!(said.contains("keeping 1 program"), "{said}");

    let (_, said, _) = moddil(&["cache", "stop"], "60", true);
    assert_eq!(said.trim(), "moddil: the cache process is stopped");
    let (_, said, _) = moddil(&["cache", "status"], "60", true);
    assert_eq!(said.trim(), "moddil: no cache process runs");

    // One nothing asks anything of ends.
    let (code, _, stderr) = moddil(&["cache", "start"], "1", true);
    assert_eq!(code, Some(0), "{stderr}");
    let ended = (0..100).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(100));
        moddil(&["cache", "status"], "1", false).1.trim() == "moddil: no cache process runs"
    });
    assert!(ended, "the cache process still runs");
}

/// A panic of `moddil`'s own says it is a bug of ours, with what a report needs, and exits with
/// a code no command gives otherwise.
#[test]
fn a_panic_of_moddils_own_says_it_is_a_bug() {
    let out = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .args(["check", "nothing.moddil"])
        .env("MODDIL_TEST_PANIC", "1")
        .output()
        .expect("moddil runs");
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(101), "{err}");
    assert!(
        err.contains("asked to panic, by MODDIL_TEST_PANIC"),
        "{err}"
    );
    assert!(
        err.contains("this is a bug in moddil, not in your program"),
        "{err}"
    );
    assert!(err.contains("moddil check nothing.moddil"), "{err}");
}
