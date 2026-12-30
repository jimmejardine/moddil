//! What the validator checks of a body whose drops are elaborated ([`crate::elaborate`]): that
//! nothing is left for a runner to decide. It does not ask how the body was made: it follows
//! the body itself.
//!
//! - **The flags** ([`Rule::DropFlag`]): no `Holds` is left; each drop flag is a `bool` local
//!   after the arguments, for a path of fields and variants into a local, and what is assigned
//!   to it is a `bool` constant.
//! - **The drops** ([`Rule::DropInit`]): a `Drop` of a place, not reached through a borrow,
//!   runs only where the place holds a value on every path there. Each place is followed
//!   together with the flag that speaks for it (its own, or that of the nearest place it is
//!   inside that has one): a place and a flag can be set or not in four ways, and a state is
//!   the set of those the paths to a point leave. A branch on the flag keeps, on each side,
//!   the ways that agree with it, so a drop behind a flag is checked for the flag having
//!   been set and cleared with the place.
//!
//! What is followed is each local a drop names, and each part of one that has a flag, is moved
//! out of or is dropped. A place holds a value once it is assigned (a call's result or error
//! too, and its parts with it), and none once it is moved out of or dropped; what a part holds
//! counts only while what it is inside holds a value. So a part an assignment to a field drops
//! holds nothing until the assignment fills it. A drop of a place needs the place, what it is
//! inside, and its fields to hold theirs; a part of another variant of an enum, or of an error
//! set's member, is not asked, the body having tested which it holds. Unwinding may begin at
//! any statement but a flag's assignment or a value's being stored, and at any terminator: from a
//! `Drop` itself, with its place emptied, a part as a local, since its destructor took it
//! (`own.drop.trap.1`). An array a pattern took apart (`own.move.array.1`), a local of the
//! pattern's own, holds no value once an element is moved out of it, so nothing may drop it.

use std::collections::HashMap;

use moddil_sema::Ty;

use super::Rule;
use crate::{
    BlockId, Body, Const, Local, Operand, Place, Projection, Rvalue, Statement, Terminator,
};

/// A place holding a value, its flag set.
const HELD_SET: u8 = 1;
/// A place holding a value, its flag clear (or without a flag).
const HELD_CLEAR: u8 = 2;
/// A place holding none, its flag set.
const GONE_SET: u8 = 4;
/// A place holding none, its flag clear (or without a flag).
const GONE_CLEAR: u8 = 8;
const HELD: u8 = HELD_SET | HELD_CLEAR;
const GONE: u8 = GONE_SET | GONE_CLEAR;
const SET: u8 = HELD_SET | GONE_SET;
const CLEAR: u8 = HELD_CLEAR | GONE_CLEAR;

/// The ways each tracked place and its flag can be, at a point.
type State = Vec<u8>;

/// A violation: its rule, block, statement and what is wrong.
pub(super) type Found = (Rule, BlockId, Option<usize>, String);

/// Checks the flags and the drops of `body`.
pub(super) fn check(body: &Body) -> Vec<Found> {
    let mut found = Vec::new();
    flags(body, &mut found);
    if found.is_empty() {
        Drops::new(body).check(&mut found);
    }
    found
}

/// The path of fields and variants `p` starts with: all of it, or what comes before its first
/// element or borrow.
fn path_of(p: &Place) -> Place {
    let n = p
        .projection
        .iter()
        .position(|x| !matches!(x, Projection::Field(_) | Projection::Downcast(_)))
        .unwrap_or(p.projection.len());
    Place {
        local: p.local,
        projection: p.projection[..n].to_vec(),
    }
}

