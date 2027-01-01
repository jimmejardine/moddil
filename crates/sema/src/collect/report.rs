//! Where collecting reports a problem, by the source it is in.
//!
//! Only problems in the file reach the user. Those in derived code are moved to the `derive`
//! attribute they come from, and the rest (the prelude's, or derived code with no attribute in
//! the file) are kept hidden, for tests.

use crate::FileId;
use moddil_syntax::TextRange;

use crate::Diagnostic;
use crate::derive::Expansion;
use crate::items::{Origin, Src};

pub(super) struct Reporter<'a> {
    expansion: &'a Expansion,
    shown: Vec<Diagnostic>,
    hidden: Vec<Diagnostic>,
}

impl<'a> Reporter<'a> {
    pub(super) fn new(expansion: &'a Expansion) -> Self {
        Reporter {
            expansion,
            shown: Vec::new(),
            hidden: Vec::new(),
        }
    }

    /// Reports `ds`, found in source `src` (at `origin`, for a derived item: what the derived
    /// code comes from).
    pub(super) fn report(&mut self, src: Src, origin: Option<Origin>, ds: Vec<Diagnostic>) {
        for mut d in ds {
            match src {
                Src::File(f) => self.shown.push(d.in_file(f)),
                Src::Derived => match origin {
                    Some(o) => {
                        d.range = o.range;
                        d.labels.clear();
                        self.shown.push(d.in_file(o.file));
                    }
                    None => self.hidden.push(d),
                },
                Src::Prelude => self.hidden.push(d),
            }
        }
    }

    /// Reports `d`, found in file `file`.
    pub(super) fn push_in(&mut self, file: FileId, d: Diagnostic) {
        self.shown.push(d.in_file(file));
    }

    /// For an item in the derived source: what in a file it comes from.
    pub(super) fn origin(&self, src: Src, range: TextRange) -> Option<Origin> {
        if src != Src::Derived {
            return None;
        }
        let (s, range) = self.origin_src(range)?;
        Some(Origin {
            file: s.file()?,
            range,
        })
    }

    /// Whether the derived item at `range` is a component's code (`dist.remote.1`).
    pub(super) fn component_code(&self, range: TextRange) -> bool {
        self.expansion
            .components
            .iter()
            .any(|r| r.start <= range.start && range.end <= r.end)
    }

    /// Whether the derived item at `range` has its name declared (`dist.remote.1`).
    pub(super) fn named(&self, range: TextRange) -> bool {
        self.expansion
            .named
            .iter()
            .any(|r| r.start <= range.start && range.end <= r.end)
    }

    /// For an item in the derived source: the source its `derive` attribute is in, and where.
    pub(super) fn origin_src(&self, range: TextRange) -> Option<(Src, TextRange)> {
        self.expansion
            .origins
            .iter()
            .find(|(r, _, _)| r.start <= range.start && range.end <= r.end)
            .map(|&(_, s, attr)| (s, attr))
    }

    /// The problems reported: those shown, and those hidden.
    pub(super) fn finish(&mut self) -> (Vec<Diagnostic>, Vec<Diagnostic>) {
        (
            std::mem::take(&mut self.shown),
            std::mem::take(&mut self.hidden),
        )
    }
}
