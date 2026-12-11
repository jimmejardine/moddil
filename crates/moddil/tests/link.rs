//! What `moddil build` leaves beside its output (`link.rs`): the files that were there, whatever
//! their names, when the link works and when its tools do not start; and what a release build
//! asks `rustc`.

use std::path::{Path, PathBuf};
use std::process::Command;

mod runtime;

/// A fresh directory for the test `name`.
fn fresh(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("link")
        .join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a directory");
    dir
}

fn write(at: &Path, text: &str) {
    std::fs::write(at, text).unwrap_or_else(|e| panic!("writing {}: {e}", at.display()));
}

/// A program, in `dir`.
fn program(dir: &Path) -> PathBuf {
    let path = dir.join("app.moddil");
    write(&path, "fn main() -> int { 0 }\n");
    path
}

/// A mod with an export, `odd`, in `dir`.
fn library(dir: &Path) -> PathBuf {
    let project = dir.join("odd");
    std::fs::create_dir_all(project.join("src")).expect("a directory");
    write(
        &project.join("moddil.toml"),
        "[mod]\nname = \"odd\"\nedition = \"2027\"\n",
    );
    write(
        &project.join("src/lib.moddil"),
        "#[export]\npub fn odd_twice(x: int) -> int {\n    x + x\n}\n",
    );
    project
}

