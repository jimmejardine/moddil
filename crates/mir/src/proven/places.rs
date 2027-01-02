//! The places of a body the pass follows ([`super`]): which locals are the body's own and which
//! are in memory, what a write to one may change, which types' values are followed and between
//! what, and the functions of the prelude known by what they do. None of it changes as the body
//! is followed.

use moddil_cast::Fit;
use moddil_sema::{FnId, ItemTree, LangTrait, LangType, Ty};

use super::facts::{Kind, MAX, MIN, Term, TermData, Terms, ZERO};
use crate::{
    Body, BufOp, Const, ConvertOp, FnKind, Intrinsic, Local, Mono, Operand, Place, Projection,
    Rvalue, SliceOp, Statement, Terminator,
};

/// Which conversion of a number a call is ([`Known::Convert`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Converts {
    /// `to`: the number, or an error.
    To,
    /// `truncate` and `wrap`: the number's low bits.
    Bits,
    /// `saturate`: the number, or the end of the type's range it is past.
    Saturate,
}

/// A function of the prelude the pass knows by what it does.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Known {
    /// A slice's `len` ([`SliceOp::Len`]): the length of what its argument borrows, and
    /// nothing written.
    SliceLen,
    /// `Range`'s `next`, given a `&mut` borrow of a local of the body's that only such calls
    /// borrow. It gives `Some(start)` and adds one to `start` if `start < end`, and `None`
    /// otherwise: the `int` in a `Some` is at least what `start` was and less than `end`,
    /// `start` is not less than it was, and nothing else is written.
    RangeNext,
    /// `into_iter` of an iterator: its argument.
    IntoIterSelf,
    /// A `Buf`'s `len` ([`BufOp::Len`]): how many elements the `Buf` its argument borrows
    /// holds, and nothing written.
    BufLen,
    /// A `Buf`'s `as_slice` or `as_mut_slice`: a borrow of its elements, as many as its
    /// `len` gives, and nothing written.
    BufSlice,
    /// A conversion of a number to another type (`num.convert.1`), which writes nothing: `to`,
    /// which gives the number itself where it returns, or one that gives it where it is one
    /// of the type, and otherwise its low bits (`truncate`, `wrap`) or the end of the type's
    /// range it is past (`saturate`).
    Convert(Converts),
}

/// Where each local is named: in one block alone, or in more.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Named {
    Nowhere,
    In(usize, u32),
    Widely,
}

/// The places of a body: what the pass asks of them before it follows it, and the types it
/// follows.
pub(super) struct Places<'a, 'db> {
    mono: &'a Mono<'db>,
    items: &'db ItemTree,
    body: &'a Body,
    /// For each local, whether its address is taken, by other than a `Range`'s `next`.
    taken: Vec<bool>,
    /// Where each local is named.
    named: Vec<Named>,
    /// `Range`'s `next` and an iterator's `into_iter`, if the prelude has them as the pass
    /// knows them.
    range_next: Option<FnId>,
    into_iter: Option<FnId>,
    /// `Option`'s `Some`, by its index.
    some: Option<u32>,
    /// For each local, whether it is a drop flag ([`Body::flags`]).
    drop_flag: Vec<bool>,
    /// Whether the pass is the one that removes checks, which follows more types.
    removes: bool,
}

impl<'a, 'db> Places<'a, 'db> {
    /// Those of `body`, for the pass that `removes` checks or for another.
    pub(super) fn new(mono: &'a Mono<'db>, body: &'a Body, removes: bool) -> Self {
        let items = mono.items();
        let (range_next, into_iter, some) = prelude(items);
        let mut places = Places {
            mono,
            items,
            body,
            taken: Vec::new(),
            named: named(body),
            range_next,
            into_iter,
            some,
            drop_flag: vec![false; body.locals.len()],
            removes,
        };
        for (flag, _) in &body.flags {
            places.drop_flag[flag.index()] = true;
        }
        places.taken = places.address_taken();
        places
    }

    /// The program they are of.
    pub(super) fn mono(&self) -> &'a Mono<'db> {
        self.mono
    }

