//! Linear values are consumed (`lin.consume.1`): a value of a linear type must be moved on every
//! path (into a call, a field, the result), never dropped. A forward analysis finds the places
//! that may still hold a linear value; a `Drop` reached while one under its place may is E0318.
//!
//! Cancellation reaches a task only where it suspends (`task.cancel.1`), so each call that may
//! suspend is also followed down its cleanup chain, the `errdefer` blocks and drops that
//! cancelling there runs, with what is held at the call: those blocks must consume what it holds
//! (`lin.cancel.1`). A trap's cleanup runs the same chain, and abandons what is left instead.

use moddil_sema::Lang;
use std::collections::{BTreeSet, HashMap};

use moddil_sema::{
    Callee, Code, Db, Diagnostic, Item, ItemTree, Owner, Program, SUSPEND, Solver, Ty,
};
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
        track: None,
        found: false,
        calls: Vec::new(),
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
    /// For a generic body (`lin.generic.1`): the type parameter whose values are tracked in
    /// place of linear ones, whether one may be dropped, and the calls given one.
    track: Option<u32>,
    found: bool,
    calls: Vec<Callee>,
}

impl Linear<'_> {
    fn is_linear(&mut self, ty: &Ty) -> bool {
        if let Some(k) = self.track {
            return holds(ty, k);
        }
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
        if self.track.is_some() {
            self.found |= held
                .iter()
                .any(|h| h.0 == k.0 && (h.1.starts_with(&k.1) || k.1.starts_with(&h.1)));
            return;
        }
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
                // A generic body's call given a value of the tracked type parameter.
                if let Some(k) = self.track
                    && callee.args().iter().any(|t| holds(t, k))
                {
                    self.calls.push(callee.clone());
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
            // A `select` waits, as a call that suspends does: cancelled there, what is held
            // runs down the cleanup chain.
            Terminator::Select {
                arms,
                target,
                range,
                ..
            } => {
                for arm in arms {
                    self.operand(&arm.handle, held);
                }
                if check && cancel.is_none() && !held.is_empty() {
                    let chain = self.body.cleanup_at(b, block.statements.len()).index();
                    let entry = held.clone();
                    self.flow(chain, entry, Some(*range));
                }
                vec![(*target, held.clone())]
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

/// Whether a value of type `t` holds a value of type parameter `k` that dropping it drops: `k`
/// itself, or a type built of it other than behind a borrow or a raw pointer.
fn holds(t: &Ty, k: u32) -> bool {
    match t {
        Ty::Param(i, _) => *i == k,
        Ty::Ref(..) | Ty::Ptr(..) => false,
        t => {
            let mut found = false;
            let _ = t.map(&mut |x| {
                found |= holds(x, k);
                x.clone()
            });
            found
        }
    }
}

/// E0320 for each call in `owner`'s body that gives a linear type to a function that may drop
/// values of it, and each type it names that would drop a linear value it holds
/// (`lin.generic.1`).
#[salsa::tracked(returns(ref))]
pub fn generic_drops<'db>(db: &'db dyn Db, owner: Owner<'db>) -> Vec<Diagnostic> {
    let Some(body) = mir(db, owner).as_ref() else {
        return Vec::new();
    };
    let program = owner.program(db);
    let items = moddil_sema::item_tree(db, program);
    if !items.adts.iter().any(|a| a.linear) {
        return Vec::new();
    }
    let mut cx = Drops {
        db,
        program,
        items,
        solver: Solver::new(items, &[]),
        fns: HashMap::new(),
        adts: HashMap::new(),
    };
    let mut out = Vec::new();
    // The types its places have: each reported once, where its place is first given a value.
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut typed: Vec<TextRange> = Vec::new();
    for (l, local) in body.locals.iter().enumerate() {
        let mut bad = Vec::new();
        cx.bad_types(&local.ty, &mut bad);
        for (adt, arg) in bad {
            let name = items.adts[adt as usize].name.clone();
            if !seen.insert(format!("{name}<{arg}>")) {
                continue;
            }
            let range = first_given(body, l as u32).unwrap_or_default();
            typed.push(range);
            out.push(Diagnostic::error(
                Code::E0320,
                range,
                format!(
                    "`{name}` drops the values it holds, so it cannot hold a `{arg}`, which is \
                     linear"
                ),
            ));
        }
    }
    // The calls, but for one whose result is such a type, reported as the type.
    for block in &body.blocks {
        let Terminator::Call {
            callee,
            name,
            range,
            ..
        } = &block.terminator
        else {
            continue;
        };
        if typed.contains(range) {
            continue;
        }
        let Some((g, args)) = cx.target(callee) else {
            continue;
        };
        for (j, a) in args.iter().enumerate() {
            if cx.solver.is_linear(a) && cx.fn_drops(g, j as u32) {
                out.push(Diagnostic::error(
                    Code::E0320,
                    *range,
                    format!(
                        "`{name}` may drop the `{a}` it is given, which is linear: a linear value \
                         is consumed by its own operations, never dropped"
                    ),
                ));
                break;
            }
        }
    }
    out
}

/// Where local `l` is first given a value: the statement or call that assigns it.
fn first_given(body: &Body, l: u32) -> Option<TextRange> {
    for block in &body.blocks {
        for (s, st) in block.statements.iter().enumerate() {
            if let Statement::Assign(d, _) = st
                && d.local.0 == l
            {
                return Some(block.spans[s]);
            }
        }
        if let Terminator::Call { dest, range, .. } = &block.terminator
            && dest.local.0 == l
        {
            return Some(*range);
        }
    }
    None
}

/// Which type parameters of functions and types may drop the values given for them
/// (`lin.generic.1`), decided from their bodies.
struct Drops<'a> {
    db: &'a dyn Db,
    program: Program,
    items: &'a ItemTree,
    solver: Solver<'a>,
    /// Each function's type parameter decided, or being decided (taken as not dropping while
    /// it is, for recursion).
    fns: HashMap<(u32, u32), bool>,
    adts: HashMap<(u32, u32), bool>,
}

impl Drops<'_> {
    /// The function a call runs and its type arguments: a trait's method resolved to its
    /// impl's, where the receiver's type is known. `None` through a type parameter or a `dyn`,
    /// whose impl is checked where it is written.
    fn target(&self, callee: &Callee) -> Option<(u32, Vec<Ty>)> {
        match callee {
            Callee::Fn { func, args } => Some((*func, args.clone())),
            Callee::Trait { func, args } => {
                if matches!(args.first(), Some(Ty::Dyn(..) | Ty::Param(..)) | None) {
                    return None;
                }
                self.items.impl_call(*func, &args[0], args)
            }
        }
    }

    /// Whether function `f` may drop a value of its type parameter `k`.
    fn fn_drops(&mut self, f: u32, k: u32) -> bool {
        if let Some(&b) = self.fns.get(&(f, k)) {
            return b;
        }
        self.fns.insert((f, k), false);
        let b = self.fn_decide(f, k);
        self.fns.insert((f, k), b);
        b
    }

    fn fn_decide(&mut self, f: u32, k: u32) -> bool {
        let sig = &self.items.fns[f as usize];
        // The one intrinsic that drops: in place, through a pointer (`core.ptr.1`).
        if sig.intrinsic || !sig.has_body {
            return self.items.core_item("ptr", "drop_in_place") == Some(moddil_sema::Def::Fn(f));
        }
        let owner = Owner::new(self.db, self.program, Item::Fn(f));
        let Some(body) = mir(self.db, owner).as_ref() else {
            return false;
        };
        let effects = moddil_sema::effects(self.db, self.program);
        let suspends = |g: u32| {
            effects
                .fns
                .get(g as usize)
                .is_some_and(|e| e.control & SUSPEND != 0)
        };
        let mut cx = Linear {
            body,
            items: self.items,
            solver: Solver::new(self.items, &[]),
            linear: HashMap::new(),
            suspends: &suspends,
            out: Vec::new(),
            reported: BTreeSet::new(),
            track: Some(k),
            found: false,
            calls: Vec::new(),
        };
        let entry: Held = (1..=body.arg_count)
            .filter(|&l| holds(&body.locals[l].ty, k))
            .map(|l| (l as u32, Vec::new()))
            .collect();
        cx.flow(0, entry, None);
        if cx.found {
            return true;
        }
        let calls = std::mem::take(&mut cx.calls);
        // The types of its places that would drop one of its values themselves.
        for local in &body.locals {
            if self.drops_within(&local.ty, k) {
                return true;
            }
        }
        calls.iter().any(|c| match self.target(c) {
            Some((g, args)) => args
                .iter()
                .enumerate()
                .any(|(j, a)| holds(a, k) && self.fn_drops(g, j as u32)),
            None => false,
        })
    }

    /// Whether struct or enum `a` drops the values of its type parameter `k` it holds itself,
    /// not as plain fields (which make it linear in turn): in its destructor, or in a `Buf`,
    /// which drops its elements.
    fn adt_drops(&mut self, a: u32, k: u32) -> bool {
        if let Some(&b) = self.adts.get(&(a, k)) {
            return b;
        }
        self.adts.insert((a, k), false);
        let b = self.adt_decide(a, k);
        self.adts.insert((a, k), b);
        b
    }

    fn adt_decide(&mut self, a: u32, k: u32) -> bool {
        // Its destructor, generic over the impl's parameters.
        let drop_trait = self.items.lang(Lang::Drop);
        let found = self.items.impls.iter().find_map(|imp| {
            let is_drop = imp.trait_ref.as_ref().map(|t| t.trait_) == drop_trait;
            match &imp.self_ty {
                Ty::Adt(b, _, args) if is_drop && *b == a => {
                    let p = match args.get(k as usize) {
                        Some(Ty::Param(p, _)) => Some(*p),
                        _ => None,
                    };
                    Some((imp.methods.first().copied(), p))
                }
                _ => None,
            }
        });
        if let Some((Some(d), Some(p))) = found
            && self.fn_drops(d, p)
        {
            return true;
        }
        let fields: Vec<Ty> = self.items.adts[a as usize]
            .variants
            .iter()
            .flat_map(|v| v.fields.iter().map(|f| f.ty.clone()))
            .collect();
        fields
            .iter()
            .any(|t| buf_of(t, k) || self.drops_within(t, k))
    }

    /// Whether `t` names a struct or enum given type parameter `k` (or a type built of it) for a
    /// parameter it drops.
    fn drops_within(&mut self, t: &Ty, k: u32) -> bool {
        if let Ty::Adt(a, _, args) = t {
            for (j, x) in args.iter().enumerate() {
                if holds(x, k) && self.adt_drops(*a, j as u32) {
                    return true;
                }
            }
        }
        let mut found = false;
        let _ = t.map(&mut |x| {
            found |= self.drops_within(x, k);
            x.clone()
        });
        found
    }

    /// The structs and enums within `t` given a linear type for a parameter they drop, each
    /// with that type.
    fn bad_types(&mut self, t: &Ty, out: &mut Vec<(u32, Ty)>) {
        if let Ty::Adt(a, _, args) = t {
            for (j, x) in args.iter().enumerate() {
                if self.solver.is_linear(x) && self.adt_drops(*a, j as u32) {
                    out.push((*a, x.clone()));
                }
            }
        }
        let _ = t.map(&mut |x| {
            self.bad_types(x, out);
            x.clone()
        });
    }
}

/// Whether `t` holds type parameter `k` in a `Buf`, which drops its elements.
fn buf_of(t: &Ty, k: u32) -> bool {
    match t {
        Ty::Buf(inner) => holds(inner, k),
        t => {
            let mut found = false;
            let _ = t.map(&mut |x| {
                found |= buf_of(x, k);
                x.clone()
            });
            found
        }
    }
}
