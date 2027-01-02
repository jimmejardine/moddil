//! Where the memory an allocator gives may go (`alloc.view.1`): what holds it holds the
//! allocator's loans, and what the caller lent is given none (E0317).

use std::collections::{BTreeSet, HashSet};

use moddil_cast::Fit;
use moddil_mir::{Body, Local, Operand, Place, Rvalue, Statement};
use moddil_sema::{Code, Diagnostic, LangTrait, Ty};
use moddil_syntax::TextRange;

use super::facts::{Facts, direct};
use super::holders::Holders;
use super::loans::Part;
use super::moved::PlaceKey;

/// The memory of the allocators a body is given and installs.
#[derive(Default)]
pub(super) struct Memory {
    /// The locals that may hold a value from outside the `with Alloc` block they are
    /// declared in, or are declared in none: `None` until a block asks.
    foreign: Option<HashSet<Local>>,
}

impl Memory {
    /// The loans of the allocators whose memory code that is given `given`, and goes on in
    /// block `target`, may come to hold or put where it can write (`alloc.view.1`): a call
    /// with its arguments, or a destructor with the value dropped. In a `with Alloc` block
    /// that is the block's allocator; anywhere, the allocators of the memory the values
    /// given hold ([`memory_in`]; `plain` says which the code takes as a plain
    /// borrow). Each place the code can write through what it is given takes those loans, as
    /// if it borrowed the allocators; a place the caller lent cannot (E0317); and neither
    /// can what shares state with a value no borrow ties to it, unless it was made in the
    /// block, with all that shares its state.
    pub(super) fn run(
        &mut self,
        facts: &mut Facts<'_>,
        span: TextRange,
        target: moddil_mir::BlockId,
        (given, plain): (&[&Place], &[bool]),
        h: &mut Holders,
        check: bool,
    ) -> (BTreeSet<usize>, Vec<Diagnostic>) {
        let mut found = Vec::new();
        let inside = match facts.body.blocks[target.index()].statements.first() {
            Some(Statement::AllocTaint {
                from,
                how: moddil_mir::Taint::Ran,
                ..
            }) => Some(*from),
            _ => None,
        };
        let around: BTreeSet<usize> = inside.map(|f| facts.install(f, h)).unwrap_or_default();
        if around.is_empty() && !facts.loans().any_of_allocators() {
            return (around, found);
        }
        let tys: Vec<Ty> = (given.iter())
            .map(|p| facts.body.place_ty(facts.items, p))
            .collect();
        let own: Vec<BTreeSet<usize>> = (given.iter().enumerate())
            .map(|(k, p)| memory_in(facts, p, plain.get(k).copied().unwrap_or(false), h))
            .collect();
        let mut lent = around.clone();
        for o in &own {
            lent.extend(o.iter().copied());
        }
        if lent.is_empty() {
            return (lent, found);
        }
        let keeps_nothing = |t: &Ty| match (t, facts.items.lang(LangTrait::KeepsNothing)) {
            (Ty::Dyn(tr, _), Some(k)) => {
                facts.items.supertraits_of(tr.trait_).contains(&k)
                    || facts.items.lang(LangTrait::Alloc) == Some(tr.trait_)
            }
            _ => false,
        };
        for ((p, ty), mine) in given.iter().zip(&tys).zip(&own) {
            // What the value is given that it does not hold already: a value's own memory
            // is where it was.
            let others: BTreeSet<usize> = (around.iter().copied())
                .chain(
                    (own.iter())
                        .filter(|o| !std::ptr::eq(*o, mine))
                        .flat_map(|o| o.iter().copied()),
                )
                .filter(|l| around.contains(l) || !mine.contains(l))
                .collect();
            if others.is_empty() {
                continue;
            }
            // A borrow of the allocator itself, or of a part of it, is given no memory of
            // its own: each loan it holds is the allocator's, or of what the allocator is
            // reached through.
            let held = &h[p.local.index()];
            let allocator = matches!(ty, Ty::Ref(..))
                && p.projection.is_empty()
                && held.iter().any(|&li| facts.loans().of_allocator_itself(li))
                && held.iter().all(|&li| {
                    facts.loans().of_allocator_itself(li)
                        || (facts.loans()[li].param.is_some() && facts.loans().of_allocator(li))
                });
            if allocator {
                continue;
            }
            // What shares state no borrow shows.
            if check && let Some(shared) = facts.items.shares_untracked(ty, &keeps_nothing) {
                let r = facts.reach(p.local, h);
                let born = !self.foreign(facts.body, p.local)
                    && r.iter().all(|&li| {
                        facts.loans().of_allocator(li)
                            || (facts.loans()[li].param.is_none()
                                && !self
                                    .foreign
                                    .as_ref()
                                    .is_some_and(|f| f.contains(&facts.loans()[li].place.local)))
                    });
                if !born {
                    let what = facts.name(&direct(p));
                    let shared = facts.items.named(&shared);
                    found.push(Diagnostic::error(
                        Code::E0317,
                        span,
                        format!(
                            "this could give what {what} shares with another value (`{shared}`) \
                             memory from the allocator a `with Alloc` installs, which nothing \
                             would keep inside the allocator's life: make the value in the \
                             block, or use it outside the block"
                        ),
                    ));
                }
            }
            let writes = writable(facts, p, h);
            found.extend(put(facts, span, p, &writes, &others, h, check));
        }
        (lent, found)
    }

