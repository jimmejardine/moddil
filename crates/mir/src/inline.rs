//! Small bodies put into their callers: a pass over an instance's body ([`crate::Mono::code`]),
//! before the checks its conditions prove are removed (`crate::proven`), so what a caller
//! knows reaches the checks of what it calls: an index into a `Vec` under a comparison with
//! its `len`, the position of a slice's iterator, a `Range`'s `next`.
//!
//! **Which calls.** A call that names an instance of a function ([`Call::Direct`], not one a
//! runner does itself), whose body, as its instance has it, is [`small`]: that is a rule on
//! the body, not on what it is called.
//!
//! - It is **tracked code** (`#[track_caller]`, the prelude's or derived code): a trap in it
//!   is reported where untracked code called it, so the code put in has the call's source
//!   for its own, and a report is what it was. The program's own functions are not put in:
//!   their lines are theirs, for a trap's report and for a debugger.
//! - It **cannot fail**, has no cleanup code that does anything, no drop flags, no loop, no
//!   `select`, no `escape`, and nothing that names a site of its own (an error's trace, an
//!   observation, an `assert` that shows its parts, a `const { }` block).
//! - It is a few blocks and statements, with a call or two at most ([`MAX_BLOCKS`],
//!   [`MAX_STATEMENTS`], [`MAX_CALLS`]).
//!
//! A call in a callee put in may be put in too, [`MAX_NESTING`] deep; never an instance into
//! itself, directly or through the calls put in around it. A body whose loops have no safe
//! points (`attr.bounded.1`) takes only such bodies, and the others only the others.
//!
//! **What stands in the call's place** ([`Inlined`]): a block that gives the arguments to
//! locals made for the callee's, the callee's blocks with its locals and blocks renamed, and
//! a block that gives the result to the call's place and goes where the call went. The call
//! is still counted, in the first of them and the last (`specs/compiler.md`: how deep the
//! calls are), so a run goes as deep as it did and a call too deep traps where it did.
//! Unwinding from the code put in is unwinding from the call: the callee had nothing to clean
//! up.
//!
//! **An argument that is a borrow** need not be a local of its own:
//!
//! - one that is a borrow in a local of the caller's whose address is not taken *is* that
//!   local, in a callee that only reads its parameter: `Vec::len(v)` reads `(*v).buf`;
//! - one that borrows a place just before the call, for the call alone (`_9 = &mut _6;
//!   next(move _9)`), in a callee that only looks through its parameter: what the callee
//!   reaches through it is the place (`(*_1).pos` is `_6.pos`), and the borrow is not made.
//!   The place is a local's or a part of one by fields, or what a borrow in a local whose
//!   address is not taken points to and a part of that by fields: where it is does not
//!   change while the callee's code runs. So an iterator in a local that only its `next`
//!   borrowed is a local whose address nothing takes. A place of a refined type is so given
//!   to a callee that takes a borrow of its base, as a refinement's predicate does
//!   (`crate::marks`).

use moddil_cast::Fit;
use moddil_sema::{Item, ItemTree, Ty};

use crate::instance::{Call, Instance, Mono};
use crate::proven::{Named, named};
use crate::{
    BasicBlock, BlockId, Body, Const, Inlined, Local, LocalDecl, Operand, Place, Projection,
    Rvalue, Statement, Terminator,
};

/// The most blocks, not cleanup code, a body put into its callers has.
pub(crate) const MAX_BLOCKS: usize = 8;
/// The most statements.
const MAX_STATEMENTS: usize = 24;
/// The most calls.
const MAX_CALLS: usize = 2;
/// How deep the calls put in may be in one another.
const MAX_NESTING: usize = 3;
/// The most calls put into one body.
const MAX_INLINED: usize = 512;

