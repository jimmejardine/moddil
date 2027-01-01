//! C calling Moddil (`ffi.export.1`): `moddil build --lib examples/cabi` makes a shared library
//! (or, with `--static`, a static one) and its header, and `examples/cabi/c/main.c`, compiled by
//! the system's C compiler against them, calls every export and checks its result.

use std::path::Path;
use std::process::Command;

use moddil_test_support::{fresh_dir, repo};

mod runtime;

/// The target triple of the C compiler, as the `cc` crate names it.
fn target() -> String {
    let arch = std::env::consts::ARCH;
    if cfg!(windows) {
        format!("{arch}-pc-windows-msvc")
    } else if cfg!(target_os = "macos") {
        format!("{arch}-apple-darwin")
    } else {
        format!("{arch}-unknown-linux-gnu")
    }
}

#[test]
fn c_calls_the_exports_through_the_generated_header() {
    c_calls_the_library(false);
}

#[test]
fn c_calls_the_exports_in_a_static_library() {
    c_calls_the_library(true);
}

/// Builds `examples/cabi` as a library (shared, or static), and `main.c` against it, and runs it.
fn c_calls_the_library(static_lib: bool) {
    runtime::ensure();
    let repo = repo();
    let dir = fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join(if static_lib {
        "cabi-static"
    } else {
        "cabi"
    }));
    let mut build = Command::new(env!("CARGO_BIN_EXE_moddil"));
    build.args(["build", "--lib"]);
    if static_lib {
        build.arg("--static");
    }
    let out = build
        .arg(repo.join("examples/cabi"))
        .arg("-o")
        .arg(&dir)
        .output()
        .expect("moddil runs");
    let stderr = String::from_utf8_lossy(&out.stderr);
    if stderr.contains("the runtime library") {
        eprintln!("skipped: {stderr}");
        return;
    }
    assert!(out.status.success(), "{stderr}");
    // A static library's program links the system libraries it names too.
    let system: Vec<String> = if static_lib {
        std::fs::read_to_string(dir.join("cabi.link"))
            .expect("the link line")
            .split_whitespace()
            .map(str::to_string)
            .collect()
    } else {
        Vec::new()
    };
    let header = std::fs::read_to_string(dir.join("cabi.h")).expect("the header");
    assert!(
        header.contains("double moddil_distance(const Point *a, const Point *b);"),
        "{header}"
    );
    assert!(header.contains("int32_t moddil_trapped(void);"), "{header}");
    assert!(
        header.contains("ptrdiff_t moddil_back(size_t n, size_t end);"),
        "{header}"
    );
    // The C program, compiled and linked against the library.
    let t = target();
    let cc = cc::Build::new()
        .target(&t)
        .host(&t)
        .opt_level(0)
        .cargo_metadata(false)
        .try_get_compiler()
        .expect("a C compiler");
    let main_c = repo.join("examples/cabi/c/main.c");
    let exe = dir.join(if cfg!(windows) { "main.exe" } else { "main" });
    let mut c = cc.to_command();
    if cfg!(windows) {
        c.arg(&main_c)
            .arg(format!("/I{}", dir.display()))
            .arg(format!("/Fe{}", exe.display()))
            .arg(format!("/Fo{}", dir.join("main.obj").display()))
            .arg("/link")
            .arg(dir.join("cabi.lib"))
            .args(&system);
    } else {
        c.arg(&main_c)
            .arg(format!("-I{}", dir.display()))
            .arg("-o")
            .arg(&exe);
        if static_lib {
            c.arg(dir.join("libcabi.a")).args(&system);
        } else {
            c.arg(format!("-L{}", dir.display()))
                .arg("-lcabi")
                .arg(format!("-Wl,-rpath,{}", dir.display()));
        }
    }
    let built = c.output().expect("the C compiler runs");
    assert!(
        built.status.success(),
        "{}{}",
        String::from_utf8_lossy(&built.stdout),
        String::from_utf8_lossy(&built.stderr)
    );
    // Beside its library, which Windows finds there.
    let run = Command::new(&exe)
        .current_dir(&dir)
        .output()
        .expect("the program runs");
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert_eq!(run.status.code(), Some(0), "{stdout}");
    assert!(stdout.contains("every result is right"), "{stdout}");
    if static_lib {
        // Nothing to find at run time: the program holds the library.
        assert!(!dir.join("cabi.dll").exists() && !dir.join("libcabi.so").exists());
    }
}