fn flags(body: &Body, found: &mut Vec<Found>) {
    let entry = BlockId(0);
    let mut seen: HashMap<Local, &Place> = HashMap::new();
    for (l, place) in &body.flags {
        let ok = body.locals.get(l.index()).is_some_and(|d| d.ty == Ty::Bool)
            && l.index() > body.arg_count
            && path_of(place) == *place
            && place.local.index() < body.locals.len()
            && seen.insert(*l, place).is_none();
        if !ok {
            found.push((
                Rule::DropFlag,
                entry,
                None,
                format!("{l:?} is not a drop flag of its own for {place:?}"),
            ));
        }
    }
    for (b, block) in body.blocks.iter().enumerate() {
        for (k, s) in block.statements.iter().enumerate() {
            let Statement::Assign(place, r) = s else {
                continue;
            };
            let at = (BlockId(b as u32), Some(k));
            if matches!(r, Rvalue::Holds(_)) {
                found.push((Rule::DropFlag, at.0, at.1, "a `Holds` is left".to_string()));
            }
            if seen.contains_key(&place.local)
                && !(place.projection.is_empty()
                    && matches!(r, Rvalue::Use(Operand::Const(Const::Bool(_)))))
            {
                found.push((
                    Rule::DropFlag,
                    at.0,
                    at.1,
                    format!("drop flag {:?} is assigned `{r}`", place.local),
                ));
            }
        }
    }
}

struct Drops<'a> {
    body: &'a Body,
    /// The tracked places: each local a drop names or a flag is for, its flagged parts, and
    /// the parts moved out of.
    places: Vec<Place>,
    of_local: HashMap<Local, Vec<usize>>,
    /// The tracked place each flag local is for.
    flag_of: HashMap<Local, usize>,
    /// For each tracked place, the tracked place whose flag speaks for it: its own, or that of
    /// the nearest place it is inside that has one.
    by: Vec<Option<usize>>,
}

impl<'a> Drops<'a> {
    fn new(body: &'a Body) -> Self {
        let mut d = Drops {
            body,
            places: Vec::new(),
            of_local: HashMap::new(),
            flag_of: HashMap::new(),
            by: Vec::new(),
        };
        // The locals to follow.
        let mut locals: Vec<Local> = body.flags.iter().map(|(_, p)| p.local).collect();
        for block in &body.blocks {
            if let Terminator::Drop { place, .. } = &block.terminator
                && path_of(place) == *place
            {
                locals.push(place.local);
            }
        }
        locals.retain(|l| l.index() < body.locals.len());
        for l in locals {
            d.add(Place::local(l));
        }
        for (flag, place) in &body.flags {
            let id = d.add(place.clone());
            d.flag_of.insert(*flag, id);
        }
        let mut moved = Vec::new();
        let mut note = |o: &Operand| {
            if let Operand::Move(p) = o
                && path_of(p) == *p
            {
                moved.push(p.clone());
            }
        };
        for block in &body.blocks {
            block
                .statements
                .iter()
                .for_each(|s| s.each_operand(&mut note));
            block.terminator.each_operand(&mut note);
        }
        // And each part that is dropped: it holds nothing until it is assigned again.
        for block in &body.blocks {
            if let Terminator::Drop { place, .. } = &block.terminator
                && path_of(place) == *place
                && !place.projection.is_empty()
            {
                moved.push(place.clone());
            }
        }
        for p in moved {
            if d.of_local.contains_key(&p.local) {
                d.add(p);
            }
        }
        let flagged: Vec<usize> = d.flag_of.values().copied().collect();
        d.by = (d.places.iter())
            .map(|p| {
                (flagged.iter().copied())
                    .filter(|&f| p.projection.starts_with(&d.places[f].projection))
                    .filter(|&f| d.places[f].local == p.local)
                    .max_by_key(|&f| d.places[f].projection.len())
            })
            .collect();
        d
    }

    /// The tracked place `place` is, added if it is not one yet.
    fn add(&mut self, place: Place) -> usize {
        if let Some(id) = self.exact(&place) {
            return id;
        }
        let id = self.places.len();
        self.of_local.entry(place.local).or_default().push(id);
        self.places.push(place);
        id
    }

    fn exact(&self, place: &Place) -> Option<usize> {
        self.of_local
            .get(&place.local)?
            .iter()
            .copied()
            .find(|&id| self.places[id] == *place)
    }

    /// The tracked places that are `place` or inside it.
    fn within(&self, place: &Place) -> Vec<usize> {
        let Some(ids) = self.of_local.get(&place.local) else {
            return Vec::new();
        };
        ids.iter()
            .copied()
            .filter(|&id| self.places[id].projection.starts_with(&place.projection))
            .collect()
    }