/// Whether `body`, an instance's as it is before anything is put into it, is one put into its
/// callers: the rule of this module's first part.
pub(crate) fn small(body: &Body) -> bool {
    let tracked = body.track_caller || !body.src.is_file();
    if !tracked
        || body.can_fail()
        || body.escape.is_some()
        || !body.flags.is_empty()
        || !body.inlined.is_empty()
    {
        return false;
    }
    let trivial = |b: &BasicBlock| {
        b.statements.is_empty()
            && matches!(
                b.terminator,
                Terminator::Resume | Terminator::Unreachable | Terminator::Goto(_)
            )
    };
    if !body.blocks.iter().all(|b| !b.cleanup || trivial(b)) {
        return false;
    }
    let Some(reached) = reached(body) else {
        return false;
    };
    let (mut statements, mut calls) = (0, 0);
    for &b in &reached {
        let block = &body.blocks[b];
        if block.cleanup {
            return false;
        }
        statements += block.statements.len();
        for s in &block.statements {
            let plain = match s {
                Statement::Assign(_, r) => {
                    let mut target = false;
                    r.each_operand(&mut |o| {
                        target |= matches!(o, Operand::Const(Const::Target(_)));
                    });
                    !target
                        && !matches!(
                            r,
                            Rvalue::Holds(_) | Rvalue::StaticRef(_) | Rvalue::StaticBlock(_)
                        )
                }
                Statement::Assert { parts, .. } => parts.is_empty(),
                Statement::Read(_) | Statement::StorageDead(_) | Statement::Destructure(_) => true,
                // (A mark is taken out before a body is asked whether it is small.)
                Statement::Assume { .. }
                | Statement::Suppressed(_)
                | Statement::Trace { .. }
                | Statement::Observe { .. }
                | Statement::AllocTaint { .. } => false,
            };
            if !plain {
                return false;
            }
        }
        match &block.terminator {
            Terminator::Goto(_)
            | Terminator::SwitchBool { .. }
            | Terminator::Return
            | Terminator::Trap(..)
            | Terminator::Unreachable
            | Terminator::Drop {
                glue_only: false, ..
            } => {}
            Terminator::Call { on_error: None, .. } => calls += 1,
            Terminator::Call { .. }
            | Terminator::Drop { .. }
            | Terminator::Fail(_)
            | Terminator::Select { .. }
            | Terminator::Resume
            | Terminator::Escape { .. } => return false,
        }
    }
    reached.len() <= MAX_BLOCKS && statements <= MAX_STATEMENTS && calls <= MAX_CALLS
}

/// The blocks of `body` control reaches from its entry, in the order of their indices, if no
/// path among them comes back to a block: `None` for a body with a loop.
fn reached(body: &Body) -> Option<Vec<usize>> {
    // 0: not seen; 1: on the path being followed; 2: done.
    let mut state = vec![0u8; body.blocks.len()];
    let mut path: Vec<(usize, usize)> = vec![(0, 0)];
    *state.first_mut()? = 1;
    while let Some((b, k)) = path.last_mut() {
        let next = body.blocks[*b].terminator.successors();
        match next.get(*k) {
            Some(to) => {
                *k += 1;
                let to = to.index();
                match state.get(to)? {
                    0 => {
                        state[to] = 1;
                        path.push((to, 0));
                    }
                    1 => return None,
                    _ => {}
                }
            }
            None => {
                state[*b] = 2;
                path.pop();
            }
        }
    }
    Some((0..state.len()).filter(|&b| state[b] == 2).collect())
}

/// Whether the loops of `item`'s body have no safe points (`attr.bounded.1`).
fn bounded(items: &ItemTree, item: Item) -> bool {
    matches!(item, Item::Fn(f) if items.fns[f].bounded)
}

/// What a parameter of a callee put in is, in its caller.
enum Param {
    /// A local of its own, which the call's first block gives the argument.
    Own,
    /// A local of the caller's: a borrow in one whose address is not taken, which the callee
    /// only reads.
    Local(Local),
    /// What it points to is this place of the caller's: the callee only looks through it.
    Points(Place),
}

/// How a callee's code names a local: all that matters of it to what its parameter may be.
#[derive(Default, Clone, Copy)]
struct Uses {
    /// It is read whole: copied or moved.
    read: bool,
    /// It is named some other way that is not through what it points to: assigned, borrowed,
    /// dropped, looked into.
    other: bool,
}

