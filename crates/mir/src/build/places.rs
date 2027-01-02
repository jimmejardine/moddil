//! Places and operands: what an expression denotes, and how its value is used (copied,
//! moved or reborrowed), keeping each operand's value if a later operand assigns.

use moddil_sema::LangTrait;
use moddil_sema::Ty;
use moddil_sema::hir::{ExprId, ExprKind, FmtPiece, Stmt};
use moddil_syntax::target::ConfigValue;

use super::Builder;
use crate::{Const, Local, Operand, Place, Rvalue};

/// An expression evaluated as far as an operand needs before it is used.
pub(super) enum Found {
    /// Its value.
    Value(Operand),
    /// The place it is, which `Builder::use_place` uses: copies, moves or lends again.
    Place(Place),
}

impl Builder<'_> {
    /// Whether evaluating `e` may assign to a local.
    pub(super) fn assigns(&self, e: ExprId) -> bool {
        let any = |xs: &[ExprId]| xs.iter().any(|&x| self.assigns(x));
        match &self.hir.exprs[e].kind {
            ExprKind::Assign { .. } => true,
            ExprKind::Missing
            | ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Bool(_)
            | ExprKind::TargetIs(_)
            | ExprKind::Unit
            | ExprKind::Char(_)
            | ExprKind::Config(_)
            | ExprKind::Str(_)
            | ExprKind::ConstParam(_)
            | ExprKind::Local(_)
            | ExprKind::Fn { .. }
            | ExprKind::AssocFn { .. }
            | ExprKind::TraitFn { .. }
            | ExprKind::Closure { .. }
            | ExprKind::AnonImpl { .. }
            | ExprKind::Continue { .. }
            | ExprKind::Halt(..) => false,
            ExprKind::Assert(c)
            | ExprKind::Deref(c)
            | ExprKind::Ref { expr: c, .. }
            | ExprKind::Question(c)
            | ExprKind::Pass(c)
            | ExprKind::Bang(c, _)
            | ExprKind::Fail(c)
            | ExprKind::Discard(c)
            | ExprKind::Repeat(c, _)
            | ExprKind::ConstBlock(c)
            | ExprKind::Refine(c, _) => self.assigns(*c),
            ExprKind::With { handlers, body } => {
                handlers.iter().any(|h| self.assigns(h.value)) || self.assigns(*body)
            }
            ExprKind::Try { body, catch } => {
                self.assigns(*body)
                    || catch
                        .iter()
                        .flatten()
                        .any(|a| self.assigns(a.body) || a.guard.is_some_and(|g| self.assigns(g)))
            }
            ExprKind::Tuple(xs) | ExprKind::Array(xs) => any(xs),
            ExprKind::RepeatN(x, n) => self.assigns(*x) || self.assigns(*n),
            ExprKind::Index { base, index } => self.assigns(*base) || self.assigns(*index),
            ExprKind::Slice {
                base, start, end, ..
            } => {
                self.assigns(*base)
                    || start.is_some_and(|x| self.assigns(x))
                    || end.is_some_and(|x| self.assigns(x))
            }
            ExprKind::Fmt(pieces) => pieces.iter().any(|p| match p {
                FmtPiece::Hole(h, spec) => {
                    self.assigns(*h)
                        || [spec.width_arg, spec.precision_arg]
                            .into_iter()
                            .flatten()
                            .any(|x| self.assigns(x))
                }
                FmtPiece::Lit(_) => false,
            }),
            ExprKind::Adt { fields, .. } => fields.iter().any(|&(_, x)| self.assigns(x)),
            ExprKind::Field { base, .. } => self.assigns(*base),
            ExprKind::Call { args, .. } => any(args),
            ExprKind::MethodCall { receiver, args, .. } => self.assigns(*receiver) || any(args),
            ExprKind::Block { stmts, tail, .. } => {
                stmts.iter().any(|s| match *s {
                    Stmt::Let { init, else_, .. } => {
                        init.is_some_and(|x| self.assigns(x))
                            || else_.is_some_and(|x| self.assigns(x))
                    }
                    Stmt::Expr { expr, .. } | Stmt::Defer(expr) | Stmt::ErrDefer(expr) => {
                        self.assigns(expr)
                    }
                }) || tail.is_some_and(|t| self.assigns(t))
            }
            ExprKind::If { cond, then, else_ } => {
                self.assigns(*cond) || self.assigns(*then) || else_.is_some_and(|x| self.assigns(x))
            }
            // A `let` condition assigns its bindings, but they are new locals no operand reads.
            ExprKind::Let { init, .. } => self.assigns(*init),
            ExprKind::Select(arms) => arms
                .iter()
                .any(|a| self.assigns(a.op) || self.assigns(a.body)),
            ExprKind::Match { scrutinee, arms } => {
                self.assigns(*scrutinee)
                    || arms
                        .iter()
                        .any(|a| self.assigns(a.body) || a.guard.is_some_and(|g| self.assigns(g)))
            }
            ExprKind::Loop { body } => self.assigns(*body),
            ExprKind::While { cond, body } => self.assigns(*cond) || self.assigns(*body),
            ExprKind::Break { value, .. } | ExprKind::Return(value) => {
                value.is_some_and(|v| self.assigns(v))
            }
            ExprKind::Escape { value, .. } => self.assigns(*value),
            ExprKind::Unary(_, x) => self.assigns(*x),
            ExprKind::Binary(_, l, r) | ExprKind::Logic(_, l, r) => {
                self.assigns(*l) || self.assigns(*r)
            }
            ExprKind::Compare { first, rest } => {
                self.assigns(*first) || rest.iter().any(|&(_, x)| self.assigns(x))
            }
        }
    }

    /// The place `e` denotes without evaluating anything, if it is a local, or fields and
    /// dereferences of one.
    pub(super) fn place_of(&mut self, e: ExprId) -> Option<Place> {
        if self.coercion(e).is_some() || self.unit_conv(e).is_some() {
            return None;
        }
        match self.hir.exprs[e].kind {
            ExprKind::Local(l) => Some(self.local_place(l)),
            ExprKind::Field { .. } if self.types.derefs().field(e).is_some() => None,
            ExprKind::Field { base, .. } => {
                let i = self.types.field_index(e)?;
                let p = self.place_of(base)?;
                let p = if self.types.field_through_borrow(e) {
                    p.deref()
                } else {
                    p
                };
                Some(p.field(i))
            }
            ExprKind::Deref(_) if self.types.index_callee(e).is_some() => None,
            ExprKind::Deref(x) => Some(self.place_of(x)?.deref()),
            _ => None,
        }
    }

    /// The value box `place` (of type `box_ty`, holding an `inner`) owns, as a place: through
    /// `Deref::deref`, or `DerefMut::deref_mut` if `mutable` (`type.box.1`).
    pub(super) fn through_box(
        &mut self,
        place: Place,
        box_ty: Ty,
        inner: Ty,
        mutable: bool,
        range: moddil_syntax::TextRange,
    ) -> Place {
        let (tr, name) = if mutable {
            (LangTrait::DerefMut, "deref_mut")
        } else {
            (LangTrait::Deref, "deref")
        };
        let t = self.items.lang(tr).expect("the prelude's `Deref`");
        let func = self.items.traits[t]
            .methods
            .iter()
            .copied()
            .find(|&f| self.items.fns[f].name == name)
            .expect("the prelude's `deref`");
        let callee = moddil_sema::Callee::Trait {
            func,
            args: vec![box_ty],
        };
        self.deref_call(place, callee, inner, range)
    }

    /// What `callee`, `Deref::deref` or `DerefMut::deref_mut`, gives for `place`, as a place of
    /// type `target`: `*deref(&place)`.
    fn deref_call(
        &mut self,
        place: Place,
        callee: moddil_sema::Callee,
        target: Ty,
        range: moddil_syntax::TextRange,
    ) -> Place {
        let mutable = self
            .items
            .fns
            .get(callee.func())
            .is_some_and(|f| f.name == "deref_mut");
        let b = self.temp(Ty::reference(mutable, callee.args()[0].clone()));
        self.cfg.assign(b, Rvalue::Ref(mutable, place));
        let r = self.temp(Ty::reference(mutable, target));
        self.lending.gives_place(mutable);
        self.call_into(
            None,
            callee,
            Place::local(r),
            vec![Operand::Move(Place::local(b))],
            range,
        );
        Place::local(r).deref()
    }

    /// The place `e` denotes, evaluating what is not a place (a call returning a borrow, a
    /// temporary to borrow) into a temporary first.
    pub(super) fn place(&mut self, e: ExprId) -> Place {
        if let Some(p) = self.place_of(e) {
            return p;
        }
        // A const item, or a `const { }` block, computed when compiling: its static data
        // (`comptime.static.1`, `comptime.block.2`).
        if let Some(c) = self.frozen_const(e) {
            let t = self.temp(Ty::reference(false, self.ty(e)));
            self.cfg.assign(t, Rvalue::StaticRef(c));
            return Place::local(t).deref();
        }
        if let Some(item) = self.frozen_block(e) {
            let t = self.temp(Ty::reference(false, self.ty(e)));
            self.cfg.assign(t, Rvalue::StaticBlock(item));
            return Place::local(t).deref();
        }
        match self.hir.exprs[e].kind {
            ExprKind::Field { base, .. } => {
                let i = self.types.field_index(e).expect("a checked field");
                let p = self.place(base);
                let p = if self.types.field_through_borrow(e) {
                    p.deref()
                } else {
                    p
                };
                // `(*Deref::deref(&base)).f` (`expr.field.deref.1`).
                let p = match self.types.derefs().field(e).cloned() {
                    Some((callee, target)) => self.deref_call(p, callee, target, self.range(e)),
                    None => p,
                };
                p.field(i)
            }
            ExprKind::Deref(x) if self.types.index_callee(e).is_some() => {
                // `*Deref::deref(&x)`, or `deref_mut` with `&mut x` (`type.box.1`).
                let callee = self.types.index_callee(e).expect("checked").clone();
                let p = self.place(x);
                self.deref_call(p, callee, self.ty(e), self.range(e))
            }
            ExprKind::Deref(x) => self.place(x).deref(),
            ExprKind::Index { base, index } if self.types.index_callee(e).is_some() => {
                // `*Index::index(&base, i)`, or `index_mut` with `&mut base`.
                let callee = self.types.index_callee(e).expect("checked").clone();
                let mutable = self
                    .items
                    .fns
                    .get(callee.func())
                    .is_some_and(|f| f.name == "index_mut");
                let p = self.place(base);
                let p = if self.types.field_through_borrow(e) {
                    p.deref()
                } else {
                    p
                };
                let base_ty = callee.args()[0].clone();
                let b = self.temp(Ty::reference(mutable, base_ty));
                self.cfg.assign(b, Rvalue::Ref(mutable, p));
                // The index: an `int`, or a value of the type the impl takes (`Index<Key>`).
                let i = self.operand(index, &[]);
                let r = self.temp(Ty::reference(mutable, self.ty(e)));
                let range = self.range(e);
                self.lending.gives_place(mutable);
                self.call_into(
                    None,
                    callee,
                    Place::local(r),
                    vec![Operand::Move(Place::local(b)), i],
                    range,
                );
                Place::local(r).deref()
            }
            ExprKind::Index { base, index } => {
                let p = self.place(base);
                let p = if self.types.field_through_borrow(e) {
                    p.deref()
                } else {
                    p
                };
                let i = self.temp(Ty::Int);
                self.eval_into(i, index);
                let ok = self.temp(Ty::Bool);
                self.cfg.assign(
                    ok,
                    Rvalue::InBounds(Operand::Copy(Place::local(i)), p.clone()),
                );
                let range = self.range(e);
                self.cfg.push(crate::Statement::Assert {
                    cond: Operand::Copy(Place::local(ok)),
                    expected: true,
                    trap: crate::TrapClass::IndexOutOfBounds,
                    range,
                    parts: Vec::new(),
                });
                p.index(i)
            }
            // Text between two positions is what the prelude's `between` borrows
            // (`text.pos.1`), wherever it is written: a receiver (`s[a..].len()`) as under a
            // `&`.
            ExprKind::Slice { .. } if self.ty(e) == Ty::Str => {
                let text = self.temp(Ty::reference(false, Ty::Str));
                self.text_slice(text, e);
                Place::local(text).deref()
            }
            ExprKind::Slice {
                base,
                start,
                end,
                inclusive,
            } => self.slice_place(e, base, start, end, inclusive),
            _ => {
                let t = self.temp(self.value_ty(e));
                self.eval_into(t, e);
                Place::local(t)
            }
        }
    }

    /// `base[start..end]` as a place (`expr.slice.1`): a part of an array, a slice, or what a
    /// `Vec`'s `as_slice` (`as_mut_slice` where it is changed) gives, checked to be in bounds.
    fn slice_place(
        &mut self,
        e: ExprId,
        base: ExprId,
        start: Option<ExprId>,
        end: Option<ExprId>,
        inclusive: bool,
    ) -> Place {
        let range = self.range(e);
        let mut p = self.place(base);
        if self.types.field_through_borrow(e) {
            p = p.deref();
        }
        // Through `Index<Range>` and the like (`expr.index.trait.1`): `*base.index(a..b)`, the
        // impl checking the range.
        if let Some(callee @ moddil_sema::Callee::Trait { .. }) =
            self.types.index_callee(e).cloned()
        {
            let mutable = self
                .items
                .fns
                .get(callee.func())
                .is_some_and(|f| f.name == "index_mut");
            let base_ty = callee.args()[0].clone();
            let range_ty = callee.args()[1].clone();
            let b = self.temp(Ty::reference(mutable, base_ty));
            self.cfg.assign(b, Rvalue::Ref(mutable, p));
            let Ty::Adt(adt, ..) = range_ty else {
                unreachable!("a range type")
            };
            let mut fields: Vec<Operand> = [start, end]
                .into_iter()
                .flatten()
                .map(|x| self.operand(x, &[]))
                .collect();
            if inclusive {
                fields.push(Operand::Const(Const::Bool(false)));
            }
            let r_val = self.temp(range_ty);
            let path = self.items.adts[adt].path(0);
            self.cfg.assign(
                r_val,
                Rvalue::Aggregate(
                    crate::AggregateKind::Adt {
                        adt,
                        variant: 0,
                        path,
                    },
                    fields,
                ),
            );
            let r = self.temp(Ty::reference(mutable, self.ty(e)));
            self.lending.gives_place(mutable);
            self.call_into(
                None,
                callee,
                Place::local(r),
                vec![
                    Operand::Move(Place::local(b)),
                    Operand::Move(Place::local(r_val)),
                ],
                range,
            );
            return Place::local(r).deref();
        }
        if let Some(callee) = self.types.index_callee(e).cloned() {
            let mutable = self
                .items
                .fns
                .get(callee.func())
                .is_some_and(|f| f.name == "as_mut_slice");
            let base_ty = match self.ty(base) {
                Ty::Ref(_, t) => (*t).clone(),
                t => t,
            };
            let b = self.temp(Ty::reference(mutable, base_ty));
            self.cfg.assign(b, Rvalue::Ref(mutable, p));
            let r = self.temp(Ty::reference(mutable, self.ty(e)));
            self.lending.gives_place(mutable);
            self.call_into(
                None,
                callee,
                Place::local(r),
                vec![Operand::Move(Place::local(b))],
                range,
            );
            p = Place::local(r).deref();
        }
        let from = self.temp(Ty::Int);
        match start {
            Some(x) => self.eval_into(from, x),
            None => self
                .cfg
                .assign(from, Rvalue::Use(Operand::Const(Const::Int(0)))),
        }
        let to = self.temp(Ty::Int);
        match end {
            Some(x) if inclusive => {
                let last = self.temp(Ty::Int);
                self.eval_into(last, x);
                self.cfg.assign(
                    to,
                    Rvalue::Binary(
                        crate::BinOp::Add,
                        Operand::Copy(Place::local(last)),
                        Operand::Const(Const::Int(1)),
                    ),
                );
            }
            Some(x) => self.eval_into(to, x),
            None => self.cfg.assign(to, Rvalue::Len(p.clone())),
        }
        let ok = self.temp(Ty::Bool);
        self.cfg.assign(
            ok,
            Rvalue::SpanOk(
                Operand::Copy(Place::local(from)),
                Operand::Copy(Place::local(to)),
                p.clone(),
            ),
        );
        self.cfg.push(crate::Statement::Assert {
            cond: Operand::Copy(Place::local(ok)),
            expected: true,
            trap: crate::TrapClass::IndexOutOfBounds,
            range,
            parts: Vec::new(),
        });
        p.subslice(from, to)
    }

    /// The operand that uses the value at `place` of type `ty`: a copy for `Copy` types, a fresh
    /// reborrow for `&mut` borrows (so using one does not use it up), and otherwise a move.
    /// The value of the `assert` part `e`, held in `v`, as an operand, noting it as moved if
    /// it is moved away.
    pub(super) fn use_part(&mut self, e: ExprId, v: Local, ty: &Ty) -> Operand {
        let op = self.use_place(Place::local(v), ty);
        if matches!(&op, Operand::Move(p) if *p == Place::local(v)) {
            self.shown.moved(e);
        }
        op
    }

    pub(super) fn use_place(&mut self, place: Place, ty: &Ty) -> Operand {
        // A value of an `impl Trait` result whose bounds do not say `Copy` is moved, whatever
        // its hidden type (`type.impl.ret.1`).
        if self.opaque_move(&place) {
            return Operand::Move(place);
        }
        match &self.solver.norm(ty) {
            Ty::Ref(true, inner) => {
                let t = self.temp(Ty::Ref(true, inner.clone()));
                self.cfg.assign(t, Rvalue::Ref(true, place.deref()));
                Operand::Move(Place::local(t))
            }
            t if self.is_copy(t) => Operand::Copy(place),
            _ => Operand::Move(place),
        }
    }

    /// Whether `place` is all of a local of an `impl Trait` result type that is moved, not
    /// copied: the local's own, or, in a closure's body, its capture.
    fn opaque_move(&self, place: &Place) -> bool {
        if self.opaque_moves.is_empty() {
            return false;
        }
        self.opaque_moves.iter().any(|&l| {
            let own = self.locals[l.into_raw().into_u32() as usize]
                .is_some_and(|m| place.projection.is_empty() && place.local == m);
            own || self.captured.get(&l) == Some(place)
        })
    }

    /// Operand `e` of an operator, read through as many borrows as the checker found
    /// (`borrow.deref.2`): `r` in `r * 2.0`, for `r: &float`, is a copy of `*r`, taken here.
    pub(super) fn read_operand(&mut self, e: ExprId, later: &[ExprId]) -> Operand {
        let n = self.types.operand_derefs(e);
        let op = self.operand(e, later);
        if n == 0 {
            return op;
        }
        let place = match op {
            Operand::Copy(p) | Operand::Move(p) => p,
            Operand::Const(c) => {
                let t = self.temp(self.ty(e));
                self.cfg.assign(t, Rvalue::Use(Operand::Const(c)));
                Place::local(t)
            }
        };
        let place = (0..n).fold(place, |p, _| p.deref());
        let ty = self.read_ty(e);
        let t = self.temp(ty);
        self.cfg.assign(t, Rvalue::Use(Operand::Copy(place)));
        Operand::Copy(Place::local(t))
    }

    /// The type operand `e` of an operator is read as: its own, past the borrows it is read
    /// through (`borrow.deref.2`).
    pub(super) fn read_ty(&mut self, e: ExprId) -> Ty {
        let mut t = self.ty(e);
        for _ in 0..self.types.operand_derefs(e) {
            if let Ty::Ref(_, inner) = self.solver.norm(&t) {
                t = (*inner).clone();
            }
        }
        t
    }

    /// `e` as an operand. If an expression evaluated later (`later`) may assign to a local, a
    /// place's value is taken into a temporary first, so the operand keeps the value it had here.
    pub(super) fn operand(&mut self, e: ExprId, later: &[ExprId]) -> Operand {
        match self.found(e, later) {
            Found::Value(o) => o,
            Found::Place(place) => {
                let ty = self.ty(e);
                self.use_place(place, &ty)
            }
        }
    }

    /// `e` evaluated as far as an operand needs before it is used: its value, or, where it is
    /// a place that nothing in `later` may assign to, that place, which `use_place` then uses.
    pub(super) fn found(&mut self, e: ExprId, later: &[ExprId]) -> Found {
        if self.unit_conv(e).is_some() {
            let ty = self.ty(e);
            let t = self.temp(ty.clone());
            self.eval_into(t, e);
            return Found::Value(self.use_place(Place::local(t), &ty));
        }
        if self.types.decimal_literal(e).is_some() {
            let t = self.temp(self.ty(e));
            self.eval_into(t, e);
            return Found::Value(Operand::Move(Place::local(t)));
        }
        if self.uncoerced != Some(e)
            && let Some(w) = self.types.wrapped(e).cloned()
        {
            let t = self.temp(w);
            self.eval_into(t, e);
            return Found::Value(Operand::Move(Place::local(t)));
        }
        if let Some(target) = self.coercion(e) {
            let shared = matches!(target, Ty::Ref(false, _));
            let t = self.temp(target);
            self.eval_into(t, e);
            return Found::Value(if shared {
                Operand::Copy(Place::local(t))
            } else {
                Operand::Move(Place::local(t))
            });
        }
        // A borrow used as a borrow of what it dereferences to (`type.deref.coerce.1`): a local
        // holding a `&Rc<T>` passed as a `&T` goes through `deref` as `&x` does.
        if self.uncoerced != Some(e)
            && let Some((_, to)) = self.types.derefs().coercion(e).cloned()
        {
            let shared = matches!(to, Ty::Ref(false, _));
            let t = self.temp(to);
            self.eval_into(t, e);
            return Found::Value(if shared {
                Operand::Copy(Place::local(t))
            } else {
                Operand::Move(Place::local(t))
            });
        }
        if let Some((v, _)) = self.shown.awaited(e) {
            self.eval_into(v, e);
            // Used as any value is: moved if it is not `Copy`, so `assert(f(v))` with `f` taking
            // `v` gives it away, and the part's local is not dropped again after.
            let ty = self.ty(e);
            return Found::Value(self.use_part(e, v, &ty));
        }
        match self.hir.exprs[e].kind {
            ExprKind::Int(v) => {
                let t = self.items.plain(&self.ty(e));
                return Found::Value(Operand::Const(crate::int_const(&t, v)));
            }
            ExprKind::Float(ref text) => {
                let t = self.items.plain(&self.ty(e));
                return Found::Value(Operand::Const(crate::float_const(&t, text)));
            }
            ExprKind::Bool(v) => return Found::Value(Operand::Const(Const::Bool(v))),
            ExprKind::TargetIs(ref p) => {
                let p = p.clone();
                return Found::Value(Operand::Const(self.cfg.target_const(&p)));
            }
            ExprKind::Config(ref v) => {
                let v = match v {
                    ConfigValue::Bool(b) => Const::Bool(*b),
                    ConfigValue::Int(n) => Const::Int(*n),
                    ConfigValue::Str(s) => self.cfg.str_const(s),
                };
                return Found::Value(Operand::Const(v));
            }
            ExprKind::Unit => return Found::Value(Operand::Const(Const::Unit)),
            ExprKind::Char(c) => return Found::Value(Operand::Const(Const::Char(c))),
            ExprKind::Str(ref s) => {
                let s = s.clone();
                return Found::Value(Operand::Const(self.cfg.str_const(&s)));
            }
            _ => {}
        }
        if !later.iter().any(|&x| self.assigns(x))
            && let Some(place) = self.place_of(e)
        {
            return Found::Place(place);
        }
        let ty = self.ty(e);
        let t = self.temp(ty.clone());
        self.eval_into(t, e);
        Found::Value(if self.is_copy(&ty) {
            Operand::Copy(Place::local(t))
        } else {
            Operand::Move(Place::local(t))
        })
    }

    /// The operands of `xs`, evaluated left to right.
    pub(super) fn operands(&mut self, xs: &[ExprId]) -> Vec<Operand> {
        (0..xs.len())
            .map(|i| self.operand(xs[i], &xs[i + 1..]))
            .collect()
    }

    /// The place holding the value `e` matched: `e`'s own place if it is one (matching does not
    /// move it; bindings move or borrow its parts), otherwise a temporary.
    pub(super) fn scrutinee(&mut self, e: ExprId) -> Place {
        if let Some(p) = self.place_of(e) {
            return p;
        }
        let t = self.temp(self.value_ty(e));
        self.eval_into(t, e);
        Place::local(t)
    }
}
