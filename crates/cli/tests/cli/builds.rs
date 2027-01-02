//! The executables `moddil build` makes: what they print, their backends and line tables.

use super::*;

#[test]
fn a_built_program_exits_with_its_exit_code() {
    let text = "fn fib(n: int) -> int { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }
        fn main() -> ExitCode { if fib(20) == 6765 { ExitCode::Config } else { ExitCode::Ok } }\n";
    if let Some(out) = built("exit", text) {
        assert_eq!(out.code, Some(78));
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
    assert_eq!(out.code, Some(0));
    let run = ran(&["run"], &file("shown.moddil", text));
    let (built, ran) = (out.stdout, run.stdout);
    assert_eq!(built, ran);
    assert!(
        built.contains("Node { value: 1, next: Some(Box { "),
        "{built}"
    );
    // `()` is not printed.
    if let Some(out) = built_unit() {
        assert!(out.stdout.is_empty() && out.ok());
    }
}

/// A built `main` giving `()`.
fn built_unit() -> Option<Ran> {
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
        assert_eq!(out.code, Some(70));
        let stderr = &out.stderr;
        assert!(stderr.contains("trap: index out of bounds"), "{stderr}");
        assert!(stderr.contains("boom.moddil:1:"), "{stderr}");
    }
}

#[test]
fn a_release_build_runs_and_splits_its_line_tables() {
    let path = file(
        "release.moddil",
        "fn fib(n: int) -> int { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }
        fn main() -> ExitCode { if fib(20) == 6765 { ExitCode::Config } else { ExitCode::Ok } }\n",
    );
    let exe = path.with_extension(std::env::consts::EXE_EXTENSION);
    let Some(out) = build(&path, &exe, &["--release", "--backend", "cranelift"]) else {
        return;
    };
    assert!(out.ok(), "{}", out.stderr);
    assert_eq!(Command::new(&exe).ran().code, Some(78));
    if cfg!(target_os = "linux") {
        assert!(
            exe.with_extension("debug").exists(),
            "the line tables split off"
        );
    }
}

/// What compile-time code finds of `target.debug` is the build's, in a debug build and in a
/// release one made after it of the same program, which takes nothing of the debug one from the
/// cache: a const, a length, a `const { }` block, a default value, and a literal's refinement, as
/// the code that runs (`comptime.target.1`).
#[test]
fn compile_time_code_is_of_the_build_made() {
    let path = file(
        "debug-or-not.moddil",
        "const fn n() -> int { if const target.debug { 1 } else { 2 } }
const N: int = n();
const fn p(x: int) -> bool { if const target.debug { x > 3 } else { x > 4 } }
type X = int where p(self);
struct S { a: [int; N] }
struct D { d: int = if const target.debug { 1 } else { 2 } }
fn d(d: int = if const target.debug { 1 } else { 2 }) -> int { d }
fn main() -> (int, int, int, int, int, int, int, bool, bool) {
    let x: X = 5;
    let a = [0; N];
    let s = S { a: [7; N] };
    (N, a.len(), n(), const { n() }, s.a.len(), D {}.d, d(), p(x), p(4))
}\n",
    );
    let exe = path.with_extension(std::env::consts::EXE_EXTENSION);
    let release: &[&str] = &["--release", "--backend", "cranelift"];
    for (how, prints) in [
        (&[][..], "(1, 1, 1, 1, 1, 1, 1, true, true)"),
        (release, "(2, 2, 2, 2, 2, 2, 2, true, false)"),
        (&[], "(1, 1, 1, 1, 1, 1, 1, true, true)"),
        (release, "(2, 2, 2, 2, 2, 2, 2, true, false)"),
    ] {
        let Some(out) = build(&path, &exe, how) else {
            return;
        };
        assert!(out.ok(), "{}", out.stderr);
        assert_eq!(Command::new(&exe).ran().stdout.trim(), prints, "{how:?}");
    }
}

/// A release build's code is LLVM's, or Cranelift's where `--backend` asks for it: either
/// way a program that does the same, tasks, an isolated scope's trap and its cleanup
/// included. Where no LLVM is to be used, the build fails, and says `--backend cranelift`
/// builds it.
#[test]
fn a_release_build_is_llvms_or_cranelifts() {
    ensure_runtime();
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
        let mut cmd = moddil();
        cmd.args(["build", "--release"])
            .args(more)
            .arg(&path)
            .arg("-o")
            .arg(&exe);
        if let Some(dir) = llvm_dir {
            cmd.env("MODDIL_LLVM_DIR", dir);
        }
        let out = cmd.ran();
        (out.ok(), out.stderr, exe)
    };
    let ran = |exe: &Path| {
        let out = Command::new(exe).ran();
        out.stdout.trim().to_string()
    };
    let (ok, stderr, exe) = build("by-cranelift", &["--backend", "cranelift"], None);
    if cannot_link(&stderr) {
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
    let out = moddil()
        .args(["build", "--backend", "llvm"])
        .arg(&path)
        .ran();
    assert!(!out.ok());
}

/// A debugger stopped where a release build records a trap shows the statement that failed,
/// in a function with checks of one class at several lines: `gdb`'s frame for the function
/// that trapped (on Linux, where `gdb` is installed: a build's line tables are DWARF). By
/// Cranelift's code: LLVM's has no line tables yet.
#[cfg(target_os = "linux")]
#[test]
fn a_debugger_shows_the_line_of_the_statement_that_trapped() {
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
    let Some(out) = build(&path, &exe, &["--release", "--backend", "cranelift"]) else {
        return;
    };
    assert!(out.ok(), "{}", out.stderr);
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
        .ran();
    let shown = &out.stdout;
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
        .ran();
    let shown = &out.stdout;
    let frame = shown
        .lines()
        .find(|l| l.contains(" pick ()"))
        .unwrap_or_else(|| panic!("no frame of the function that threw: {shown}"));
    assert!(frame.ends_with("debugged.moddil:3"), "{shown}");
}

/// A built executable runs on the runtime its manifest's `[[exe]]` says, with its `cores`.
#[test]
fn a_built_program_runs_on_the_manifests_runtime() {
    ensure_runtime();
    let dir = tmp("cli-built-exe");
    write(
        dir.join("src/main.moddil"),
        "fn main() -> bool { __parallel() }\n",
    );
    let exe = dir
        .join("main")
        .with_extension(std::env::consts::EXE_EXTENSION);
    let build = |exe_lines: &str| {
        let text = format!(
            "[mod]\nname = \"exe\"\nedition = \"2027\"\ncapabilities = [\"runtime\"]\n\n[[exe]]\nmain = \"src/main.moddil\"\n{exe_lines}\n"
        );
        write(dir.join("moddil.toml"), &text);
        moddil().arg("build").arg(&dir).arg("-o").arg(&exe).ran()
    };
    let ran = |built: Ran| {
        let stderr = &built.stderr;
        if cannot_link(stderr) {
            return None;
        }
        assert!(built.ok(), "{stderr}");
        let out = Command::new(&exe).ran();
        Some(out.stdout.trim().to_string())
    };
    let Some(parallel) = ran(build("runtime = \"parallel\"\ncores = 3")) else {
        return;
    };
    assert_eq!(parallel, "true");
    assert_eq!(ran(build("cores = 3")).as_deref(), Some("false"));
    let refused = build("runtime = \"parallel\"\nthreads = \"one\"");
    assert!(!refused.ok());
}
