//! The loans of a body: the borrows it makes, and those its parameters arrive with.

use moddil_cast::Fit;
use std::collections::{BTreeSet, HashMap, HashSet};

use moddil_sema::{ItemTree, Ty};
use moddil_syntax::TextRange;

use super::live::operand_local;
use super::moved::PlaceKey;
use moddil_mir::{Body, Local, Operand, Place, Rvalue, Statement, Terminator};

/// A point in the body: a block and a statement index (the terminator is at `statements.len()`).
pub(super) type Point = (usize, usize);

/// A loan: a borrow of a place made at some point, or the borrow a parameter arrives with.
#[derive(Clone, Debug)]
pub(super) struct Loan {
    pub(super) place: Place,
    pub(super) mutable: bool,
    pub(super) span: TextRange,
    /// For the borrow a parameter holds on entry: which parameter (0-based).
    pub(super) param: Option<u32>,
    /// A borrow that only stops the matched value changing while guards run: it conflicts with
    /// assignments and `&mut` borrows, not with reads or moves.
    pub(super) guard: bool,
    /// For a parameter's: what of it the loan stands for.
    pub(super) part: Part,
    /// For a closure's arguments, which arrive as one tuple: which of them.
    pub(super) elem: Option<u32>,
    /// For a parameter's: whether a borrow can be put where it reaches.
    pub(super) target: Keeps,
    /// For a parameter's: that it stands for what a value of a type not known here holds.
    pub(super) unknown: bool,
    /// That what it borrows may be an allocator, or give a way to one, by its type
    /// ([`ItemTree::may_allocate`]): memory may hold it (`alloc.view.1`).
    pub(super) gives: bool,
}

/// What a loan a parameter arrives with stands for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Part {
    /// The borrow a parameter declared `&T` or `&mut T` is: of what it points to.
    Passed,
    /// The borrows held by what a borrowed parameter points to, or by a parameter that is a
    /// view by value. A value read out of what the parameter points to holds only these.
    Held,
}

/// Whether a borrow can be put in the place a loan borrows, or in what it holds
/// (`view.borrow.1`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Keeps {
    No,
    /// Its type holds borrows.
    View,
    /// Its type is not known here (a type parameter, a `dyn` value): it may keep a value of a
    /// type its function does not know either, which the caller alone knows to hold a borrow.
    Unknown,
}

/// Every loan of a body, each known by its index, and which of them are of the allocators
/// `with Alloc` blocks install (`alloc.view.1`).
pub(super) struct Loans {
    all: Vec<Loan>,
    /// The loan created at each `Rvalue::Ref`.
    made: HashMap<Point, usize>,
    /// The loans of each local: those of a place in it or reached through it.
    on: HashMap<Local, Vec<usize>>,
    /// The loans of the allocators of `with Alloc` blocks, which what they allocate holds.
    of_allocators: HashSet<usize>,
    /// Those of them that are borrows of an allocator itself, not of what one is reached
    /// through (`&self.arena` holds the borrow `self` is too).
    of_one_itself: HashSet<usize>,
}