    /// Whether `local` may hold a value from outside the `with Alloc` block it is declared
    /// in, or is declared in none: a parameter, a local of the code around the block, or
    /// one such a local's value is moved or borrowed into. What a call in the block gives
    /// is not from outside.
    fn foreign(&mut self, body: &Body, local: Local) -> bool {
        if self.foreign.is_none() {
            let mut foreign: HashSet<Local> = (0..body.locals.len())
                .map(|i| Local(i.fit::<u32>()))
                .filter(|l| body.locals[l.index()].alloc.is_none())
                .collect();
            let from = |r: &Rvalue| -> Vec<Local> {
                let of = |o: &Operand| match o {
                    Operand::Copy(p) | Operand::Move(p) => Some(p.local),
                    Operand::Const(_) => None,
                };
                match r {
                    Rvalue::Use(o) | Rvalue::Unsize(o, _) | Rvalue::Widen(o, _) => {
                        of(o).into_iter().collect()
                    }
                    Rvalue::Repeat(o, _) => of(o).into_iter().collect(),
                    Rvalue::Aggregate(_, ops) => ops.iter().filter_map(of).collect(),
                    Rvalue::Ref(_, p) => vec![p.local],
                    _ => Vec::new(),
                }
            };
            loop {
                let mut changed = false;
                for st in body.blocks.iter().flat_map(|b| &b.statements) {
                    if let Statement::Assign(dest, r) = st
                        && !foreign.contains(&dest.local)
                        && from(r).iter().any(|l| {
                            foreign.contains(l)
                                || body.locals[l.index()].alloc
                                    != body.locals[dest.local.index()].alloc
                        })
                    {
                        changed |= foreign.insert(dest.local);
                    }
                }
                if !changed {
                    break;
                }
            }
            self.foreign = Some(foreign);
        }
        self.foreign.as_ref().is_some_and(|f| f.contains(&local))
    }
}

/// What an allocator gave, the loans `lent` of it, is written through the borrow `dest` goes
/// through, whatever the place's type shows (`alloc.view.1`): the places that borrow may point
/// to take them.
pub(super) fn written(
    facts: &Facts<'_>,
    span: TextRange,
    dest: &Place,
    lent: &BTreeSet<usize>,
    h: &mut Holders,
    check: bool,
) -> Vec<Diagnostic> {
    let writes = points(facts, dest.local, h);
    put(facts, span, dest, &writes, lent, h, check)
}

