//! `moddil test`: properties, contracts, seeds, time limits and root capabilities.

use super::*;

/// A copy of the project `tests/<name>` in a directory of its own, as `how` names it, for a
/// run that writes beside its manifest. It reads the mod `prop` where it is.
fn project_copy(name: &str, how: &str) -> PathBuf {
    let from = fixture(name);
    let dir = fresh(format!("cli/{name}-{how}"));
    write(
        dir.join("src/lib.moddil"),
        &std::fs::read_to_string(from.join("src/lib.moddil")).expect("a source"),
    );
    let manifest = std::fs::read_to_string(from.join("moddil.toml")).expect("a manifest");
    write(
        dir.join("moddil.toml"),
        &manifest.replace("../../../../mods", &mods()),
    );
    dir
}

/// A property that does not hold is told of with the smallest value found, and its test ends
/// with the trap itself; what the value was drawn with is kept, and tried first by the next
/// run, which holds for as many values as it is told (`test.property.1`, `test.property.4`,
/// `test.property.5`, `test.property.6`).
fn a_failing_value_is_kept(how: &[&str], way: &str) {
    let project = project_copy("property", way);
    let run = |more: &[&str]| {
        let out = ran(&[how, more].concat(), &project);
        (out.ok(), out.said())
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
    let out = ran(&["test", "--interp"], &project);
    let stdout = &out.stdout;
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
    let run = moddil().args(["doc", "-o"]).arg(&pages).arg(&project).ran();
    assert!(run.ok(), "{run:?}");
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
    let project = fixture("caps");
    let dir = fresh(format!("cli/caps-{way}"));
    std::fs::create_dir_all(dir.join("data")).expect("a temporary directory");
    let out = moddil().args(how).arg(&project).current_dir(&dir).ran();
    let stdout = &out.stdout;
    let stderr = &out.stderr;
    if stderr.contains("no Node") {
        return;
    }
    assert!(out.ok(), "{how:?}: {stdout}{stderr}");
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
fn seeds_reorder_tasks_and_a_failure_names_its_seed() {
    let path = file("order.moddil", ORDER);
    for runner in [&[][..], &["--interp"][..], &["--wasm"][..]] {
        let args = [&["test"][..], runner].concat();
        assert!(ran(&args, &path).ok());
        let args = [&["test", "--seeds", "10"][..], runner].concat();
        let out = ran(&args, &path);
        assert!(!out.ok());
        let stdout = &out.stdout;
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
            let out = ran(&args, &path);
            let said = &out.stderr;
            assert!(said.contains(found), "{runner:?}, seed {seed}: {said}");
        }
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
                let out = ran(&args, path);
                let stdout = &out.stdout;
                assert!(!out.ok(), "{runner:?}: {stdout}");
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
        let out = ran(&["test", "--timeout", bad], &path);
        assert!(!out.ok(), "{bad}");
        assert!(out.stderr.contains("--timeout"), "{bad}");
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
fn hash_order(args: &[&str], path: &Path) -> (String, String) {
    let out = ran(args, path);
    let stdout = &out.stdout;
    let stderr = &out.stderr;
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
