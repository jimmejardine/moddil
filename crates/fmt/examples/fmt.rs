//! `moddil fmt` without the rest of the CLI: `cargo run -p moddil-fmt --example fmt -- [--check]
//! [paths…]` formats the `.moddil` files the paths name, or with `--check` lists those not in
//! the layout and fails if there are any. `tools/ci.py` checks the repository's sources this
//! way, without building the compiler.

use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let (flags, paths): (Vec<String>, Vec<String>) =
        std::env::args().skip(1).partition(|a| a.starts_with("--"));
    assert!(
        flags.iter().all(|f| f == "--check"),
        "the only flag is --check"
    );
    let paths: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
    moddil_fmt::command::run(&paths, !flags.is_empty())
}
