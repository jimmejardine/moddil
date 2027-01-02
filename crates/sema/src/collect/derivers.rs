//! The derive functions of a program (`comptime.derive.1`), and what names them before its items
//! are resolved.

use std::collections::{HashMap, HashSet};

use moddil_syntax::{SyntaxNode, TextRange};

use crate::derive;
use crate::items::Src;
use crate::{FileId, FnId, ModuleId, TraitId};

use super::{Site, templates};

/// The derive functions, by index among the functions.
#[derive(Clone, Default)]
pub(super) struct Derivers {
    /// Each one's source, module and node.
    fns: HashMap<FnId, Site>,
    /// Each one's `#[derive_for(…)]` (`comptime.derive.for.1`), by the attribute's source and
    /// range: the function, whose template each impl it makes is.
    made: HashMap<(Src, TextRange), FnId>,
    /// The template of each one asked for it.
    templates: HashMap<FnId, Option<SyntaxNode>>,
    /// The traits whose `#[derive_by(f)]` names one, which is not resolved yet.
    named: HashSet<TraitId>,
}

/// What is kept of those of a program's files: each one's function, file, module and where its
/// node is, and the traits that name one.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct Kept {
    fns: Vec<(FnId, FileId, ModuleId, TextRange)>,
    named: Vec<TraitId>,
}

impl Derivers {
    pub(super) fn add(&mut self, f: FnId, site: Site) {
        if let Some((range, _)) = derive::derive_for_attr(&site.2) {
            self.made.insert((site.0, range), f);
        }
        self.fns.insert(f, site);
    }

    pub(super) fn has(&self, f: FnId) -> bool {
        self.fns.contains_key(&f)
    }

    pub(super) fn get(&self, f: FnId) -> Option<&Site> {
        self.fns.get(&f)
    }

    /// The derive function whose `#[derive_for(…)]`, at `attr`, made an impl.
    pub(super) fn made_for(&self, attr: (Src, TextRange)) -> Option<FnId> {
        self.made.get(&attr).copied()
    }

    /// The template of derive function `f`: looked for in its body once, however many impls are
    /// derived by it.
    pub(super) fn template(&mut self, f: FnId) -> Option<SyntaxNode> {
        let (_, _, node) = self.fns.get(&f)?;
        let found = self.templates.entry(f);
        found
            .or_insert_with(|| templates::template_impl(node))
            .clone()
    }

    /// Trait `t` has a `#[derive_by(…)]`, to be resolved.
    pub(super) fn name(&mut self, t: TraitId) {
        self.named.insert(t);
    }

    pub(super) fn is_named(&self, t: TraitId) -> bool {
        self.named.contains(&t)
    }

    /// These, where every trait's `#[derive_by(…)]` is resolved.
    pub(super) fn without_names(mut self) -> Derivers {
        self.named.clear();
        self
    }

    /// What is kept of these, beside the prelude's, which are `base`: `None` if one is not in a
    /// file.
    pub(super) fn keep(&self, base: &Derivers) -> Option<Kept> {
        let mut fns = Vec::new();
        for (f, (src, module, node)) in &self.fns {
            match src {
                Src::File(file) => fns.push((*f, *file, *module, node.text_range())),
                Src::Prelude if base.has(*f) => {}
                _ => return None,
            }
        }
        fns.sort_unstable_by_key(|d| d.0);
        let mut named: Vec<TraitId> = self.named.iter().copied().collect();
        named.sort_unstable();
        Some(Kept { fns, named })
    }

    /// The prelude's, which these are, with those `kept` of a program's files: `node` finds the
    /// one in a file at a range.
    pub(super) fn with(
        &self,
        kept: &Kept,
        node: &dyn Fn(FileId, TextRange) -> Option<SyntaxNode>,
    ) -> Derivers {
        let mut all = self.clone();
        for &(f, file, module, range) in &kept.fns {
            if let Some(node) = node(file, range) {
                all.fns.insert(f, (Src::File(file), module, node));
            }
        }
        all.named.extend(kept.named.iter().copied());
        all
    }
}
