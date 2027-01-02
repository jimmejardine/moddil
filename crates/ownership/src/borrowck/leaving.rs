//! What may leave a body: its result, what it fails with and what it escapes with hold only the
//! borrows the signature its callers see permits (`view.borrow.3`), and none of its own.

use std::collections::BTreeSet;

use moddil_cast::Fit;
use moddil_mir::{Local, Place, Projection};
use moddil_sema::{Code, Diagnostic, ItemTree, LangType, Ty};
use moddil_syntax::TextRange;

use super::facts::{Facts, direct};
use super::loans::Part;
use moddil_sema::permits::Flow;

/// How a value leaves a body.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Leaves {
    /// As its result.
    Result,
    /// As what it fails with.
    Error,
    /// As the value of an `escape`.
    Escape,
}

impl Leaves {
    /// The value, for a message: "the borrow is returned".
    fn participle(self) -> &'static str {
        match self {
            Leaves::Result => "returned",
            Leaves::Error => "failed with",
            Leaves::Escape => "escaped with",
        }
    }
}

/// A value that leaves a body, for [`refused`].
struct Exit {
    how: Leaves,
    span: TextRange,
    /// Whether its type is one its caller takes as a borrow: in another, nothing would keep what
    /// an allocator gave from outliving the allocator (`alloc.view.1`).
    shows: bool,
    /// Whether the result is a raw pointer, which is no borrow: what it is made from is its
    /// user's to see to.
    raw: bool,
    /// Whether what it holds of an allocator's memory is raw pointers ([`shows_raw`]).
    raw_shown: bool,
}

/// The errors of what leaves the body, `leaving` being the loans it holds: a result, an error or an
/// `escape`'s value holds only what the signature the callers see permits
/// (`view.borrow.3`), and no borrow of the body's own.
pub(super) fn refused(
    facts: &Facts<'_>,
    span: TextRange,
    leaving: &BTreeSet<usize>,
    how: Leaves,
) -> Vec<Diagnostic> {
    if how == Leaves::Result && facts.of.static_result {
        return Vec::new();
    }
    let ret = &facts.body.locals[Local::RETURN.index()].ty;
    let exit = Exit {
        how,
        span,
        shows: match how {
            Leaves::Result => facts.items.is_view(ret),
            Leaves::Error => facts.of.fails,
            Leaves::Escape => true,
        },
        raw: how == Leaves::Result && matches!(ret, Ty::Ptr(..)),
        raw_shown: match how {
            Leaves::Result => shows_raw(facts.items, ret),
            Leaves::Error => shows_raw(facts.items, &facts.body.fails),
            Leaves::Escape => false,
        },
    };
    let (mut found, through) = own_leaving(facts, &exit, leaving);
    found.extend(lent_leaving(facts, &exit, leaving, &through));
    found
}

/// What of parameter `slot`'s argument may leave, as `how`.
fn may_leave(facts: &Facts<'_>, how: Leaves, slot: usize) -> Flow {
    match how {
        Leaves::Result => facts.permits.result(slot),
        Leaves::Error => facts.permits.error(slot),
        // Only what the closure captured.
        Leaves::Escape if slot == 0 => Flow::Held,
        Leaves::Escape => Flow::No,
    }
}