    /// The tracked places `place` is or is inside.
    fn around(&self, place: &Place) -> Vec<usize> {
        let Some(ids) = self.of_local.get(&place.local) else {
            return Vec::new();
        };
        ids.iter()
            .copied()
            .filter(|&id| place.projection.starts_with(&self.places[id].projection))
            .collect()
    }

    fn at_entry(&self) -> State {
        self.places
            .iter()
            .zip(&self.by)
            .map(|(p, by)| {
                let flagged = by.is_some();
                let arg = (1..=self.body.arg_count).contains(&p.local.index());
                let held = !p.projection.is_empty() || arg;
                match (held, flagged) {
                    // A flag is anything until the body sets it.
                    (true, true) => HELD,
                    (false, true) => GONE,
                    (true, false) => HELD_CLEAR,
                    (false, false) => GONE_CLEAR,
                }
            })
            .collect()
    }

    /// The place holds a value: each way, with its flag as it was.
    fn fill(st: &mut State, id: usize) {
        let s = st[id];
        st[id] = s & HELD;
        if s & GONE_SET != 0 {
            st[id] |= HELD_SET;
        }
        if s & GONE_CLEAR != 0 {
            st[id] |= HELD_CLEAR;
        }
    }

    /// The place holds none.
    fn empty(st: &mut State, id: usize) {
        let s = st[id];
        st[id] = s & GONE;
        if s & HELD_SET != 0 {
            st[id] |= GONE_SET;
        }
        if s & HELD_CLEAR != 0 {
            st[id] |= GONE_CLEAR;
        }
    }

    /// The flag of tracked place `flag` is `to`: for each place it speaks for.
    fn flag(&self, st: &mut State, flag: usize, to: bool) {
        for (id, by) in self.by.iter().enumerate() {
            if *by == Some(flag) {
                Self::flagged(st, id, to);
            }
        }
    }

    /// The flag that speaks for the place is `to`.
    fn flagged(st: &mut State, id: usize, to: bool) {
        let s = st[id];
        let (held, gone) = if to {
            (HELD_SET, GONE_SET)
        } else {
            (HELD_CLEAR, GONE_CLEAR)
        };
        st[id] = 0;
        if s & HELD != 0 {
            st[id] |= held;
        }
        if s & GONE != 0 {
            st[id] |= gone;
        }
    }

    fn moves(&self, st: &mut State, each: impl FnOnce(&mut dyn FnMut(&Operand))) {
        each(&mut |o| {
            let Operand::Move(p) = o else {
                return;
            };
            if let Some(id) = self.exact(p) {
                Self::empty(st, id);
            }
            // An element moved out of an array a pattern took apart, which is a local of the
            // pattern's own: the array holds no value to drop from then on
            // (`own.move.array.1`). (A move out of a named array's element is an error the
            // borrow check reports, E0312, on a body built all the same.)
            let array = path_of(p);
            let taken_apart = array.projection.is_empty()
                && (self.body.locals.get(array.local.index())).is_some_and(|l| l.name.is_none());
            if taken_apart
                && matches!(
                    p.projection.get(array.projection.len()),
                    Some(Projection::Index(_))
                )
            {
                for id in self.within(&array) {
                    Self::empty(st, id);
                }
            }
        });
    }

    fn assigned(&self, st: &mut State, place: &Place) {
        if path_of(place) != *place {
            return;
        }
        for id in self.within(place) {
            Self::fill(st, id);
        }
    }

    /// The flag assigned by `s`, if it is the assignment of one.
    fn flag_set(&self, s: &Statement) -> Option<(usize, bool)> {
        match s {
            Statement::Assign(p, Rvalue::Use(Operand::Const(Const::Bool(to)))) => {
                self.flag_of.get(&p.local).map(|&id| (id, *to))
            }
            _ => None,
        }
    }