/// A C library CMake builds (`ffi.c.1`, a `[[c]]` part with `build = "cmake"`) is linked into what `moddil build` makes: the
/// program's result is the library's. So it is in a build for this machine's own processor
/// (`--target native`), whose shim is compiled for it too.
#[test]
fn a_cmake_library_is_linked_in() {
    runtime::ensure();
    let repo = repo();
    let dir = fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("cmake-lib"));
    let exe = dir.join(if cfg!(windows) { "area.exe" } else { "area" });
    for target in [None, Some("native")] {
        let mut build = Command::new(env!("CARGO_BIN_EXE_moddil"));
        build
            .arg("build")
            .arg(repo.join("crates/moddil/tests/cmake-lib"))
            .arg("-o")
            .arg(&exe);
        if let Some(target) = target {
            build.args(["--target", target]);
        }
        let out = build.output().expect("moddil runs");
        let stderr = String::from_utf8_lossy(&out.stderr);
        if stderr.contains("the runtime library") {
            eprintln!("skipped: {stderr}");
            return;
        }
        assert!(out.status.success(), "{target:?}: {stderr}");
        let run = Command::new(&exe).output().expect("the program runs");
        // `main`'s result: 2 * 3, times the scale of 3 the manifest configures.
        assert_eq!(
            String::from_utf8_lossy(&run.stdout).trim(),
            "18",
            "{target:?}"
        );
    }
}

/// A static library built already (a part's `lib_dirs` and `static_libs`, `ffi.c.1`) is linked in:
/// the fixture's library, built here by CMake directly, called from a mod that names it.
#[test]
fn a_prebuilt_static_library_is_linked_in() {
    let repo = repo();
    let dir = fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("prebuilt"));
    let build = dir.join("build");
    let cmake = |args: &[&std::ffi::OsStr]| {
        let out = Command::new("cmake").args(args).output();
        match out {
            Ok(o) => {
                let stderr = String::from_utf8_lossy(&o.stderr);
                assert!(o.status.success(), "{stderr}");
                true
            }
            Err(e) => {
                eprintln!("skipped: no cmake ({e})");
                false
            }
        }
    };
    let src = repo.join("crates/moddil/tests/cmake-lib/geometry");
    let mut configure: Vec<&std::ffi::OsStr> = vec!["-S".as_ref(), src.as_os_str()];
    configure.extend([
        "-B".as_ref(),
        build.as_os_str(),
        "-DGEOMETRY_SCALE=5".as_ref(),
    ]);
    if cfg!(windows) {
        configure.push("-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreadedDLL".as_ref());
        configure.push("-DCMAKE_POLICY_DEFAULT_CMP0091=NEW".as_ref());
    }
    configure.push("-DCMAKE_POSITION_INDEPENDENT_CODE=ON".as_ref());
    if !cmake(&configure) {
        return;
    }
    let target: Vec<&std::ffi::OsStr> = vec![
        "--build".as_ref(),
        build.as_os_str(),
        "--config".as_ref(),
        "Release".as_ref(),
        "--target".as_ref(),
        "geometry".as_ref(),
    ];
    assert!(cmake(&target));
    // Where the generator put it: `Release/` under a multi-configuration one.
    let file = if cfg!(windows) {
        "geometry.lib"
    } else {
        "libgeometry.a"
    };
    let lib_dir = [build.join("Release"), build.clone()]
        .into_iter()
        .find(|d| d.join(file).is_file())
        .expect("the built library");
    let m = dir.join("app");
    std::fs::create_dir_all(m.join("src")).expect("a directory");
    let lib_dir = lib_dir.display().to_string().replace('\\', "/");
    std::fs::write(
        m.join("moddil.toml"),
        format!(
            "[mod]\nname = \"app\"\nedition = \"2027\"\ncapabilities = [\"ffi\", \"unsafe\"]\n\n\
             [[c]]\nname = \"geometry\"\nlib_dirs = [\"{lib_dir}\"]\n\
             static_libs = [\"geometry\"]\n"
        ),
    )
    .expect("written");
    std::fs::write(
        m.join("src/lib.moddil"),
        "extern \"C\" {
    fn geometry_area(w: int, h: int) -> int;
}

         test \"a prebuilt library\" {
    unsafe(\"two numbers\") {
                 geometry_area(2, 3)
    }  // => 30
}
",
    )
    .expect("written");
    let out = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .arg("test")
        .arg(&m)
        .output()
        .expect("moddil runs");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A mod's C code is built once wherever the mod is, again when a header its C reads changes,
