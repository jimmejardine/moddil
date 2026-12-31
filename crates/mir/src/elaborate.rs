//! Drop elaboration (`specs/mir.md`): what a `Drop` leaves to whoever runs it, made explicit.
//!
//! As built, a `Drop` terminator drops what its place still holds: nothing, if the value was
//! moved out or never assigned on the way there, or the parts that are left of one moved out of.
//! [`elaborate`] decides that here, once, so that no runner keeps track of it:
//!
//! - It follows each **tracked place** through the body: every local whose type may need
//!   dropping, and every part of one (a path of fields and variants) that is moved out of or
//!   dropped by itself. A
//!   move empties the place, an assignment (a call's result or error too) fills it and its
//!   parts, a drop empties it and its parts. Unwinding may begin at any statement and at any
//!   terminator (from a `Drop` itself, with its place emptied: what a destructor that unwinds
//!   leaves is not dropped again), so a cleanup block sees what every point of its scope node
//!   leaves.
//! - A point whose scope node's cleanup would begin by dropping places that hold nothing there
//!   is given the node of the cleanup after those: unwinding from past a local's last move, or
//!   past its drop, does not pass by its drop. So the cleanup that drops a local is reached
//!   only from where the local may hold its value, and most need no flag.
//! - A `Drop` of a place that holds a value on every path stays, now unconditional; one of a
//!   place that never does is removed; and one in doubt is guarded by the place's **drop
//!   flag**, a `bool` local ([`Body::flags`]) the body sets where the place is filled and
//!   clears where it is emptied. A flag exists only where some drop (or an `errdefer`'s
//!   [`Rvalue::Holds`]) is in doubt about it.
//! - A place whose tracked parts all hold their values is dropped whole. One with parts out
//!   is dropped part by part, each by its own flag: a tuple's
//!   or struct's fields, last first; an enum's fields in the variants with such parts, by its
//!   discriminant, and whole in another variant; an error set whole, unless a member was moved
//!   out of it. The type's own destructor does not run on what was taken apart.
//! - [`Rvalue::Holds`] becomes the flag, or the constant where the answer is known.
//! - A block nothing reaches any more is emptied, as [`crate::mir_for`] leaves the branch of an
//!   `if const` not taken. A block made here follows the block it was made for, so the blocks
//!   stay in the order control passes through them (a runner takes a jump to an earlier block
//!   for a loop's).
//!
//! Whether a type needs dropping is asked of the caller: of the body's types as written, for
//! the body every instance shares (a type parameter may need it), or of an instance's own
//! types, where a local whose type has nothing to drop gets no flag and no drop.

use std::collections::HashMap;

use moddil_sema::{ItemTree, Ty};
use moddil_syntax::TextRange;

use crate::{
    BasicBlock, BinOp, BlockId, Body, Const, Local, LocalDecl, Operand, Place, Projection, Rvalue,
    Statement, Terminator,
};

/// Elaborates the drops of `body`, a body as built (its target's branches decided or not).
/// `needs_drop` says whether a value of a type the body names may need dropping. If `open`
/// (for an instance, whose types `needs_drop` knows), a drop of a value's fields alone (of
/// `self` at the end of its destructor) becomes the drops of those of its fields that need
/// one, so none is left for a runner to take apart.
pub(crate) fn elaborate(
    items: &ItemTree,
    body: &mut Body,
    needs_drop: &mut dyn FnMut(&Ty) -> bool,
    open: bool,
) {
    let mut pass = Pass {
        items,
        needs_drop,
        open,
        droppable: HashMap::new(),
        places: Vec::new(),
        of_local: vec![Vec::new(); body.locals.len()],
        after_drop: HashMap::new(),
        flags: None,
    };
    pass.track(body);
    let entry = pass.flow(body);
    pass.renode(body, &entry);
    let entry = pass.flow(body);
    let needed = pass.needed(body, &entry);
    pass.emit_body(body, &entry, &needed);
}

/// Whether a tracked place holds a value at a point, by the paths that reach the point.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Holds {
    No,
    Yes,
    Maybe,
}

/// What each tracked place holds, by its index.
type State = Vec<Holds>;

/// How a place with parts moved out of is dropped, by its type.
enum Shape {
    /// A tuple or struct: each of so many fields.
    Fields(u32),
    /// An enum, of so many variants.
    Variants(u32),
    /// An error set: for each member, the struct or enum it is, if it is one.
    Errors(Vec<Option<u32>>),
    /// As a whole.
    Whole,
}

/// What a `Drop` becomes.
enum Plan {
    /// Nothing.
    Nothing,
    /// The place dropped (only its fields, if the flag is set), unconditionally.
    Drop(Place, bool),
    /// Each in turn.
    Seq(Vec<Plan>),
    /// The plan, if the tracked place's flag is set.
    If(usize, Box<Plan>),
    /// The tracked places' flags cleared.
    Clear(Vec<usize>),
    /// By the discriminant of the enum at the place: a variant's plan, or the last for the
    /// others.
    Variants(Place, Vec<(u32, Plan)>, Box<Plan>),
    /// By the member the error set at the place holds: the plan of a member (a struct or
    /// enum, by its number), or the last for the others.
    Members(Place, Vec<(u32, Plan)>, Box<Plan>),
}

impl Plan {
    /// `steps` in turn, without those that do nothing.
    fn seq(steps: Vec<Plan>) -> Plan {
        let mut out: Vec<Plan> = Vec::new();
        for s in steps {
            match s {
                Plan::Nothing => {}
                Plan::Clear(ids) if ids.is_empty() => {}
                Plan::Seq(inner) => out.extend(inner),
                s => out.push(s),
            }
        }
        match out.len() {
            0 => Plan::Nothing,
            1 => out.pop().expect("one"),
            _ => Plan::Seq(out),
        }
    }

