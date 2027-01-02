//! What a body's `escape`s carry out of it (`expr.escape.1`, `view.borrow.8`).

use std::collections::BTreeSet;

use moddil_cast::Fit;
use moddil_mir::Local;
use moddil_sema::{ClosureTy, Ty};

use super::facts::Facts;

/// Where the values of a body's `escape`s go, and what they may hold.
pub(super) struct Escapes<'a> {
    /// In a function: the slot, which the function returns.
    slot: Option<Local>,
    /// In a closure: whether it captures the borrow of the slot.
    captured: bool,
    /// For each closure made in the body: which of its captures its `escape`s' values may
    /// hold a borrow of, or of what they hold ([`super::Checked::escapes`]).
    of_closure: &'a dyn Fn(&ClosureTy) -> Vec<u32>,
    /// For a closure's body: the captures its `escape`s' values may hold, so far.
    captures: BTreeSet<u32>,
    /// The locals a closure that may `escape` with what they hold has a `&mut` borrow of:
    /// what they come to hold later, the slot may hold too.
    feeds: BTreeSet<Local>,
}

impl<'a> Escapes<'a> {
    pub(super) fn new(
        slot: Option<Local>,
        captured: bool,
        of_closure: &'a dyn Fn(&ClosureTy) -> Vec<u32>,
    ) -> Self {
        Escapes {
            slot,
            captured,
            of_closure,
            captures: BTreeSet::new(),
            feeds: BTreeSet::new(),
        }
    }

    /// The captures of closure `c`, made in the body, that what it escapes with may hold: none
    /// where no closure of the function escapes.
    pub(super) fn of_closure(&self, c: &ClosureTy) -> Vec<u32> {
        match self.slot.is_some() || self.captured {
            true => (self.of_closure)(c),
            false => Vec::new(),
        }
    }

    /// A closure's `escape` gives `leaving` to the function it returns from: the captures
    /// they are of are those the closure escapes with.
    pub(super) fn give(&mut self, facts: &Facts<'_>, leaving: &BTreeSet<usize>) {
        if !facts.of.closure {
            return;
        }
        let count = match &facts.body.locals[1].ty {
            Ty::Tuple(ts) => ts.len().fit::<u32>(),
            _ => 0,
        };
        for &l in leaving {
            let loan = &facts.loans()[l];
            match (loan.param, loan.elem) {
                (Some(0), Some(k)) => {
                    self.captures.insert(k);
                }
                (Some(0), None) => self.captures.extend(0..count),
                _ => {}
            }
        }
    }

    /// A closure that may `escape` with the loans `given` can change what those made by `&mut`
    /// borrow: what the locals they are of come to hold later, the slot may ([`Escapes::feeds`]).
    pub(super) fn feed(&mut self, facts: &Facts<'_>, given: &BTreeSet<usize>) {
        for &l in given {
            let loan = &facts.loans()[l];
            if loan.param.is_none() && loan.mutable && !loan.place.is_indirect() {
                self.feeds.insert(loan.place.local);
            }
        }
    }

    /// Whether what `local` comes to hold, the slot may too.
    pub(super) fn feeds(&self, local: Local) -> bool {
        self.feeds.contains(&local)
    }

    /// Those of the loans `given` that a value of the slot's type may hold (`view.borrow.4`): a
    /// borrow of a local only of a type it holds a borrow of. None where there is no slot.
    pub(super) fn slot_takes(
        &self,
        facts: &Facts<'_>,
        given: &BTreeSet<usize>,
    ) -> Option<BTreeSet<usize>> {
        let slot = &facts.body.locals[self.slot?.index()].ty;
        let fits = |l: usize| {
            let loan = &facts.loans()[l];
            facts.may_carry(slot, l)
                && (loan.param.is_some() || {
                    let of = facts.body.place_ty(facts.items, &loan.place);
                    facts.items.may_borrow_of(slot, &of)
                })
        };
        Some(given.iter().copied().filter(|&l| fits(l)).collect())
    }

    /// The captures found, those of a closure's body that what it escapes with may hold.
    pub(super) fn captures(self) -> Vec<u32> {
        self.captures.into_iter().collect()
    }
}