/// and `moddil cache show` says whose it is.
#[test]
fn built_c_code_is_kept_by_what_it_is_made_of() {
    let root = fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("kept-c"));
    let cache = root.join("cache");
    let write = |at: std::path::PathBuf, text: &str| {
        std::fs::create_dir_all(at.parent().expect("in a directory")).expect("a directory");
        std::fs::write(at, text).expect("written");
    };
    let mod_in = |at: &str| {
        let m = root.join(at);
        write(
            m.join("moddil.toml"),
            "[mod]\nname = \"a.com/seven\"\nedition = \"2027\"\n\
             capabilities = [\"ffi\", \"unsafe\"]\n\n\
             [[c]]\nname = \"own\"\nsources = [\"c/seven.c\"]\n",
        );
        write(
            m.join("c/seven.c"),
            "#include \"beside.h\"\nint seven(void) { return SEVEN; }\n",
        );
        write(m.join("c/beside.h"), "#define SEVEN 7\n");
        write(
            m.join("src/lib.moddil"),
            "extern \"C\" {\n    fn seven() -> i32;\n}\n\n\
             test \"seven\" {\n    unsafe(\"it reads nothing\") {\n        seven()\n    }  // => 7\n}\n",
        );
        m
    };
    let moddil = |args: &[&std::ffi::OsStr]| {
        let out = Command::new(env!("CARGO_BIN_EXE_moddil"))
            .args(args)
            .env("MODDIL_CACHE", &cache)
            .output()
            .expect("moddil runs");
        let (stdout, stderr) = (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        );
        (out.status.success(), stdout + &stderr)
    };
    let kept = || {
        let found = std::fs::read_dir(cache.join("c")).expect("the cache");
        let mut names: Vec<String> = found
            .map(|e| {
                e.expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    };
    let (one, two) = (mod_in("one"), mod_in("deep/er/two"));
    let (ok, said) = moddil(&["test".as_ref(), one.as_os_str()]);
    assert!(ok, "{said}");
    let first = kept();
    // The part's library and the mod's, and nothing of their making.
    assert_eq!(first.len(), 2, "{first:?}");
    let (ok, said) = moddil(&["test".as_ref(), two.as_os_str()]);
    assert!(ok, "{said}");
    assert_eq!(kept(), first);
    let (_, shown) = moddil(&["cache".as_ref(), "show".as_ref()]);
    assert!(
        shown.contains("c        built C code: 2 entries, ")
            && shown.contains("\n           a.com/seven: 2 entries, "),
        "{shown}"
    );
    // A header beside the source, which no `include` names.
    write(two.join("c/beside.h"), "#define SEVEN 8\n");
    let (ok, said) = moddil(&["test".as_ref(), two.as_os_str()]);
    assert!(!ok && said.contains('8'), "{said}");
    assert_eq!(kept().len(), 4);
}

/// As WASM (`ffi.native.1`), a program is refused only when it may reach a C function: one its
/// mod declares but its tests never call does not stop it.
#[test]
fn wasm_refuses_only_c_it_reaches() {
    let dir = fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("declared-c"));
    std::fs::create_dir_all(dir.join("src")).expect("a directory");
    std::fs::write(
        dir.join("moddil.toml"),
        "[mod]\nname = \"declared\"\nedition = \"2027\"\ncapabilities = [\"ffi\", \"unsafe\"]\n",
    )
    .expect("written");
    let lib = |test: &str| {
        format!(
            "extern \"C\" {{\n    fn abs(x: i32) -> i32;\n}}\n\n\
             pub fn native_abs(x: i32) -> i32 {{\n    unsafe(\"abs reads nothing\") {{\n        \
             abs(x)\n    }}\n}}\n\n\
             pub fn portable_abs(x: i32) -> i32 {{\n    if x < 0 {{ -x }} else {{ x }}\n}}\n\n\
             test \"abs\" {{\n    {test}(-3)  // => 3\n}}\n"
        )
    };
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_moddil"))
            .args(["test", "--wasm"])
            .arg(&dir)
            .output()
            .expect("moddil runs")
    };
    std::fs::write(dir.join("src/lib.moddil"), lib("portable_abs")).expect("written");
    let out = run();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if stderr.contains("no Node") {
        eprintln!("skipped: {stderr}");
        return;
    }
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "{stdout}{stderr}"
    );
    std::fs::write(dir.join("src/lib.moddil"), lib("native_abs")).expect("written");
    let out = run();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(stderr.contains("calls C (`abs`)"), "{stderr}");
}