impl Loans {
    /// Those of `body`, a closure's or not, where the bounds in scope say the types `owned`
    /// hold no borrow and the types `allocators` are allocators.
    pub(super) fn of_body(
        body: &Body,
        items: &ItemTree,
        closure: bool,
        (owned, allocators): (&[Ty], &[Ty]),
    ) -> Loans {
        let mut all = arriving(body, items, closure, (owned, allocators));
        let made = loans_made(body, items, allocators, &mut all);
        let mut on: HashMap<Local, Vec<usize>> = HashMap::new();
        for (i, l) in all.iter().enumerate() {
            on.entry(l.place.local).or_default().push(i);
        }
        let of_allocators = (all.iter().enumerate())
            .filter(|(_, l)| l.gives)
            .map(|(i, _)| i)
            .collect();
        Loans {
            all,
            made,
            on,
            of_allocators,
            of_one_itself: HashSet::new(),
        }
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (usize, &Loan)> {
        self.all.iter().enumerate()
    }

    /// The loan the `Rvalue::Ref` at `at` makes.
    pub(super) fn made_at(&self, at: Point) -> usize {
        self.made[&at]
    }

    /// The loans of places in `local`, or reached through it.
    pub(super) fn on(&self, local: Local) -> &[usize] {
        self.on.get(&local).map_or(&[], |on| on)
    }

    /// Takes `lent`, what an allocator a `with Alloc` block installs holds, as loans of an
    /// allocator.
    pub(super) fn install(&mut self, lent: &BTreeSet<usize>) {
        self.of_allocators.extend(lent.iter().copied());
        // A borrow made here of the allocator, if there is one: the others are of what it
        // is reached through.
        let made = lent.iter().any(|&l| self.all[l].param.is_none());
        self.of_one_itself
            .extend((lent.iter().copied()).filter(|&l| !made || self.all[l].param.is_none()));
    }

    /// Whether any loan is of an allocator.
    pub(super) fn any_of_allocators(&self) -> bool {
        !self.of_allocators.is_empty()
    }

    /// Whether loan `l` is of an allocator, or of what one is reached through.
    pub(super) fn of_allocator(&self, l: usize) -> bool {
        self.of_allocators.contains(&l)
    }

    /// Whether loan `l` is of an allocator itself, or of a part of one.
    pub(super) fn of_allocator_itself(&self, l: usize) -> bool {
        self.of_one_itself.contains(&l)
            || (self.all[l].param.is_none() && self.in_allocator(&PlaceKey::of(&self.all[l].place)))
    }

    /// Whether the place `key` is an allocator the body borrowed, or a part of one.
    pub(super) fn in_allocator(&self, key: &PlaceKey) -> bool {
        self.of_one_itself
            .iter()
            .any(|&o| self.all[o].param.is_none() && PlaceKey::of(&self.all[o].place).contains(key))
    }
}

impl std::ops::Index<usize> for Loans {
    type Output = Loan;

