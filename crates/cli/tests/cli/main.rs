//! Runs the `moddil` binary on small programs and projects, a module for each subject.

use std::path::{Path, PathBuf};
use std::process::Command;

use moddil_test_support::{Ran, Run, Running, free_port, node, repo, write};

#[path = "../common/mod.rs"]
mod common;
use common::{cannot_link, ensure_runtime, fixture, fresh, moddil, mods, tmp};

/// Writes `text` to a file named `name` in the tests' directory under the target directory.
fn file(name: &str, text: &str) -> PathBuf {
    let path = tmp("cli").join(name);
    write(&path, text);
    path
}

/// `moddil` with `args`, on the program or project at `path`.
fn ran(args: &[&str], path: &Path) -> Ran {
    moddil().args(args).arg(path).ran()
}

/// Whether `how` can run here: as WASM, where there is a Node. It says so where it cannot.
fn can_run(how: &[&str]) -> bool {
    let can = !how.contains(&"--wasm") || node().is_some();
    if !can {
        eprintln!("skipped {how:?}: no Node");
    }
    can
}

/// As [`ran`], where `how` can run.
fn on(how: &[&str], path: &Path) -> Option<Ran> {
    can_run(how).then(|| ran(how, path))
}

/// A test for each way a check runs, side by side: `each_way!(check: native => &["run"], …)`
/// makes `check::native` and the rest, each calling `check(&["run"], "native")`. Its short
/// forms are each runner of `moddil run` (with the parallel runtime or not) and of `moddil test`.
/// Each way is a `moddil` process that checks the program and its mods whole, so the ways are
/// tests of their own: run one after another, a check took minutes.
macro_rules! each_way {
    ($check:ident: $($way:ident => $how:expr),+ $(,)?) => {
        mod $check {
            $(
                #[test]
                fn $way() {
                    super::$check($how, stringify!($way));
                }
            )+
        }
    };
    ($check:ident, run) => {
        each_way!($check:
            native => &["run"],
            interp => &["run", "--interp"],
            wasm => &["run", "--wasm"],
        );
    };
    ($check:ident, run_and_parallel) => {
        each_way!($check:
            native => &["run"],
            parallel => &["run", "--runtime", "parallel"],
            interp => &["run", "--interp"],
            wasm => &["run", "--wasm"],
        );
    };
    ($check:ident, test) => {
        each_way!($check:
            native => &["test"],
            interp => &["test", "--interp"],
            wasm => &["test", "--wasm"],
        );
    };
}

mod builds;
mod cache;
mod cache_process;
mod commands;
mod deadlocks;
mod files;
mod fmt;
mod network;
mod perf;
mod runs;
mod tests;
mod traps;

const PROGRAM: &str = "\
fn fib(n: int) -> int { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }
fn main() -> int { fib(20) }
test \"fib\" { fib(10) }
";

/// Tasks whose values arrive in the order they run.
const ORDER: &str = "\
test \"in turn\" {
    let (tx, rx) = channel::<int>(3);
    scope(|s| {
        s.spawn(|| tx.send(1) ?! \"open\");
        s.spawn(|| tx.send(2) ?! \"open\");
        s.spawn(|| tx.send(3) ?! \"open\");
    });
    (rx.recv(), rx.recv(), rx.recv())  // => (Some(1), Some(2), Some(3))
}
";

/// The executable `moddil build` makes of the program or project at `path`, with `more`
/// arguments, and what the build said; `None` where there is nothing to link with.
fn build(path: &Path, exe: &Path, more: &[&str]) -> Option<Ran> {
    ensure_runtime();
    let out = moddil()
        .arg("build")
        .args(more)
        .arg(path)
        .arg("-o")
        .arg(exe)
        .ran();
    (!cannot_link(&out.stderr)).then_some(out)
}

/// Builds `text` into an executable and runs it, where there is something to link it with.
fn built(name: &str, text: &str) -> Option<Ran> {
    let path = file(&format!("{name}.moddil"), text);
    let exe = path.with_extension(std::env::consts::EXE_EXTENSION);
    let out = build(&path, &exe, &[])?;
    assert!(out.ok(), "{}", out.stderr);
    Some(Command::new(&exe).ran())
}
