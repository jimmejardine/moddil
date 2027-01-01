#![doc = include_str!("../README.md")]

mod cfg;
mod clif;
mod compile;
mod js;
pub mod module;
mod package;
mod run;
mod runtime;

pub use compile::{Compiled, compile, compile_kept, compile_main, compile_main_kept};
pub use package::{Package, RUNTIME_FILE, package, package_kept};
pub use run::{Hosts, Observed, TestPlan, TestRuns, Wasm, host_available};

#[cfg(test)]
mod tests;
