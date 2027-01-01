//! Marks: where the builder knows a value was just found to be of its refinement, it says so
//! with a [`Statement::Assume`], and the predicate becomes a fact for the checks a body's
//! conditions prove (`crate::proven`; `specs/performance.md`: Checks and their elision).
//!
//! **Why a mark and not the type.** A place of a refined type is not taken to hold a value its
//! predicate holds of. Safe code keeps it so (`refine.base.2`, `refine.base.3`: what a
//! function of the base's trait made, and what a call was lent as its base, are asked the
//! predicate when the call returns), but `unsafe` code writes what it will through a raw
//! pointer, and MIR holds a refined value as its base, in a place a check may be reached
//! before. So a parameter, a call's result and a field of a refined type are **not** marked:
//! a mark is made only where the body itself has just seen the predicate hold of the value,
//! at the places the builder asks it:
//!
//! - the result of the refinement's `new`, where the call returns without an error
//!   (`refine.new.1`: the compiler writes `new`'s body, which gives the value back only once
//!   the predicate has held of it), and of `Refined::refine`, which is that `new`
//!   (`refine.trait.1`);
//! - what a function of the base's trait made or changed, past the check that it is still of
//!   the refinement (`refine.base.2`, [`crate::TrapClass::Refinement`]): one mark for the
//!   refinement and one for each refinement it is of, all of which the check asked. Not in
//!   generic code, where the type is not known to be a refinement;
//! - a refined value a call was lent as its base, or whose part was written, past the check
//!   that follows the call or the write (`refine.base.3`);
//! - the value a pattern `q: X` matched, on the way the predicate held (`refine.pat.1`,
//!   `refine.pat.2`).
//!
//! A literal of a refined type needs none: its value is a constant the pass knows. Cleanup
//! code (a `defer`'s body as unwinding runs it) has none: its checks stay.
//!
//! **What a mark is.** As the builder leaves it, in the body every instance shares: a borrow of
//! the place, a call of the refinement's predicate (its `check`: of the refinement alone, not
//! of the refinements it is of) given that borrow, whose result goes to a `bool` local, and
//! an `Assume` of that local where the call returns. The call is made for the mark alone
//! ([`Body::mark_call`]): the MIR interpreter does not run it, and the borrow is not one that
//! takes its place's address ([`Body::address_taken`]) or that the ownership checks hold
//! against the place.
//!
//! **What becomes of it in an instance** ([`put_in`], [`finish`]). The predicate's body is put
//! in the call's place as any small body is (`crate::inline`). A mark is kept for the pass
//! only if that left the condition as plain code of the place itself:
//!
//! - the borrow is gone: the predicate looks through its parameter alone, so what it reads
//!   is the place (not a place reached through a raw pointer, or one that may move);
//! - the code put in has no check, no call, no borrow and no write but to its own locals:
//!   comparisons, `&&`, `||` and the bitwise operators. Not arithmetic: what is left of it
//!   without a check wraps (`+%`), and the pass's facts are of sums that do not. It reads the place
//!   as the check that came just before it did, and the predicate is pure (`refine.1`), so it gives
//!   what that check gave: true.
//!
//! Any other mark is taken out before the pass, with its call. So a predicate the pass cannot
//! read is no fact, and one that could trap or not return is never run again. After the pass
//! the marks that were kept are taken out too, with the code of their predicates: a back end
//! is given no `Assume`, and a mark makes no code. Where the proven checks are kept to be
//! checked (`MODDIL_VERIFY_ELIDED`), a mark that was kept is instead an `Assert` of
//! [`crate::TrapClass::Proven`], with the predicate's code before it: a run then traps where
//! a mark was wrong.
//!
//! A fact from a mark is a fact as one from a branch is: it holds where the mark is, and ends
//! where the pass's rules end it (a write to the place, a call or a write through a borrow for
//! a place in memory). Nothing is known of the value later by its type.

use crate::instance::{Instance, Mono};
use crate::proven::{Named, named};
use crate::{
    BinOp, BlockId, Body, Local, Operand, Place, Rvalue, Statement, Terminator, TrapClass,
};
use moddil_cast::Fit;

impl Body {
    /// Whether block `b` ends in the call of a mark: one whose result is a local that an
    /// `Assume` where the call returns reads. It is made for the mark alone, and running
    /// it changes nothing.
    #[must_use]
    pub fn mark_call(&self, b: usize) -> bool {
        match self.blocks.get(b).map(|b| &b.terminator) {
            Some(Terminator::Call { dest, target, .. }) => self.mark_reads(dest, *target),
            _ => false,
        }
    }

    /// Whether a call whose result goes to `dest` and that returns to block `target` is a
    /// mark's ([`Body::mark_call`]): an `Assume` there reads `dest`, a local.
    #[must_use]
    pub fn mark_reads(&self, dest: &Place, target: BlockId) -> bool {
        dest.projection.is_empty()
            && self.blocks.get(target.index()).is_some_and(|to| {
                to.statements.iter().any(
                    |s| matches!(s, Statement::Assume { cond: Operand::Copy(p), .. } if p == dest),
                )
            })
    }