    /// The body they are of.
    pub(super) fn body(&self) -> &'a Body {
        self.body
    }

    /// Whether `local`'s address is taken, by other than a `Range`'s `next`.
    pub(super) fn taken(&self, local: Local) -> bool {
        self.taken[local.index()]
    }

    /// Whether a write to `to` writes memory: through a borrow, or to a local whose address is
    /// taken.
    pub(super) fn in_memory(&self, to: &Place) -> bool {
        to.is_indirect() || self.taken(to.local)
    }

    /// Where `local` is named.
    pub(super) fn named(&self, local: Local) -> Named {
        self.named[local.index()]
    }

    /// `Option`'s `Some`, by its index.
    pub(super) fn some(&self) -> Option<u32> {
        self.some
    }

    /// Whether `local` is a drop flag.
    pub(super) fn is_drop_flag(&self, local: Local) -> bool {
        self.drop_flag[local.index()]
    }

    /// For each local, whether its address is taken, as [`Body::address_taken`] has it, but
    /// by a `&mut` borrow that is only the argument of a `Range`'s `next` in its block: the
    /// call writes what the pass knows it to ([`super::Pass::range_next`]), and keeps no borrow.
    /// (Nor is it by the borrow a mark's call is given, there as here.)
    fn address_taken(&self) -> Vec<bool> {
        let mut taken = vec![false; self.body.locals.len()];
        for (b, block) in self.body.blocks.iter().enumerate() {
            // The borrow a call the pass knows is given: of a `Range`, or of a `Buf`.
            let (next_of, buf_of) = match &block.terminator {
                Terminator::Call { callee, args, .. } => {
                    let given = match args.first() {
                        Some(Operand::Move(p) | Operand::Copy(p)) if p.projection.is_empty() => {
                            Some(p.local)
                        }
                        _ => None,
                    };
                    match self.known(callee, args) {
                        Some(Known::RangeNext) => (given, None),
                        Some(Known::BufLen | Known::BufSlice) => (None, given),
                        _ => (None, None),
                    }
                }
                _ => (None, None),
            };
            // A mark's predicate reads through the borrow it is given, and keeps none.
            let mark = self.body.mark_borrow(b);
            for (k, s) in block.statements.iter().enumerate() {
                let Statement::Assign(to, Rvalue::Ref(mutable, p)) = s else {
                    continue;
                };
                if mark == Some(k) {
                    continue;
                }
                let alone =
                    to.projection.is_empty() && self.named[to.local.index()] == Named::In(b, 2);
                // A `Buf`'s `len` reads its length and keeps no borrow, and the slice its
                // `as_slice` gives is of its elements, which are no part the pass follows.
                let for_next = alone
                    && ((*mutable && p.projection.is_empty() && Some(to.local) == next_of)
                        || Some(to.local) == buf_of);
                if !p.is_indirect() && !for_next {
                    taken[p.local.index()] = true;
                }
            }
            if let Terminator::Select { arms, .. } = &block.terminator {
                for arm in arms {
                    for p in [&arm.result, &arm.error, &arm.failed]
                        .into_iter()
                        .chain(&arm.send)
                    {
                        taken[p.local.index()] = true;
                    }
                }
            }
        }
        taken
    }

    /// Which function of the prelude a call is, if one the pass knows.
    pub(super) fn known(&self, callee: &moddil_sema::Callee, args: &[Operand]) -> Option<Known> {
        if args.len() != 1 {
            return None;
        }
        match callee {
            moddil_sema::Callee::Fn { func, .. } => match self.mono.kind(*func) {
                FnKind::Intrinsic(Intrinsic::Slice(SliceOp::Len)) => Some(Known::SliceLen),
                FnKind::Intrinsic(Intrinsic::Buf(BufOp::Len)) => Some(Known::BufLen),
                FnKind::Intrinsic(Intrinsic::Buf(BufOp::AsSlice | BufOp::AsMutSlice)) => {
                    Some(Known::BufSlice)
                }
                FnKind::Intrinsic(Intrinsic::Convert(op)) => match op {
                    ConvertOp::Truncate | ConvertOp::Wrap => Some(Known::Convert(Converts::Bits)),
                    ConvertOp::Saturate => Some(Known::Convert(Converts::Saturate)),
                    ConvertOp::CheckedTo => None,
                },
                // A number type's `to`: `checked_to`'s value, or an error.
                FnKind::Body(Some(crate::Builtin::NumberTo)) => Some(Known::Convert(Converts::To)),
                _ => None,
            },
            moddil_sema::Callee::Trait { .. } => {
                let range = self.items.lang(LangType::Range)?;
                if !matches!(callee.args().first(), Some(Ty::Adt(a, ..)) if *a == range) {
                    return None;
                }
                let crate::Call::Direct(instance, _) = &*self.mono.call(callee, &[]) else {
                    return None;
                };
                let moddil_sema::Item::Fn(f) = instance.item else {
                    return None;
                };
                if Some(f) == self.range_next {
                    Some(Known::RangeNext)
                } else if Some(f) == self.into_iter {
                    Some(Known::IntoIterSelf)
                } else {
                    None
                }
            }
        }
    }

    /// The type of the value stored at `place` and whether it is in memory, if the place is
    /// one the pass follows: a local, or a part of one reached by fields, variants and
    /// borrows (not raw pointers, and not an element or a part of a slice).
    pub(super) fn storage(&self, place: &Place) -> Option<(Ty, bool)> {
        let mut ty = self.body.locals.get(place.local.index())?.ty.clone();
        let mut memory = self.taken[place.local.index()];
        let mut variant = 0;
        for proj in &place.projection {
            match proj {
                Projection::Field(_) | Projection::Downcast(_) => {}
                Projection::Deref if matches!(ty, Ty::Ref(..)) => memory = true,
                _ => return None,
            }
            ty = Body::project(self.items, &ty, &mut variant, proj)?;
        }
        Some((self.plain(ty), memory))
    }

    /// `ty` as the type of the values it holds: of a refinement, its base's, a refined value
    /// being its base's as it is (`refine.base.1`). Nothing is taken to hold of the value for
    /// its type: only a mark says a predicate holds ([`crate::marks`]). The pass that removes
    /// checks alone follows a refined value so.
    fn plain(&self, mut ty: Ty) -> Ty {
        while self.removes && matches!(ty, Ty::Refined(..)) {
            ty = self.items.base(&ty);
        }
        ty
    }

    /// The least and the greatest value of an integer type the pass follows: `int`, and for
    /// the pass that removes checks a sized integer of 64 bits at most, whose arithmetic is
    /// checked against its own bounds: one as wide as a pointer against those of the target
    /// the instance is for (`num.types.2`). Not a wider one, whose sums an `i128` does not
    /// hold.
    pub(super) fn bounds(&self, ty: &Ty) -> Option<(i128, i128)> {
        match self.plain(ty.clone()) {
            Ty::Int => Some((MIN, MAX)),
            // What cannot pass is said of every target: not of a width that is one's own.
            Ty::Num(n)
                if !n.is_float() && n.bits() <= 64 && (self.removes || !n.is_pointer_sized()) =>
            {
                Some(self.num_range(n))
            }
            _ => None,
        }
    }

    /// The range of an integer type on the target.
    fn num_range(&self, n: moddil_sema::Num) -> (i128, i128) {
        let narrow = self.mono.target().arch == moddil_syntax::target::Arch::Wasm32;
        match n {
            moddil_sema::Num::Usize if narrow => moddil_sema::Num::U32.int_range(),
            moddil_sema::Num::Isize if narrow => moddil_sema::Num::I32.int_range(),
            n => n.int_range(),
        }
    }

    /// The bounds of the type of an integer operand, if the pass follows it.
    pub(super) fn bounds_of(&self, o: &Operand) -> Option<(i128, i128)> {
        match o {
            Operand::Const(Const::Int(_)) => Some((MIN, MAX)),
            Operand::Const(Const::Num(n, _)) => self.bounds(&Ty::Num(*n)),
            Operand::Const(_) => None,
            Operand::Copy(p) | Operand::Move(p) => self.bounds(&self.body.place_ty(self.items, p)),
        }
    }

    /// Whether a write to `w` may change `t`.
    pub(super) fn changes(&self, terms: &Terms, w: &Place, t: Term) -> bool {
        if t == ZERO {
            return false;
        }
        let d = terms.of(t);
        let w_memory = self.in_memory(w);
        if d.place.local != w.local {
            return w_memory && d.memory && self.may_hold(w, d);
        }
        // By the paths from the one local: the term reads its own place, and each borrow on
        // the way there.
        let path = &d.place.projection;
        let reads = (0..path.len())
            .filter(|&k| path[k] == Projection::Deref)
            .chain([path.len()]);
        for upto in reads {
            if overlap(&w.projection, &path[..upto]) {
                return true;
            }
        }
        // Through another borrow of the same memory: not of another field of one value.
        w_memory && d.memory && !other_field(&w.projection, path) && self.may_hold(w, d)
    }

    /// Whether the value written to `w` may hold the term `t`, which is somewhere else in
    /// memory: not if `w`, reached through borrows alone, is a number, a `bool` or a `char`,
    /// unless the term is an integer of that type (told by its bounds). A length is in a
    /// borrow of a slice or in a `Buf`, and no borrow of a number points there, so `v[i] = x`
    /// leaves what is known of `v.len()`. Through a raw pointer anything may be written.
    fn may_hold(&self, w: &Place, t: &TermData) -> bool {
        let Some(local) = self.body.locals.get(w.local.index()) else {
            return true;
        };
        let mut ty = local.ty.clone();
        let mut variant = 0;
        for proj in &w.projection {
            if *proj == Projection::Deref && !matches!(ty, Ty::Ref(..)) {
                return true;
            }
            match Body::project(self.items, &ty, &mut variant, proj) {
                Some(t) => ty = t,
                None => return true,
            }
        }
        self.holds(&ty, t, 4)
    }

    /// Whether a value of type `ty` may hold the term `t`: an integer of its type (told by
    /// its bounds) in one of its parts, as far as `depth` parts in. A borrow or a `Buf` in it
    /// may hold anything: a length, and whatever a term reaches through it.
    fn holds(&self, ty: &Ty, t: &TermData, depth: u32) -> bool {
        let mut ty = ty.clone();
        while matches!(ty, Ty::Refined(..)) {
            ty = self.items.base(&ty);
        }
        match &ty {
            Ty::Int => t.kind == Kind::Int && (t.least, t.greatest) == (MIN, MAX),
            Ty::Num(n) => {
                t.kind == Kind::Int && !n.is_float() && (t.least, t.greatest) == self.num_range(*n)
            }
            Ty::Bool | Ty::Char | Ty::Unit => false,
            _ if depth == 0 => true,
            Ty::Tuple(parts) => parts.iter().any(|p| self.holds(p, t, depth - 1)),
            Ty::Array(of, _) => self.holds(of, t, depth - 1),
            Ty::Adt(a, ..) => {
                let Some(adt) = self.items.adts.get(*a) else {
                    return true;
                };
                (0..adt.variants.len().fit::<u32>()).any(|v| {
                    (self.items.field_types(&ty, v).iter()).any(|f| self.holds(f, t, depth - 1))
                })
            }
            _ => true,
        }
    }

    /// Whether `place` stays where it is while its local is not written: a local or a part
    /// of one by fields, or what a borrow in a local whose address is not taken points to,
    /// or a part of that by fields.
    pub(super) fn stays(&self, place: &Place) -> bool {
        let fields = |path: &[Projection]| path.iter().all(|p| matches!(p, Projection::Field(_)));
        match place.projection.split_first() {
            Some((Projection::Deref, rest)) => {
                fields(rest)
                    && !self.taken[place.local.index()]
                    && matches!(self.body.locals[place.local.index()].ty, Ty::Ref(..))
            }
            _ => fields(&place.projection),
        }
    }
}