    fn check(&self, found: &mut Vec<Found>) {
        let body = self.body;
        if body.blocks.is_empty() || self.places.is_empty() {
            return;
        }
        let mut entry: Vec<Option<State>> = vec![None; body.blocks.len()];
        entry[0] = Some(self.at_entry());
        let mut work = vec![0];
        let join =
            |entry: &mut Vec<Option<State>>, work: &mut Vec<usize>, to: usize, st: &State| {
                // A way no place can be: no path comes here.
                if st.contains(&0) {
                    return;
                }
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
                            if *o | *n != *o {
                                *o |= *n;
                                changed = true;
                            }
                        }
                        if changed {
                            work.push(to);
                        }
                    }
                }
            };
        let cleanup = |node: u32| body.cleanups.get(node as usize).map(|c| c.index());
        while let Some(b) = work.pop() {
            let block = &body.blocks[b];
            let mut st = entry[b].clone().expect("reached");
            for (k, s) in block.statements.iter().enumerate() {
                if let Some((id, to)) = self.flag_set(s) {
                    self.flag(&mut st, id, to);
                    continue;
                }
                self.moves(&mut st, |f| s.each_operand(f));
                let node = block.nodes.get(k).copied().unwrap_or(block.terminator_node);
                // A value moved, copied or written into a place does not unwind: what was
                // dropped to make room for it is not seen empty by the cleanup.
                let stores = matches!(s, Statement::Assign(_, Rvalue::Use(_)));
                if !stores && let Some(c) = cleanup(node) {
                    join(&mut entry, &mut work, c, &st);
                }
                if let Statement::Assign(place, _) = s
                    && !place.is_indirect()
                {
                    self.assigned(&mut st, place);
                }
            }
            self.moves(&mut st, |f| block.terminator.each_operand(f));
            // A drop that unwinds leaves its place holding nothing.
            let dropped = match &block.terminator {
                Terminator::Drop { place, .. } => self.exact(place),
                _ => None,
            };
            if let Some(id) = dropped {
                Self::empty(&mut st, id);
            }
            if let Some(c) = cleanup(block.terminator_node) {
                join(&mut entry, &mut work, c, &st);
            }
            if let Some(id) = dropped {
                Self::empty(&mut st, id);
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
                        if !p.is_indirect() {
                            self.assigned(&mut failed, p);
                        }
                        join(&mut entry, &mut work, e.index(), &failed);
                    }
                    if !dest.is_indirect() {
                        self.assigned(&mut st, dest);
                    }
                    join(&mut entry, &mut work, target.index(), &st);
                }
                Terminator::SwitchBool {
                    cond: Operand::Copy(c),
                    then,
                    else_,
                } if c.projection.is_empty() && self.flag_of.contains_key(&c.local) => {
                    let id = self.flag_of[&c.local];
                    let mut yes = st.clone();
                    let governed = (self.by.iter().enumerate()).filter(|(_, by)| **by == Some(id));
                    for (at, _) in governed {
                        yes[at] &= SET;
                        st[at] &= CLEAR;
                    }
                    join(&mut entry, &mut work, then.index(), &yes);
                    join(&mut entry, &mut work, else_.index(), &st);
                }
                t => {
                    for s in t.successors() {
                        join(&mut entry, &mut work, s.index(), &st);
                    }
                }
            }
        }
        // Each drop, where the places are as its block leaves them.
        for (b, block) in body.blocks.iter().enumerate() {
            let Terminator::Drop { place, .. } = &block.terminator else {
                continue;
            };
            if place.is_indirect() || path_of(place) != *place {
                continue;
            }
            let Some(mut st) = entry[b].clone() else {
                continue;
            };
            for s in &block.statements {
                if let Some((id, to)) = self.flag_set(s) {
                    self.flag(&mut st, id, to);
                    continue;
                }
                self.moves(&mut st, |f| s.each_operand(f));
                if let Statement::Assign(p, _) = s
                    && !p.is_indirect()
                {
                    self.assigned(&mut st, p);
                }
            }
            // The place and what it is inside; and its own fields, as far as no variant is
            // chosen.
            let fields = self.within(place).into_iter().filter(|&id| {
                self.places[id].projection[place.projection.len()..]
                    .iter()
                    .all(|x| matches!(x, Projection::Field(_)))
            });
            let asked: Vec<usize> = self.around(place).into_iter().chain(fields).collect();
            if let Some(&id) = asked.iter().find(|&&id| st[id] & GONE != 0) {
                found.push((
                    Rule::DropInit,
                    BlockId(b as u32),
                    None,
                    format!(
                        "{place:?} is dropped where {:?} may hold no value",
                        self.places[id]
                    ),
                ));
            }
        }
    }
}
