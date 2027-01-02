//! What a place comes to keep of what is written or lent there (`view.borrow.1`,
//! `view.borrow.2`), and the errors of a borrow kept where it cannot be.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};

use moddil_mir::{Local, Place};
use moddil_sema::{Code, Diagnostic, Ty};
use moddil_syntax::TextRange;

use super::facts::{Facts, direct};
use super::holders::Holders;
use super::loans::Part;
use super::moved::PlaceKey;
use moddil_sema::permits::Flow;

/// Which loans a place may come to keep.
#[derive(Default)]
pub(super) struct Keeping {
    /// What [`moddil_sema::ItemTree::may_borrow_of`] said of two types, which is asked of each
    /// borrow a call is given and each place it could put it.
    borrows_of: RefCell<HashMap<(Ty, Ty), bool>>,
    /// While a call's places take what it may keep: the loans of the arguments whose types
    /// the callee does not know.
    unknown: BTreeSet<usize>,
}

impl Keeping {
    /// The places a call changes take what it is given, until [`Keeping::end_call`]: `unknown`
    /// are the loans of the arguments whose types its callee does not know.
    pub(super) fn begin_call(&mut self, unknown: BTreeSet<usize>) {
        self.unknown = unknown;
    }

    pub(super) fn end_call(&mut self) {
        self.unknown.clear();
    }

    /// Which of the loans `given` the place of loan `t` may come to hold, and whether one not
    /// among them is of part of the place, made through a borrow of it: a value does not hold a
    /// borrow of itself (`view.borrow.1`). `written` is as for `Checker::lend`.
    pub(super) fn entering(
        &self,
        facts: &Facts<'_>,
        t: usize,
        given: &BTreeSet<usize>,
        written: bool,
        h: &Holders,
    ) -> (BTreeSet<usize>, bool) {
        let into = &facts.loans()[t];
        // A call is not taken to put in the place a borrow of a place of a type it holds no
        // borrow of.
        let fits = if written { None } else { facts.holder_ty(t) };
        let mut itself = false;
        let enters = |&g: &usize| {
            let loan = &facts.loans()[g];
            let holder = &h[loan.place.local.index()];
            if g == t || !facts.may_enter(t, g) {
                return false;
            }
            if let Some(ty) = &fits {
                // What a value of the place's type may hold (`view.borrow.4`).
                if !facts.may_carry(ty, g) {
                    return false;
                }
                let known = loan.param.is_none() && !self.unknown.contains(&g);
                if known && !self.may_borrow_loaned(facts, ty, g) {
                    return false;
                }
            }
            // A borrow of another part of the same local is not made through it.
            let apart = loan.place.local == into.place.local
                && !PlaceKey::of(&loan.place).overlaps(&PlaceKey::of(&into.place));
            let through_it =
                loan.param.is_none() && loan.place.is_indirect() && holder.contains(&t) && !apart;
            if through_it && into.param.is_none() {
                itself |= !facts.through_held(&loan.place);
                return false;
            }
            if written {
                !(through_it && (into.part == Part::Held) == facts.through_held(&loan.place))
            } else {
                // A closure's arguments are parts of one local, which holds the loans of them
                // all: another argument is no part of this one.
                let another = facts.of.closure
                    && loan.param.is_some()
                    && into.param.is_some()
                    && facts.slot(g) != facts.slot(t);
                another || !holder.contains(&t)
            }
        };
        let entering = given.iter().copied().filter(enters).collect();
        (entering, itself)
    }

    /// Whether a value of type `holder` may hold a borrow of what loan `g`, the body's own,
    /// borrows.
    fn may_borrow_loaned(&self, facts: &Facts<'_>, holder: &Ty, g: usize) -> bool {
        let of = facts.body.place_ty(facts.items, &facts.loans()[g].place);
        let key = (holder.clone(), of);
        let known = self.borrows_of.borrow().get(&key).copied();
        known.unwrap_or_else(|| {
            let may = facts.items.may_borrow_of(&key.0, &key.1);
            self.borrows_of.borrow_mut().insert(key, may);
            may
        })
    }
}

/// Whether `given` has a borrow of what the parameter of loan `t` points to, which would be
/// put in what that holds.
pub(super) fn keeps_of_itself(facts: &Facts<'_>, t: usize, given: &BTreeSet<usize>) -> bool {
    let into = &facts.loans()[t];
    into.param.is_some()
        && facts.part(t) == Flow::Passed
        && given.iter().any(|&g| {
            // A closure's captured `&mut` is reborrowed through the closure, so no other
            // capture keeps it past the call (`view.borrow.7`).
            let loan = &facts.loans()[g];
            loan.param == into.param
                && (loan.elem == into.elem || (facts.of.closure && into.param == Some(0)))
                && facts.part(g) == Flow::Passed
        })
}