/// The C a program reaches is by type (`ffi.native.1`): a trait's method called on one type does
/// not reach the impl of another, whose C the program cannot call; made a `dyn` value, a type's
/// impl is reached.
#[test]
fn wasm_refuses_only_the_c_of_the_types_it_uses() {
    let dir = fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("c-by-type"));
    std::fs::create_dir_all(dir.join("src")).expect("a directory");
    std::fs::write(
        dir.join("moddil.toml"),
        "[mod]\nname = \"bytype\"\nedition = \"2027\"\ncapabilities = [\"ffi\", \"unsafe\"]\n",
    )
    .expect("written");
    let lib = |test: &str| {
        format!(
            "extern \"C\" {{\n    fn abs(x: i32) -> i32;\n}}\n\n\
             trait Size {{\n    fn size(&self) -> i32;\n}}\n\n\
             struct Native {{\n    n: i32,\n}}\n\n\
             struct Portable {{\n    n: i32,\n}}\n\n\
             impl Size for Native {{\n    fn size(&self) -> i32 {{\n        \
             unsafe(\"abs reads nothing\") {{\n            abs(self.n)\n        }}\n    }}\n}}\n\n\
             impl Size for Portable {{\n    fn size(&self) -> i32 {{\n        self.n\n    }}\n}}\n\n\
             fn size_of(s: &dyn Size) -> i32 {{\n    s.size()\n}}\n\n\
             test \"size\" {{\n    {test}  // => 3\n}}\n"
        )
    };
    let run = |test: &str| {
        std::fs::write(dir.join("src/lib.moddil"), lib(test)).expect("written");
        Command::new(env!("CARGO_BIN_EXE_moddil"))
            .args(["test", "--wasm"])
            .arg(&dir)
            .output()
            .expect("moddil runs")
    };
    for portable in ["Portable { n: 3 }.size()", "size_of(&Portable { n: 3 })"] {
        let out = run(portable);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        if stderr.contains("no Node") {
            eprintln!("skipped: {stderr}");
            return;
        }
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "{portable}: {stdout}{stderr}"
        );
    }
    for native in ["Native { n: 3 }.size()", "size_of(&Native { n: 3 })"] {
        let out = run(native);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{native}: {stderr}");
        assert!(stderr.contains("calls C (`abs`)"), "{native}: {stderr}");
    }
}