    /// Each tracked place whose flag the plan tests.
    fn tested(&self, f: &mut dyn FnMut(usize)) {
        match self {
            Plan::Nothing | Plan::Drop(..) | Plan::Clear(_) => {}
            Plan::Seq(steps) => steps.iter().for_each(|s| s.tested(f)),
            Plan::If(id, inner) => {
                f(*id);
                inner.tested(f);
            }
            Plan::Variants(_, arms, rest) | Plan::Members(_, arms, rest) => {
                arms.iter().for_each(|(_, p)| p.tested(f));
                rest.tested(f);
            }
        }
    }
}

/// Whether `p` is a path of fields and variants into a local: what a flag can speak for. (An
/// element moved out of an array is of one a pattern took apart, which is never dropped:
/// `own.move.array.1`.)
fn is_path(p: &Place) -> bool {
    p.projection
        .iter()
        .all(|x| matches!(x, Projection::Field(_) | Projection::Downcast(_)))
}

struct Pass<'a> {
    items: &'a ItemTree,
    needs_drop: &'a mut dyn FnMut(&Ty) -> bool,
    /// Whether a drop of a value's fields alone is made the drops of its fields.
    open: bool,
    /// What `needs_drop` said of each type asked.
    droppable: HashMap<Ty, bool>,
    /// The tracked places: the locals that may need dropping, then the parts moved out of.
    places: Vec<Place>,
    /// Each local's tracked places.
    of_local: Vec<Vec<usize>>,
    /// For a block that ends in a `Drop` of a place with no tracked part: the scope node
    /// unwinding from the drop itself is from, its place emptied ([`Pass::renode`]).
    after_drop: HashMap<usize, u32>,
    /// Once known: the flag of each tracked place that needs one.
    flags: Option<Vec<Option<Local>>>,
}