/// The errors of the borrows the body itself made, and of an allocator's memory, among the
/// loans `leaving`; and the parameters a borrow of what they point to leaves through, where
/// only what that holds may: reported where the borrow is made.
fn own_leaving(
    facts: &Facts<'_>,
    exit: &Exit,
    leaving: &BTreeSet<usize>,
) -> (Vec<Diagnostic>, Vec<u32>) {
    let how = exit.how;
    let what = how.participle();
    let (mut found, mut through) = (Vec::new(), Vec::new());
    for &li in leaving {
        let loan = &facts.loans()[li];
        // What a parameter's value holds is its caller's to follow: the caller takes what
        // the call gives to hold the memory its arguments held (`super::memory`).
        let passed = loan.part == Part::Passed && !(facts.of.closure && loan.param == Some(0));
        if !exit.shows && loan.param.is_some() && facts.loans().of_allocator(li) {
            if !passed || exit.raw_shown {
                continue;
            }
            let does = match how {
                Leaves::Error => "fails with",
                _ => "returns",
            };
            found.push(Diagnostic::error(
                Code::E0310,
                exit.span,
                format!(
                    "this {does} memory an allocator it was given allocated, in a type \
                     that holds no borrow, so its caller could not keep it from outliving \
                     the allocator: allocate it where it is used"
                ),
            ));
            continue;
        }
        if loan.param.is_some() {
            continue;
        }
        // A borrow through a borrow borrows what that one points to, whose own loans are
        // checked with it.
        if loan.place.is_indirect() {
            // A reborrow through what a value the closure owns with a destructor holds.
            if facts.through_guard(li) {
                found.push(Diagnostic::error(
                    Code::E0308,
                    loan.span,
                    format!(
                        "this borrows through {}, which has a destructor, and the borrow \
                         is {what}: the destructor runs when the closure is dropped, and \
                         could change what the borrow points to while it is still used",
                        facts.name(&direct(&loan.place)),
                    ),
                ));
                continue;
            }
            // A borrow of the value a parameter borrows, not of what it holds:
            // `&self.spare` where the result holds no borrow of `self`
            // (`view.borrow.5`).
            if let Some(p) = of_borrowed_value(facts, &loan.place)
                && facts.permits.by_ref(p as usize)
                && !exit.raw
                && may_leave(facts, how, p as usize) < Flow::Passed
            {
                through.push(p);
                found.push(Diagnostic::error(
                    Code::E0308,
                    loan.span,
                    format!(
                        "this borrows the value {} points to, not what it holds, and the \
                         borrow is {what}: by the signature its callers see, they may drop \
                         or change the value while they use it{}",
                        facts.name(&Place::local(loan.place.local)),
                        hint_from(facts, how, loan.place.local),
                    ),
                ));
            }
            continue;
        }
        if facts.loans().of_allocator(li) {
            found.push(Diagnostic::error(
                Code::E0308,
                loan.span,
                format!(
                    "this installs {} as the allocator, which belongs to the function, so \
                     what it allocated cannot be {what}",
                    facts.name(&direct(&loan.place))
                ),
            ));
            continue;
        }
        let owner = if facts.of.closure {
            "closure"
        } else {
            "function"
        };
        found.push(Diagnostic::error(
            Code::E0308,
            loan.span,
            format!(
                "this borrows {}, which belongs to the {owner}, so the borrow cannot be \
                 {what}",
                facts.name(&direct(&loan.place))
            ),
        ));
    }
    (found, through)
}

/// The errors of the borrows the body was lent among the loans `leaving`, which the
/// signature does not permit to leave: not those of a parameter in `through`, reported
/// already.
fn lent_leaving(
    facts: &Facts<'_>,
    exit: &Exit,
    leaving: &BTreeSet<usize>,
    through: &[u32],
) -> Vec<Diagnostic> {
    let hidden = exit.how == Leaves::Result && !exit.shows;
    let mut found = Vec::new();
    for &li in leaving {
        let Some(p) = facts.loans()[li].param else {
            continue;
        };
        if exit.raw || (hidden && facts.loans().of_allocator(li)) {
            continue;
        }
        let permitted = facts.part(li) <= may_leave(facts, exit.how, facts.slot(li));
        if !permitted && !through.contains(&p) {
            found.push(lent_leaves(facts, exit, p));
        }
    }
    found
}