/// Puts the small bodies `body` calls into it, an instance's own body (`own`), as this
/// module's first part says.
pub(crate) fn inline(mono: &Mono<'_>, own: &Instance, body: &mut Body) {
    let items = mono.items();
    let bounded_here = bounded(items, own.item);
    // The instance each call put in is of ([`Body::inlined`]).
    let mut of: Vec<Instance> = Vec::new();
    // The call each block is of.
    let mut at: Vec<Option<u32>> = vec![None; body.blocks.len()];
    let mut pruned = false;
    let (mut from, mut upto) = (0, body.blocks.len());
    for _ in 0..MAX_NESTING {
        if from == upto || !(from..upto).any(|b| call_of(mono, body, b).is_some()) {
            break;
        }
        // What is known of the caller's locals, as this round begins: what a call put in
        // adds is not named by the calls still to look at.
        let names = named(body);
        let taken = body.address_taken();
        for b in from..upto {
            if body.inlined.len() >= MAX_INLINED {
                break;
            }
            let Some(instance) = call_of(mono, body, b) else {
                continue;
            };
            // Not into itself, directly or through the calls it is in.
            let mut around = at[b];
            let mut recursive = instance == *own;
            while let Some(k) = around {
                recursive |= of[k as usize] == instance;
                around = body.inlined[k as usize].parent;
            }
            if recursive || bounded(items, instance.item) != bounded_here {
                continue;
            }
            let Some(callee) = mono.small(&instance) else {
                continue;
            };
            pruned |= put_in(items, body, b, &callee, at[b], &names, &taken);
            of.push(instance);
            at.resize(body.blocks.len(), Some(body.inlined.len().fit::<u32>() - 1));
        }
        (from, upto) = (upto, body.blocks.len());
    }
    if pruned {
        crate::build::empty_unreached(body);
    }
}

/// The instance block `b` of `body` calls, if it is not cleanup code and ends in a call of
/// one that no runner does itself.
fn call_of(mono: &Mono<'_>, body: &Body, b: usize) -> Option<Instance> {
    let block = &body.blocks[b];
    let Terminator::Call { callee, .. } = &block.terminator else {
        return None;
    };
    if block.cleanup {
        return None;
    }
    match &*mono.call(callee, &[]) {
        Call::Direct(instance, None) if matches!(instance.item, Item::Fn(_)) => {
            Some(instance.clone())
        }
        _ => None,
    }
}