    fn index(&self, l: usize) -> &Loan {
        &self.all[l]
    }
}

/// The loans a body's parameters arrive holding. Each borrowed parameter, and each view, holds a
/// borrow of something outside the function: the borrow it is, and the borrows what it points to
/// holds.
fn arriving(
    body: &Body,
    items: &ItemTree,
    closure: bool,
    (owned, allocators): (&[Ty], &[Ty]),
) -> Vec<Loan> {
    let mut loans = Vec::new();
    let target = |ty: &Ty, writes: bool| {
        if !writes {
            Keeps::No
        } else if items.is_view(ty) {
            Keeps::View
        } else if items.may_be_view_but(ty, owned) {
            Keeps::Unknown
        } else {
            Keeps::No
        }
    };
    let mut arrive = |i: usize, elem: Option<u32>, ty: &Ty| {
        let loan = |mutable, part, target| Loan {
            place: Place::local(Local(i.fit::<u32>() + 1)).deref(),
            mutable,
            span: TextRange::default(),
            param: Some(i.fit::<u32>()),
            guard: false,
            part,
            elem,
            target,
            unknown: false,
            gives: match ty {
                Ty::Ref(_, to) => items.may_allocate(to, allocators),
                ty => items.may_allocate(ty, allocators),
            },
        };
        // What it holds can be changed through it, but not through a shared borrow of it.
        let held = |ty: &Ty, shared: bool| {
            let target = if shared {
                Keeps::No
            } else if items.may_take_borrow(ty) {
                Keeps::View
            } else if items.may_be_view_but(ty, owned) {
                Keeps::Unknown
            } else {
                Keeps::No
            };
            Loan {
                unknown: !items.is_view(ty),
                ..loan(false, Part::Held, target)
            }
        };
        match ty {
            Ty::Ref(m, to) => {
                loans.push(loan(*m, Part::Passed, target(to, *m)));
                if items.is_view(to) || items.may_be_view_but(to, owned) {
                    loans.push(held(to, !*m));
                }
            }
            // A value of a type not known here may hold borrows: a closure given for
            // a type parameter, what it captured.
            ty if items.is_view(ty) => loans.push(held(ty, false)),
            ty if items.may_be_view_but(ty, owned) => loans.push(held(ty, false)),
            _ => {}
        }
    };
    for i in 0..body.arg_count {
        let ty = &body.locals[i + 1].ty;
        match ty {
            // A closure's captures, and its arguments, arrive as one tuple each.
            Ty::Tuple(ts) if closure && i < 2 => {
                for (k, t) in ts.iter().enumerate() {
                    arrive(i, Some(k.fit::<u32>()), t);
                }
            }
            _ => arrive(i, None, ty),
        }
    }
    loans
}

/// Adds to `loans` those the body makes, one for each `Rvalue::Ref`: which each statement makes.
fn loans_made(
    body: &Body,
    items: &ItemTree,
    allocators: &[Ty],
    loans: &mut Vec<Loan>,
) -> HashMap<Point, usize> {
    let mut loan_at = HashMap::new();
    // The locals a `Statement::Read` reads: few, and only one of them is a guard's borrow.
    let read: HashSet<Local> = (body.blocks.iter())
        .flat_map(|b| &b.statements)
        .filter_map(|s| match s {
            Statement::Read(p) => Some(p.local),
            _ => None,
        })
        .collect();
    for (b, block) in body.blocks.iter().enumerate() {
        for (s, stmt) in block.statements.iter().enumerate() {
            if let Statement::Assign(dest, Rvalue::Ref(m, place)) = stmt {
                loan_at.insert((b, s), loans.len());
                let guard = body.locals[dest.local.index()].name.is_none()
                    && !*m
                    && read.contains(&dest.local)
                    && is_guard_borrow(body, dest.local);
                loans.push(Loan {
                    place: place.clone(),
                    mutable: *m,
                    span: block.spans[s],
                    param: None,
                    guard,
                    part: Part::Passed,
                    elem: None,
                    target: Keeps::No,
                    unknown: false,
                    gives: items.may_allocate(&body.place_ty(items, place), allocators),
                });
            }
        }
    }
    loan_at
}

/// Whether `local` is the borrow `match` makes so guards cannot change the matched value: one
/// that is used only by `Statement::Read`, at least once.
fn is_guard_borrow(body: &Body, local: Local) -> bool {
    let mut read = false;
    for b in &body.blocks {
        for s in &b.statements {
            match s {
                Statement::Read(p) if p.local == local => read = true,
                Statement::Assign(_, r) if rvalue_uses(r, local) => return false,
                Statement::Assert { cond: o, .. } | Statement::Observe { value: o, .. }
                    if operand_local(o) == Some(local) =>
                {
                    return false;
                }
                _ => {}
            }
        }
        match &b.terminator {
            Terminator::SwitchBool { cond, .. } if operand_local(cond) == Some(local) => {
                return false;
            }
            Terminator::Call { args, .. }
                if args.iter().any(|a| operand_local(a) == Some(local)) =>
            {
                return false;
            }
            Terminator::Select { arms, .. }
                if arms.iter().any(|a| operand_local(&a.handle) == Some(local)) =>
            {
                return false;
            }
            _ => {}
        }
    }
    read
}

fn rvalue_uses(r: &Rvalue, local: Local) -> bool {
    let uses = |o: &Operand| operand_local(o) == Some(local);
    match r {
        Rvalue::Use(a)
        | Rvalue::Unsize(a, _)
        | Rvalue::Widen(a, _)
        | Rvalue::Unary(_, a)
        | Rvalue::NegOverflows(a)
        | Rvalue::Repeat(a, _) => uses(a),
        Rvalue::ConstArg(_) | Rvalue::StaticRef(_) | Rvalue::StaticBlock(_) | Rvalue::FnPtr(_) => {
            false
        }
        Rvalue::InBounds(a, p) => uses(a) || p.local == local,
        Rvalue::SpanOk(a, b, p) => uses(a) || uses(b) || p.local == local,
        Rvalue::Binary(_, a, b) | Rvalue::Overflows(_, a, b) => uses(a) || uses(b),
        Rvalue::Aggregate(_, ops) => ops.iter().any(uses),
        Rvalue::Discriminant(p)
        | Rvalue::ErrorIs(p, _)
        | Rvalue::Ref(_, p)
        | Rvalue::Len(p)
        | Rvalue::Holds(p) => p.local == local,
    }
}