    /// The statement of block `b` that makes the borrow a mark's call is given, if the block
    /// ends in one ([`Body::mark_call`]).
    pub(crate) fn mark_borrow(&self, b: usize) -> Option<usize> {
        if !self.mark_call(b) {
            return None;
        }
        let Terminator::Call { args, .. } = &self.blocks[b].terminator else {
            return None;
        };
        let [Operand::Move(given)] = &args[..] else {
            return None;
        };
        self.blocks[b]
            .statements
            .iter()
            .rposition(|s| matches!(s, Statement::Assign(to, Rvalue::Ref(false, _)) if to == given))
    }
}

/// A mark as the builder left it.
struct Made {
    /// The block that ends in its call.
    call: usize,
    /// The local the borrow it gives the call is in.
    borrow: Option<Local>,
    /// The `bool` local the call's result goes to, which the `Assume` reads.
    cond: Local,
}

/// The marks of `body` whose calls are still calls.
fn made(body: &Body) -> Vec<Made> {
    (0..body.blocks.len())
        .filter(|&b| body.mark_call(b))
        .filter_map(|b| {
            let Terminator::Call { args, dest, .. } = &body.blocks[b].terminator else {
                return None;
            };
            let borrow = match &args[..] {
                [Operand::Move(p)] if p.projection.is_empty() => Some(p.local),
                _ => None,
            };
            Some(Made {
                call: b,
                borrow,
                cond: dest.local,
            })
        })
        .collect()
}

/// Whether `body` has a mark.
pub(crate) fn any(body: &Body) -> bool {
    (body.blocks.iter().flat_map(|b| &b.statements)).any(|s| matches!(s, Statement::Assume { .. }))
}

/// Takes statement `at` of block `b` out.
fn take(body: &mut Body, b: usize, at: usize) {
    let block = &mut body.blocks[b];
    block.statements.remove(at);
    block.spans.remove(at);
    block.nodes.remove(at);
}

/// Takes the `Assume` that reads `cond` out of block `b`, and the borrow in `borrow` out of
/// block `from`, if it is still made there.
fn unmark(body: &mut Body, from: usize, borrow: Option<Local>, b: usize, cond: Local) {
    let read = Place::local(cond);
    let at = body.blocks[b]
        .statements
        .iter()
        .position(|s| matches!(s, Statement::Assume { cond: Operand::Copy(p), .. } if *p == read));
    if let Some(at) = at {
        take(body, b, at);
    }
    let Some(borrow) = borrow.map(Place::local) else {
        return;
    };
    let at = body.blocks[from]
        .statements
        .iter()
        .rposition(|s| matches!(s, Statement::Assign(to, Rvalue::Ref(false, _)) if *to == borrow));
    if let Some(at) = at {
        take(body, from, at);
    }
}

/// Takes a mark whose call is still a call out of `body`: the borrow, the call and the
/// `Assume`.
fn unmake(body: &mut Body, mark: &Made) {
    let block = &mut body.blocks[mark.call];
    let Terminator::Call { target, .. } = &block.terminator else {
        return;
    };
    let target = *target;
    block.terminator = Terminator::Goto(target);
    unmark(body, mark.call, mark.borrow, target.index(), mark.cond);
}

/// Takes every mark out of `body`, in which no call was put in place: a body that is itself
/// put into its callers has none, and neither has one of a back end that keeps each call a
/// call.
pub(crate) fn drop_all(body: &mut Body) {
    for mark in made(body) {
        unmake(body, &mark);
    }
}

/// The code of a mark's predicate, put in the place of its call.
struct Region {
    /// The block that goes to it.
    from: usize,
    /// Its blocks: those of the call, and of the calls put in inside it.
    blocks: Vec<usize>,
    /// The block it goes to, which has the `Assume`.
    to: usize,
}

/// The code put in the place of the call whose result went to `cond`, a mark's.
fn region(body: &Body, cond: Local) -> Option<Region> {
    let result = Place::local(cond);
    let k = body.inlined.iter().position(|call| {
        (body.blocks[call.exit()].statements.iter())
            .any(|s| matches!(s, Statement::Assign(to, _) if *to == result))
    })?;
    let mut within = vec![false; body.inlined.len()];
    within[k] = true;
    let mut blocks: Vec<usize> = Vec::new();
    for (j, call) in body.inlined.iter().enumerate().skip(k) {
        within[j] |= call.parent.is_some_and(|p| within[p as usize]);
        if within[j] {
            blocks.extend(call.blocks.clone().map(|b| b as usize));
        }
    }
    let entry = BlockId(body.inlined[k].entry().fit::<u32>());
    let from = (0..body.blocks.len()).find(|b| {
        !blocks.contains(b)
            && matches!(body.blocks[*b].terminator, Terminator::Goto(to) if to == entry)
    })?;
    let Terminator::Goto(to) = body.blocks[body.inlined[k].exit()].terminator else {
        return None;
    };
    Some(Region {
        from,
        blocks,
        to: to.index(),
    })
}