/// The error of a borrow of what the parameter of loan `t` points to, put in what that holds.
pub(super) fn stores_of_itself(facts: &Facts<'_>, span: TextRange, t: usize) -> Diagnostic {
    if facts.of.closure && facts.loans()[t].param == Some(0) {
        return Diagnostic::error(
            Code::E0308,
            span,
            "this keeps a `&mut` borrow the closure captured in a place that outlives \
             the call: a closure that can be called again would give the same `&mut` \
             borrow twice",
        );
    }
    let what = facts.name(&Place::local(facts.loans()[t].place.local));
    Diagnostic::error(
        Code::E0308,
        span,
        format!(
            "this stores a borrow of what {what} points to in what that holds, which \
             outlives the borrow: a caller does not take the value to borrow itself"
        ),
    )
}

/// The error, if there is one, of the loans `given` being put in a place parameter `param`
/// reaches, that of loan `t`, where they outlive the call.
pub(super) fn outlives_call(
    facts: &Facts<'_>,
    span: TextRange,
    t: usize,
    param: u32,
    given: &BTreeSet<usize>,
) -> Option<Diagnostic> {
    let into = facts.slot(t);
    let lent = |g: usize| facts.loans()[g].param.is_some();
    let text = if (given.iter()).any(|&g| !lent(g) && !facts.loans()[g].place.is_indirect()) {
        "this stores a borrow of a local where it outlives the function: in a view the \
         caller lent"
            .to_string()
    } else if let Some(&g) = given.iter().find(|&&g| facts.through_guard(g)) {
        format!(
            "this stores a borrow made through {}, which has a destructor, where it \
             outlives the call: the destructor runs when the closure is dropped, and could \
             change what the borrow points to while it is still used",
            facts.name(&direct(&facts.loans()[g].place))
        )
    } else if (given.iter())
        .any(|&g| lent(g) && facts.slot(g) == into && facts.part(g) == Flow::Passed)
    {
        // Its callers do not take the value to borrow itself.
        format!(
            "this stores a borrow of what {} points to in what that holds, which outlives \
             the borrow: a caller does not take the value to borrow itself",
            facts.name(&Place::local(Local(param + 1)))
        )
    } else {
        // What the signature does not permit to be kept there.
        let &g = given.iter().find(|&&g| {
            lent(g)
                && facts.slot(g) != into
                && facts.part(g) > facts.permits.keeps(facts.slot(g), into)
        })?;
        let from = facts.loans()[g].param.unwrap_or_default();
        let (from, what) = lent_and_kept(facts, from, param);
        format!(
            "this stores {from} where it outlives the call, {what}: the callers lend the \
             borrow for the call alone, since nothing they see says it is kept{}",
            keeps_hint(facts)
        )
    };
    Some(Diagnostic::error(Code::E0308, span, text))
}

/// For a message: a borrow lent to parameter `from`, and what parameter `into` reaches. A
/// closure's two parameters are described, not named.
fn lent_and_kept(facts: &Facts<'_>, from: u32, into: u32) -> (String, String) {
    if facts.of.closure {
        let from = match from {
            0 => "a borrow the closure captured (it has it for the call)",
            _ => "a borrow the closure was lent",
        };
        let what = match into {
            0 => "in what the closure captured",
            _ => "in what the closure is given",
        };
        return (from.to_string(), what.to_string());
    }
    let name = |p: u32| facts.name(&Place::local(Local(p + 1)));
    (
        format!("a borrow it was lent, {},", name(from)),
        format!("in what {} reaches", name(into)),
    )
}

/// How a signature says a lent borrow is kept, for the message of one that does not.
fn keeps_hint(facts: &Facts<'_>) -> &'static str {
    if facts.of.closure {
        " (a closure keeps what its bound gives it for a type parameter, `F: FnMut(T)`, \
         and a borrow the bound says is `from` a parameter, `F: FnMut(&T from xs)`)"
    } else {
        " (a place declared to hold such a borrow keeps it, `&mut Vec<&T>`, and one with a \
         `from` clause, `out: &mut Out from x`; an impl's method is held to its trait's \
         declaration)"
    }
}
