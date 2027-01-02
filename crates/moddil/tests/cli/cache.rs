//! The cache: mods checked before, code kept a mod at a time, and the cache process.

use super::*;

/// The generic code of a mod checked before is checked for the types a program gives it: the
/// walk of the program's instances goes through that mod's generic functions, and leaves
/// alone only those with no type parameters, which were walked with the mod.
#[test]
fn generic_code_of_a_mod_checked_before_is_checked_for_the_program() {
    let root = fresh("cli-kept-generic");
    let (app, lib) = (root.join("app"), root.join("lib"));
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
        let out = moddil()
            .arg("check")
            .arg(&app)
            .env("MODDIL_CACHE", root.join("cache"))
            .ran();
        (out.ok(), out.stderr.clone())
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
    let root = fresh("cli-code-parts");
    let (app, lib) = (root.join("app"), root.join("lib"));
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
        let out = moddil()
            .args(["--timings", command])
            .arg(&app)
            .env("MODDIL_CACHE", root.join("cache"))
            .ran();
        let (traps, generated, read) = traps_and_parts(&out.stdout, &out.stderr);
        (traps, generated, read, out.said())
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
    let root = fresh(dir);
    let exe = |name: &str| root.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    // The program built from parts and as one object, and run: where it trapped, which
    // mods' code was generated and which read, and that both say and exit the same.
    let build = |app: &Path| {
        let mut ran = Vec::new();
        let mut said = (Vec::new(), Vec::new());
        for (name, whole) in [("parts", false), ("whole", true)] {
            let mut cmd = moddil();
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
            let out = cmd.ran();
            let stderr = &out.stderr;
            assert!(out.ok(), "{stderr}");
            if !whole {
                let (_, generated, read) = traps_and_parts("", stderr);
                said = (generated, read);
            }
            let out = Command::new(exe(name)).ran();
            let (traps, ..) = traps_and_parts(&out.stdout, &out.stderr);
            ran.push((traps, out.said(), out.code));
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

/// A program kept whole (its items, its effects and what its check found) tests as one that
/// is collected and checked: the functions it reaches are checked from the kept items.
#[test]
fn a_program_kept_whole_tests_as_it_did() {
    let root = fresh("cli-kept");
    let (app, lib) = (root.join("app"), root.join("lib"));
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
         unsafe(\"it came from the system\") {\n            \
         System.free(p, size, align);\n        }\n    }\n}\n\n\
         pub fn one() -> int {\n    let c = Counting { n: UnsafeCell::new(0) };\n    \
         with Alloc = &c {\n        let mut v: Vec<int> = Vec::new();\n        v.push(1);\n    }\n    \
         if c.n.into_inner() > 0 { 1 } else { 0 }\n}\n",
    );
    let test = |off: bool| {
        let mut cmd = moddil();
        cmd.args(["--timings", "test"])
            .arg(&app)
            .env("MODDIL_CACHE", root.join("cache"));
        if off {
            cmd.env("MODDIL_CACHE_CHECKED", "off");
        }
        let out = cmd.ran();
        let stderr = &out.stderr;
        let kept = stderr.lines().any(|l| l.ends_with(", 0 checked"));
        // A test's line without how long it took.
        let lines: Vec<String> = out
            .stdout
            .lines()
            .filter(|l| !l.starts_with("hash seed "))
            .map(|l| l.split(" (").next().unwrap_or(l).to_string())
            .collect();
        (out.ok(), lines, kept, out.stderr)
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
    let out = moddil()
        .args(["--timings", "test", "--interp"])
        .arg(&app)
        .env("MODDIL_CACHE", root.join("cache"))
        .ran();
    let stderr = &out.stderr;
    let stdout = &out.stdout;
    assert!(out.ok(), "{stdout}\n{stderr}");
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
    let dir = fresh("cli-made");
    write(
        dir.join("moddil.toml"),
        "[mod]\nname = \"exe\"\nedition = \"2027\"\n\n[[exe]]\nmain = \"src/main.moddil\"\n",
    );
    let exe = dir.join(format!("made{}", std::env::consts::EXE_SUFFIX));
    // Whether the build's code was the cache's, and what the program built exits with.
    let build = |main: &str, off: bool| {
        write(dir.join("src/main.moddil"), main);
        let mut cmd = moddil();
        cmd.args(["--timings", "build"])
            .arg(&dir)
            .arg("-o")
            .arg(&exe)
            .env("MODDIL_CACHE", dir.join("cache"));
        if off {
            cmd.env("MODDIL_CACHE_CHECKED", "off");
        }
        let out = cmd.ran();
        let stderr = &out.stderr;
        assert!(out.ok(), "{stderr}");
        let kept = stderr.contains("timings: the code from the cache");
        assert!(kept || stderr.contains("timings: the code generated in "));
        let ran = Command::new(&exe).ran();
        (kept, ran.stdout.trim().to_string())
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
        let out = moddil()
            .args(["--timings", "build", "--wasm"])
            .arg(&dir)
            .arg("-o")
            .arg(dir.join("made.mjs"))
            .env("MODDIL_CACHE", dir.join("cache"))
            .ran();
        let stderr = &out.stderr;
        assert!(out.ok(), "{stderr}");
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
    let dir = fresh("cli-ran");
    write(
        dir.join("moddil.toml"),
        "[mod]\nname = \"exe\"\nedition = \"2027\"\n\n[[exe]]\nmain = \"src/main.moddil\"\n",
    );
    // Whether the command's code was the cache's, whether it passed, and what it printed.
    let moddil = |command: &[&str], main: &str, off: bool| {
        write(dir.join("src/main.moddil"), main);
        let mut cmd = moddil();
        cmd.arg("--timings")
            .args(command)
            .arg(&dir)
            .env("MODDIL_CACHE", dir.join("cache"));
        if off {
            cmd.env("MODDIL_CACHE_CHECKED", "off");
        }
        let out = cmd.ran();
        let stderr = &out.stderr;
        if stderr.contains("no Node") {
            return None;
        }
        let kept = stderr.contains(" from the cache, read in ");
        assert!(kept || stderr.contains(" generated in "), "{stderr}");
        let stdout = &out.stdout;
        let said: Vec<&str> = stdout
            .lines()
            .filter(|l| !l.starts_with("hash seed"))
            .collect();
        Some((kept, out.ok(), said.join("\n"), out.stderr))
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

/// A mod checked before, the same to its last byte with the same dependencies, is not checked
/// again: what was found in it is kept in the cache of checked mods, whatever directory it is
/// read from, and shown as a check shows it. One that changed, or that depends on one that
/// did, is checked.
#[test]
fn a_mod_checked_before_is_not_checked_again() {
    let root = fresh("cli-checked");
    let cache = root.join("cache");
    let tree = |at: &str| {
        let (app, lib) = (root.join(at).join("app"), root.join(at).join("lib"));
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
        let mut cmd = moddil();
        cmd.args(["--timings", "check"])
            .arg(app)
            .env("MODDIL_CACHE", &cache);
        if off {
            cmd.env("MODDIL_CACHE_CHECKED", "off");
        }
        let out = cmd.ran();
        let stderr = out.stderr.replace('\\', "/");
        let (timings, shown): (Vec<&str>, Vec<&str>) =
            stderr.lines().partition(|l| l.starts_with("timings: "));
        let cached = timings
            .iter()
            .find(|l| l.contains("from the cache"))
            .map(|l| l.trim_start_matches("timings: ").to_string())
            .unwrap_or_default();
        (out.ok(), shown.join("\n"), cached)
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
        let out = moddil()
            .arg("cache")
            .args(args)
            .env("MODDIL_CACHE", &cache)
            .ran();
        out.stdout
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

/// `moddil check` asks a cache process that runs, and shows what it would have shown by itself: of
/// a program the cache process knows, of one whose file changed since, and of one with an error.
/// The cache process runs from `cache start` until `cache stop`, or until it was idle too long.
#[test]
fn a_daemon_checks_as_the_command_does() {
    let root = fresh("cli-cache-process");
    let (app, lib) = (root.join("app"), root.join("lib"));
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
        let out = moddil()
            .args(args)
            .current_dir(&root)
            .env("MODDIL_CACHE", root.join("cache"))
            .env("MODDIL_CACHE_DAEMON_IDLE", idle)
            .env(
                "MODDIL_CACHE_DAEMON",
                if cache_process { "on" } else { "off" },
            )
            .ran();
        (out.code, out.stdout, out.stderr)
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