/// Whether the code of `region` is plain code that reads what it is of and writes its own
/// locals alone, those made after the first `before`, and `cond`: no check, no call, no
/// borrow, nothing that can trap.
fn plain(body: &Body, region: &Region, before: usize, cond: Local) -> bool {
    let own = |l: Local| l.index() >= before;
    let reads = |o: &Operand| match o {
        Operand::Move(p) => own(p.local),
        Operand::Copy(_) | Operand::Const(_) => true,
    };
    region.blocks.iter().all(|&b| {
        let block = &body.blocks[b];
        let statements = block.statements.iter().all(|s| match s {
            Statement::Assign(to, r) => {
                let writes = !to.is_indirect() && (own(to.local) || *to == Place::local(cond));
                let value = match r {
                    // `!`, of a `bool` or of bits. Not a negation, which is arithmetic: `-x`
                    // of the least value wraps to itself. (A
                    // negative number written out is one value.)
                    Rvalue::Use(a) | Rvalue::Unary(crate::UnOp::Not, a) => reads(a),
                    Rvalue::Unary(crate::UnOp::Neg, a) => matches!(a, Operand::Const(_)),
                    // A comparison, or `&`, `|` or `^`. Not arithmetic: what is left of it
                    // here is unchecked, so it wraps (`+%`), and a sum that wraps is not the
                    // sum the pass's facts are of.
                    Rvalue::Binary(op, a, b) => {
                        matches!(
                            op,
                            BinOp::Eq
                                | BinOp::Ne
                                | BinOp::Lt
                                | BinOp::Le
                                | BinOp::Gt
                                | BinOp::Ge
                                | BinOp::BitAnd
                                | BinOp::BitOr
                                | BinOp::BitXor
                        ) && reads(a)
                            && reads(b)
                    }
                    _ => false,
                };
                writes && value
            }
            Statement::StorageDead(l) => own(*l),
            _ => false,
        });
        let ends = matches!(
            block.terminator,
            Terminator::Goto(_) | Terminator::SwitchBool { .. }
        );
        !block.cleanup && statements && ends
    })
}

/// Takes the mark whose predicate's code is `region` out of `body`, with that code: the block
/// before it goes on to the block after it.
fn strip(body: &mut Body, region: &Region, borrow: Option<Local>, cond: Local) {
    body.blocks[region.from].terminator = Terminator::Goto(BlockId(region.to.fit::<u32>()));
    for &b in &region.blocks {
        let block = &mut body.blocks[b];
        block.statements.clear();
        block.spans.clear();
        block.nodes.clear();
        block.terminator = Terminator::Unreachable;
    }
    unmark(body, region.from, borrow, region.to, cond);
}

/// Puts the small bodies `body` calls into it, an instance's own body (`crate::inline`), if
/// `inlines`, and then keeps the marks the pass may read, as this module's first part says:
/// every other is taken out, with its call or the code put in for it.
pub(crate) fn put_in(mono: &Mono<'_>, own: &Instance, body: &mut Body, inlines: bool) {
    let marks = made(body);
    let before = body.locals.len();
    if inlines {
        crate::inline::inline(mono, own, body);
    }
    if marks.is_empty() {
        return;
    }
    let names = named(body);
    for mark in &marks {
        if body.mark_call(mark.call) {
            unmake(body, mark);
            continue;
        }
        let Some(region) = region(body, mark.cond) else {
            debug_assert!(false, "a mark's call is neither a call nor put in");
            unmark(body, mark.call, mark.borrow, mark.call, mark.cond);
            continue;
        };
        let unborrowed = mark
            .borrow
            .is_some_and(|l| names[l.index()] == Named::Nowhere);
        if !(unborrowed && plain(body, &region, before, mark.cond)) {
            strip(body, &region, mark.borrow, mark.cond);
        }
    }
    debug_assert!(made(body).is_empty());
}

/// Takes the marks left in `body` out, once the pass has read them, with the code of their
/// predicates; or, if `verify`, makes each an `Assert` that traps as
/// [`TrapClass::Proven`].
pub(crate) fn finish(body: &mut Body, verify: bool) {
    let mut left: Vec<Local> = Vec::new();
    for block in &mut body.blocks {
        for s in &mut block.statements {
            let Statement::Assume { cond, range, .. } = s else {
                continue;
            };
            if verify {
                *s = Statement::Assert {
                    cond: cond.clone(),
                    expected: true,
                    trap: TrapClass::Proven,
                    range: *range,
                    parts: Vec::new(),
                };
            } else if let Operand::Copy(p) = cond {
                left.push(p.local);
            }
        }
    }
    for cond in left {
        match region(body, cond) {
            Some(region) => strip(body, &region, None, cond),
            None => debug_assert!(false, "a mark kept has its predicate's code"),
        }
    }
    debug_assert!(verify || !any(body));
}