/// A mod's C code is fetched and built only when the program may call it (`ffi.c.1`): a mod whose
/// fetched part names an archive that is not there runs while its tests call only Moddil, and
/// fails on the fetch once one calls its C.
#[test]
fn c_is_fetched_only_when_called() {
    let dir = fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("lazy-c"));
    std::fs::create_dir_all(dir.join("src")).expect("a directory");
    std::fs::write(
        dir.join("moddil.toml"),
        "[mod]\nname = \"lazy\"\nedition = \"2027\"\ncapabilities = [\"ffi\", \"unsafe\"]\n\n\
         [[c]]\nname = \"lazy\"\nurl = \"missing.tar.gz\"\n\
         sha256 = \"0000000000000000000000000000000000000000000000000000000000000000\"\n\
         sources = [\"*.c\"]\n",
    )
    .expect("written");
    let lib = |test: &str| {
        format!(
            "extern \"C\" {{\n    fn lazy_twice(x: int) -> int;\n}}\n\n\
             pub fn native_twice(x: int) -> int {{\n    unsafe(\"reads nothing\") {{\n        \
             lazy_twice(x)\n    }}\n}}\n\n\
             pub fn portable_twice(x: int) -> int {{\n    x + x\n}}\n\n\
             test \"twice\" {{\n    {test}(4)  // => 8\n}}\n"
        )
    };
    let run = |interp: bool| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_moddil"));
        c.arg("test");
        if interp {
            c.arg("--interp");
        }
        c.arg(&dir)
            .env("MODDIL_CACHE", dir.join("cache"))
            .output()
            .expect("moddil runs")
    };
    std::fs::write(dir.join("src/lib.moddil"), lib("portable_twice")).expect("written");
    for interp in [false, true] {
        let out = run(interp);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "{stdout}{stderr}"
        );
    }
    std::fs::write(dir.join("src/lib.moddil"), lib("native_twice")).expect("written");
    // Twice: the second run has what the program reaches from the first, kept with the
    // program (the cache of what a compiler made), and not what it reached before it changed.
    for _ in 0..2 {
        let out = run(false);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{stderr}");
        assert!(stderr.contains("missing.tar.gz"), "{stderr}");
    }
}

/// Per-target code (`comptime.target.1`): a function whose WASM branch is Moddil and whose other
/// branch calls C runs as WASM (only its target's branch counts for the C it reaches) and
/// natively through C; and of two C parts for different targets (`[[when."<pred>".c]]`), only
/// the host's is built.
#[test]
fn per_target_code_and_c_parts() {
    let dir = fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("per-target"));
    std::fs::create_dir_all(dir.join("src")).expect("a directory");
    std::fs::create_dir_all(dir.join("c")).expect("a directory");
    let write = |p: &str, text: &str| std::fs::write(dir.join(p), text).expect("written");
    write(
        "moddil.toml",
        r#"[mod]
name = "per_target"
edition = "2027"
capabilities = ["ffi", "unsafe"]

[[c]]
name = "twice"
sources = ["c/twice.c"]

[[when."target.os == Os::Windows".c]]
name = "windows"
sources = ["c/windows.c"]

[[when."target.os != Os::Windows".c]]
name = "other"
sources = ["c/other.c"]
"#,
    );
    write(
        "c/twice.c",
        "long long pt_twice(long long x) { return 2 * x; }\n",
    );
    write("c/windows.c", "long long pt_os(void) { return 1; }\n");
    write("c/other.c", "long long pt_os(void) { return 2; }\n");
    write(
        "src/lib.moddil",
        r#"extern "C" {
    fn pt_twice(x: int) -> int;
    fn pt_os() -> int;
}

pub fn twice(x: int) -> int {
    if const target.arch == Arch::Wasm32 {
        x + x
    } else {
        unsafe("reads nothing") {
            pt_twice(x)
        }
    }
}

