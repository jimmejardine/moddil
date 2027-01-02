//! Which locals are used later than a point of a body.

use moddil_cast::Fit;
use std::collections::HashSet;

use moddil_sema::{ItemTree, Ty};

use super::loans::Point;
use super::unwind::Unwinds;
use moddil_mir::{Body, Local, Operand, Rvalue, Statement, Terminator};

/// Which locals of a body are used later, at each of its points.
pub(super) struct Live {
    /// The locals live on exit from each point.
    after: Vec<Vec<HashSet<Local>>>,
    /// The locals named on some path from each block's entry before being defined again: a
    /// drop names its local, whatever it reads.
    named: Vec<Locals>,
    /// In a body that may hold an allocator's memory: as `after`, where the drop of a local
    /// that owns memory uses it (`alloc.view.1`).
    freed: Option<Vec<Vec<HashSet<Local>>>>,
    /// Where unwinding runs cleanup code that uses what is live there.
    unwinds: Unwinds,
}

impl Live {
    /// Those of `body`, where the bounds in scope say the types `owned` hold no borrow.
    /// `lends` says an allocator's loan may be in it: what the allocator gave is given back
    /// where the value that holds it is dropped, a use of the allocator whatever the drop
    /// reads.
    pub(super) fn of_body(body: &Body, items: &ItemTree, owned: &[Ty], lends: bool) -> Live {
        // A local whose drop reads no borrow it holds does not use them where it is dropped.
        let quiet: HashSet<Local> = (body.locals.iter().enumerate())
            .filter(|(_, l)| !items.drop_reads(&l.ty, owned))
            .map(|(i, _)| Local(i.fit::<u32>()))
            .collect();
        let keeps = lends.then(|| -> HashSet<Local> {
            (quiet.iter().copied())
                .filter(|l| !items.owns_heap(&body.locals[l.index()].ty))
                .collect()
        });
        let unwinds = Unwinds::of_body(body, keeps.as_ref().unwrap_or(&quiet));
        Live {
            after: liveness(body, &quiet, &unwinds),
            named: live_at_entry(body, &HashSet::new(), &unwinds),
            freed: keeps.map(|quiet| liveness(body, &quiet, &unwinds)),
            unwinds,
        }
    }

    /// Where unwinding runs cleanup code the check follows.
    pub(super) fn unwinds(&self) -> &Unwinds {
        &self.unwinds
    }

    /// The locals used later than `at`.
    pub(super) fn after(&self, at: Point) -> &HashSet<Local> {
        &self.after[at.0][at.1]
    }

    /// The locals used later than `at`, or whose memory is given back later; `None` where the
    /// body holds no allocator's memory.
    pub(super) fn freed_after(&self, at: Point) -> Option<&HashSet<Local>> {
        self.freed.as_ref().map(|f| &f[at.0][at.1])
    }

    /// The locals named from `block`'s entry on.
    pub(super) fn named_from(&self, block: usize) -> &Locals {
        &self.named[block]
    }
}

pub(super) fn operand_local(o: &Operand) -> Option<Local> {
    match o {
        Operand::Copy(p) | Operand::Move(p) => Some(p.local),
        Operand::Const(_) => None,
    }
}

