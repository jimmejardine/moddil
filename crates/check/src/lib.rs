#![doc = include_str!("../README.md")]

pub mod cache;
mod consts;

use std::sync::Arc;

use moddil_interp::TagEvaluator;
use moddil_sema::{Database, Db, Diagnostic, Program};

/// What compiling computes of a const, for the backends, which write it as data.
pub use moddil_interp::frozen_instance;

/// A database for compiling programs whose tags give their literals fields: it evaluates them
/// while collecting (`comptime.tag.fields.2`).
pub fn database() -> Database {
    Database::with_evaluator(Arc::new(TagEvaluator::default()))
}

/// Every diagnostic for `program`: the front end's and the ownership check's, then, if it has
/// no errors, those of evaluating its const items when compiling (E1004), and of a value that
/// cannot be static data (E1008).
pub fn diagnostics(db: &dyn Db, program: Program) -> Vec<Diagnostic> {
    consts::diagnostics(db, program)
}

/// Whether `program` has any errors, including those of evaluating its consts.
pub fn has_errors(db: &dyn Db, program: Program) -> bool {
    diagnostics(db, program)
        .iter()
        .any(|d| d.severity == moddil_sema::Severity::Error)
}

#[cfg(test)]
mod tests;
