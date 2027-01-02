//! The values of a program's const items, which its types may name.

use std::collections::BTreeMap;

use moddil_syntax::TextRange;

use crate::ty::ConstValue;
use crate::{Evaluated, FileId, FnId};

/// The values of a program's const items and of the calls in its lengths, each with why it has
/// none if so: those folded from their syntax as the program is collected, and those running
/// code gave before.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct ConstValues {
    /// Of each free `int` const item whose initialiser folds (`generic.const.3`), by its
    /// function's index: what types may name.
    ints: BTreeMap<FnId, Result<i64, String>>,
    /// Of each free const item of another type a const parameter may have (`bool`, `char`,
    /// `&str`, a struct or an enum; `generic.const.5`): what a const argument may name.
    others: BTreeMap<FnId, Result<ConstValue, String>>,
    /// Of each call in a length (`generic.const.4`), by its file and where it starts and ends
    /// there.
    calls: BTreeMap<(FileId, u32, u32), Result<Evaluated, String>>,
    /// Of each free const item whose initialiser is code and which a const argument may name
    /// (`generic.const.5`), by its file and name.
    ran: BTreeMap<(FileId, String), Result<Evaluated, String>>,
}

impl ConstValues {
    /// Takes what was evaluated before the program is collected: the `calls` in its lengths, and
    /// the const items `ran`.
    pub(crate) fn evaluated(
        &mut self,
        calls: &BTreeMap<(FileId, u32, u32), Result<Evaluated, String>>,
        ran: &BTreeMap<(FileId, String), Result<Evaluated, String>>,
    ) {
        self.calls.clone_from(calls);
        self.ran.clone_from(ran);
    }

    /// The `int` const item `f` holds, if it is one.
    pub(crate) fn int(&self, f: FnId) -> Option<Result<i64, String>> {
        self.ints.get(&f).cloned()
    }

    /// The value const item `f` of another type than `int` holds, if it is one.
    pub(crate) fn other(&self, f: FnId) -> Option<Result<ConstValue, String>> {
        self.others.get(&f).cloned()
    }

    pub(crate) fn found_int(&mut self, f: FnId, value: Result<i64, String>) {
        self.ints.insert(f, value);
    }

    pub(crate) fn found_other(&mut self, f: FnId, value: Result<ConstValue, String>) {
        self.others.insert(f, value);
    }

    /// What the call at `range` of `file` gave, if it was run.
    pub(crate) fn call(&self, file: FileId, range: TextRange) -> Option<Result<Evaluated, String>> {
        self.calls.get(&(file, range.start, range.end)).cloned()
    }

    /// What running the initialiser of `file`'s const item `name` gave, if it was run.
    pub(crate) fn ran(&self, file: FileId, name: &str) -> Option<&Result<Evaluated, String>> {
        self.ran.get(&(file, name.to_string()))
    }
}