/// The locals each statement and terminator uses, and the local it defines wholly.
fn uses_defs(stmt: Option<&Statement>, term: Option<&Terminator>) -> (Vec<Local>, Option<Local>) {
    let mut uses = Vec::new();
    let op = |o: &Operand, uses: &mut Vec<Local>| {
        if let Some(l) = operand_local(o) {
            uses.push(l);
        }
    };
    let mut def = None;
    if let Some(s) = stmt {
        match s {
            Statement::Assign(dest, r) => {
                match r {
                    Rvalue::Use(a)
                    | Rvalue::Unsize(a, _)
                    | Rvalue::Widen(a, _)
                    | Rvalue::Unary(_, a)
                    | Rvalue::NegOverflows(a)
                    | Rvalue::Repeat(a, _) => {
                        op(a, &mut uses);
                    }
                    Rvalue::ConstArg(_)
                    | Rvalue::StaticRef(_)
                    | Rvalue::StaticBlock(_)
                    | Rvalue::FnPtr(_) => {}
                    Rvalue::InBounds(a, p) => {
                        op(a, &mut uses);
                        uses.push(p.local);
                    }
                    Rvalue::Len(p) | Rvalue::Holds(p) => uses.push(p.local),
                    Rvalue::SpanOk(a, b, p) => {
                        op(a, &mut uses);
                        op(b, &mut uses);
                        uses.push(p.local);
                    }
                    Rvalue::Binary(_, a, b) | Rvalue::Overflows(_, a, b) => {
                        op(a, &mut uses);
                        op(b, &mut uses);
                    }
                    Rvalue::Aggregate(_, ops) => ops.iter().for_each(|o| op(o, &mut uses)),
                    Rvalue::Discriminant(p) | Rvalue::ErrorIs(p, _) | Rvalue::Ref(_, p) => {
                        uses.push(p.local);
                    }
                }
                if dest.projection.is_empty() {
                    def = Some(dest.local);
                } else {
                    // Writing through a borrow, or into part of a local, uses the local.
                    uses.push(dest.local);
                }
            }
            Statement::Assert { cond, .. }
            | Statement::Assume { cond, .. }
            | Statement::Suppressed(cond) => op(cond, &mut uses),
            Statement::Observe { value, .. } => op(value, &mut uses),
            Statement::AllocTaint { from, .. } => uses.push(*from),
            Statement::Read(p) => uses.push(p.local),
            Statement::StorageDead(l) => def = Some(*l),
            Statement::Destructure(_) | Statement::Trace { note: None, .. } => {}
            Statement::Trace { note: Some(n), .. } => op(n, &mut uses),
        }
    }
    if let Some(t) = term {
        match t {
            Terminator::SwitchBool { cond, .. } => op(cond, &mut uses),
            Terminator::Call { args, dest, .. } => {
                args.iter().for_each(|a| op(a, &mut uses));
                if dest.projection.is_empty() {
                    def = Some(dest.local);
                } else {
                    uses.push(dest.local);
                }
            }
            // What it may write stays live across it: only the chosen arm's places are
            // written.
            Terminator::Select { arms, chosen, .. } => {
                for arm in arms {
                    op(&arm.handle, &mut uses);
                    let written = [&arm.result, &arm.error, &arm.failed];
                    uses.extend(written.into_iter().chain(&arm.send).map(|p| p.local));
                }
                if chosen.projection.is_empty() {
                    def = Some(chosen.local);
                } else {
                    uses.push(chosen.local);
                }
            }
            Terminator::Return => uses.push(Local::RETURN),
            Terminator::Drop { place, .. } => uses.push(place.local),
            Terminator::Fail(e) => op(e, &mut uses),
            Terminator::Escape { slot, value } => {
                op(value, &mut uses);
                uses.push(slot.local);
            }
            Terminator::Goto(_)
            | Terminator::Resume
            | Terminator::Unreachable
            | Terminator::Trap(..) => {}
        }
    }
    (uses, def)
}

/// What a statement or a terminator uses and defines, the drop of a local in `quiet` being no
/// use of it.
fn uses_defs_but(
    quiet: &HashSet<Local>,
    stmt: Option<&Statement>,
    term: Option<&Terminator>,
) -> (Vec<Local>, Option<Local>) {
    let (mut uses, def) = uses_defs(stmt, term);
    if let Some(Terminator::Drop { place, .. }) = term
        && place.projection.is_empty()
        && quiet.contains(&place.local)
    {
        uses.clear();
    }
    (uses, def)
}

