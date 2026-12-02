//! Linear values are consumed (`lin.consume.1`): a value of a linear type must be moved on every
//! path (into a call, a field, the result), never dropped. A forward analysis finds the places
//! that may still hold a linear value; a `Drop` reached while one under its place may is E0318.
//!
//! Cancellation reaches a task only where it suspends (`task.cancel.1`), so each call that may
//! suspend is also followed down its cleanup chain, the `errdefer` blocks and drops that
//! cancelling there runs, with what is held at the call: those blocks must consume what it holds
//! (`lin.cancel.1`). A trap's cleanup runs the same chain, and abandons what is left instead.

use std::collections::{BTreeSet, HashMap};

use moddil_sema::{Code, Db, Diagnostic, ItemTree, Owner, SUSPEND, Solver, Ty};
use moddil_syntax::TextRange;

use crate::{Body, Operand, Place, Projection, Rvalue, Statement, Terminator, mir};

/// A place without dereferences or indexing: a local and the fields and variants it is reached
/// through, which this analysis tracks.
type Key = (u32, Vec<Step>);

/// A field (`false`) or a variant (`true`), by index.
type Step = (bool, u32);

/// The places that may still hold a linear value.
type Held = BTreeSet<Key>;

/// E0318 for each place in `owner`'s body that may still hold a linear value where it is
/// dropped, on a path that returns, fails or is cancelled.
#[salsa::tracked(returns(ref))]
pub fn unconsumed<'db>(db: &'db dyn Db, owner: Owner<'db>) -> Vec<Diagnostic> {
    let Some(body) = mir(db, owner).as_ref() else {
        return Vec::new();
    };
    let program = owner.program(db);
    let items = moddil_sema::item_tree(db, program);
    if !items.adts.iter().any(|a| a.linear) {
        return Vec::new();
    }
    let effects = moddil_sema::effects(db, program);
    let mut cx = Linear {
        body,
        items,
        solver: Solver::new(items, &[]),
        linear: HashMap::new(),
        suspends: &|f: u32| {
            effects
                .fns
                .get(f as usize)
                .is_some_and(|e| e.control & SUSPEND != 0)
        },
        out: Vec::new(),
        reported: BTreeSet::new(),
    };
    if !(0..body.locals.len()).any(|l| {
        let ty = body.locals[l].ty.clone();
        cx.is_linear(&ty)
    }) {
        return Vec::new();
    }
    // The parameters arrive holding their values.
    let entry: Held = (1..=body.arg_count)
        .filter(|&l| {
            let ty = body.locals[l].ty.clone();
            cx.is_linear(&ty)
        })
        .map(|l| (l as u32, Vec::new()))
        .collect();
    cx.flow(0, entry, None);
    cx.out
}

struct Linear<'a> {
    body: &'a Body,
    items: &'a ItemTree,
    solver: Solver<'a>,
    linear: HashMap<Ty, bool>,
    /// Whether a function may suspend.
    suspends: &'a dyn Fn(u32) -> bool,
    out: Vec<Diagnostic>,
    reported: BTreeSet<(u32, u32)>,
}

