//! The suite trusts the cache of checked mods for the standard mods a test depends on, and
//! for nothing else (`moddil_check::cache::diagnostics_trusting`).

use std::path::Path;
use std::process::Command;

use moddil_conformance::{Checked, Implementation, MirInterpreter};
use moddil_test_support::fresh_dir;

/// Set for the process that checks: the directory with the mods.
const ROOT: &str = "MODDIL_TEST_TRUST";

/// Checks `test` in the directory [`ROOT`] gives, whose `mods/` are the standard mods, and
/// prints its diagnostics and how many states of each mod the cache has. Nothing, run with no
/// directory: [`a_standard_mod_is_checked_once_and_a_test_each_time`] runs it, each time in
/// a process whose cache is the directory's.
#[test]
fn checks_in_a_process() {
    let Some(root) = std::env::var_os(ROOT) else {
        return;
    };
    let root = Path::new(&root);
    let loaded = moddil_project::load(&root.join("test"));
    let project = loaded.as_ref().expect("it loads");
    let checked = Checked::new(project, &root.join("mods"));
    let found = MirInterpreter.run(&loaded, Some(checked)).diagnostics;
    let found: Vec<String> = found
        .iter()
        .map(|((file, line), code)| format!("{}:{line} {code}", file.replace('\\', "/")))
        .collect();
    let held = moddil_check::cache::held().by_mod;
    let held: Vec<String> = held.iter().map(|(m, (n, _))| format!("{m} {n}")).collect();
    println!("found [{}] kept [{}]", found.join(", "), held.join(", "));
}

#[test]
fn a_standard_mod_is_checked_once_and_a_test_each_time() {
    let root = fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("trust"));
    let write = |at: &str, text: &str| {
        let at = root.join(at);
        std::fs::create_dir_all(at.parent().expect("in a directory")).expect("a directory");
        std::fs::write(at, text).expect("written");
    };
    let manifest = |at: &str, name: &str, deps: &str| {
        write(
            &format!("{at}/moddil.toml"),
            &format!("[mod]\nname = \"{name}\"\nedition = \"2027\"\n{deps}"),
        );
    };
    manifest("mods/std", "std", "");
    manifest("test/own", "own", "");
    manifest(
        "test",
        "test",
        "\n[dependencies]\nstd = { path = \"../mods/std\" }\nown = { path = \"own\" }\n",
    );
    // An arm no value reaches: a warning.
    let arms = "    match b {\n        _ => 1,\n        true => 2,\n    }\n";
    write(
        "mods/std/src/lib.moddil",
        &format!("pub fn one(b: bool) -> int {{\n{arms}}}\n"),
    );
    write("test/own/src/lib.moddil", "pub fn two() -> int { 2 }\n");
    let uses = "pub fn f() -> int { std::one(true) + own::two() }\n";
    write(
        "test/src/lib.moddil",
        &format!("{uses}fn bad() -> int {{ true }}\n"),
    );
    let check = || {
        let out = Command::new(std::env::current_exe().expect("this test"))
            .args(["--exact", "checks_in_a_process", "--nocapture"])
            .env(ROOT, &root)
            .env("MODDIL_CACHE", root.join("cache"))
            .env_remove("MODDIL_CACHE_CHECKED")
            .output()
            .expect("it runs");
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            out.status.success(),
            "{said}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let at = said.find("found [").expect("what it found");
        said[at..].lines().next().unwrap_or_default().to_string()
    };
    // The standard mod has an entry though the test has an error; the test's mods have none.
    let first = check();
    assert!(
        first.contains("src/lib.moddil:2 E0201")
            && first.contains("W")
            && first.ends_with("kept [std 1]"),
        "{first}"
    );
    // The same from the entry, its warning too.
    assert_eq!(check(), first);
    // The test's own files are checked each time, those of a mod of its own too.
    write("test/src/lib.moddil", uses);
    write("test/own/src/lib.moddil", "pub fn two() -> int { true }\n");
    let own = check();
    assert!(
        own.contains("own/src/lib.moddil:1 E0201") && own.ends_with("kept [std 1]"),
        "{own}"
    );
    write("test/own/src/lib.moddil", "pub fn two() -> int { 2 }\n");
    // A standard mod that changed is checked again; with an error it gets no entry, and
    // the error is found each time.
    write(
        "mods/std/src/lib.moddil",
        "pub fn one(b: bool) -> int { b }\n",
    );
    for _ in 0..2 {
        let broken = check();
        assert!(
            broken.contains("std/src/lib.moddil:1 E0201") && broken.ends_with("kept [std 1]"),
            "{broken}"
        );
    }
    // Several processes at once: one checks it, and each gives the same.
    write(
        "mods/std/src/lib.moddil",
        &format!("// Changed.\npub fn one(b: bool) -> int {{\n{arms}}}\n"),
    );
    let said: Vec<String> = std::thread::scope(|s| {
        let all: Vec<_> = (0..4).map(|_| s.spawn(check)).collect();
        let all = all.into_iter().map(|t| t.join().expect("it checks"));
        all.collect()
    });
    for one in &said {
        assert!(
            one == &said[0] && one.contains("W") && one.ends_with("kept [std 2]"),
            "{said:?}"
        );
    }
    // What they waited on is in the compiler's database, not a file each.
    let files = std::fs::read_dir(root.join("cache/checked")).expect("the cache");
    let files = files.flatten().map(|f| f.file_name().into_string());
    let other: Vec<String> = (files.flatten())
        .filter(|f| f != "pruned" && !f.contains(".db"))
        .collect();
    assert!(other.is_empty(), "{other:?}");
}