impl Pass<'_> {
    fn droppable(&mut self, ty: &Ty) -> bool {
        if let Some(&known) = self.droppable.get(ty) {
            return known;
        }
        let known = (self.needs_drop)(ty);
        self.droppable.insert(ty.clone(), known);
        known
    }

    // ----- the tracked places ----------------------------------------------------------------

    fn track(&mut self, body: &Body) {
        for (i, local) in body.locals.iter().enumerate() {
            if self.droppable(&local.ty) {
                self.add(Place::local(Local(i as u32)));
            }
        }
        let mut parts: Vec<Place> = Vec::new();
        let mut note = |o: &Operand| {
            if let Operand::Move(p) = o
                && !p.projection.is_empty()
                && is_path(p)
                && !parts.contains(p)
            {
                parts.push(p.clone());
            }
        };
        for block in &body.blocks {
            block
                .statements
                .iter()
                .for_each(|s| s.each_operand(&mut note));
            block.terminator.each_operand(&mut note);
        }
        // And each part that is dropped by itself (an assignment to a field drops what the
        // field held): if its destructor unwinds, the part holds nothing, and what it is a
        // part of is dropped without it.
        for block in &body.blocks {
            if let Terminator::Drop { place, .. } = &block.terminator
                && !place.projection.is_empty()
                && is_path(place)
                && !parts.contains(place)
                && self.droppable(&body.place_ty(self.items, place))
            {
                parts.push(place.clone());
            }
        }
        for p in parts {
            if !self.of_local[p.local.index()].is_empty() {
                self.add(p);
            }
        }
    }

    fn add(&mut self, place: Place) {
        self.of_local[place.local.index()].push(self.places.len());
        self.places.push(place);
    }

    /// The tracked place `place` is.
    fn exact(&self, place: &Place) -> Option<usize> {
        self.of_local
            .get(place.local.index())?
            .iter()
            .copied()
            .find(|&id| self.places[id] == *place)
    }

    /// The tracked places that are `place` or inside it.
    fn within(&self, place: &Place) -> Vec<usize> {
        let Some(ids) = self.of_local.get(place.local.index()) else {
            return Vec::new();
        };
        ids.iter()
            .copied()
            .filter(|&id| self.places[id].projection.starts_with(&place.projection))
            .collect()
    }

    /// The tracked place a move of operand `o` empties.
    fn moved(&self, o: &Operand) -> Option<usize> {
        match o {
            Operand::Move(p) if is_path(p) => self.exact(p),
            _ => None,
        }
    }

    /// The tracked places an assignment to `place` fills: it and its parts, unless it is
    /// reached through a borrow.
    fn filled(&self, place: &Place) -> Vec<usize> {
        if place.is_indirect() {
            return Vec::new();
        }
        self.within(place)
    }

    /// The tracked places a `Drop` of `place` empties.
    fn dropped(&mut self, body: &Body, place: &Place) -> Vec<usize> {
        if place.is_indirect() || !self.droppable(&body.place_ty(self.items, place)) {
            return Vec::new();
        }
        self.within(place)
    }

    /// The tracked places the operands of a statement or terminator move out of.
    fn moves(&self, each: impl FnOnce(&mut dyn FnMut(&Operand))) -> Vec<usize> {
        let mut out = Vec::new();
        each(&mut |o| out.extend(self.moved(o)));
        out
    }

    // ----- what each place holds, where ------------------------------------------------------

    /// What the tracked places hold on entry: the arguments their values, the parts of them
    /// too (only a local's own flag says whether there is anything there).
    fn at_entry(&self, body: &Body) -> State {
        self.places
            .iter()
            .map(|p| {
                let arg = (1..=body.arg_count).contains(&p.local.index());
                if !p.projection.is_empty() || arg {
                    Holds::Yes
                } else {
                    Holds::No
                }
            })
            .collect()
    }

    /// What the tracked places hold on entry to each block; `None` for a block never reached.
    /// Unwinding may begin at any statement and at the terminator, with what holds there.
    fn flow(&mut self, body: &Body) -> Vec<Option<State>> {
        let mut entry: Vec<Option<State>> = vec![None; body.blocks.len()];
        if body.blocks.is_empty() {
            return entry;
        }
        entry[0] = Some(self.at_entry(body));
        let mut work = vec![0];
        let join =
            |entry: &mut Vec<Option<State>>, work: &mut Vec<usize>, to: usize, st: &State| {
                let Some(slot) = entry.get_mut(to) else {
                    return;
                };
                match slot {
                    None => {
                        *slot = Some(st.clone());
                        work.push(to);
                    }
                    Some(old) => {
                        let mut changed = false;
                        for (o, n) in old.iter_mut().zip(st) {
                            if *o != *n && *o != Holds::Maybe {
                                *o = Holds::Maybe;
                                changed = true;
                            }
                        }
                        if changed {
                            work.push(to);
                        }
                    }
                }
            };
        while let Some(b) = work.pop() {
            let block = &body.blocks[b];
            let mut st = entry[b].clone().expect("reached");
            let cleanup = |node: u32| body.cleanups.get(node as usize).map(|c| c.index());
            // The node unwinding was last joined for, while the state has not changed since.
            let mut joined = None;
            for (k, s) in block.statements.iter().enumerate() {
                for id in self.moves(|f| s.each_operand(f)) {
                    if st[id] != Holds::No {
                        st[id] = Holds::No;
                        joined = None;
                    }
                }
                let node = block.nodes.get(k).copied().unwrap_or(block.terminator_node);
                if joined != Some(node) {
                    if let Some(c) = cleanup(node) {
                        join(&mut entry, &mut work, c, &st);
                    }
                    joined = Some(node);
                }
                if let Statement::Assign(place, _) = s {
                    for id in self.filled(place) {
                        if st[id] != Holds::Yes {
                            st[id] = Holds::Yes;
                            joined = None;
                        }
                    }
                }
            }
            for id in self.moves(|f| block.terminator.each_operand(f)) {
                if st[id] != Holds::No {
                    st[id] = Holds::No;
                    joined = None;
                }
            }
            if joined != Some(block.terminator_node)
                && let Some(c) = cleanup(block.terminator_node)
            {
                join(&mut entry, &mut work, c, &st);
            }
            // A drop that unwinds leaves its place holding nothing: what a destructor that
            // unwinds leaves is not dropped again.
            if let Terminator::Drop { place, .. } = &block.terminator {
                for id in self.dropped(body, place) {
                    st[id] = Holds::No;
                }
                let node = (self.after_drop.get(&b).copied()).unwrap_or(block.terminator_node);
                if let Some(c) = cleanup(node) {
                    join(&mut entry, &mut work, c, &st);
                }
            }
            match &block.terminator {
                Terminator::Call {
                    dest,
                    target,
                    on_error,
                    ..
                } => {
                    if let Some((p, e)) = on_error {
                        let mut failed = st.clone();
                        for id in self.filled(p) {
                            failed[id] = Holds::Yes;
                        }
                        join(&mut entry, &mut work, e.index(), &failed);
                    }
                    for id in self.filled(dest) {
                        st[id] = Holds::Yes;
                    }
                    join(&mut entry, &mut work, target.index(), &st);
                }
                t => {
                    for s in t.successors() {
                        join(&mut entry, &mut work, s.index(), &st);
                    }
                }
            }
        }
        entry
    }

    /// Gives each statement and terminator the scope node of the cleanup that does what its
    /// own does, where the places hold what they do there: past each cleanup block that only
    /// drops a place that holds nothing.
    fn renode(&mut self, body: &mut Body, entry: &[Option<State>]) {
        if body.cleanups.is_empty() {
            return;
        }
        // The node each cleanup block is the cleanup of.
        let mut node_of: HashMap<usize, u32> = HashMap::new();
        for (n, c) in body.cleanups.iter().enumerate() {
            node_of.entry(c.index()).or_insert(n as u32);
        }
        for b in 0..body.blocks.len() {
            let Some(mut st) = entry[b].clone() else {
                continue;
            };
            for k in 0..body.blocks[b].statements.len() {
                let block = &body.blocks[b];
                let s = &block.statements[k];
                for id in self.moves(|f| s.each_operand(f)) {
                    st[id] = Holds::No;
                }
                if let Some(&node) = block.nodes.get(k) {
                    let node = self.past_empty(body, &node_of, node, &st);
                    body.blocks[b].nodes[k] = node;
                }
                if let Statement::Assign(place, _) = &body.blocks[b].statements[k] {
                    for id in self.filled(place) {
                        st[id] = Holds::Yes;
                    }
                }
            }
            let block = &body.blocks[b];
            for id in self.moves(|f| block.terminator.each_operand(f)) {
                st[id] = Holds::No;
            }
            let node = self.past_empty(body, &node_of, block.terminator_node, &st);
            // The drop itself, of a place dropped as a whole: past its own cleanup too.
            if let Terminator::Drop { place, .. } = &body.blocks[b].terminator
                && self.within(place).len() <= 1
            {
                for id in self.dropped(body, place) {
                    st[id] = Holds::No;
                }
                let after = self.past_empty(body, &node_of, node, &st);
                self.after_drop.insert(b, after);
            }
            body.blocks[b].terminator_node = node;
        }
    }

    /// The node whose cleanup is what is left of `node`'s once the drops it begins with, of
    /// places that hold nothing in `st`, are passed.
    fn past_empty(
        &mut self,
        body: &Body,
        node_of: &HashMap<usize, u32>,
        mut node: u32,
        st: &State,
    ) -> u32 {
        loop {
            let Some(c) = body.cleanups.get(node as usize) else {
                return node;
            };
            let block = &body.blocks[c.index()];
            if !block.statements.is_empty() {
                return node;
            }
            // On to the cleanup after it, through blocks that only go on.
            let mut next = match &block.terminator {
                Terminator::Goto(to) => to.index(),
                Terminator::Drop { place, target, .. } => {
                    let empty = !self.droppable(&body.place_ty(self.items, place))
                        || (is_path(place)
                            && self.exact(place).is_some_and(|id| st[id] == Holds::No));
                    if !empty {
                        return node;
                    }
                    target.index()
                }
                _ => return node,
            };
            let after = loop {
                if let Some(&m) = node_of.get(&next) {
                    break Some(m);
                }
                match body.blocks.get(next) {
                    Some(b) if b.statements.is_empty() => match b.terminator {
                        Terminator::Goto(to) => next = to.index(),
                        _ => break None,
                    },
                    _ => break None,
                }
            };
            match after {
                Some(m) if m != node => node = m,
                _ => return node,
            }
        }
    }

    /// The tracked places that need a flag: those some drop, or some `Holds`, is in doubt
    /// about.
    fn needed(&mut self, body: &Body, entry: &[Option<State>]) -> Vec<bool> {
        let mut needed = vec![false; self.places.len()];
        for (b, block) in body.blocks.iter().enumerate() {
            let Some(mut st) = entry[b].clone() else {
                continue;
            };
            for s in &block.statements {
                for id in self.moves(|f| s.each_operand(f)) {
                    st[id] = Holds::No;
                }
                if let Statement::Assign(place, r) = s {
                    if let Rvalue::Holds(p) = r
                        && let Some(id) = self.holder(p)
                        && st[id] == Holds::Maybe
                    {
                        needed[id] = true;
                    }
                    for id in self.filled(place) {
                        st[id] = Holds::Yes;
                    }
                }
            }
            for id in self.moves(|f| block.terminator.each_operand(f)) {
                st[id] = Holds::No;
            }
            if let Terminator::Drop {
                place, glue_only, ..
            } = &block.terminator
            {
                self.plan(body, place, *glue_only, &st)
                    .tested(&mut |id| needed[id] = true);
            }
        }
        needed
    }

    /// The tracked place whose flag says whether `p` holds its value: its own, or its local's.
    fn holder(&self, p: &Place) -> Option<usize> {
        self.exact(p).or_else(|| self.exact(&Place::local(p.local)))
    }

    // ----- what a drop becomes ---------------------------------------------------------------

    /// Whether tracked place `id` has a flag to set (before the flags are known: it may).
    fn kept(&self, id: usize) -> bool {
        self.flags.as_ref().is_none_or(|f| f[id].is_some())
    }

    /// What a `Drop` of `place` becomes, where the tracked places hold `st`.
    fn plan(&mut self, body: &Body, place: &Place, glue_only: bool, st: &State) -> Plan {
        let ty = body.place_ty(self.items, place);
        if !self.droppable(&ty) {
            return Plan::Nothing;
        }
        if !is_path(place) {
            let whole = Plan::Drop(place.clone(), glue_only);
            return self.opened(body, whole);
        }
        let top = self.path(body, place, glue_only, st);
        let top = self.opened(body, top);
        // Its parts hold nothing after it, whichever way it went.
        let rest = self
            .within(place)
            .into_iter()
            .filter(|&id| self.places[id] != *place && st[id] != Holds::No && self.kept(id))
            .collect();
        Plan::seq(vec![top, Plan::Clear(rest)])
    }

    /// `plan`, with each drop of a place's fields alone as the drops of the fields, if such
    /// drops are opened ([`elaborate`]'s `open`).
    fn opened(&mut self, body: &Body, plan: Plan) -> Plan {
        if !self.open {
            return plan;
        }
        match plan {
            Plan::Drop(place, true) => self.fields(body, &place),
            Plan::Seq(steps) => Plan::seq(
                steps
                    .into_iter()
                    .map(|step| self.opened(body, step))
                    .collect(),
            ),
            Plan::If(id, inner) => Plan::If(id, Box::new(self.opened(body, *inner))),
            Plan::Variants(place, arms, rest) => Plan::Variants(
                place,
                arms.into_iter()
                    .map(|(v, arm)| (v, self.opened(body, arm)))
                    .collect(),
                Box::new(self.opened(body, *rest)),
            ),
            Plan::Members(place, arms, rest) => Plan::Members(
                place,
                arms.into_iter()
                    .map(|(a, arm)| (a, self.opened(body, arm)))
                    .collect(),
                Box::new(self.opened(body, *rest)),
            ),
            plan @ (Plan::Nothing | Plan::Drop(_, false) | Plan::Clear(_)) => plan,
        }
    }

    /// The fields of the struct or enum at `place` dropped, those that need it: a struct's
    /// last first, an enum's in the variant it holds. Its own destructor does not run.
    fn fields(&mut self, body: &Body, place: &Place) -> Plan {
        let ty = body.place_ty(self.items, place);
        let part = |pass: &mut Self, field: Place| {
            let ty = body.place_ty(pass.items, &field);
            if pass.droppable(&ty) {
                Plan::Drop(field, false)
            } else {
                Plan::Nothing
            }
        };
        match self.shape(&ty) {
            Shape::Fields(n) => {
                Plan::seq((0..n).rev().map(|i| part(self, place.field(i))).collect())
            }
            Shape::Variants(n) => {
                let Ty::Adt(adt, ..) = self.plain(&ty) else {
                    unreachable!("an enum")
                };
                let mut arms = Vec::new();
                for v in 0..n {
                    let down = place.downcast(v);
                    let fields = self.items.variant(adt, v).fields.len() as u32;
                    let arm = Plan::seq(
                        (0..fields)
                            .rev()
                            .map(|i| part(self, down.field(i)))
                            .collect(),
                    );
                    if !matches!(arm, Plan::Nothing) {
                        arms.push((v, arm));
                    }
                }
                if arms.is_empty() {
                    Plan::Nothing
                } else {
                    Plan::Variants(place.clone(), arms, Box::new(Plan::Nothing))
                }
            }
            Shape::Errors(_) | Shape::Whole => Plan::Drop(place.clone(), true),
        }
    }

    /// Drops what `place` holds, by its flag and its parts'.
    fn path(&mut self, body: &Body, place: &Place, glue_only: bool, st: &State) -> Plan {
        let ty = body.place_ty(self.items, place);
        if !self.droppable(&ty) {
            return Plan::Nothing;
        }
        let root = self.exact(place);
        if let Some(id) = root
            && st[id] == Holds::No
        {
            return Plan::Nothing;
        }
        let parts: Vec<usize> = self
            .within(place)
            .into_iter()
            .filter(|&id| Some(id) != root)
            .collect();
        let whole = || Plan::Drop(place.clone(), glue_only);
        // Whole, where no part of it is out: by its own destructor, if it has one.
        let inner = if parts.iter().all(|&p| st[p] == Holds::Yes) {
            whole()
        } else {
            match self.shape(&ty) {
                Shape::Fields(n) => Plan::seq(
                    (0..n)
                        .rev()
                        .map(|i| self.path(body, &place.field(i), false, st))
                        .collect(),
                ),
                Shape::Variants(n) => {
                    let Ty::Adt(adt, ..) = self.plain(&ty) else {
                        unreachable!("an enum")
                    };
                    let mut arms = Vec::new();
                    for v in 0..n {
                        let down = place.downcast(v);
                        let has = parts
                            .iter()
                            .any(|&p| self.places[p].projection.starts_with(&down.projection));
                        if !has {
                            continue;
                        }
                        let fields = self.items.variant(adt, v).fields.len() as u32;
                        let plan = Plan::seq(
                            (0..fields)
                                .rev()
                                .map(|i| self.path(body, &down.field(i), false, st))
                                .collect(),
                        );
                        arms.push((v, plan));
                    }
                    if arms.is_empty() {
                        whole()
                    } else {
                        Plan::Variants(place.clone(), arms, Box::new(whole()))
                    }
                }
                // It holds one member: if that one was moved out whole (a caught error,
                // `err as Missing`), nothing is left (`err.catch.1`). A member's flag is
                // clear only while the set holds that member, moved out. A member with parts
                // moved out of it (`Err(Denied { why, .. })`, `err.set.2`) is dropped by
                // its own parts, while the set holds that member.
                Shape::Errors(members) => {
                    let mut plan = Plan::Drop(place.clone(), false);
                    let mut arms = Vec::new();
                    for (k, adt) in members.into_iter().enumerate() {
                        let Some(adt) = adt else {
                            continue;
                        };
                        let down = place.downcast(k as u32);
                        let id = self.exact(&down);
                        if self.within(&down).into_iter().any(|p| Some(p) != id) {
                            arms.push((adt, self.path(body, &down, false, st)));
                            continue;
                        }
                        let Some(id) = id else {
                            continue;
                        };
                        plan = match st[id] {
                            Holds::No => Plan::Nothing,
                            Holds::Yes => plan,
                            Holds::Maybe => Plan::If(id, Box::new(plan)),
                        };
                    }
                    if arms.is_empty() {
                        plan
                    } else {
                        Plan::Members(place.clone(), arms, Box::new(plan))
                    }
                }
                Shape::Whole => whole(),
            }
        };
        let Some(id) = root else {
            return inner;
        };
        let clear = Plan::Clear(if self.kept(id) { vec![id] } else { Vec::new() });
        match (st[id], Plan::seq(vec![clear, inner])) {
            (Holds::Maybe, Plan::Nothing) => Plan::Nothing,
            // Only its flag to clear: set or not.
            (Holds::Maybe, clear @ Plan::Clear(_)) => clear,
            (Holds::Maybe, then) => Plan::If(id, Box::new(then)),
            (_, then) => then,
        }
    }

    /// `ty`, a refined type as its base.
    fn plain(&self, ty: &Ty) -> Ty {
        let mut t = ty.clone();
        while matches!(t, Ty::Refined(..)) {
            t = self.items.base(&t);
        }
        t
    }

    fn shape(&self, ty: &Ty) -> Shape {
        match &self.plain(ty) {
            Ty::Tuple(ts) => Shape::Fields(ts.len() as u32),
            Ty::Closure(c) => Shape::Fields(c.captures.len() as u32),
            Ty::Anon(a) => Shape::Fields(a.captures().len() as u32),
            t @ Ty::Adt(a, ..) => {
                let def = &self.items.adts[*a as usize];
                if def.is_enum {
                    Shape::Variants(def.variants.len() as u32)
                } else if self.items.is_packed(t) {
                    Shape::Whole
                } else {
                    Shape::Fields(def.variants.first().map_or(0, |v| v.fields.len()) as u32)
                }
            }
            Ty::Errors(ms) => Shape::Errors(ms.iter().map(|m| m.adt()).collect()),
            _ => Shape::Whole,
        }
    }

    // ----- the body rewritten ----------------------------------------------------------------

    /// The flag of tracked place `id`, which has one.
    fn flag(&self, id: usize) -> Local {
        self.flags.as_ref().expect("the flags")[id].expect("a flag")
    }

    /// `flag = to` for tracked place `id`, if it has a flag that is not known to be `to`
    /// already.
    fn set(&self, id: usize, to: bool, st: &mut State) -> Option<Statement> {
        let now = if to { Holds::Yes } else { Holds::No };
        let was = std::mem::replace(&mut st[id], now);
        (was != now && self.kept(id)).then(|| assign_flag(self.flag(id), to))
    }

    fn emit_body(&mut self, body: &mut Body, entry: &[Option<State>], needed: &[bool]) {
        let first = body.locals.len();
        let flags: Vec<Option<Local>> = needed
            .iter()
            .scan(first as u32, |next, &n| {
                Some(n.then(|| {
                    *next += 1;
                    Local(*next - 1)
                }))
            })
            .collect();
        for (id, flag) in flags.iter().enumerate() {
            if let Some(l) = flag {
                // A flag is declared where what it is the flag of is.
                let of = &body.locals[self.places[id].local.index()];
                let flag = LocalDecl {
                    ty: Ty::Bool,
                    name: None,
                    span: of.span,
                    scope: of.scope,
                    alloc: of.alloc,
                };
                body.locals.push(flag);
                body.flags.push((*l, self.places[id].clone()));
            }
        }
        self.flags = Some(flags);
        // How many edges reach each block: one whose only edge is a call's gets the call's
        // flags set at its start; another, in a block on the edge.
        let mut preds = vec![0u32; body.blocks.len()];
        if let Some(p) = preds.first_mut() {
            *p += 1;
        }
        for c in &body.cleanups {
            if let Some(p) = preds.get_mut(c.index()) {
                *p += 2;
            }
        }
        for block in &body.blocks {
            for s in block.terminator.successors() {
                if let Some(p) = preds.get_mut(s.index()) {
                    *p += 1;
                }
            }
        }
        let mut prepend: HashMap<usize, Vec<Local>> = HashMap::new();
        // The block each new block was made for.
        let made = entry.len();
        let mut origins: Vec<usize> = Vec::new();
        for b in 0..made {
            origins.resize(body.blocks.len() - made, b.saturating_sub(1));
            let Some(mut st) = entry[b].clone() else {
                // Never reached: emptied.
                let block = &mut body.blocks[b];
                block.statements.clear();
                block.spans.clear();
                block.nodes.clear();
                block.terminator = Terminator::Unreachable;
                block.terminator_node = 0;
                continue;
            };
            let block = &mut body.blocks[b];
            let statements = std::mem::take(&mut block.statements);
            let spans = std::mem::take(&mut block.spans);
            let nodes = std::mem::take(&mut block.nodes);
            let (tspan, tnode, cleanup) =
                (block.terminator_span, block.terminator_node, block.cleanup);
            let mut out = Emit {
                body,
                cur: b,
                cleanup,
                node: tnode,
                span: tspan,
            };
            for (k, s) in statements.into_iter().enumerate() {
                out.span = spans.get(k).copied().unwrap_or(tspan);
                out.node = nodes.get(k).copied().unwrap_or(tnode);
                for id in self.moves(|f| s.each_operand(f)) {
                    out.extend(self.set(id, false, &mut st));
                }
                match s {
                    Statement::Assign(place, r) => {
                        let r = match r {
                            Rvalue::Holds(p) => Rvalue::Use(self.held(&p, &st)),
                            r => r,
                        };
                        let filled = self.filled(&place);
                        out.push(Statement::Assign(place, r));
                        for id in filled {
                            out.extend(self.set(id, true, &mut st));
                        }
                    }
                    s => out.push(s),
                }
            }
            out.span = tspan;
            out.node = tnode;
            let terminator = out.body.blocks[b].terminator.clone();
            for id in self.moves(|f| terminator.each_operand(f)) {
                out.extend(self.set(id, false, &mut st));
            }
            match terminator {
                Terminator::Call {
                    dest,
                    target,
                    on_error,
                    ..
                } => {
                    let mut edge = |pass: &Self, out: &mut Emit<'_>, place: &Place, to: BlockId| {
                        let set: Vec<Local> = pass
                            .filled(place)
                            .into_iter()
                            .filter(|&id| st[id] != Holds::Yes && pass.kept(id))
                            .map(|id| pass.flag(id))
                            .collect();
                        if set.is_empty() {
                            return to;
                        }
                        if preds[to.index()] == 1 {
                            prepend.entry(to.index()).or_default().extend(set);
                            return to;
                        }
                        let outer = out.cur;
                        let on_edge = out.block();
                        out.cur = on_edge.index();
                        for flag in set {
                            out.push(assign_flag(flag, true));
                        }
                        out.end(Terminator::Goto(to));
                        out.cur = outer;
                        on_edge
                    };
                    let ok = edge(self, &mut out, &dest, target);
                    let failed = on_error.as_ref().map(|(p, e)| edge(self, &mut out, p, *e));
                    if let Terminator::Call {
                        target, on_error, ..
                    } = &mut out.body.blocks[b].terminator
                    {
                        *target = ok;
                        if let (Some((_, e)), Some(failed)) = (on_error, failed) {
                            *e = failed;
                        }
                    }
                }
                Terminator::Drop {
                    place,
                    target,
                    glue_only,
                } => {
                    let plan = self.plan(out.body, &place, glue_only, &st);
                    let after = self.after_drop.get(&b).copied();
                    self.emit(plan, target, &mut out, after);
                }
                _ => {}
            }
        }
        for (b, flags) in prepend {
            let block = &mut body.blocks[b];
            let span = block
                .spans
                .first()
                .copied()
                .unwrap_or(block.terminator_span);
            let node = block
                .nodes
                .first()
                .copied()
                .unwrap_or(block.terminator_node);
            for (i, flag) in flags.into_iter().enumerate() {
                block.statements.insert(i, assign_flag(flag, true));
                block.spans.insert(i, span);
                block.nodes.insert(i, node);
            }
        }
        origins.resize(body.blocks.len() - made, made.saturating_sub(1));
        self.set_on_entry(body, preds.first().is_some_and(|&p| p > 1));
        origins.resize(body.blocks.len() - made, 0);
        unread(body, first);
        lay_out(body, &origins);
    }

    /// Each flag set to what its place holds on entry, before anything else runs: in the entry
    /// block, or, if an edge comes back to that, in a block before it.
    fn set_on_entry(&self, body: &mut Body, looped: bool) {
        let at_entry = self.at_entry(body);
        let flags = self.flags.as_ref().expect("the flags");
        let inits: Vec<Statement> = flags
            .iter()
            .enumerate()
            .filter_map(|(id, f)| f.map(|l| assign_flag(l, at_entry[id] == Holds::Yes)))
            .collect();
        if inits.is_empty() || body.blocks.is_empty() {
            return;
        }
        if looped {
            let moved = BlockId(body.blocks.len() as u32);
            let block = body.blocks[0].clone();
            body.blocks.push(block);
            for block in &mut body.blocks {
                for s in block.terminator.successors_mut() {
                    if *s == BlockId(0) {
                        *s = moved;
                    }
                }
            }
            let entry = &mut body.blocks[0];
            entry.statements.clear();
            entry.spans.clear();
            entry.nodes.clear();
            entry.terminator = Terminator::Goto(moved);
        }
        let block = &mut body.blocks[0];
        let span = block
            .spans
            .first()
            .copied()
            .unwrap_or(block.terminator_span);
        let node = block
            .nodes
            .first()
            .copied()
            .unwrap_or(block.terminator_node);
        let n = inits.len();
        block.statements.splice(0..0, inits);
        block.spans.splice(0..0, std::iter::repeat_n(span, n));
        block.nodes.splice(0..0, std::iter::repeat_n(node, n));
    }

    /// What `Holds(p)` is, where the tracked places hold `st`: the flag, or the constant.
    fn held(&self, p: &Place, st: &State) -> Operand {
        match self.holder(p).map(|id| (id, st[id])) {
            Some((id, Holds::Maybe)) => Operand::Copy(Place::local(self.flag(id))),
            Some((_, Holds::No)) => Operand::Const(Const::Bool(false)),
            Some((_, Holds::Yes)) | None => Operand::Const(Const::Bool(true)),
        }
    }

    /// Writes `plan` from the block `out` is filling, which then goes on to `next`. A drop in
    /// it unwinds from scope node `after`, if one is given.
    fn emit(&self, plan: Plan, next: BlockId, out: &mut Emit<'_>, after: Option<u32>) {
        match plan {
            Plan::Nothing => out.end(Terminator::Goto(next)),
            Plan::Clear(ids) => {
                for id in ids {
                    out.push(assign_flag(self.flag(id), false));
                }
                out.end(Terminator::Goto(next));
            }
            Plan::Drop(place, glue_only) => {
                out.end(Terminator::Drop {
                    place,
                    target: next,
                    glue_only,
                });
                if let Some(node) = after {
                    out.body.blocks[out.cur].terminator_node = node;
                }
            }
            Plan::If(id, then) => {
                let yes = out.block();
                out.end(Terminator::SwitchBool {
                    cond: Operand::Copy(Place::local(self.flag(id))),
                    then: yes,
                    else_: next,
                });
                out.cur = yes.index();
                self.emit(*then, next, out, after);
            }
            Plan::Seq(steps) => {
                let last = steps.len() - 1;
                for (i, step) in steps.into_iter().enumerate() {
                    match step {
                        Plan::Clear(ids) if i < last => {
                            for id in ids {
                                out.push(assign_flag(self.flag(id), false));
                            }
                        }
                        step if i < last => {
                            let then = out.block();
                            self.emit(step, then, out, after);
                            out.cur = then.index();
                        }
                        step => self.emit(step, next, out, after),
                    }
                }
            }
            Plan::Variants(place, arms, rest) => {
                let d = out.temp(Ty::Int);
                out.push(Statement::Assign(
                    Place::local(d),
                    Rvalue::Discriminant(place),
                ));
                for (v, plan) in arms {
                    let is = out.temp(Ty::Bool);
                    out.push(Statement::Assign(
                        Place::local(is),
                        Rvalue::Binary(
                            BinOp::Eq,
                            Operand::Copy(Place::local(d)),
                            Operand::Const(Const::Int(i64::from(v))),
                        ),
                    ));
                    let no = out.block();
                    let cond = Operand::Copy(Place::local(is));
                    if matches!(plan, Plan::Nothing) {
                        out.end(Terminator::SwitchBool {
                            cond,
                            then: next,
                            else_: no,
                        });
                    } else {
                        let yes = out.block();
                        out.end(Terminator::SwitchBool {
                            cond,
                            then: yes,
                            else_: no,
                        });
                        out.cur = yes.index();
                        self.emit(plan, next, out, after);
                    }
                    out.cur = no.index();
                }
                self.emit(*rest, next, out, after);
            }
            Plan::Members(place, arms, rest) => {
                for (adt, plan) in arms {
                    let is = out.temp(Ty::Bool);
                    out.push(Statement::Assign(
                        Place::local(is),
                        Rvalue::ErrorIs(place.clone(), adt),
                    ));
                    let no = out.block();
                    let cond = Operand::Copy(Place::local(is));
                    if matches!(plan, Plan::Nothing) {
                        out.end(Terminator::SwitchBool {
                            cond,
                            then: next,
                            else_: no,
                        });
                    } else {
                        let yes = out.block();
                        out.end(Terminator::SwitchBool {
                            cond,
                            then: yes,
                            else_: no,
                        });
                        out.cur = yes.index();
                        self.emit(plan, next, out, after);
                    }
                    out.cur = no.index();
                }
                self.emit(*rest, next, out, after);
            }
        }
    }
}

