//! Where the handlers a body can use are.

use std::collections::HashMap;

use moddil_sema::Evidence;
use moddil_sema::hir::ExprId;

use crate::Place;

/// Where each handler in scope is: the function's own, and those each `with` installs.
#[derive(Default)]
pub(super) struct Handlers {
    /// The function's own, by their index in its needs: its hidden parameters, or, in a
    /// closure's body, its captures.
    given: HashMap<usize, Place>,
    /// By the `with` and the handler's index in it.
    installed: HashMap<(ExprId, usize), Place>,
}

impl Handlers {
    /// The handler `ev` names is at `place`.
    pub(super) fn put(&mut self, ev: Evidence, place: Place) {
        match ev {
            Evidence::Param(i) => self.given.insert(i, place),
            Evidence::Install(w, k) => self.installed.insert((w, k), place),
        };
    }

    /// Where the handler `ev` names is.
    pub(super) fn place(&self, ev: Evidence) -> Place {
        match ev {
            Evidence::Param(i) => self.given[&i].clone(),
            Evidence::Install(w, k) => self.installed[&(w, k)].clone(),
        }
    }
}
