//! Where the code lowered comes from: the source location the lowering gives each instruction is
//! the number of a place in a file, and a counted call has one of its own, by which its return
//! address names its site.

use std::collections::HashMap;

use cranelift_codegen::ir::SourceLoc;
use moddil_cast::Fit;
use moddil_sema::FileId;

/// The places a module's code comes from, and its counted calls' sites.
#[derive(Default)]
pub(crate) struct Locations {
    /// Each a file and an offset in it, numbered by the source location (less one) its code is
    /// given.
    places: Vec<(FileId, u32)>,
    /// The number of each place that is not a counted call's.
    ids: HashMap<(FileId, u32), u32>,
    /// Each counted call's site, by the source location its instruction alone has: how a
    /// return address is known for a counted call's, where a trap reads them off the frames.
    counted: HashMap<u32, u32>,
}

impl Locations {
    /// The source location of the code from offset `offset` of file `file`.
    pub(super) fn at(&mut self, file: FileId, offset: u32) -> SourceLoc {
        let n = self.places.len().fit::<u32>();
        let id = *self.ids.entry((file, offset)).or_insert(n);
        if id == n {
            self.places.push((file, offset));
        }
        SourceLoc::new(id + 1)
    }

    /// A source location for the counted call at site `site`, from offset `offset` of file
    /// `file`: the call's alone.
    pub(super) fn counted(&mut self, file: FileId, offset: u32, site: u32) -> SourceLoc {
        self.places.push((file, offset));
        let loc = SourceLoc::new(self.places.len().fit::<u32>());
        self.counted.insert(loc.bits(), site);
        loc
    }

    /// The site of the counted call whose source location is `loc`, if it is one's.
    pub(super) fn site(&self, loc: u32) -> Option<u32> {
        self.counted.get(&loc).copied()
    }

    /// The counted calls' source locations, each with its site, in order.
    pub(super) fn sites(&self) -> Vec<(u32, u32)> {
        let mut all: Vec<(u32, u32)> = self.counted.iter().map(|(a, b)| (*a, *b)).collect();
        all.sort_unstable();
        all
    }

    /// The places, by their numbers.
    pub(super) fn places(&self) -> &[(FileId, u32)] {
        &self.places
    }
}