/// The error of a borrow lent to parameter `p` that leaves as `exit` says.
fn lent_leaves(facts: &Facts<'_>, exit: &Exit, p: u32) -> Diagnostic {
    let (how, span) = (exit.how, exit.span);
    let name = facts.name(&Place::local(Local(p + 1)));
    match how {
        // A handler the function was given, which a boxed closure it returns borrows
        // (`expr.closure.stored.1`).
        Leaves::Result if !facts.of.closure && p >= facts.of.written_params => Diagnostic::error(
            Code::E0310,
            span,
            "the returned value holds a borrow of a handler the function was given, \
             which lives only as long as the call: install the handler inside it, or \
             move the `with` out to where the value is used",
        ),
        Leaves::Result if facts.of.closure => Diagnostic::error(
            Code::E0308,
            span,
            "this gives back a `&mut` borrow the closure captured, which it has for \
             as long as it can be called: a closure called once (one that moves it \
             out) may give it",
        ),
        Leaves::Result if facts.of.declares_borrow => Diagnostic::error(
            Code::E0310,
            span,
            format!(
                "the returned borrow may come from {name}, which the signature does \
                 not allow{}",
                hint_from(facts, how, Local(p + 1)),
            ),
        ),
        Leaves::Result => Diagnostic::error(
            Code::E0308,
            span,
            format!(
                "this gives back a borrow it was lent, {name}: its callers lend the \
                 borrow for the call alone, since the result they see holds no borrow \
                 of it{}",
                hint_from(facts, how, Local(p + 1)),
            ),
        ),
        Leaves::Error => Diagnostic::error(
            Code::E0308,
            span,
            format!(
                "this fails with a borrow it was lent, {name}: its callers lend the \
                 borrow for the call alone, since the error they see holds no borrow \
                 of it"
            ),
        ),
        Leaves::Escape => Diagnostic::error(
            Code::E0308,
            span,
            "this escapes with what the closure was given or lent, which whoever \
             called the closure may have made for the call alone: an `escape`'s value \
             holds only what the closure captured",
        ),
    }
}

/// How the signature would permit a borrow of the parameter `local` in the result, for
/// the message of one that does not.
fn hint_from(facts: &Facts<'_>, how: Leaves, local: Local) -> String {
    if how != Leaves::Result || facts.of.closure {
        return String::new();
    }
    let name = facts.body.locals[local.index()].name.clone();
    let name = name.unwrap_or_else(|| "it".to_string());
    if facts.of.of_trait {
        format!(": the trait's method says so with `from {name}` after its result type")
    } else {
        format!(": say `from {name}` after the result type")
    }
}

/// Whether `place` is part of the value a borrowed parameter points to, reached without
/// going through a borrow that value holds: `(*self).buf`, and what a `Box` of it owns, not
/// `*(*self).xs` for a field `xs: &[T]`. The parameter, if it is.
fn of_borrowed_value(facts: &Facts<'_>, place: &Place) -> Option<u32> {
    let l = place.local.index();
    if l == 0 || l > facts.body.arg_count || facts.of.closure {
        return None;
    }
    if !matches!(facts.body.locals[l].ty, Ty::Ref(..))
        || place.projection.first() != Some(&Projection::Deref)
    {
        return None;
    }
    (1..place.projection.len())
        .all(|k| {
            place.projection[k] != Projection::Deref || {
                let through = Place {
                    local: place.local,
                    projection: place.projection[..k].to_vec(),
                };
                !matches!(
                    facts.body.place_ty(facts.items, &through),
                    Ty::Ref(..) | Ty::Ptr(..)
                )
            }
        })
        .then_some(l.fit::<u32>() - 1)
}

/// Whether the heap memory a value of type `ty` holds is raw pointers', alone or in an `Option`,
/// a `Result` or a tuple: an allocator's own functions give their memory so.
fn shows_raw(items: &ItemTree, ty: &Ty) -> bool {
    let all = |ts: &[Ty]| (ts.iter()).all(|t| !items.may_own_heap(t) || shows_raw(items, t));
    match ty {
        Ty::Ptr(..) => true,
        Ty::Tuple(ts) => all(ts),
        Ty::Adt(a, _, args) => {
            let holder = [LangType::Option, LangType::Result]
                .into_iter()
                .any(|k| items.lang(k) == Some(*a));
            holder && all(args)
        }
        _ => false,
    }
}