/// Whether a write to the place at path `w` from a local writes the storage at path `read`
/// from the same local, or what the way there reads: not if the two part at different
/// fields, and not if `w` goes on from `read` through a borrow (it writes what that points
/// to).
fn overlap(w: &[Projection], read: &[Projection]) -> bool {
    let same = w.iter().zip(read).take_while(|(a, b)| a == b).count();
    match (w.get(same), read.get(same)) {
        (Some(Projection::Field(a)), Some(Projection::Field(b))) => a == b,
        (Some(_), None) => !w[same..].contains(&Projection::Deref),
        _ => true,
    }
}

/// Whether the places at paths `a` and `b` from one local are different fields of one value:
/// they part at two fields, with no borrow followed after.
fn other_field(a: &[Projection], b: &[Projection]) -> bool {
    let same = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    matches!(
        (a.get(same), b.get(same)),
        (Some(Projection::Field(x)), Some(Projection::Field(y))) if x != y
    ) && !a[same..].contains(&Projection::Deref)
        && !b[same..].contains(&Projection::Deref)
}

/// `Range`'s `next`, an iterator's `into_iter` and `Option`'s `Some`, in the prelude: the
/// one method of `Range`'s impl of `Iterator`, the one method of the impl of `IntoIterator`
/// for every iterator (a type parameter's), and the one variant of `Option` with a field.
fn prelude(items: &ItemTree) -> (Option<FnId>, Option<FnId>, Option<u32>) {
    let method = |trait_: LangTrait, of: &dyn Fn(&Ty) -> bool| {
        let trait_ = items.lang(trait_)?;
        let mut found = items.impls.iter().filter(|i| {
            i.src == moddil_sema::Src::Prelude
                && i.trait_ref.as_ref().is_some_and(|t| t.trait_ == trait_)
                && of(&i.self_ty)
        });
        match (found.next(), found.next()) {
            (Some(i), None) if i.methods.len() == 1 => Some(i.methods[0]),
            _ => None,
        }
    };
    let range = items.lang(LangType::Range);
    let next = method(
        LangTrait::Iterator,
        &|t| matches!(t, Ty::Adt(a, ..) if Some(a) == range.as_ref()),
    );
    let into_iter = method(LangTrait::IntoIterator, &|t| matches!(t, Ty::Param(..)));
    let some = items.lang(LangType::Option).and_then(|o| {
        let variants = &items.adts[o].variants;
        let mut with = (0..variants.len()).filter(|&v| !variants[v].fields.is_empty());
        match (with.next(), with.next()) {
            (Some(v), None) => Some(v.fit::<u32>()),
            _ => None,
        }
    });
    (next, into_iter, some)
}

