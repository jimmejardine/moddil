//! What the CLI's tests share: the `moddil` under test, directories of their own, and the
//! runtime library built programs are linked with.

// Each test binary has this module, and uses some of it.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

use moddil_syntax::Runner;
use moddil_test_support::{fresh_dir, repo};

/// The `moddil` under test.
pub(crate) fn moddil() -> Command {
    Command::new(env!("CARGO_BIN_EXE_moddil"))
}

/// The path `name` under the tests' directory of the target directory.
pub(crate) fn tmp(name: impl AsRef<Path>) -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join(name)
}

/// The directory `name` there, new and empty.
pub(crate) fn fresh(name: impl AsRef<Path>) -> PathBuf {
    fresh_dir(tmp(name))
}

/// The project `tests/<name>` of this crate.
pub(crate) fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join(name)
}

/// The directory of the standard mods, as a manifest writes a path.
pub(crate) fn mods() -> String {
    repo().join("mods").display().to_string().replace('\\', "/")
}

/// Whether the build that said `stderr` could not be tried, as there is no runtime library to
/// link with: its test is skipped, and says so.
pub(crate) fn no_runtime(stderr: &str) -> bool {
    let skip = stderr.contains("the runtime library");
    if skip {
        eprintln!("skipped: {stderr}");
    }
    skip
}

/// Whether it could not be tried, as there is no runtime library, no linker or, for a release
/// build, no `rust-lld`.
pub(crate) fn cannot_link(stderr: &str) -> bool {
    let skip = stderr.contains("link.exe") || stderr.contains("rust-lld is not in");
    if skip {
        eprintln!("skipped: {stderr}");
    }
    skip || no_runtime(stderr)
}

/// Builds the runtime library built programs are linked with (`moddil-rt-main`), once per test
/// binary, in the profile `moddil` was built in: before a test builds a program, a C library
/// or a Python module. `cargo test` builds what the tests depend on, and the library is no
/// dependency of `moddil` (it is beside it, `link.rs` finds it), so it could be older than the
/// `moddil` under test: its link would then fail on what the runtime gained since.
pub(crate) fn ensure_runtime() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let mut cmd = Command::new(cargo);
        cmd.args(["build", "-q", "-p", "moddil-rt-main"])
            .current_dir(env!("CARGO_MANIFEST_DIR"));
        let exe = Path::new(env!("CARGO_BIN_EXE_moddil"));
        if exe.parent().and_then(|d| d.file_name()) == Some("release".as_ref()) {
            cmd.arg("--release");
        }
        let status = cmd.status().expect("cargo runs");
        assert!(status.success(), "building the runtime library: {status}");
    });
}

/// The flags of `moddil run` and `moddil test` that choose `runner`: none of them chooses LLVM's
/// code, which is built.
pub(crate) fn flags(runner: Runner) -> &'static [&'static str] {
    match runner {
        Runner::Native => &[],
        Runner::Parallel => &["--runtime", "parallel"],
        Runner::OneThread => &["--threads", "one"],
        Runner::Interp => &["--interp"],
        Runner::Wasm => &["--wasm"],
        Runner::Llvm => panic!("`moddil` runs no code of LLVM's"),
    }
}