impl Linear<'_> {
    fn is_linear(&mut self, ty: &Ty) -> bool {
        if let Some(&b) = self.linear.get(ty) {
            return b;
        }
        let b = self.solver.is_linear(ty);
        self.linear.insert(ty.clone(), b);
        b
    }

    /// The tracked part of `p`: `None` if it is reached through a dereference or an index,
    /// whose values this body does not own as a local's.
    fn key(p: &Place) -> Option<Key> {
        let mut steps = Vec::new();
        for proj in &p.projection {
            match proj {
                Projection::Field(i) => steps.push((false, *i)),
                Projection::Downcast(v) => steps.push((true, *v)),
                _ => return None,
            }
        }
        Some((p.local.0, steps))
    }

    fn place_of(k: &Key) -> Place {
        let mut p = Place::local(crate::Local(k.0));
        for &(variant, i) in &k.1 {
            p.projection.push(if variant {
                Projection::Downcast(i)
            } else {
                Projection::Field(i)
            });
        }
        p
    }

    fn key_ty(&self, k: &Key) -> Ty {
        self.body.place_ty(self.items, &Self::place_of(k))
    }

    /// `p` is given a value: it holds one, if its type is linear.
    fn define(&mut self, p: &Place, held: &mut Held) {
        let Some(k) = Self::key(p) else {
            return;
        };
        held.retain(|h| !(h.0 == k.0 && h.1.starts_with(&k.1)));
        let ty = self.key_ty(&k);
        if self.is_linear(&ty) {
            held.insert(k);
        }
    }

    /// `p` is moved out of (or dropped): nothing under it is held any more, and a held place it
    /// is part of now holds only its other linear parts.
    fn consume(&mut self, p: &Place, held: &mut Held) {
        let Some(k) = Self::key(p) else {
            return;
        };
        held.retain(|h| !(h.0 == k.0 && h.1.starts_with(&k.1)));
        let outer: Vec<Key> = held
            .iter()
            .filter(|h| h.0 == k.0 && k.1.starts_with(&h.1) && h.1.len() < k.1.len())
            .cloned()
            .collect();
        for h in outer {
            held.remove(&h);
            // Down the path from the held place to `p`: each field beside the one taken stays
            // held, if it is linear.
            let mut at = h.clone();
            for &(variant, i) in &k.1[h.1.len()..] {
                if !variant {
                    let ty = self.key_ty(&at);
                    let variant_at = at.1.last().filter(|s| s.0).map_or(0, |s| s.1);
                    let n = match &ty {
                        Ty::Tuple(ts) => ts.len(),
                        Ty::Adt(..) => self.items.field_types(&ty, variant_at).len(),
                        _ => 0,
                    };
                    for j in (0..n as u32).filter(|&j| j != i) {
                        let mut sib = at.clone();
                        sib.1.push((false, j));
                        let t = self.key_ty(&sib);
                        if self.is_linear(&t) {
                            held.insert(sib);
                        }
                    }
                }
                at.1.push((variant, i));
            }
        }
    }

    /// `p` is taken apart: it is consumed, and each of its linear fields is what is left to
    /// move.
    fn destructure(&mut self, p: &Place, held: &mut Held) {
        let Some(k) = Self::key(p) else {
            return;
        };
        let was = held.iter().any(|h| h.0 == k.0 && k.1.starts_with(&h.1));
        if !was {
            return;
        }
        // Its fields: one past its last step, for each variant or the struct.
        let mut probe = k.clone();
        probe.1.push((false, u32::MAX));
        self.consume(&Self::place_of(&probe), held);
        held.retain(|h| !(h.0 == k.0 && h.1.starts_with(&k.1)));
        let ty = self.key_ty(&k);
        let variant = k.1.last().filter(|s| s.0).map_or(0, |s| s.1);
        let n = match &ty {
            Ty::Tuple(ts) => ts.len(),
            Ty::Adt(..) => self.items.field_types(&ty, variant).len(),
            _ => 0,
        };
        for i in 0..n as u32 {
            let mut f = k.clone();
            f.1.push((false, i));
            let t = self.key_ty(&f);
            if self.is_linear(&t) {
                held.insert(f);
            }
        }
    }

    fn operand(&mut self, o: &Operand, held: &mut Held) {
        if let Operand::Move(p) = o {
            self.consume(p, held);
        }
    }

    fn rvalue(&mut self, r: &Rvalue, held: &mut Held) {
        match r {
            Rvalue::Use(a)
            | Rvalue::Unsize(a, _)
            | Rvalue::Widen(a, _)
            | Rvalue::Unary(_, a)
            | Rvalue::NegOverflows(a)
            | Rvalue::Repeat(a, _)
            | Rvalue::InBounds(a, _) => self.operand(a, held),
            Rvalue::SpanOk(a, b, _) | Rvalue::Binary(_, a, b) | Rvalue::Overflows(_, a, b) => {
                self.operand(a, held);
                self.operand(b, held);
            }
            Rvalue::Aggregate(_, ops) => {
                for o in ops {
                    self.operand(o, held);
                }
            }
            _ => {}
        }
    }

    /// A name for held place `k`.
    fn name(&self, k: &Key) -> String {
        let Some(mut s) = self.body.locals[k.0 as usize].name.clone() else {
            return "the value made here".to_string();
        };
        // Each field by its name, a tuple's by its position.
        let mut at: Key = (k.0, Vec::new());
        for &(variant, i) in &k.1 {
            if !variant {
                let ty = self.key_ty(&at);
                let v = at.1.last().filter(|s| s.0).map_or(0, |s| s.1);
                let field = match ty.adt() {
                    Some(a) => self.items.adts[a as usize]
                        .variants
                        .get(v as usize)
                        .and_then(|var| var.fields.get(i as usize))
                        .map(|f| f.name.clone()),
                    None => None,
                };
                s = format!("{s}.{}", field.unwrap_or_else(|| i.to_string()));
            }
            at.1.push((variant, i));
        }
        format!("`{s}`")
    }

    /// The methods that consume a value of `ty`: those of its impls taking `self` by value.
    fn consumers(&self, ty: &Ty) -> Vec<String> {
        let Some(a) = ty.adt() else {
            return Vec::new();
        };
        let mut out: Vec<String> = self
            .items
            .fns
            .iter()
            .filter(|f| {
                f.self_kind == Some(moddil_sema::SelfKind::Value)
                    && matches!(f.container, moddil_sema::Container::Impl(k)
                        if self.items.impls[k as usize].self_ty.adt() == Some(a))
            })
            .map(|f| format!("`{}`", f.name))
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// E0318 for the held places under `p`, dropped at `range`; `cancel`, the call whose
    /// cancellation the drop is on.
    fn dropped(&mut self, p: &Place, held: &Held, range: TextRange, cancel: Option<TextRange>) {
        let Some(k) = Self::key(p) else {
            return;
        };
        let under: Vec<Key> = held
            .iter()
            .filter(|h| h.0 == k.0 && (h.1.starts_with(&k.1) || k.1.starts_with(&h.1)))
            .cloned()
            .collect();
        for h in under {
            let at = cancel.unwrap_or(range);
            if !self.reported.insert((at.start, h.0)) {
                continue;
            }
            let ty = self.key_ty(&h);
            let name = self.name(&h);
            let ops = self.consumers(&ty);
            let how = if ops.is_empty() {
                "move it on (pass it by value, or return it)".to_string()
            } else {
                format!("consume it ({})", ops.join(", "))
            };
            let message = match cancel {
                // A value no variable holds, discarded where it is made.
                None if name.starts_with("the value") => format!(
                    "this `{ty}` is linear, so it cannot be discarded: {how}, or bind it with \
                     `let` and consume it later"
                ),
                Some(_) => format!(
                    "{name} holds a `{ty}`, which is linear, and cancelling the task while this \
                     call waits would drop it: {how} in an `errdefer` before the call"
                ),
                None => format!(
                    "{name} may still hold a `{ty}` here, which is linear and so cannot be \
                     dropped: {how} on every path, `?` and `return` included"
                ),
            };
            self.out.push(Diagnostic::error(Code::E0318, at, message));
        }
    }

    /// The analysis from block `start`, holding `entry`: to a fixed point, then each drop
    /// checked. `cancel` is the call a cleanup chain runs for.
    fn flow(&mut self, start: usize, entry: Held, cancel: Option<TextRange>) {
        let n = self.body.blocks.len();
        let mut held_in: Vec<Option<Held>> = vec![None; n];
        held_in[start] = Some(entry);
        let mut work = vec![start];
        while let Some(b) = work.pop() {
            let mut held = held_in[b].clone().expect("a state");
            let outs = self.block(b, &mut held, false, cancel);
            for (succ, h) in outs {
                let i = succ.index();
                let changed = match &mut held_in[i] {
                    Some(old) => {
                        let before = old.len();
                        old.extend(h);
                        old.len() != before
                    }
                    slot => {
                        *slot = Some(h);
                        true
                    }
                };
                if changed {
                    work.push(i);
                }
            }
        }
        for (b, held) in held_in.into_iter().enumerate() {
            if let Some(mut held) = held {
                self.block(b, &mut held, true, cancel);
            }
        }
    }

    /// Runs block `b` from `held`: the state on each edge out. With `check`, reports the drops
    /// of held places, and follows the cleanup chain of each call that may suspend.
    fn block(
        &mut self,
        b: usize,
        held: &mut Held,
        check: bool,
        cancel: Option<TextRange>,
    ) -> Vec<(crate::BlockId, Held)> {
        let block = &self.body.blocks[b];
        for st in &block.statements {
            match st {
                Statement::Assign(dest, r) => {
                    self.rvalue(r, held);
                    self.define(dest, held);
                }
                Statement::Assert { cond, .. } => self.operand(cond, held),
                Statement::Destructure(p) => self.destructure(p, held),
                Statement::Observe { value, .. } => self.operand(value, held),
                _ => {}
            }
        }
        match &block.terminator {
            Terminator::Call {
                callee,
                args,
                dest,
                target,
                on_error,
                range,
                ..
            } => {
                for a in args {
                    self.operand(a, held);
                }
                // Cancelled while it waits: what is held runs down the cleanup chain.
                if check && cancel.is_none() && (self.suspends)(callee.func()) && !held.is_empty() {
                    let chain = self.body.cleanup_at(b, block.statements.len()).index();
                    let entry = held.clone();
                    self.flow(chain, entry, Some(*range));
                }
                let mut out = Vec::new();
                let mut ok = held.clone();
                self.define(dest, &mut ok);
                out.push((*target, ok));
                if let Some((err, to)) = on_error {
                    let mut e = held.clone();
                    self.define(err, &mut e);
                    out.push((*to, e));
                }
                out
            }
            Terminator::Drop { place, target, .. } => {
                if check {
                    self.dropped(place, held, block.terminator_span, cancel);
                }
                self.consume(place, held);
                vec![(*target, held.clone())]
            }
            Terminator::Fail(o) => {
                self.operand(o, held);
                Vec::new()
            }
            Terminator::Escape { value, .. } => {
                self.operand(value, held);
                Vec::new()
            }
            // Past a test that a place still holds its value (an `errdefer`'s guard): on the
            // edge where it does not, it holds nothing (`lin.errdefer.1`).
            Terminator::SwitchBool {
                cond: Operand::Copy(t),
                then,
                else_,
            } if t.projection.is_empty() => {
                let tested = block.statements.iter().rev().find_map(|st| match st {
                    Statement::Assign(d, Rvalue::Holds(p)) if d == t => Some(p.clone()),
                    _ => None,
                });
                let mut gone = held.clone();
                if let Some(p) = tested {
                    self.consume(&p, &mut gone);
                }
                vec![(*then, held.clone()), (*else_, gone)]
            }
            t => t
                .successors()
                .into_iter()
                .map(|s| (s, held.clone()))
                .collect(),
        }
    }
}