/// Puts `callee`, a [`small`] body, in the place of the call that ends block `b` of `body`,
/// a call inside the call `parent` if that is one put in. `names` and `taken` are where each
/// local of `body` is named and whether its address is taken, or were when no call of the
/// block's round was put in. Says whether the call had an error edge, which is gone.
fn put_in(
    items: &ItemTree,
    body: &mut Body,
    b: usize,
    callee: &Body,
    parent: Option<u32>,
    names: &[Named],
    taken: &[bool],
) -> bool {
    let Terminator::Call {
        args,
        dest,
        target,
        on_error,
        range,
        ..
    } = std::mem::replace(&mut body.blocks[b].terminator, Terminator::Unreachable)
    else {
        unreachable!("a call");
    };
    let node = body.blocks[b].terminator_node;
    let base = body.locals.len().fit::<u32>();
    let strs = body.strs.len().fit::<u32>();
    let blocks = reached(callee).expect("a small body has no loop");
    let first = body.blocks.len().fit::<u32>();
    // The call's first block, the callee's blocks, the call's last block.
    let entry = BlockId(first);
    let exit = BlockId(first + 1 + blocks.len().fit::<u32>());
    let renamed = |old: BlockId| {
        let k = blocks.binary_search(&old.index()).expect("a block reached");
        BlockId(first + 1 + k.fit::<u32>())
    };
    let uses = uses(callee, &blocks);
    // What each parameter is.
    let mut params: Vec<Param> = Vec::new();
    let mut unmade: Vec<usize> = Vec::new();
    for (k, arg) in args.iter().enumerate() {
        let p = k + 1;
        let (used, ty) = (uses[p], &callee.locals[p].ty);
        let whole = match arg {
            Operand::Copy(a) | Operand::Move(a) if a.projection.is_empty() => Some(a.local),
            _ => None,
        };
        let points = match whole {
            // A borrow made in this block for the call alone, of a place that stays where
            // it is.
            Some(l)
                if !used.read
                    && !used.other
                    && matches!(ty, Ty::Ref(..))
                    && names[l.index()] == Named::In(b, 2) =>
            {
                borrowed(body, b, l, taken)
                    .filter(|(_, place)| points_to(items, ty, body.place_ty(items, place)))
            }
            _ => None,
        };
        let param = match (points, whole) {
            (Some((made, place)), _) => {
                unmade.push(made);
                Param::Points(place)
            }
            (None, Some(l))
                if !used.other
                    && matches!(ty, Ty::Ref(..))
                    && !taken[l.index()]
                    && body.locals[l.index()].ty == *ty =>
            {
                Param::Local(l)
            }
            _ => Param::Own,
        };
        params.push(param);
    }
    // The borrows that are not made.
    unmade.sort_unstable();
    for &k in unmade.iter().rev() {
        let block = &mut body.blocks[b];
        block.statements.remove(k);
        block.spans.remove(k);
        block.nodes.remove(k);
    }
    // The callee's locals, each a temporary of the caller's: no source of the caller's
    // declares them.
    body.locals
        .extend(callee.locals.iter().map(|l| LocalDecl::temp(l.ty.clone())));
    body.strs.extend(callee.strs.iter().cloned());
    let local = |l: Local| match params.get((l.index()).wrapping_sub(1)) {
        Some(Param::Local(of)) => *of,
        _ => Local(base + l.0),
    };
    let place = |p: &mut Place| {
        for proj in &mut p.projection {
            match proj {
                Projection::Index(i) => *i = local(*i),
                Projection::Subslice(from, to) => (*from, *to) = (local(*from), local(*to)),
                Projection::Field(_) | Projection::Downcast(_) | Projection::Deref => {}
            }
        }
        match params.get(p.local.index().wrapping_sub(1)) {
            Some(Param::Points(of)) => {
                debug_assert_eq!(p.projection.first(), Some(&Projection::Deref));
                let mut path = of.projection.clone();
                path.extend_from_slice(&p.projection[1..]);
                *p = Place {
                    local: of.local,
                    projection: path,
                };
            }
            _ => p.local = local(p.local),
        }
    };
    // (An operand's place is given to `place`.)
    let operand = |o: &mut Operand| {
        if let Operand::Const(Const::Str(k)) = o {
            *k += strs;
        }
    };
    let block_of = |statements: Vec<Statement>, terminator: Terminator| BasicBlock {
        spans: vec![range; statements.len()],
        nodes: vec![node; statements.len()],
        statements,
        terminator,
        terminator_span: range,
        terminator_node: node,
        cleanup: false,
    };
    // The first block: the arguments, to the parameters that are locals of their own.
    let given = (args.into_iter().enumerate())
        .filter(|(k, _)| matches!(params[*k], Param::Own))
        .map(|(k, arg)| {
            Statement::Assign(
                Place::local(Local(base + 1 + k.fit::<u32>())),
                Rvalue::Use(arg),
            )
        })
        .collect();
    body.blocks
        .push(block_of(given, Terminator::Goto(renamed(BlockId(0)))));
    for &old in &blocks {
        let mut block = callee.blocks[old].clone();
        // A parameter that is no local of its own has no storage to end.
        block.statements.retain(|s| match s {
            Statement::StorageDead(l) => !matches!(
                params.get(l.index().wrapping_sub(1)),
                Some(Param::Local(_) | Param::Points(_))
            ),
            _ => true,
        });
        for s in &mut block.statements {
            each_place_mut(s, &mut |p, _| place(p), &mut |o| operand(o));
            match s {
                Statement::StorageDead(l) => *l = local(*l),
                Statement::Assert { range: at, .. } => *at = range,
                _ => {}
            }
        }
        terminator_places_mut(&mut block.terminator, &mut |p, _| place(p), &mut |o| {
            operand(o);
        });
        if let Terminator::Call { range: at, .. } = &mut block.terminator {
            *at = range;
        }
        for to in block.terminator.successors_mut() {
            *to = renamed(*to);
        }
        if matches!(block.terminator, Terminator::Return) {
            block.terminator = Terminator::Goto(exit);
        }
        let made = block_of(block.statements, block.terminator);
        body.blocks.push(made);
    }
    // The last block: the result, to where the call's went.
    let result = Statement::Assign(dest, Rvalue::Use(Operand::Move(Place::local(Local(base)))));
    body.blocks
        .push(block_of(vec![result], Terminator::Goto(target)));
    body.blocks[b].terminator = Terminator::Goto(entry);
    // A call in a callee put in has the source of the call that put the callee in already.
    debug_assert!(parent.is_none_or(|k| body.inlined[k as usize].call == range));
    body.inlined.push(Inlined {
        name: callee.name.clone(),
        call: range,
        parent,
        blocks: entry.0..exit.0 + 1,
    });
    on_error.is_some()
}