/// The names of the files in `dir`, in order.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("the directory")
        .map(|e| {
            e.expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

/// The files of a user's that a build into `out` (an executable `app.bar`, or the libraries of
/// `odd`) must not take for its own: ones named as its object file and its debug file once
/// were, and the libraries of the build before.
const THEIRS: [&str; 12] = [
    "app.obj",
    "app.o",
    "app.debug",
    "odd.obj",
    "odd.o",
    "odd.lib",
    "libodd.a",
    "odd.dll",
    "libodd.so",
    "libodd.dylib",
    "odd.dll.obj",
    "libodd.so.o",
];

/// `moddil`, where no linker, no archiver and no `rustc` starts: the ones the environment names
/// are not there, and neither is anything on the path, which is the empty directory `tools`.
/// On Windows, where the MSVC tools are found without the path, it is a developer prompt's
/// environment whose `link.exe` and `lib.exe` are no programs.
fn moddil_without_tools(tools: &Path) -> Command {
    std::fs::create_dir_all(tools).expect("a directory");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_moddil"));
    if cfg!(windows) {
        for tool in ["link.exe", "lib.exe"] {
            write(&tools.join(tool), "not a program");
        }
        cmd.env("VCINSTALLDIR", tools)
            .env_remove("VSCMD_ARG_TGT_ARCH");
    }
    cmd.env("PATH", tools)
        .env("CC", tools.join("no-cc"))
        .env("AR", tools.join("no-ar"))
        .env("RUSTC", tools.join("no-rustc"));
    cmd
}

/// Whether the build that printed `stderr` could not be tried: there is no runtime library.
fn skipped(stderr: &str) -> bool {
    let skip = stderr.contains("the runtime library");
    if skip {
        eprintln!("skipped: {stderr}");
    }
    skip
}

/// A link whose tool does not start leaves the directory as it was: no object file, and the
/// files that were there, the last build's library among them, as they were.
#[test]
fn a_link_whose_tool_does_not_start_leaves_no_file() {
    runtime::ensure();
    let kinds: [(&str, &[&str]); 4] = [
        ("executable", &["build"]),
        ("release", &["build", "--release"]),
        ("shared", &["build", "--lib"]),
        ("static", &["build", "--lib", "--static"]),
    ];
    for (kind, how) in kinds {
        let dir = fresh(&format!("no-tools-{kind}"));
        let out = dir.join("out");
        std::fs::create_dir_all(&out).expect("a directory");
        for name in THEIRS {
            write(&out.join(name), "theirs");
        }
        let lib = how.contains(&"--lib");
        let (source, output) = if lib {
            (library(&dir), out.clone())
        } else {
            (program(&dir), out.join("app.bar"))
        };
        let built = moddil_without_tools(&dir.join("tools"))
            .args(how)
            .arg(&source)
            .arg("-o")
            .arg(&output)
            .output()
            .expect("moddil runs");
        let stderr = String::from_utf8_lossy(&built.stderr);
        if skipped(&stderr) {
            return;
        }
        assert!(!built.status.success(), "{kind}: it linked");
        assert!(stderr.contains("running "), "{kind}: {stderr}");
        // A library's header is written before its link.
        let mut expected: Vec<String> = THEIRS.iter().map(|s| (*s).to_string()).collect();
        if lib {
            expected.push("odd.h".to_string());
        }
        expected.sort();
        assert_eq!(names(&out), expected, "{kind}: {stderr}");
        for name in THEIRS {
            let text = std::fs::read_to_string(out.join(name)).expect("it is there");
            assert_eq!(text, "theirs", "{kind}: {name}");
        }
    }
}

/// A build that works leaves the files beside its output alone, whatever the output is called
/// (`app.bar` is no reason to write `app.obj`), removes its object file, and replaces the last
/// build's library.
#[test]
fn a_link_leaves_the_files_beside_its_output() {
    runtime::ensure();
    let object = if cfg!(windows) { ".obj" } else { ".o" };
    let (shared, archive) = if cfg!(windows) {
        ("odd.dll", "odd.lib")
    } else if cfg!(target_os = "macos") {
        ("libodd.dylib", "libodd.a")
    } else {
        ("libodd.so", "libodd.a")
    };
    let kinds: [(&str, &[&str], &str); 4] = [
        ("executable", &["build"], "app.bar"),
        ("release", &["build", "--release"], "app.bar"),
        ("shared", &["build", "--lib"], shared),
        ("static", &["build", "--lib", "--static"], archive),
    ];
    for (kind, how, made) in kinds {
        let dir = fresh(&format!("beside-{kind}"));
        let out = dir.join("out");
        std::fs::create_dir_all(&out).expect("a directory");
        // A static library's last build is there; a shared library is not, nor its import
        // library, which Windows names as the static one.
        let theirs: Vec<&str> = THEIRS
            .into_iter()
            .filter(|&name| kind != "shared" || (name != made && name != archive))
            .collect();
        for name in &theirs {
            write(&out.join(name), "theirs");
        }
        let lib = how.contains(&"--lib");
        let (source, output) = if lib {
            (library(&dir), out.clone())
        } else {
            (program(&dir), out.join("app.bar"))
        };
        let built = Command::new(env!("CARGO_BIN_EXE_moddil"))
            .args(how)
            .arg(&source)
            .arg("-o")
            .arg(&output)
            .output()
            .expect("moddil runs");
        let stderr = String::from_utf8_lossy(&built.stderr);
        if skipped(&stderr) {
            return;
        }
        if kind == "release" && (stderr.contains("link.exe") || stderr.contains("rust-lld")) {
            eprintln!("skipped: {stderr}");
            continue;
        }
        assert!(built.status.success(), "{kind}: {stderr}");
        let after = names(&out);
        assert!(after.iter().any(|n| n == made), "{kind}: {after:?}");
        for &name in &theirs {
            let text = std::fs::read(out.join(name)).expect("it is there");
            if name == made {
                assert_ne!(text, b"theirs", "{kind}: {name} is the last build's");
            } else {
                assert_eq!(text, b"theirs", "{kind}: {name}");
            }
        }
        let objects: Vec<&String> = after
            .iter()
            .filter(|n| n.ends_with(object) && !theirs.contains(&n.as_str()))
            .collect();
        assert!(objects.is_empty(), "{kind}: {objects:?} left");
        if kind == "release" && cfg!(target_os = "linux") {
            assert!(
                after.iter().any(|n| n == "app.bar.debug"),
                "the line tables split off: {after:?}"
            );
        }
    }
}

/// A release build of `app.moddil` in `dir`, with `rustc` as the `RUSTC` in the environment:
/// whether it linked, and what it printed.
fn release_build_with_rustc(dir: &Path, rustc: &Path) -> (bool, String) {
    runtime::ensure();
    let built = Command::new(env!("CARGO_BIN_EXE_moddil"))
        .args(["build", "--release"])
        .arg(program(dir))
        .arg("-o")
        .arg(dir.join("app.bar"))
        .env("RUSTC", rustc)
        .output()
        .expect("moddil runs");
    (
        built.status.success(),
        String::from_utf8_lossy(&built.stderr).into_owned(),
    )
}

/// A `rustc` that fails is reported as that, with what it printed: not as a toolchain without
/// `rust-lld`. (`moddil` itself is the failing `rustc` here: it has no `--print`.)
#[test]
fn a_failing_rustc_is_reported() {
    let dir = fresh("failing-rustc");
    let (linked, stderr) = release_build_with_rustc(&dir, Path::new(env!("CARGO_BIN_EXE_moddil")));
    if linked || skipped(&stderr) {
        // With `mold`, a release build asks `rustc` nothing.
        return;
    }
    assert!(stderr.contains("rustc"), "{stderr}");
    assert!(stderr.contains("--print"), "its own words: {stderr}");
    assert!(!stderr.contains("rust-lld is not in"), "{stderr}");
}

/// The Rust toolchain's tools are looked for under the host `rustc` names, which need not be the
/// one this platform usually has (a musl host's is not `*-unknown-linux-gnu`).
#[test]
fn rust_lld_is_looked_for_under_the_host_rustc_names() {
    let dir = fresh("rustc-host");
    let sysroot = dir.join("sysroot");
    let host = "riscv64gc-unknown-linux-musl";
    let tools = sysroot.join("lib/rustlib").join(host).join("bin");
    std::fs::create_dir_all(&tools).expect("a directory");
    write(
        &tools.join(format!("rust-lld{}", std::env::consts::EXE_SUFFIX)),
        "not a program",
    );
    // A `rustc` that answers `--print sysroot --print host-tuple` with these.
    let rustc = if cfg!(windows) {
        let rustc = dir.join("rustc.cmd");
        write(
            &rustc,
            &format!("@echo {}\r\n@echo {host}\r\n", sysroot.display()),
        );
        rustc
    } else {
        let rustc = dir.join("rustc");
        write(
            &rustc,
            &format!("#!/bin/sh\necho '{}'\necho {host}\n", sysroot.display()),
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&rustc, std::fs::Permissions::from_mode(0o755))
                .expect("it is made a program");
        }
        rustc
    };
    let (_, stderr) = release_build_with_rustc(&dir, &rustc);
    if skipped(&stderr) {
        return;
    }
    assert!(!stderr.contains("rust-lld is not in"), "{stderr}");
}
