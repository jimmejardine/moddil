//! Which loans each local may hold at a point.

use moddil_cast::Fit;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::rc::Rc;

use super::live::Locals;
use super::loans::Loans;
use moddil_mir::Local;

/// The loans each local may hold: who holds each loan, by local, and ([`Holders::KEPT`]) the
/// loans kept in a view the caller lent, which live until the body ends. Only the locals that
/// hold one are kept: a body of a thousand locals has a state at each of its blocks, and most
/// of its locals hold none.
#[derive(Clone, Default)]
pub(super) struct Holders {
    /// Each set is shared with the states it was carried to until one of them changes it: a
    /// local that holds a thousand loans holds them at each block after.
    held: BTreeMap<usize, Rc<BTreeSet<usize>>>,
}

impl Holders {
    /// Where the loans kept in a view the caller lent are held.
    pub(super) const KEPT: usize = usize::MAX;

    /// What `other` holds too; whether that is more.
    pub(super) fn join(&mut self, other: &Holders) -> bool {
        let mut changed = false;
        for (&at, more) in &other.held {
            if more.is_empty() {
                continue;
            }
            match self.held.get_mut(&at) {
                None => {
                    self.held.insert(at, more.clone());
                }
                Some(mine) if Rc::ptr_eq(mine, more) || more.is_subset(mine) => continue,
                Some(mine) => Rc::make_mut(mine).extend(more.iter().copied()),
            }
            changed = true;
        }
        changed
    }

    /// Each loan held is kept only where `keep` says so.
    pub(super) fn retain(&mut self, mut keep: impl FnMut(usize) -> bool) {
        self.held.retain(|_, held| {
            if held.iter().any(|&l| !keep(l)) {
                Rc::make_mut(held).retain(|&l| keep(l));
            }
            !held.is_empty()
        });
    }

    pub(super) fn clear(&mut self, at: usize) {
        self.held.remove(&at);
    }

    /// What goes on to a block where the locals `mentioned` are still named: what they hold,
    /// what is kept, and what the locals those loans borrow hold, which is read through them.
    /// What a local named nowhere later holds is read by nothing.
    pub(super) fn carried(&self, mentioned: &Locals, loans: &Loans) -> Holders {
        let mut out = Holders::default();
        let mut reached: Vec<usize> = Vec::new();
        for (&at, held) in &self.held {
            if at == Self::KEPT || mentioned.has(Local(at.fit::<u32>())) {
                out.held.insert(at, held.clone());
                reached.extend(held.iter());
            }
        }
        let mut looked = Locals::default();
        while let Some(li) = reached.pop() {
            let local = loans[li].place.local;
            let at = local.index();
            if looked.has(local) {
                continue;
            }
            looked.insert(local);
            if !out.held.contains_key(&at)
                && let Some(held) = self.held.get(&at)
            {
                out.held.insert(at, held.clone());
                reached.extend(held.iter());
            }
        }
        out
    }

    /// The loans held where `live` says a local is, and those kept.
    pub(super) fn of<'h>(
        &'h self,
        live: impl Fn(Local) -> bool + 'h,
    ) -> impl Iterator<Item = &'h BTreeSet<usize>> {
        (self.held.iter())
            .filter(move |&(&at, _)| at == Self::KEPT || live(Local(at.fit::<u32>())))
            .map(|(_, held)| &**held)
    }
}

impl std::ops::Index<usize> for Holders {
    type Output = BTreeSet<usize>;

    fn index(&self, at: usize) -> &BTreeSet<usize> {
        static NONE: BTreeSet<usize> = BTreeSet::new();
        self.held.get(&at).map_or(&NONE, |held| held)
    }
}

impl std::ops::IndexMut<usize> for Holders {
    fn index_mut(&mut self, at: usize) -> &mut BTreeSet<usize> {
        Rc::make_mut(self.held.entry(at).or_default())
    }
}