/// Where each local of `body` is named: in the statements and the terminator of one block,
/// and how many times, or more widely (an argument, the result, a local the body's own
/// tables name).
pub(crate) fn named(body: &Body) -> Vec<Named> {
    let mut named = vec![Named::Nowhere; body.locals.len()];
    for n in named.iter_mut().take(body.arg_count + 1) {
        *n = Named::Widely;
    }
    let widely = (body.flags.iter().flat_map(|(l, p)| [*l, p.local]))
        .chain(body.escape)
        .chain(body.late.iter().map(|(l, _)| *l));
    for l in widely {
        named[l.index()] = Named::Widely;
    }
    for (b, block) in body.blocks.iter().enumerate() {
        let mut name = |l: Local| {
            let n = &mut named[l.index()];
            *n = match *n {
                Named::Nowhere => Named::In(b, 1),
                Named::In(at, k) if at == b => Named::In(b, k + 1),
                _ => Named::Widely,
            };
        };
        let mut place = |p: &Place| {
            name(p.local);
            for proj in &p.projection {
                match proj {
                    Projection::Index(i) => name(*i),
                    Projection::Subslice(from, to) => {
                        name(*from);
                        name(*to);
                    }
                    Projection::Field(_) | Projection::Downcast(_) | Projection::Deref => {}
                }
            }
        };
        let operand = |o: &Operand, place: &mut dyn FnMut(&Place)| match o {
            Operand::Copy(p) | Operand::Move(p) => place(p),
            Operand::Const(_) => {}
        };
        for s in &block.statements {
            match s {
                Statement::Assign(to, r) => {
                    place(to);
                    r.each_operand(&mut |o| operand(o, &mut place));
                    match r {
                        Rvalue::Discriminant(p)
                        | Rvalue::ErrorIs(p, _)
                        | Rvalue::Ref(_, p)
                        | Rvalue::InBounds(_, p)
                        | Rvalue::Len(p)
                        | Rvalue::Holds(p)
                        | Rvalue::SpanOk(_, _, p) => place(p),
                        Rvalue::Use(_)
                        | Rvalue::Unary(..)
                        | Rvalue::Binary(..)
                        | Rvalue::Overflows(..)
                        | Rvalue::NegOverflows(_)
                        | Rvalue::Aggregate(..)
                        | Rvalue::Unsize(..)
                        | Rvalue::Widen(..)
                        | Rvalue::Repeat(..)
                        | Rvalue::ConstArg(_)
                        | Rvalue::StaticRef(_)
                        | Rvalue::StaticBlock(_)
                        | Rvalue::FnPtr(_) => {}
                    }
                }
                Statement::Assert { cond, parts, .. } => {
                    operand(cond, &mut place);
                    for part in parts {
                        place(&part.value);
                        place(&Place::local(part.evaluated));
                    }
                }
                Statement::Suppressed(o)
                | Statement::Observe { value: o, .. }
                | Statement::Assume { cond: o, .. } => {
                    operand(o, &mut place);
                }
                Statement::Trace { note, .. } => {
                    if let Some(o) = note {
                        operand(o, &mut place);
                    }
                }
                Statement::Read(p) | Statement::Destructure(p) => place(p),
                Statement::StorageDead(l) => place(&Place::local(*l)),
                Statement::AllocTaint { place: p, from, .. } => {
                    place(p);
                    place(&Place::local(*from));
                }
            }
        }
        block
            .terminator
            .each_operand(&mut |o| operand(o, &mut place));
        match &block.terminator {
            Terminator::Call { dest, on_error, .. } => {
                place(dest);
                if let Some((error, _)) = on_error {
                    place(error);
                }
            }
            Terminator::Drop { place: p, .. } => place(p),
            Terminator::Select { arms, chosen, .. } => {
                for arm in arms {
                    for p in [&arm.result, &arm.error, &arm.failed]
                        .into_iter()
                        .chain(&arm.send)
                    {
                        place(p);
                    }
                }
                place(chosen);
            }
            Terminator::Escape { slot, .. } => place(slot),
            Terminator::Goto(_)
            | Terminator::SwitchBool { .. }
            | Terminator::Fail(_)
            | Terminator::Trap(..)
            | Terminator::Return
            | Terminator::Resume
            | Terminator::Unreachable => {}
        }
    }
    named
}
