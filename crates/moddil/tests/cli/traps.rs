//! What a run, a test and a panic say of a failure: traps, asserts, crashes.

use super::*;

#[test]
fn a_trap_exits_with_70() {
    let path = file(
        "trap.moddil",
        "fn most() -> int { 9223372036854775807 }\nfn main() -> int { most() + 1 }\n",
    );
    let out = ran(&["run"], &path);
    assert_eq!(out.code, Some(70));
    let stderr = &out.stderr;
    assert!(stderr.contains("trap: overflow"), "{stderr}");
}

#[test]
fn a_failed_assert_shows_its_parts() {
    let text = "fn fee(a: int) -> int { a / 10 }\n\
                test \"fees\" { let amount = 250; assert(fee(amount) + amount == 260); }\n";
    let out = ran(&["test"], &file("assert.moddil", text));
    assert_eq!(out.code, Some(1));
    let stderr = &out.stderr;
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
        let Some(out) = on(how, &path) else {
            continue;
        };
        let stderr = &out.stderr;
        assert_eq!(out.code, Some(70), "{how:?}: {stderr}");
        assert!(
            stderr.contains("trap: assertion failed"),
            "{how:?}: {stderr}"
        );
        assert!(stderr.contains("fee(amount) + amount"), "{how:?}: {stderr}");
        assert!(stderr.contains("= 275"), "{how:?}: {stderr}");
    }
}

/// A trap written with a reason reports it (`trap.1`, `err.bang.1`) on every runtime: an error
/// `?!` said cannot happen, a reached `unreachable` and a `todo`, in a function, in a closure and
/// in tracked code, whose trap is its caller's; and as a built program, debug and release, by each
/// backend there is.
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
        (
            "#[track_caller]
             fn held(v: Option<int>) -> int { v ?! \"one is held\" }
             fn main() -> int { held(None) }\n",
            "trap: unexpected error: one is held",
        ),
    ];
    let mut backends = vec![vec![], vec!["--release", "--backend", "cranelift"]];
    if moddil_llvm::version().is_some() {
        backends.push(vec!["--release", "--backend", "llvm"]);
    }
    for (k, (text, expected)) in cases.iter().enumerate() {
        let path = file(&format!("reason{k}.moddil"), text);
        for how in [&["run"][..], &["run", "--interp"], &["run", "--wasm"]] {
            let Some(out) = on(how, &path) else {
                continue;
            };
            let stderr = &out.stderr;
            assert_eq!(out.code, Some(70), "{how:?}: {stderr}");
            assert!(stderr.contains(expected), "{how:?}: {stderr}");
        }
        let exe = path.with_extension(std::env::consts::EXE_EXTENSION);
        for how in &backends {
            let Some(out) = build(&path, &exe, how) else {
                continue;
            };
            assert!(out.ok(), "{how:?}: {}", out.stderr);
            let out = Command::new(&exe).ran();
            let stderr = &out.stderr;
            assert_eq!(out.code, Some(70), "{how:?}: {stderr}");
            // Its first line, the trap's: then where it was.
            assert_eq!(stderr.lines().next(), Some(*expected), "{how:?}: {stderr}");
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
        let Some(out) = on(how, &path) else {
            continue;
        };
        let stdout = &out.stdout;
        let stderr = &out.stderr;
        assert_eq!(out.code, Some(1), "{how:?}: {stdout}{stderr}");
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
        let Some(out) = on(how, &path) else {
            continue;
        };
        let stderr = &out.stderr;
        assert_eq!(out.code, Some(1), "{how:?}: {stderr}");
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

/// A test that crashes native code fails alone: the tests run with it are run again, and the
/// crash is reported as the one test's.
#[test]
fn a_crash_in_a_native_test_fails_that_test_only() {
    let project = fixture("crash");
    let out = ran(&["test"], &project);
    let stdout = &out.stdout;
    assert_eq!(out.code, Some(1), "{stdout}");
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

/// A panic of `moddil`'s own says it is a bug of ours, with what a report needs, and exits with
/// a code no command gives otherwise.
#[test]
fn a_panic_of_moddils_own_says_it_is_a_bug() {
    let out = moddil()
        .args(["check", "nothing.moddil"])
        .env("MODDIL_TEST_PANIC", "1")
        .ran();
    let err = &out.stderr;
    assert_eq!(out.code, Some(101), "{err}");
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