/// What a borrow's type points to.
fn pointee(ty: &Ty) -> Option<&Ty> {
    match ty {
        Ty::Ref(_, t) => Some(t),
        _ => None,
    }
}

/// Whether a borrow of type `ty` may be one of a place of type `of`: it points to that type,
/// or to what that is a refinement of, a refined value being its base's as it is
/// (`refine.base.1`; a refinement's predicate is given a borrow of its base).
fn points_to(items: &ItemTree, ty: &Ty, mut of: Ty) -> bool {
    loop {
        if pointee(ty) == Some(&of) {
            return true;
        }
        if !matches!(of, Ty::Refined(..)) {
            return false;
        }
        of = items.base(&of);
    }
}

/// The statement of block `b` that makes the borrow in local `l`, which the block names in
/// that statement and its call alone, with the place borrowed, if what the place is does not
/// change before the block ends and while a callee's code runs: a local or a part of one by
/// fields, or what a borrow in a local whose address is not taken points to, or a part of
/// that by fields, with no assignment of that local after the borrow is made.
fn borrowed(body: &Body, b: usize, l: Local, taken: &[bool]) -> Option<(usize, Place)> {
    let block = &body.blocks[b];
    let (made, place) = block
        .statements
        .iter()
        .enumerate()
        .find_map(|(k, s)| match s {
            Statement::Assign(to, Rvalue::Ref(_, place)) if *to == Place::local(l) => {
                Some((k, place))
            }
            _ => None,
        })?;
    let fields = |path: &[Projection]| path.iter().all(|p| matches!(p, Projection::Field(_)));
    match place.projection.split_first() {
        Some((Projection::Deref, rest)) => {
            let through = place.local;
            let assigned = block.statements[made + 1..].iter().any(|s| match s {
                Statement::Assign(to, _) => to.local == through && !to.is_indirect(),
                Statement::StorageDead(dead) => *dead == through,
                _ => false,
            });
            let stays = fields(rest)
                && !taken[through.index()]
                && matches!(body.locals[through.index()].ty, Ty::Ref(..))
                && !assigned;
            stays.then(|| (made, place.clone()))
        }
        _ => fields(&place.projection).then(|| (made, place.clone())),
    }
}

/// How the blocks `blocks` of `callee` name each of its locals.
fn uses(callee: &Body, blocks: &[usize]) -> Vec<Uses> {
    let mut uses = vec![Uses::default(); callee.locals.len()];
    let mut name = |p: &mut Place, read: bool| {
        let through = p.projection.first() == Some(&Projection::Deref);
        let u = &mut uses[p.local.index()];
        if !through {
            u.read |= read;
            u.other |= !read;
        }
    };
    for &b in blocks {
        let mut block = callee.blocks[b].clone();
        for s in &mut block.statements {
            each_place_mut(s, &mut |p, read| name(p, read), &mut |_| {});
        }
        terminator_places_mut(
            &mut block.terminator,
            &mut |p, read| name(p, read),
            &mut |_| {},
        );
    }
    uses
}