/// Takes out each assignment of a flag that nothing reads before the flag is next assigned: a
/// flag cleared for a place no later drop asks about. (Cleanup code that only clears flags is
/// then cleanup code that does nothing, which a runner need not enter.) The flags are the
/// locals from `first` that [`Body::flags`] lists.
fn unread(body: &mut Body, first: usize) {
    let n = body.flags.len();
    if n == 0 {
        return;
    }
    let mut index = vec![usize::MAX; body.locals.len() - first];
    for (i, (l, _)) in body.flags.iter().enumerate() {
        index[l.index() - first] = i;
    }
    let flag = |l: Local| {
        l.index()
            .checked_sub(first)
            .and_then(|i| index.get(i).copied())
            .filter(|&i| i != usize::MAX)
    };
    let read = |o: &Operand, live: &mut Vec<bool>| {
        if let Operand::Copy(p) | Operand::Move(p) = o
            && let Some(i) = flag(p.local)
        {
            live[i] = true;
        }
    };
    let assigned = |s: &Statement| match s {
        Statement::Assign(p, Rvalue::Use(Operand::Const(Const::Bool(_)))) => flag(p.local),
        _ => None,
    };
    // Which flags are read after each point of `b`, from its end back, given which are on
    // entry to each block; `at` is told of each of its assignments of a flag that is not.
    let walk = |body: &Body, b: usize, live_in: &[Vec<bool>], at: &mut dyn FnMut(usize)| {
        let block = &body.blocks[b];
        let mut live = vec![false; n];
        let join = |live: &mut Vec<bool>, from: usize| {
            for (l, f) in live.iter_mut().zip(&live_in[from]) {
                *l |= *f;
            }
        };
        for s in block.terminator.successors() {
            join(&mut live, s.index());
        }
        // Unwinding may begin at the terminator, and at each statement.
        let unwinds = |node: u32| body.cleanups.get(node as usize).map(|c| c.index());
        if let Some(c) = unwinds(block.terminator_node) {
            join(&mut live, c);
        }
        block.terminator.each_operand(&mut |o| read(o, &mut live));
        for (k, s) in block.statements.iter().enumerate().rev() {
            if let Some(i) = assigned(s) {
                if !live[i] {
                    at(k);
                }
                live[i] = false;
                continue;
            }
            let node = block.nodes.get(k).copied().unwrap_or(block.terminator_node);
            if let Some(c) = unwinds(node) {
                join(&mut live, c);
            }
            s.each_operand(&mut |o| read(o, &mut live));
        }
        live
    };
    let mut live_in = vec![vec![false; n]; body.blocks.len()];
    loop {
        let mut changed = false;
        for b in (0..body.blocks.len()).rev() {
            let live = walk(body, b, &live_in, &mut |_| {});
            if live != live_in[b] {
                live_in[b] = live;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    for b in 0..body.blocks.len() {
        let mut dead = Vec::new();
        walk(body, b, &live_in, &mut |k| dead.push(k));
        // Last first.
        let block = &mut body.blocks[b];
        for k in dead {
            block.statements.remove(k);
            if k < block.spans.len() {
                block.spans.remove(k);
            }
            if k < block.nodes.len() {
                block.nodes.remove(k);
            }
        }
    }
}

/// Puts each block made (the last `origins.len()`, each for the block `origins` names) after
/// the block it was made for, in the order made: a body's blocks stay in the order control
/// passes through them, so a jump to an earlier block is still a loop's.
pub(crate) fn lay_out(body: &mut Body, origins: &[usize]) {
    if origins.is_empty() {
        return;
    }
    let made = body.blocks.len() - origins.len();
    let mut after: Vec<Vec<usize>> = vec![Vec::new(); made];
    for (i, &origin) in origins.iter().enumerate() {
        after[origin].push(made + i);
    }
    let order: Vec<usize> = (0..made)
        .flat_map(|b| std::iter::once(b).chain(after[b].iter().copied()))
        .collect();
    let mut now = vec![BlockId(0); body.blocks.len()];
    for (to, &from) in order.iter().enumerate() {
        now[from] = BlockId(to as u32);
    }
    let mut blocks: Vec<Option<BasicBlock>> = std::mem::take(&mut body.blocks)
        .into_iter()
        .map(Some)
        .collect();
    body.blocks = order
        .iter()
        .map(|&from| blocks[from].take().expect("each once"))
        .collect();
    for block in &mut body.blocks {
        for s in block.terminator.successors_mut() {
            *s = now[s.index()];
        }
    }
    for c in &mut body.cleanups {
        *c = now[c.index()];
    }
}

/// `flag = to`.
fn assign_flag(flag: Local, to: bool) -> Statement {
    Statement::Assign(
        Place::local(flag),
        Rvalue::Use(Operand::Const(Const::Bool(to))),
    )
}

/// The block being written, and where the code written comes from: its source, its scope node
/// and whether it is cleanup code are those of the block elaborated.
struct Emit<'b> {
    body: &'b mut Body,
    cur: usize,
    cleanup: bool,
    node: u32,
    span: TextRange,
}

impl Emit<'_> {
    /// A new block, to fill.
    fn block(&mut self) -> BlockId {
        self.body.blocks.push(BasicBlock {
            statements: Vec::new(),
            spans: Vec::new(),
            terminator: Terminator::Unreachable,
            terminator_span: self.span,
            nodes: Vec::new(),
            terminator_node: self.node,
            cleanup: self.cleanup,
        });
        BlockId(self.body.blocks.len() as u32 - 1)
    }

    fn push(&mut self, s: Statement) {
        let block = &mut self.body.blocks[self.cur];
        block.statements.push(s);
        block.spans.push(self.span);
        block.nodes.push(self.node);
    }

    fn extend(&mut self, s: Option<Statement>) {
        if let Some(s) = s {
            self.push(s);
        }
    }

    fn end(&mut self, t: Terminator) {
        self.body.blocks[self.cur].terminator = t;
    }

    fn temp(&mut self, ty: Ty) -> Local {
        self.body.locals.push(LocalDecl::temp(ty));
        Local(self.body.locals.len() as u32 - 1)
    }
}
