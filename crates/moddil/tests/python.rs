//! `moddil build --wheel` (`ffi.python.1`): the example `examples/python` built as a wheel,
//! installed with pip into a directory of its own, and checked from Python by
//! `examples/python/py/check.py`. Skipped where there is no Python 3.11 or later, but not on CI
//! (`CI` set, as GitHub sets it), where Python and numpy must be there.

use std::process::Command;

use moddil_test_support::{Run, python, repo};

mod common;
use common::{ensure_runtime, fresh, moddil, no_runtime};

#[test]
fn the_example_builds_installs_and_runs_as_a_python_module() {
    let ci = std::env::var_os("CI").is_some();
    let Some(py) = python() else {
        assert!(!ci, "CI has Python 3.11 or later (actions/setup-python)");
        eprintln!("skipped: no Python 3.11 or later");
        return;
    };
    ensure_runtime();
    let repo = repo();
    let dir = fresh("python");
    let out = moddil()
        .args(["build", "--wheel"])
        .arg(repo.join("examples/python"))
        .arg("-o")
        .arg(&dir)
        .env("MODDIL_PYTHON", py)
        .ran();
    let stderr = &out.stderr;
    if no_runtime(stderr) {
        return;
    }
    assert!(out.ok(), "{stderr}");
    let wheel = std::fs::read_dir(&dir)
        .expect("the directory")
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|x| x == "whl"))
        .expect("a wheel");
    assert!(
        wheel.to_string_lossy().contains("stats-0.2.0-cp311-abi3-"),
        "{}",
        wheel.display()
    );
    let site = dir.join("site");
    let pip = Command::new(py)
        .args([
            "-m",
            "pip",
            "install",
            "--quiet",
            "--no-deps",
            "--no-index",
            "--target",
        ])
        .arg(&site)
        .arg(&wheel)
        .ran();
    if !ci && pip.stderr.contains("No module named pip") {
        eprintln!("skipped: no pip");
        return;
    }
    assert!(pip.ok(), "{}", pip.stderr);
    assert!(site.join("stats.pyi").is_file(), "the stubs are installed");
    let run = Command::new(py)
        .arg(repo.join("examples/python/py/check.py"))
        .env("PYTHONPATH", &site)
        .ran();
    let stdout = &run.stdout;
    assert!(run.ok(), "{stdout}{}", run.stderr);
    assert!(stdout.contains("every check passed"), "{stdout}");
}