/// Gives `place` each place statement `s` names, to change, saying whether it is one an
/// operand reads whole (copies or moves), and `operand` each operand, after its place.
fn each_place_mut(
    s: &mut Statement,
    place: &mut dyn FnMut(&mut Place, bool),
    operand: &mut dyn FnMut(&mut Operand),
) {
    let mut read = |o: &mut Operand, place: &mut dyn FnMut(&mut Place, bool)| {
        if let Operand::Copy(p) | Operand::Move(p) = o {
            place(p, true);
        }
        operand(o);
    };
    match s {
        Statement::Assign(to, r) => {
            match r {
                Rvalue::Use(a)
                | Rvalue::Unary(_, a)
                | Rvalue::NegOverflows(a)
                | Rvalue::Unsize(a, _)
                | Rvalue::Widen(a, _)
                | Rvalue::Repeat(a, _) => read(a, place),
                Rvalue::Binary(_, a, b) | Rvalue::Overflows(_, a, b) => {
                    read(a, place);
                    read(b, place);
                }
                Rvalue::Aggregate(_, xs) => xs.iter_mut().for_each(|x| read(x, place)),
                Rvalue::InBounds(a, p) => {
                    read(a, place);
                    place(p, false);
                }
                Rvalue::SpanOk(a, b, p) => {
                    read(a, place);
                    read(b, place);
                    place(p, false);
                }
                Rvalue::Discriminant(p)
                | Rvalue::ErrorIs(p, _)
                | Rvalue::Ref(_, p)
                | Rvalue::Len(p)
                | Rvalue::Holds(p) => place(p, false),
                Rvalue::ConstArg(_)
                | Rvalue::StaticRef(_)
                | Rvalue::StaticBlock(_)
                | Rvalue::FnPtr(_) => {}
            }
            place(to, false);
        }
        Statement::Assert { cond, parts, .. } => {
            read(cond, place);
            for part in parts {
                place(&mut part.value, false);
            }
        }
        Statement::Suppressed(o)
        | Statement::Observe { value: o, .. }
        | Statement::Assume { cond: o, .. } => read(o, place),
        Statement::Trace { note, .. } => note.iter_mut().for_each(|o| read(o, place)),
        Statement::Read(p) | Statement::Destructure(p) | Statement::AllocTaint { place: p, .. } => {
            place(p, false);
        }
        Statement::StorageDead(_) => {}
    }
}

/// As [`each_place_mut`], of a terminator.
fn terminator_places_mut(
    t: &mut Terminator,
    place: &mut dyn FnMut(&mut Place, bool),
    operand: &mut dyn FnMut(&mut Operand),
) {
    let mut read = |o: &mut Operand, place: &mut dyn FnMut(&mut Place, bool)| {
        if let Operand::Copy(p) | Operand::Move(p) = o {
            place(p, true);
        }
        operand(o);
    };
    match t {
        Terminator::Call {
            args,
            dest,
            on_error,
            ..
        } => {
            args.iter_mut().for_each(|a| read(a, place));
            place(dest, false);
            if let Some((error, _)) = on_error {
                place(error, false);
            }
        }
        Terminator::Select { arms, chosen, .. } => {
            for arm in arms {
                read(&mut arm.handle, place);
                for p in [&mut arm.result, &mut arm.error, &mut arm.failed]
                    .into_iter()
                    .chain(&mut arm.send)
                {
                    place(p, false);
                }
            }
            place(chosen, false);
        }
        Terminator::SwitchBool { cond: o, .. } | Terminator::Fail(o) => read(o, place),
        Terminator::Escape { slot, value } => {
            place(slot, false);
            read(value, place);
        }
        Terminator::Drop { place: p, .. } => place(p, false),
        Terminator::Goto(_)
        | Terminator::Trap(..)
        | Terminator::Return
        | Terminator::Resume
        | Terminator::Unreachable => {}
    }
}