test "twice, by C or by Moddil" {
    twice(4)  // => 8
}

test "the C part for the host" {
    if const target.arch == Arch::Wasm32 {
        true
    } else {
        let got = unsafe("reads nothing") {
            pt_os()
        };
        if const target.os == Os::Windows { got == 1 } else { got == 2 }
    }  // => true
}
"#,
    );
    for how in [None, Some("--interp"), Some("--wasm")] {
        let mut c = Command::new(env!("CARGO_BIN_EXE_moddil"));
        c.arg("test");
        if let Some(h) = how {
            c.arg(h);
        }
        let out = c.arg(&dir).output().expect("moddil runs");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        if how == Some("--wasm") && stderr.contains("no Node") {
            eprintln!("skipped as WASM: {stderr}");
            continue;
        }
        assert!(
            out.status.success() && stdout.contains("2 passed"),
            "{how:?}: {stdout}{stderr}"
        );
    }
}

/// A trap in a Moddil function C calls through a function pointer ends the process where it
/// happens (`type.fnptr.1`, `ffi.native.2`), natively and on the MIR interpreter: C's `qsort`
/// has no value to go on with.
#[test]
fn a_trap_in_a_callback_ends_the_process() {
    let dir = fresh_dir(Path::new(env!("CARGO_TARGET_TMPDIR")).join("callback-trap"));
    std::fs::create_dir_all(dir.join("src")).expect("the project's folder");
    std::fs::write(
        dir.join("moddil.toml"),
        "[mod]\nname = \"trap\"\nedition = \"2027\"\ncapabilities = [\"ffi\", \"unsafe\"]\n\n\
         [[exe]]\nmain = \"src/main.moddil\"\n",
    )
    .expect("the manifest");
    std::fs::write(
        dir.join("src/main.moddil"),
        "extern \"C\" {\n    fn qsort(base: *mut (), n: usize, size: usize, cmp: fn(*const (), \
         *const ()) -> i32);\n}\n\nfn past() -> int {\n    2\n}\n\nfn never(a: *const (), b: *const ()) -> i32 {\n    let xs: \
         [i32; 1] = [0];\n    xs[past()]\n}\n\nfn main() {\n    let \
         mut xs: [i32; 3] = [3, 1, 2];\n    unsafe(\"qsort calls `never` with pointers to two \
         of the `i32`s\") {\n        qsort(core::ptr::cast_mut_to(&mut xs[0]), 3, 4, never);\n    \
         }\n}\n\ntest \"first passes\" {\n    assert(1 + 1 == 2);\n}\n\ntest \"the comparator \
         traps\" {\n    main();\n}\n\ntest \"last passes\" {\n    assert(2 + 2 == 4);\n}\n",
    )
    .expect("the program");
    for runner in [None, Some("--interp")] {
        let mut run = Command::new(env!("CARGO_BIN_EXE_moddil"));
        run.arg("run").args(runner).arg(&dir);
        let out = run.output().expect("moddil runs");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(70), "{runner:?}: {stderr}");
        assert!(
            stderr.contains("a Moddil function called from C; the process ends"),
            "{runner:?}: {stderr}"
        );
    }
    // In a test, natively: the test fails, and the others run.
    let out = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .arg("test")
        .arg(&dir)
        .output()
        .expect("moddil runs");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    assert!(
        stdout.contains("test \"the comparator traps\" ... trapped in a function C called"),
        "{stdout}"
    );
    assert!(stdout.contains("2 passed, 1 failed"), "{stdout}");
    // On the MIR interpreter: the run ends there, saying which test it was in.
    let out = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .args(["test", "--interp"])
        .arg(&dir)
        .output()
        .expect("moddil runs");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(70), "{stderr}");
    assert!(
        stderr.contains("it was in test \"the comparator traps\""),
        "{stderr}"
    );
}
