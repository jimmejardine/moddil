//! `moddil run` and `check`: a program's result, its exit code, and the runtime it runs on.

use super::*;

#[test]
fn runs_main_and_prints_its_result() {
    let out = ran(&["run"], &file("fib.moddil", PROGRAM));
    assert!(out.ok());
    assert_eq!(out.stdout.trim(), "6765");
}

#[test]
fn runs_tests() {
    let out = ran(&["test"], &file("fib-test.moddil", PROGRAM));
    assert!(out.ok());
    let stdout = &out.stdout;
    assert!(stdout.contains("test \"fib\" ... ok"), "{stdout}");
}

#[test]
fn reports_errors_with_codes() {
    let out = ran(
        &["check"],
        &file("bad.moddil", "fn main() -> int { true }\n"),
    );
    assert_eq!(out.code, Some(1));
    let stderr = &out.stderr;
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
    let out = ran(&["check"], &file("cli_deep.moddil", &text));
    let stderr = &out.stderr;
    assert!(out.ok(), "{stderr}");
    let out = ran(&["run", "--interp"], &file("cli_deep_run.moddil", &text));
    assert_eq!(out.stdout.trim(), "10");
}

#[test]
fn runs_as_wasm_when_asked() {
    let out = ran(&["run", "--wasm"], &file("fib-wasm.moddil", PROGRAM));
    let stderr = &out.stderr;
    if stderr.contains("no Node") {
        return;
    }
    assert!(out.ok(), "{stderr}");
    assert_eq!(out.stdout.trim(), "6765");
    let out = ran(&["test", "--wasm"], &file("fib-wasm-test.moddil", PROGRAM));
    assert!(out.ok());
    assert!(out.stdout.contains("test \"fib\" ... ok"));
}

#[test]
fn runs_on_the_interpreter_when_asked() {
    let out = ran(&["run", "--interp"], &file("fib-interp.moddil", PROGRAM));
    assert!(out.ok());
    assert_eq!(out.stdout.trim(), "6765");
}

#[test]
fn run_exits_with_mains_exit_code() {
    let path = file(
        "code.moddil",
        "fn main() -> ExitCode { ExitCode::new(42) }\n",
    );
    assert_eq!(ran(&["run"], &path).code, Some(42));
    assert_eq!(ran(&["run", "--interp"], &path).code, Some(42));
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
        let out = ran(&[&["run"][..], runner].concat(), &path);
        assert!(out.ok(), "{out:?}");
        out.stdout.trim().to_string()
    };
    let order = run(&[]);
    assert_eq!(order.len(), 8, "{order}");
    assert_eq!(run(&[]), order);
    assert_eq!(run(&["--interp"]), order);
}

#[test]
fn the_parallel_runtime_runs_tasks_at_once_natively() {
    let out = ran(
        &["run", "--runtime", "parallel"],
        &file("par.moddil", PROGRAM),
    );
    assert!(out.ok());
    assert_eq!(out.stdout.trim(), "6765");
    let out = ran(
        &["test", "--runtime", "parallel"],
        &file("par-order.moddil", ORDER),
    );
    // The order its tasks send in is the machine's: the test may see another.
    assert!(out.stdout.contains("test \"in turn\""));
    let out = ran(
        &["run", "--interp", "--runtime", "parallel"],
        &file("par-i.moddil", PROGRAM),
    );
    assert!(!out.ok());
    let stderr = &out.stderr;
    assert!(stderr.contains("runs native code"), "{stderr}");
}

#[test]
fn a_one_thread_build_runs_as_the_threaded_one_does() {
    let path = file("order-one.moddil", ORDER);
    let out = ran(&["test", "--threads", "one"], &path);
    assert!(out.ok(), "{}", out.stdout);
    let out = ran(
        &["run", "--threads", "one"],
        &file("fib-one.moddil", PROGRAM),
    );
    assert_eq!(out.stdout.trim(), "6765");
    let out = ran(&["test", "--threads", "two"], &path);
    assert!(!out.ok());
}

#[test]
fn the_manifest_chooses_the_runtime_and_threads() {
    let dir = tmp("cli-exe");
    write(dir.join("src/main.moddil"), "fn main() -> int { 1 }\n");
    let manifest = |exe: &str| {
        let text = format!(
            "[mod]\nname = \"exe\"\nedition = \"2027\"\ncapabilities = [\"runtime\"]\n\n[[exe]]\nmain = \"src/main.moddil\"\n{exe}\n"
        );
        write(dir.join("moddil.toml"), &text);
    };
    manifest("threads = \"one\"");
    assert!(ran(&["run"], &dir).ok());
    manifest("runtime = \"parallel\"");
    assert!(ran(&["run"], &dir).ok());
    let out = ran(&["run", "--threads", "one"], &dir);
    assert!(!out.ok());
    manifest("threads = \"eight\"");
    let out = ran(&["run"], &dir);
    assert!(out.stderr.contains("E0704"));
}
