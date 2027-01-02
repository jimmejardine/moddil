//! Closures: the value a closure expression makes (its captures), calls of closures, and the MIR
//! of a closure's own body.
//!
//! A closure's body is a body of its own, with two parameters: its captures, as a tuple (each a
//! borrow of a place the enclosing body has, or a value moved in, then the handlers it uses), and
//! its arguments, as a tuple. Inside it, a captured local is a place in the first: through the
//! borrow, or the value itself.

use moddil_sema::hir::{ExprId, ExprKind};
use moddil_sema::{Callee, Capture, CaptureMode, Evidence, FnId, SelfKind, Ty};
use moddil_sema::{LangTrait, LangType};

use super::Builder;
use crate::{AggregateKind, Const, Local, Operand, Place, Rvalue};

impl Builder<'_> {
    /// The place a local is: its own, or, in a closure's body, where its capture is.
    pub(super) fn local_place(&mut self, l: moddil_sema::hir::LocalId) -> Place {
        match self.captured.get(&l) {
            Some(p) => p.clone(),
            None => Place::local(self.local(l)),
        }
    }

    /// `|p, …| body`: the closure's value, built from what it captures.
    pub(super) fn closure_value(&mut self, dest: Local, e: ExprId) {
        let ty = self.ty(e);
        let mut ops = Vec::new();
        for cap in self.types.captures(e).to_vec() {
            let op = match cap {
                Capture::Local(l, CaptureMode::Move) => {
                    let place = self.local_place(l);
                    let t = self.types.local(l);
                    self.use_place(place, &t)
                }
                Capture::Local(l, mode) => {
                    let m = mode == CaptureMode::Mut;
                    let place = self.local_place(l);
                    let t = self.temp(Ty::reference(m, self.types.local(l)));
                    self.cfg.assign(t, Rvalue::Ref(m, place));
                    Operand::Move(Place::local(t))
                }
                Capture::Evidence(ev) => Operand::Copy(self.handlers.place(ev)),
            };
            ops.push(op);
        }
        self.cfg
            .assign(dest, Rvalue::Aggregate(AggregateKind::Closure(ty), ops));
    }

    /// Where the handler `ev` names is, here.
    pub(super) fn evidence_place(&self, ev: Evidence) -> Place {
        self.handlers.place(ev)
    }

    /// The type of argument `e` as [`Builder::operand`] passes it: after its conversion, if it
    /// has one.
    fn passed_ty(&mut self, e: ExprId) -> Ty {
        if self.unit_conv(e).is_some() {
            return self.ty(e);
        }
        if let Some(w) = self.types.wrapped(e).cloned() {
            return w;
        }
        if let Some(target) = self.coercion(e) {
            return target;
        }
        if let Some((_, to)) = self.types.derefs().coercion(e).cloned() {
            return to;
        }
        self.ty(e)
    }

    /// Whether call `e` calls a closure (or a value of a type bounded by a closure trait): its
    /// callee is a closure trait's method, and it is not named by a path.
    pub(super) fn closure_call(&self, e: ExprId, callee: ExprId) -> Option<FnId> {
        let Some(Callee::Trait { func, .. }) = self.types.callee(e) else {
            return None;
        };
        let t = self.items.trait_of(*func)?;
        let closure = [LangTrait::Fn, LangTrait::FnMut, LangTrait::FnOnce]
            .iter()
            .any(|&n| self.items.lang(n) == Some(t));
        let named = matches!(
            self.hir.exprs[callee].kind,
            ExprKind::Fn { .. } | ExprKind::AssocFn { .. } | ExprKind::TraitFn { .. }
        );
        (closure && !named).then_some(*func)
    }

    /// `f(args)` for a closure `f`: through its trait's method, with `f` borrowed (or moved, for
    /// `call_once`) and the arguments as a tuple.
    pub(super) fn call_closure(
        &mut self,
        e: ExprId,
        func: FnId,
        dest: Local,
        callee: ExprId,
        args: &[ExprId],
    ) {
        let recv = match self.items.fns[func].self_kind {
            Some(SelfKind::Ref | SelfKind::RefMut) => {
                let m = self.items.fns[func].self_kind == Some(SelfKind::RefMut);
                let mut place = self.place(callee);
                let mut ty = self.ty(callee);
                // One reached through a borrow (`expr.closure.call.1`).
                if self.types.field_through_borrow(e)
                    && let Ty::Ref(_, to) = &ty
                {
                    ty = (**to).clone();
                    place = place.deref();
                }
                // A stored closure is called through its box (`expr.closure.stored.1`).
                if let Ty::Adt(b, _, xs) = &ty
                    && Some(*b) == self.items.lang(LangType::Box)
                {
                    let inner = xs[0].clone();
                    place = self.through_box(place, ty.clone(), inner.clone(), m, self.range(e));
                    ty = inner;
                }
                let t = self.temp(Ty::reference(m, ty));
                self.cfg.assign(t, Rvalue::Ref(m, place));
                Operand::Move(Place::local(t))
            }
            _ if self.types.field_through_borrow(e) => Operand::Move(self.place(callee).deref()),
            _ => self.operand(callee, args),
        };
        let tuple = if args.is_empty() {
            Operand::Const(Const::Unit)
        } else {
            let mut ops = self.operands(args);
            // Each argument's type as it is passed: converted, where it is (a `&String` passed
            // as a `&str`, `type.deref.coerce.1`).
            let mut tys: Vec<Ty> = args.iter().map(|&a| self.passed_ty(a)).collect();
            // A refined value lent to the closure as its base (`refine.base.3`) is borrowed
            // again as that, and the tuple lends it: its call asks it as any call does.
            let params: Vec<Option<Ty>> = match self.types.callee(e).and_then(|c| c.args().get(1)) {
                Some(t) => match self.solver.deep(t) {
                    Ty::Tuple(ts) => ts.iter().cloned().map(Some).collect(),
                    _ => Vec::new(),
                },
                None => Vec::new(),
            };
            let lent = self.lent_for(&params, &mut ops);
            for (k, param) in params.into_iter().enumerate() {
                let Some(param @ Ty::Ref(true, _)) = param else {
                    continue;
                };
                let given = self.solver.deep(&tys[k]);
                if let Ty::Ref(true, of) = &given
                    && matches!(**of, Ty::Refined(..))
                    && given != param
                {
                    if let Operand::Copy(p) | Operand::Move(p) = &ops[k]
                        && self.cfg.mut_borrow_of(p.local).is_some()
                    {
                        let again = self.temp(param.clone());
                        let of = p.deref();
                        self.cfg.assign(again, Rvalue::Ref(true, of));
                        ops[k] = Operand::Move(Place::local(again));
                    }
                    tys[k] = param;
                }
            }
            let t = self.temp(Ty::tuple(tys));
            if !lent.is_empty() {
                self.lent_on.insert(t, lent);
            }
            self.cfg
                .assign(t, Rvalue::Aggregate(AggregateKind::Tuple, ops));
            Operand::Move(Place::local(t))
        };
        self.call(e, dest, vec![recv, tuple]);
    }
}