/// The locals live on entry to each block: used on some path from there before being defined
/// again. The drop of a local in `quiet` is no use of it.
fn live_at_entry(body: &Body, quiet: &HashSet<Local>, unwinds: &Unwinds) -> Vec<Locals> {
    let n = body.blocks.len();
    let succs: Vec<Vec<moddil_mir::BlockId>> = (body.blocks.iter())
        .map(|b| b.terminator.successors())
        .collect();
    let next = |b: usize, k: usize| match succs[b].get(k) {
        Some(s) => Some(s.index()),
        None => unwinds.of(b).get(k - succs[b].len()).map(|&(_, c)| c),
    };
    // The blocks, each after those it goes on at where no loop stands in the way: what is
    // live comes back from a body's end, and a body's blocks are a long line, so a pass in
    // this order is the only one a body with no loop needs.
    let mut order = Vec::with_capacity(n);
    let mut seen = vec![false; n];
    for root in 0..n {
        if std::mem::replace(&mut seen[root], true) {
            continue;
        }
        let mut stack = vec![(root, 0)];
        while let Some((b, k)) = stack.pop() {
            match next(b, k) {
                Some(s) => {
                    stack.push((b, k + 1));
                    if !std::mem::replace(&mut seen[s], true) {
                        stack.push((s, 0));
                    }
                }
                None => order.push(b),
            }
        }
    }
    let mut live_in = vec![Locals::default(); n];
    let mut changed = true;
    while changed {
        changed = false;
        for &b in &order {
            let block = &body.blocks[b];
            let mut live = Locals::default();
            for s in &succs[b] {
                live.join(&live_in[s.index()]);
            }
            let term = uses_defs_but(quiet, None, Some(&block.terminator));
            let steps =
                (block.statements.iter().rev()).map(|s| uses_defs_but(quiet, Some(s), None));
            let mut unwinding = unwinds.of(b).iter().rev().peekable();
            let points = (0..=block.statements.len()).rev();
            for (at, (uses, def)) in points.zip([term].into_iter().chain(steps)) {
                if let Some(d) = def {
                    live.remove(d);
                }
                // (What it defines has its old value still, where it unwinds.)
                if let Some((_, c)) = unwinding.next_if(|(p, _)| *p == at) {
                    live.join(&live_in[*c]);
                }
                uses.into_iter().for_each(|l| live.insert(l));
            }
            changed |= live_in[b].join(&live);
        }
    }
    live_in
}

/// A set of locals, a bit each.
#[derive(Clone, Default)]
pub(super) struct Locals(Vec<u64>);

impl Locals {
    pub(super) fn has(&self, l: Local) -> bool {
        (self.0.get(l.index() / 64)).is_some_and(|w| w >> (l.index() % 64) & 1 == 1)
    }

    pub(super) fn insert(&mut self, l: Local) {
        if self.0.len() <= l.index() / 64 {
            self.0.resize(l.index() / 64 + 1, 0);
        }
        self.0[l.index() / 64] |= 1 << (l.index() % 64);
    }

    fn remove(&mut self, l: Local) {
        if let Some(w) = self.0.get_mut(l.index() / 64) {
            *w &= !(1 << (l.index() % 64));
        }
    }

    /// Those of `other` too; whether that is more.
    fn join(&mut self, other: &Locals) -> bool {
        if self.0.len() < other.0.len() {
            self.0.resize(other.0.len(), 0);
        }
        let mut more = false;
        for (mine, theirs) in self.0.iter_mut().zip(&other.0) {
            more |= *theirs & !*mine != 0;
            *mine |= *theirs;
        }
        more
    }

    fn iter(&self) -> impl Iterator<Item = Local> + '_ {
        (self.0.iter().enumerate()).flat_map(|(i, &w)| {
            (0..64)
                .filter(move |k| w >> k & 1 == 1)
                .map(move |k| Local((i * 64 + k).fit::<u32>()))
        })
    }
}

/// For each point, the locals live on exit from it (used later on some path before being
/// defined again).
///
/// The drop of a local in `quiet` is no use of it: it reads none of the borrows the local
/// holds, so they need not last until then (`view.borrow.9`).
fn liveness(body: &Body, quiet: &HashSet<Local>, unwinds: &Unwinds) -> Vec<Vec<HashSet<Local>>> {
    let live_in = live_at_entry(body, quiet, unwinds);
    let uses_defs = |stmt, term| uses_defs_but(quiet, stmt, term);
    let n = body.blocks.len();
    let mut out = Vec::with_capacity(n);
    for (b, block) in body.blocks.iter().enumerate() {
        let unwound = |at: usize| (unwinds.at(b, at).into_iter()).flat_map(|c| live_in[c].iter());
        let mut points = vec![HashSet::new(); block.statements.len() + 1];
        let mut live: HashSet<Local> = block
            .terminator
            .successors()
            .iter()
            .flat_map(|s| live_in[s.index()].iter())
            .collect();
        let end = block.statements.len();
        points[end] = live.clone();
        points[end].extend(unwound(end));
        let (uses, def) = uses_defs(None, Some(&block.terminator));
        if let Some(d) = def {
            live.remove(&d);
        }
        live.extend(unwound(end));
        live.extend(uses);
        for (i, s) in block.statements.iter().enumerate().rev() {
            points[i] = live.clone();
            points[i].extend(unwound(i));
            let (uses, def) = uses_defs(Some(s), None);
            if let Some(d) = def {
                live.remove(&d);
            }
            live.extend(unwound(i));
            live.extend(uses);
        }
        out.push(points);
    }
    out
}