/// In a `with Alloc` block, `place` may come to hold what the allocator `from` gives
/// (`alloc.view.1`): a call's result or error (`borrow` is `None`), or a place borrowed
/// (`&mut`, or shared with interior mutability). The locals holding it take the allocator's
/// loans; one the caller lent cannot (E0317).
pub(super) fn installed(
    facts: &mut Facts<'_>,
    span: TextRange,
    place: &Place,
    from: Local,
    borrow: Option<bool>,
    h: &mut Holders,
    check: bool,
) -> Vec<Diagnostic> {
    let mut found = Vec::new();
    let given = facts.install(from, h);
    if given.is_empty() {
        return found;
    }
    let ty = facts.body.place_ty(facts.items, place);
    let taints = match borrow {
        None | Some(true) => facts.items.may_own_heap(&ty),
        Some(false) => facts.items.has_interior(&ty),
    };
    if !taints {
        return found;
    }
    // The allocator itself, or a part of it, is given no memory of its own.
    let key = PlaceKey::of(place);
    if facts.loans().in_allocator(&key) {
        return found;
    }
    // What it is reached through: the locals a borrow it goes through borrows.
    let mut targets = Vec::new();
    if place.is_indirect() {
        for &li in &h[place.local.index()] {
            let loan = &facts.loans()[li];
            if loan.param.is_some() {
                if check {
                    let what = facts.name(&direct(place));
                    found.push(Diagnostic::error(
                        Code::E0317,
                        span,
                        format!(
                            "this could give {what}, which the caller lent, memory from the \
                             allocator a `with Alloc` around it installs, which may not \
                             outlive the block: change it outside the block, or make the \
                             value in the block and return it"
                        ),
                    ));
                }
            } else {
                targets.push(loan.place.local);
            }
        }
    } else {
        targets.push(place.local);
    }
    for t in targets {
        h[t.index()].extend(given.iter().copied());
    }
    found
}

/// The allocators' loans that the memory in the value at `place` holds, which code given
/// the value can take out of it, and those of the allocators the value gives a way to,
/// which the code can allocate from (`alloc.view.1`). `borrow` says the code takes it as
/// a plain borrow (`&T`): what that borrows is not memory it holds, and what the code
/// allocates from it leaves only as its signature shows (E0310, E0317 in its body), so
/// the borrow's own loans are not among them; those of what it points to are.
fn memory_in(facts: &Facts<'_>, place: &Place, borrow: bool, h: &Holders) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    let ty = facts.body.place_ty(facts.items, place);
    if !facts.items.gives_heap(&ty) && !facts.may_allocate(&ty) {
        return out;
    }
    let mut todo = vec![(place.local, borrow)];
    let mut seen = Vec::new();
    while let Some((l, borrow)) = todo.pop() {
        if seen.contains(&l) {
            continue;
        }
        seen.push(l);
        for &li in &h[l.index()] {
            if !borrow && facts.loans().of_allocator(li) {
                out.insert(li);
            }
            if facts.loans()[li].param.is_none() {
                let t = facts.loans()[li].place.local;
                let plain = matches!(facts.body.locals[t.index()].ty, Ty::Ref(..));
                todo.push((t, plain));
            }
        }
    }
    out
}

/// The loans of the places that code given the value at `place` can write: what a
/// `&mut` borrow the value holds points to, or a shared one of state changed through a
/// shared borrow, and what the values there give a way to write in turn. A value whose
/// type holds no such borrow gives no way to what the loans it holds borrow: memory
/// holds its allocator's loan (`alloc.view.1`), and is no way to the allocator.
fn writable(facts: &Facts<'_>, place: &Place, h: &Holders) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    let mut todo = vec![(place.local, facts.body.place_ty(facts.items, place))];
    let mut seen = Vec::new();
    while let Some((l, ty)) = todo.pop() {
        if seen.contains(&l) || !facts.items.writes_through(&ty) {
            continue;
        }
        seen.push(l);
        for li in points(facts, l, h) {
            let loan = &facts.loans()[li];
            let writes = match (loan.param, loan.part) {
                (Some(_), Part::Passed) => {
                    loan.mutable
                        || matches!(facts.param_ty(li), Some(Ty::Ref(_, to))
                            if facts.items.shared_writes(to))
                        || facts.param_ty(li).is_none()
                }
                (Some(_), Part::Held) => true,
                (None, _) => {
                    let of = facts.body.place_ty(facts.items, &loan.place);
                    loan.mutable || facts.items.shared_writes(&of)
                }
            };
            if !writes {
                continue;
            }
            out.insert(li);
            if loan.param.is_none() {
                let t = loan.place.local;
                todo.push((t, facts.body.locals[t.index()].ty.clone()));
            }
        }
    }
    out
}

