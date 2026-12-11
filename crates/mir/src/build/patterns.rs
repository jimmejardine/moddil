//! Patterns: testing a place against a pattern and binding its names.

use moddil_sema::hir::{LocalId, PatId, PatKind};
use moddil_sema::{Ty, tuple_positions};

use super::Builder;
use crate::{BinOp, BlockId, Const, Local, Operand, Place, Rvalue, Statement, Terminator};

/// A binding a pattern makes once it has matched: the local, its value, and the place it moves
/// out of, if it does.
pub(super) type Binding = (Local, Rvalue, Option<Place>);

impl Builder<'_> {
    /// Tests whether the value at `place` matches `pat`, and only then binds its names, so a
    /// pattern that fails part way moves nothing; continues in the current block if it matches
    /// and goes to `fail` if not. Returns the locals bound by moving, and where from, so that a
    /// guard that fails can move them back.
    pub(super) fn match_pat(
        &mut self,
        pat: PatId,
        place: &Place,
        fail: BlockId,
    ) -> Vec<(Local, Place)> {
        let outer = self.binds.replace(Vec::new());
        self.test_pat(pat, place, fail);
        let found = std::mem::replace(&mut self.binds, outer).unwrap_or_default();
        let mut moved = Vec::new();
        for (l, value, from) in found {
            self.cfg.assign(l, value);
            if let Some(p) = from {
                moved.push((l, p));
            }
        }
        moved
    }

    /// Continues if `cond` (a guard) holds; if not, moves the values `moved` back where they
    /// came from and goes to `fail`.
    pub(super) fn guard_branch(&mut self, cond: Operand, moved: &[(Local, Place)], fail: BlockId) {
        if moved.is_empty() {
            self.cfg.branch(cond, fail);
            return;
        }
        let back = self.cfg.new_block();
        self.cfg.branch(cond, back);
        let matched = self.cfg.current();
        self.cfg.continue_in(back);
        for (l, p) in moved {
            self.cfg
                .assign(p.clone(), Rvalue::Use(Operand::Move(Place::local(*l))));
        }
        self.cfg.terminate_into(Terminator::Goto(fail), matched);
    }

    /// Tests whether the value at `place` matches `pat`, binding its names as it goes; continues
    /// in the current block if it does and goes to `fail` if not.
    pub(super) fn test_pat(&mut self, pat: PatId, place: &Place, fail: BlockId) {
        let span = self.hir.pats[pat].range;
        let outer = self.cfg.set_span(span);
        self.test_pat_kind(pat, place, fail);
        self.cfg.set_span(outer);
    }

    pub(super) fn test_pat_kind(&mut self, pat: PatId, place: &Place, fail: BlockId) {
        // Matching through a borrow tests what it points to.
        let place = &if self.types.pat_through_borrow(pat) {
            place.deref()
        } else {
            place.clone()
        };
        // A pattern of a member of an error set: the error is that member, and matches as it
        // (`err.set.2`).
        if let Some(Ty::Errors(members)) = self.types.set_pattern(pat).cloned() {
            let (PatKind::OfType { adt, .. } | PatKind::Adt { adt, .. }) = self.hir.pats[pat].kind
            else {
                unreachable!("a checked member's pattern")
            };
            let is = self.temp(Ty::Bool);
            self.cfg.assign(is, Rvalue::ErrorIs(place.clone(), adt));
            self.cfg.branch(Operand::Copy(Place::local(is)), fail);
            let k = members
                .iter()
                .position(|m| m.adt() == Some(adt))
                .unwrap_or(0);
            let member = place.downcast(k as u32);
            match self.hir.pats[pat].kind {
                PatKind::OfType { pat: inner, .. } => self.test_pat(inner, &member, fail),
                _ => self.test_pat_as_is(pat, &member, fail),
            }
            return;
        }
        self.test_pat_as_is(pat, place, fail);
    }

    /// Tests `pat` on the value at `place` as it is: not as a member of an error set.
    fn test_pat_as_is(&mut self, pat: PatId, place: &Place, fail: BlockId) {
        match self.hir.pats[pat].kind.clone() {
            PatKind::Missing | PatKind::Wild | PatKind::Unit => {}
            // The error's type is tested before (`try_catch`); here the pattern matches it.
            PatKind::OfType { pat: inner, .. } => self.test_pat(inner, place, fail),
            PatKind::Refined {
                refinement,
                pat: inner,
                ..
            } => self.test_refined(pat, refinement, inner, place, fail),
            PatKind::Bind { local, sub } => self.test_bind(pat, local, sub, place, fail),
            PatKind::Ref { pat: inner, .. } => self.test_pat(inner, &place.deref(), fail),
            // At the scrutinee's integer type (`pat.lit.1`).
            PatKind::Int(v) => {
                let t = self.items.base(self.types.pat(pat).strip_ref());
                let c = crate::int_const(&t, self.types.pat_int(pat, v));
                self.test_cmp(BinOp::Eq, place, c, fail);
            }
            PatKind::Bool(v) => self.test_cmp(BinOp::Eq, place, Const::Bool(v), fail),
            PatKind::Char(c) => self.test_cmp(BinOp::Eq, place, Const::Char(c), fail),
            PatKind::Str(ref s) => {
                let c = self.cfg.str_const(s);
                self.test_cmp(BinOp::Eq, place, c, fail);
            }
            PatKind::Range {
                lo,
                hi,
                inclusive,
                chars,
            } => {
                let t = self.items.base(self.types.pat(pat).strip_ref());
                // In the scrutinee's unit (`unit.pat.1`).
                let (lo, hi) = (self.types.pat_int(pat, lo), self.types.pat_hi(pat, hi));
                let bound = |v: moddil_syntax::ast::IntValue| {
                    if chars {
                        Const::Char(char::from_u32(v.bits() as u32).expect("a checked `char`"))
                    } else {
                        crate::int_const(&t, v)
                    }
                };
                self.test_cmp(BinOp::Ge, place, bound(lo), fail);
                if let Some(hi) = hi {
                    let op = if inclusive { BinOp::Le } else { BinOp::Lt };
                    self.test_cmp(op, place, bound(hi), fail);
                }
            }
            PatKind::Slice {
                pats,
                rest,
                rest_pat,
            } => self.test_slice(&pats, rest, rest_pat, place, fail),
            PatKind::Tuple { pats, rest } => {
                let arity = match self.types.pat(pat).strip_ref() {
                    Ty::Tuple(ts) => ts.len(),
                    _ => pats.len(),
                };
                for (&s, i) in pats.iter().zip(tuple_positions(pats.len(), rest, arity)) {
                    self.test_pat(s, &place.field(i as u32), fail);
                }
            }
            PatKind::Adt {
                adt,
                variant,
                fields,
            } => self.test_adt(adt, variant, &fields, place, fail),
            PatKind::Or(alts) => {
                let matched = self.cfg.new_block();
                for (k, &alt) in alts.iter().enumerate() {
                    let next = if k + 1 == alts.len() {
                        fail
                    } else {
                        self.cfg.new_block()
                    };
                    // Each alternative binds on its own path to the join.
                    let outer = self.binds.take();
                    self.test_pat(alt, place, next);
                    self.binds = outer;
                    self.cfg.terminate_into(Terminator::Goto(matched), next);
                }
                self.cfg.continue_in(matched);
            }
        }
    }

    /// Tests `pat`, an `inner: X` of refinement `X` (`refine.pat.1`): `X::holds` on (a copy
    /// of) the value at `place`, then `inner`. A value that is not `Copy` is moved into
    /// `holds` and put back from what it gives back.
    fn test_refined(
        &mut self,
        pat: PatId,
        refinement: u32,
        inner: PatId,
        place: &Place,
        fail: BlockId,
    ) {
        let r = self.items.types[refinement as usize]
            .refinement
            .as_ref()
            .expect("a refinement");
        let (holds, holds_ref) = (r.holds, r.holds_ref);
        // The refined type the inner pattern matches, with its type arguments (`refine.generic.1`).
        let refined = self.types.pat(inner);
        let args = match &refined {
            Ty::Refined(_, _, args) => args.to_vec(),
            _ => Vec::new(),
        };
        let base = self.items.base(&refined);
        let copy = self.is_copy(&base);
        // Matched through a borrow, a value that is not `Copy` is tested where it is
        // (`refine.pat.2`).
        if !copy
            && self.types.pat_through_borrow(pat)
            && let Some(f) = holds_ref
        {
            let r = self.temp(Ty::reference(false, base));
            self.cfg.assign(r, Rvalue::Ref(false, place.clone()));
            let ok = self.temp(Ty::Bool);
            let range = self.hir.pats[pat].range;
            self.call_into(
                None,
                moddil_sema::Callee::Fn {
                    func: f,
                    args: args.clone(),
                },
                Place::local(ok),
                vec![Operand::Move(Place::local(r))],
                range,
            );
            self.cfg.branch(Operand::Copy(Place::local(ok)), fail);
            self.test_pat(inner, place, fail);
            return;
        }
        let ok = self.temp(Ty::tuple(vec![Ty::Bool, base]));
        let range = self.hir.pats[pat].range;
        let value = if copy {
            Operand::Copy(place.clone())
        } else {
            Operand::Move(place.clone())
        };
        self.call_into(
            None,
            moddil_sema::Callee::Fn { func: holds, args },
            Place::local(ok),
            vec![value],
            range,
        );
        if !copy {
            self.cfg.assign(
                place.clone(),
                Rvalue::Use(Operand::Move(Place::local(ok).field(1))),
            );
        }
        self.cfg
            .branch(Operand::Copy(Place::local(ok).field(0)), fail);
        self.test_pat(inner, place, fail);
    }

    /// Tests `pat`, a binding of `local` (with `sub`, the pattern after its `@`, if it has
    /// one): the value at `place`, or a borrow of it, goes into the local, now or once the
    /// whole pattern has matched.
    fn test_bind(
        &mut self,
        pat: PatId,
        local: LocalId,
        sub: Option<PatId>,
        place: &Place,
        fail: BlockId,
    ) {
        if let Some(s) = sub {
            self.test_pat(s, place, fail);
        }
        let l = self.local(local);
        let value = match self.types.binds_borrow(pat) {
            Some(m) => Rvalue::Ref(m, place.clone()),
            None => {
                let ty = self.types.pat(pat);
                Rvalue::Use(self.use_place(place.clone(), &ty))
            }
        };
        match &mut self.binds {
            Some(found) => {
                let from = match &value {
                    Rvalue::Use(Operand::Move(p)) if !p.is_indirect() => Some(p.clone()),
                    _ => None,
                };
                found.push((l, value, from));
            }
            None => self.cfg.assign(l, value),
        }
    }

    /// Tests `[a, .., z]` (`pat.slice.1`) on the array or slice at `place`: the length, then
    /// each element of `pats` from the front or, past `rest` (where the `..` is), from the
    /// back, then what the `..` stands for, as a part, against `rest_pat`.
    fn test_slice(
        &mut self,
        pats: &[PatId],
        rest: Option<usize>,
        rest_pat: Option<PatId>,
        place: &Place,
        fail: BlockId,
    ) {
        let len = self.temp(Ty::Int);
        self.cfg.assign(len, Rvalue::Len(place.clone()));
        let n = pats.len() as i64;
        let op = if rest.is_some() { BinOp::Ge } else { BinOp::Eq };
        self.test_cmp(op, &Place::local(len), Const::Int(n), fail);
        let before = rest.unwrap_or(pats.len());
        for (i, &s) in pats.iter().enumerate() {
            let at = self.temp(Ty::Int);
            if i < before {
                self.cfg
                    .assign(at, Rvalue::Use(Operand::Const(Const::Int(i as i64))));
            } else {
                // Counted from the end.
                self.cfg.assign(
                    at,
                    Rvalue::Binary(
                        BinOp::Sub,
                        Operand::Copy(Place::local(len)),
                        Operand::Const(Const::Int(n - i as i64)),
                    ),
                );
            }
            self.test_pat(s, &place.index(at), fail);
        }
        if let Some(r) = rest_pat {
            let from = self.temp(Ty::Int);
            self.cfg
                .assign(from, Rvalue::Use(Operand::Const(Const::Int(before as i64))));
            let to = self.temp(Ty::Int);
            self.cfg.assign(
                to,
                Rvalue::Binary(
                    BinOp::Sub,
                    Operand::Copy(Place::local(len)),
                    Operand::Const(Const::Int(n - before as i64)),
                ),
            );
            self.test_pat(r, &place.subslice(from, to), fail);
        }
    }

    /// Tests a struct's or a variant's pattern on the value at `place`: the variant, for an
    /// enum, then each of `fields` (a field's index and its pattern).
    fn test_adt(
        &mut self,
        adt: u32,
        variant: u32,
        fields: &[(u32, PatId)],
        place: &Place,
        fail: BlockId,
    ) {
        let inner = if self.items.adts[adt as usize].is_enum {
            let d = self.temp(Ty::Int);
            self.cfg.assign(d, Rvalue::Discriminant(place.clone()));
            self.test_cmp(
                BinOp::Eq,
                &Place::local(d),
                Const::Int(i64::from(variant)),
                fail,
            );
            place.downcast(variant)
        } else {
            place.clone()
        };
        // A linear value taken apart is consumed, past its tests (`lin.consume.1`).
        let ty = self.cfg.place_ty(self.items, place);
        if self.solver.is_linear(&ty) {
            self.cfg.push(Statement::Destructure(place.clone()));
        }
        // A `linear struct` it owns is taken apart for good: each field is moved out, so that
        // nothing is left for its `abandon` to run on (`lin.abandon.1`). The pattern matches the
        // fields as moved.
        let def = &self.items.adts[adt as usize];
        if def.linear && !def.is_enum && !place.is_indirect() {
            let tys = self.items.field_types(&ty, 0);
            let moved: Vec<Place> = tys
                .into_iter()
                .enumerate()
                .map(|(i, t)| {
                    let l = self.temp(t);
                    self.cfg
                        .assign(l, Rvalue::Use(Operand::Move(inner.field(i as u32))));
                    Place::local(l)
                })
                .collect();
            for &(i, s) in fields {
                self.test_pat(s, &moved[i as usize], fail);
            }
            return;
        }
        for &(i, s) in fields {
            self.test_pat(s, &inner.field(i), fail);
        }
    }

    /// Continues if `place op c` holds, else goes to `fail`.
    pub(super) fn test_cmp(&mut self, op: BinOp, place: &Place, c: Const, fail: BlockId) {
        let t = self.temp(Ty::Bool);
        self.cfg.assign(
            t,
            Rvalue::Binary(op, Operand::Copy(place.clone()), Operand::Const(c)),
        );
        self.cfg.branch(Operand::Copy(Place::local(t)), fail);
    }
}
