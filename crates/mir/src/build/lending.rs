//! What a body lends as less than it is: a refined value as its base, or a part of one, which is
//! asked its predicate once what it was lent to may have changed it (`refine.base.3`).

use std::collections::HashMap;

use moddil_cast::Fit;
use moddil_sema::Ty;
use moddil_syntax::TextRange;

use super::exprs::Inherited;
use crate::{Local, Place};

/// What a call was lent, asked a refinement's predicate where the call is left by unwinding
/// (`refine.base.3`).
pub(super) struct Asked {
    /// The call's source.
    pub(super) range: TextRange,
    /// The refined values lent as their bases, each with its type.
    pub(super) lent: Vec<(Ty, Place)>,
    /// What a function of the base's trait may have changed (`refine.base.2`).
    pub(super) inherited: Option<Inherited>,
}

/// The refined values lent, and what is to ask them.
#[derive(Default)]
pub(super) struct Lending {
    /// For a local holding a view a call gave: the refined values that call was lent as less
    /// than they are, which the view may still borrow. They are asked their predicates when
    /// something is written through it.
    views: HashMap<Local, Vec<(Ty, Place)>>,
    /// Whether the call built next gives a place that is about to be written or lent
    /// (`index_mut`, `deref_mut`): it is asked nothing itself.
    places: bool,
    /// What each call was lent that is asked where the call is left by unwinding.
    asked: Vec<Asked>,
}

impl Lending {
    /// The call built next gives a place, which is to be written or lent if it is `mutable`.
    pub(super) fn gives_place(&mut self, mutable: bool) {
        self.places = mutable;
    }

    /// Whether the call being built is one [`Lending::gives_place`] was said of: no other is.
    pub(super) fn takes_place(&mut self) -> bool {
        std::mem::take(&mut self.places)
    }

    /// `local` holds a view of what was made from `lent`.
    pub(super) fn view_of(&mut self, local: Local, lent: Vec<(Ty, Place)>) {
        if !lent.is_empty() {
            self.views.insert(local, lent);
        }
    }

    /// What may be changed through the view `local` holds, if it holds one.
    pub(super) fn through(&self, local: Local) -> &[(Ty, Place)] {
        self.views.get(&local).map_or(&[], |lent| lent)
    }

    /// Keeps what a call was lent, to be asked where the call is left by unwinding, by the
    /// number a [`super::ScopeItem::Lent`] names it with.
    pub(super) fn ask_on_unwind(&mut self, asked: Asked) -> u32 {
        self.asked.push(asked);
        self.asked.len().fit::<u32>() - 1
    }

    pub(super) fn asked(&self, k: u32) -> &Asked {
        &self.asked[k as usize]
    }
}