/// The loans local `l` holds as borrows it may write through: not those it holds only as
/// the allocators of its memory, or as borrows its type can only read through.
fn points(facts: &Facts<'_>, l: Local, h: &Holders) -> BTreeSet<usize> {
    let ty = &facts.body.locals[l.index()].ty;
    (h[l.index()].iter().copied())
        .filter(|&li| {
            let loan = &facts.loans()[li];
            let of = match loan.param {
                None => facts.body.place_ty(facts.items, &loan.place),
                Some(_) if loan.part == Part::Passed => match facts.param_ty(li) {
                    Some(Ty::Ref(_, to)) => (**to).clone(),
                    _ => return true,
                },
                Some(_) => return true,
            };
            facts.items.may_write_of(ty, &of)
        })
        .collect()
}

/// Whether what loan `g` borrows, an allocator, holds the place loan `li` borrows: the
/// allocator is given no memory of its own, which would only say that it lives as long
/// as itself.
fn within(facts: &Facts<'_>, li: usize, g: usize) -> bool {
    let (place, alloc) = (&facts.loans()[li], &facts.loans()[g]);
    match (place.param, alloc.param) {
        (Some(a), Some(b)) => a == b && place.elem == alloc.elem,
        // A reborrow of what a parameter points to, and the parameter's own borrow.
        _ if place.elem.is_some() || alloc.elem.is_some() => false,
        _ => PlaceKey::of(&alloc.place).contains(&PlaceKey::of(&place.place)),
    }
}

/// The places the loans `writes` borrow, which what is at `through` gives a way to write
/// to, take the allocators' loans `lent` (`alloc.view.1`): a place of the body's as if it
/// borrowed the allocators, another part of the allocator's own local too. A place the
/// caller lent cannot (E0317), but for what the signature says it may keep, which the
/// caller sees.
fn put(
    facts: &Facts<'_>,
    span: TextRange,
    through: &Place,
    writes: &BTreeSet<usize>,
    lent: &BTreeSet<usize>,
    h: &mut Holders,
    check: bool,
) -> Vec<Diagnostic> {
    let mut found = Vec::new();
    for &li in writes {
        let given: Vec<usize> = (lent.iter().copied())
            .filter(|&g| g != li && !within(facts, li, g))
            .collect();
        if given.is_empty() {
            continue;
        }
        let loan = &facts.loans()[li];
        if loan.param.is_some() {
            // What a parameter's value holds is its caller's to follow.
            let kept = |g: usize| {
                let loan = &facts.loans()[g];
                loan.param.is_some()
                    && (loan.part == Part::Held || (facts.of.closure && loan.param == Some(0)))
            };
            if check && !given.iter().all(|&g| kept(g)) {
                let what = facts.name(&direct(through));
                found.push(Diagnostic::error(
                    Code::E0317,
                    span,
                    format!(
                        "this could give {what}, which the caller lent, memory from the \
                         allocator a `with Alloc` around it installs, which may not \
                         outlive the block: change it outside the block, or make the \
                         value in the block and return it"
                    ),
                ));
            }
            continue;
        }
        let t = loan.place.local;
        if !facts.items.may_own_heap(&facts.body.locals[t.index()].ty) {
            continue;
        }
        h[t.index()].extend(given);
    }
    found
}
