//! Expressions: the type of each kind, checked against what is expected where it is known.

use crate::items::{LangTrait, LangType};
use moddil_cast::Fit;
use moddil_syntax::TextRange;
use moddil_syntax::target::ConfigValue;

use crate::hir::{Arm, ExprId, ExprKind};
use crate::{AdtId, Callee, Code, Diagnostic, Home, Item, Ty};

use super::finish::Deferred;
use super::{Checker, LoopCx, index};

impl Checker<'_> {
    /// Literal `e`'s type `t`, as a quantity if it is written with a unit (`unit.lit.1`).
    fn with_literal_unit(&mut self, e: ExprId, t: Ty) -> Ty {
        match self.body.units.get(&e) {
            Some(u) => Ty::quantity(t, u.clone()),
            None => t,
        }
    }

    /// `fmt"…"` (`expr.fmt.1`): each hole's type (or what a borrow in it points to) is
    /// `Display`, or `Debug` for `{e:?}`; and its spec fits it (`expr.fmt.spec.2`,
    /// `expr.fmt.spec.3`).
    pub(super) fn fmt(&mut self, pieces: &[crate::hir::FmtPiece]) {
        for p in pieces {
            let crate::hir::FmtPiece::Hole(h, spec) = p else {
                continue;
            };
            let tr = if spec.debug {
                LangTrait::Debug
            } else {
                LangTrait::Display
            };
            let t = self.infer(*h);
            // A quantity written in a unit is converted to it (`unit.fmt.1`).
            match &spec.unit {
                Some(crate::hir::FmtUnit::Named(u)) => self.fmt_in_unit(*h, &t, u),
                // Its own unit is known once its type is (`unit.fmt.2`).
                Some(crate::hir::FmtUnit::Own) => self.own_units.push((*h, t.clone())),
                None => {}
            }
            let t = match self.norm(&t) {
                Ty::Ref(_, x) => (*x).clone(),
                t => t,
            };
            // `{x:#?}`: written across lines by the prelude's `debug_pretty`
            // (`expr.fmt.debug.2`).
            let pretty = spec.debug && spec.prefix;
            if let Some(d) = &self.items.lang_ref(tr) {
                self.require(t.clone(), d.clone(), self.range(*h));
                if pretty && let Some(func) = self.items.prelude_fn("debug_pretty") {
                    self.out.fmt_calls.insert(
                        *h,
                        Callee::Fn {
                            func,
                            args: vec![t.clone()],
                        },
                    );
                } else if let Some((_, func)) = self.op_trait(tr, "fmt") {
                    self.out.fmt_calls.insert(
                        *h,
                        Callee::Trait {
                            func,
                            args: vec![t.clone()],
                        },
                    );
                }
            }
            let base = self.items.plain(&t.split_unit().0);
            let number = matches!(base, Ty::Int | Ty::Num(_));
            let float = matches!(base, Ty::Num(n) if n.is_float());
            let text = base == Ty::Str || base == self.items.string_ty();
            // A width or precision named `name$` is an `int`.
            for x in [spec.width_arg, spec.precision_arg].into_iter().flatten() {
                self.check(x, &Ty::Int);
            }
            let integer = matches!(base, Ty::Int) || (number && !float);
            let wrong = if spec.zero && !number {
                Some("`0` pads a number with zeros")
            } else if spec.plus && !number {
                Some("`+` writes a number's sign")
            } else if spec.radix.is_some() && !integer {
                Some("`x`, `X`, `b` and `o` write an integer's digits in base 16, 2 or 8")
            } else if spec.exponent.is_some() && !float {
                Some("`e` and `E` write a float in exponent form")
            } else if spec.has_precision() && !(float || text) {
                Some("a precision is a float's digits or how much of a text is written")
            } else if spec.has_precision() && text && spec.debug {
                Some("a precision cuts text written by `Display`, not by `Debug`")
            } else {
                None
            };
            if let Some(why) = wrong
                && !matches!(base, Ty::Error | Ty::Infer(_))
            {
                self.out
                    .diagnostics
                    .push(Diagnostic::error(Code::E0902, self.range(*h), why));
            }
        }
    }

    pub(super) fn infer_inner(&mut self, e: ExprId) -> Ty {
        let range = self.range(e);
        match &self.body.exprs[e].kind {
            ExprKind::Missing => Ty::Error,
            // An exact number until its type is known (`num.lit.1`): checked against it then.
            // With a unit, a quantity of it (`unit.lit.1`).
            &ExprKind::Int(v) => {
                self.literals.push((e, v));
                let t = self.solver.table.fresh_lit(crate::Lit::Int);
                self.with_literal_unit(e, t)
            }
            ExprKind::Float(_) => {
                let t = self.solver.table.fresh_lit(crate::Lit::Float);
                self.with_literal_unit(e, t)
            }
            ExprKind::Bool(_) | ExprKind::TargetIs(_) => Ty::Bool,
            ExprKind::Config(v) => match v {
                ConfigValue::Bool(_) => Ty::Bool,
                ConfigValue::Int(_) => Ty::Int,
                ConfigValue::Str(_) => Ty::reference(false, Ty::Str),
            },
            ExprKind::Unit => Ty::Unit,
            ExprKind::Char(_) => Ty::Char,
            ExprKind::Str(_) => Ty::reference(false, Ty::Str),
            ExprKind::Fmt(pieces) => {
                let pieces = pieces.clone();
                self.fmt(&pieces);
                self.items.string_ty()
            }
            ExprKind::Array(elements) => {
                let elements = elements.clone();
                let elem = match self.hints.built.take(e) {
                    Some(Ty::Array(t, _)) => (*t).clone(),
                    _ => self.solver.fresh_n(1).remove(0),
                };
                for &x in &elements {
                    self.check(x, &elem);
                }
                // An array of borrows is a view (`view.infect.1`), as a tuple of them is.
                let elem = self.norm(&elem);
                Ty::array(elem, Ty::Len(elements.len().fit::<i64>()))
            }
            ExprKind::Repeat(value, n) => {
                let (value, n) = (*value, n.clone());
                let t = match self.hints.built.take(e) {
                    Some(Ty::Array(t, _)) => {
                        self.check(value, &t);
                        (*t).clone()
                    }
                    _ => self.infer(value),
                };
                let t = self.norm(&t);
                // Each element is a copy of the one value, or a clone of it
                // (`expr.array.repeat.1`).
                if let Some(clone) = self.items.lang_ref(LangTrait::Clone) {
                    self.require(t.clone(), clone, self.range(value));
                }
                Ty::array(t, n)
            }
            &ExprKind::Index { base, index } => self.index(e, base, index),
            &ExprKind::Slice {
                base,
                start,
                end,
                inclusive,
            } => {
                let t = self.slice(e, base, start, end);
                // A position is between characters, so text is sliced up to one (`text.pos.1`).
                if inclusive && t == Ty::Str {
                    self.report(
                        Code::E0201,
                        range,
                        "text is sliced up to a position, not through one: write `a..b`",
                    );
                }
                t
            }
            ExprKind::RepeatN(..) => {
                self.report(
                    Code::E0201,
                    range,
                    "the length of an array is known when it is compiled: a literal or a const \
                     parameter (a `Vec` can be made with any length: `let v: Vec<T> = [x; n];`)",
                );
                Ty::Error
            }
            // Its value, of the type it declares (`generic.const.5`).
            &ExprKind::ConstParam(i) => match self.owner {
                Item::Fn(f) | Item::Closure(Home::Fn(f), _) => self.items.fns[f]
                    .generics
                    .params
                    .get(i.index())
                    .and_then(|p| p.const_ty.clone())
                    .unwrap_or(Ty::Int),
                _ => Ty::Int,
            },
            &ExprKind::ConstBlock(x) => self.infer(x),
            // In the refinement's `new`, whose type parameters are the refinement's.
            &ExprKind::Refine(x, t) => {
                let def = &self.items.types[t];
                let refined = Ty::Refined(t, def.name.as_str().into(), def.identity().into());
                let base = def.ty.clone();
                self.check(x, &base);
                refined
            }
            &ExprKind::Local(l) => self.out.local_types[index(l)].clone(),
            ExprKind::Fn { .. } | ExprKind::AssocFn { .. } | ExprKind::TraitFn { .. } => {
                self.out
                    .diagnostics
                    .push(Diagnostic::unsupported(range, "a function used as a value"));
                Ty::Error
            }
            ExprKind::Tuple(elements) => {
                let elements = elements.clone();
                let ts: Vec<Ty> = match self.hints.built.take(e) {
                    Some(Ty::Tuple(xs)) if xs.len() == elements.len() => elements
                        .iter()
                        .zip(xs.iter())
                        .map(|(&x, t)| {
                            self.check(x, t);
                            t.clone()
                        })
                        .collect(),
                    _ => elements.iter().map(|&x| self.infer(x)).collect(),
                };
                // A tuple holding a borrow is a view (`view.infect.1`).
                let ts: Vec<Ty> = ts.iter().map(|t| self.norm(t)).collect();
                Ty::tuple(ts)
            }
            // A `for` loop's borrow of the lender it was given by `&mut`: of what that points
            // to (`expr.for.lend.2`).
            &ExprKind::Ref { expr, .. } if self.out.field_derefs.contains(&e) => self.infer(expr),
            &ExprKind::Ref { mutable, expr } => self.borrow_expr(range, mutable, expr),
            &ExprKind::Deref(x) => self.deref_expr(e, x),
            ExprKind::Adt {
                adt,
                variant,
                fields,
                args,
            } => {
                let (adt, variant) = (*adt, *variant);
                let (fields, args) = (fields.clone(), args.clone());
                self.adt_expr(e, adt, variant, &fields, &args)
            }
            ExprKind::Field {
                base,
                name,
                name_range,
            } => {
                let (base, name, name_range) = (*base, name.clone(), *name_range);
                self.field(e, base, &name, name_range)
            }
            ExprKind::Call { callee, args } => {
                let (callee, args) = (*callee, args.clone());
                self.call(e, callee, &args)
            }
            ExprKind::MethodCall {
                receiver,
                name,
                name_range,
                generic_args,
                args,
            } => {
                let (receiver, name, name_range) = (*receiver, name.clone(), *name_range);
                let (generic_args, args) = (generic_args.clone(), args.clone());
                self.method_call(
                    e,
                    receiver,
                    &name,
                    name_range,
                    generic_args.as_deref(),
                    &args,
                )
            }
            ExprKind::Block { stmts, tail, .. } => {
                let (stmts, tail) = (stmts.clone(), *tail);
                self.block(&stmts, tail)
            }
            &ExprKind::If { cond, then, else_ } => self.if_expr(cond, then, else_),
            &ExprKind::Let { pat, init } => {
                let t = self.infer(init);
                self.check_pat(pat, &t, None);
                Ty::Bool
            }
            ExprKind::Match { scrutinee, arms } => {
                let (scrutinee, arms) = (*scrutinee, arms.clone());
                self.match_expr(e, scrutinee, &arms)
            }
            ExprKind::Select(arms) => {
                let arms = arms.clone();
                self.select_expr(&arms)
            }
            &ExprKind::Loop { body } => {
                self.loops.push(LoopCx {
                    id: e,
                    is_while: false,
                    ty: None,
                });
                self.check(body, &Ty::Unit);
                let cx = self.loops.pop().expect("the loop");
                // A loop without `break` never finishes.
                cx.ty.unwrap_or(Ty::Never)
            }
            &ExprKind::While { cond, body } => {
                self.check(cond, &Ty::Bool);
                self.loops.push(LoopCx {
                    id: e,
                    is_while: true,
                    ty: None,
                });
                self.check(body, &Ty::Unit);
                self.loops.pop();
                Ty::Unit
            }
            &ExprKind::Break { target, value } => self.break_expr(range, target, value),
            ExprKind::Continue { .. } | ExprKind::Halt(..) => Ty::Never,
            &ExprKind::Question(x) => self.question(e, x),
            &ExprKind::Pass(x) => self.pass(e, x),
            &ExprKind::Bang(x, _) => self.bang(e, x),
            &ExprKind::Fail(x) => self.fail(e, x),
            &ExprKind::Discard(x) => self.discard(x),
            ExprKind::Try { body, catch } => {
                let (body, catch) = (*body, catch.clone());
                self.try_expr(e, body, catch.as_deref())
            }
            ExprKind::With { handlers, body } => {
                let (handlers, body) = (handlers.clone(), *body);
                self.with_expr(e, &handlers, body)
            }
            ExprKind::AnonImpl { trait_ref, methods } => {
                let (trait_ref, methods) = (trait_ref.clone(), methods.clone());
                self.anon_impl(e, &trait_ref, &methods)
            }
            ExprKind::Closure {
                params, ret, body, ..
            } => {
                let (params, ret, body) = (params.clone(), ret.clone(), *body);
                self.closure_expr(e, &params, ret.as_ref(), body)
            }
            &ExprKind::Assert(cond) => {
                self.check(cond, &Ty::Bool);
                Ty::Unit
            }
            // `escape v` in a closure: `v` is the function's result (`expr.escape.1`).
            &ExprKind::Escape { value, .. } => {
                let ret = self.fn_ret.clone();
                self.check(value, &ret);
                Ty::Never
            }
            &ExprKind::Return(value) => self.return_expr(range, value),
            &ExprKind::Unary(op, x) => self.unary(e, op, x),
            &ExprKind::Binary(op, l, r) => {
                let lt = self.infer(l);
                let lt = self.read_through(l, &lt, true);
                self.binary(e, range, op, &lt, Some(l), r)
            }
            &ExprKind::Logic(_, l, r) => {
                self.check(l, &Ty::Bool);
                self.check(r, &Ty::Bool);
                Ty::Bool
            }
            ExprKind::Compare { first, rest } => {
                let (first, rest) = (*first, rest.clone());
                self.compare(e, first, &rest)
            }
            &ExprKind::Assign { target, op, value } => self.assign(e, target, op, value),
        }
    }

    /// `&x` or `&mut x`: a borrow of `expr`, which a `&mut` must be able to change.
    fn borrow_expr(&mut self, range: TextRange, mutable: bool, expr: ExprId) -> Ty {
        let t = self.infer(expr);
        if mutable {
            self.check_mutable(expr, "borrowed as `&mut`");
            if self.packed_field(expr) {
                self.report(
                    Code::E0231,
                    range,
                    "a packed struct's field is some of its bits, which a `&mut` cannot \
                     point to: assign the field instead",
                );
            }
        }
        match self.norm(&t) {
            // A shared borrow may point to a borrow (`borrow.type.1`); a `&mut` may
            // not, so that nothing writes a borrow that lives less in its place.
            Ty::Ref(..) if mutable => {
                self.report(
                    Code::E0309,
                    range,
                    "a `&mut` cannot point to a borrow, only a shared `&` can: to borrow \
                     what it points to, write `&mut *r`",
                );
                Ty::Error
            }
            Ty::Error => Ty::Error,
            t => Ty::reference(mutable, t),
        }
    }

    /// Whether `*` is defined for a value of type `t`: a borrow, or a type with `Deref`.
    fn derefs(&mut self, t: &Ty) -> bool {
        matches!(t, Ty::Ref(..))
            || self
                .op_trait(LangTrait::Deref, "deref")
                .is_some_and(|(tr, _)| self.solver.implements(t, &tr) != crate::traits::Answer::No)
    }

    /// `*x`: what a borrow or, in `unsafe`, a raw pointer points to, or what `Deref` gives.
    fn deref_expr(&mut self, e: ExprId, x: ExprId) -> Ty {
        let range = self.range(e);
        let t = self.infer(x);
        self.solver.table.default_literal(&t);
        // A refinement of a borrow is dereferenced as its base (`refine.view.1`), and so is one
        // of a type with `Deref` (`refine.base.1`): what it gives to change is a part of the
        // refined value, asked once it is changed (`refine.base.3`).
        let t = match self.norm(&t) {
            r @ Ty::Refined(..) => match self.items.plain(&r) {
                base @ (Ty::Ref(..) | Ty::Adt(..)) if self.derefs(&base) => base,
                _ => r,
            },
            t => t,
        };
        match t {
            Ty::Ref(_, t) => (*t).clone(),
            // A raw pointer, only in an `unsafe` block (`expr.unsafe.1`).
            Ty::Ptr(_, t) => {
                if !self.body.unsafe_derefs.contains(&e) {
                    self.report(
                        Code::E0218,
                        range,
                        "a raw pointer is dereferenced only in an `unsafe(\"why\") { … }` \
                         block",
                    );
                }
                (*t).clone()
            }
            Ty::Error => Ty::Error,
            Ty::Infer(_) => self.unknown(range, "to dereference it"),
            // Through `Deref` (`type.box.1`); `DerefMut` where it is changed.
            t @ Ty::Adt(..)
                if self
                    .op_trait(LangTrait::Deref, "deref")
                    .is_some_and(|(tr, _)| {
                        self.solver.implements(&t, &tr) != crate::traits::Answer::No
                    }) =>
            {
                match self.operator(e, range, "*", &t, (LangTrait::Deref, "deref")) {
                    Some(t) => {
                        if let Some(c) = self.out.calls.remove(&e) {
                            self.out.index_calls.insert(e, c);
                        }
                        t
                    }
                    None => Ty::Error,
                }
            }
            t => {
                let t = self.show(&t);
                self.report(
                    Code::E0205,
                    range,
                    format!("`*` is not defined for `{t}`: only a borrow can be dereferenced"),
                );
                Ty::Error
            }
        }
    }

    /// A struct or variant built from its fields' values (`fields`, by index): each of its
    /// field's type, and visible here.
    fn adt_expr(
        &mut self,
        e: ExprId,
        adt: AdtId,
        variant: u32,
        fields: &[(u32, ExprId)],
        args: &[Ty],
    ) -> Ty {
        let args: Vec<Ty> = args.iter().map(|a| self.instantiate(a)).collect();
        let mut ty = self.items.adts[adt].ty_with(adt, args);
        if let Some(x) = self.hints.built.take(e)
            && self.solver.can_unify(&ty, &x)
        {
            self.solver.unify(&ty, &x);
            // A field's error set (`E | B`) is of the types now known.
            ty = self.solver.deep(&ty);
        }
        let types = self.items.field_types(&ty, variant);
        for &(i, value) in fields {
            let t = self.open_assoc(&types[i as usize], self.range(value));
            self.check(value, &t);
            // A default of a type that names a type parameter is the one of the literal's type
            // arguments, those its own type does not name too (`item.struct.default.1`).
            if let Some(Callee::Fn { func, args }) = self.out.callee(value).cloned()
                && self.items.fns[func].is_default()
                && let Ty::Adt(_, _, given) = &ty
            {
                for (a, b) in args.iter().zip(given.iter()) {
                    self.solver.unify(a, b);
                }
            }
            if !self.items.adts[adt].is_enum && !self.body.made_roots.contains(&e) {
                self.field_visible(adt, i, self.range(value));
            }
        }
        ty
    }

    /// `return` or `return v`: `v`, or `()`, is the result of the function or closure.
    fn return_expr(&mut self, range: TextRange, value: Option<ExprId>) -> Ty {
        let ret = self.ret.clone();
        match value {
            Some(v) => {
                self.check(v, &ret);
            }
            None if !self.coerce(&Ty::Unit, &ret) => {
                let mut d = Diagnostic::error(
                    Code::E0201,
                    range,
                    format!("expected a value of type `{ret}` after `return`"),
                );
                if let Some(r) = self.ret_range {
                    d = d.with_label(r, "the return type");
                }
                self.out.diagnostics.push(d);
            }
            None => {}
        }
        Ty::Never
    }

    /// `target = value`, or `target op= value` (`expr.assign.compound.1`).
    fn assign(
        &mut self,
        e: ExprId,
        target: ExprId,
        op: Option<crate::hir::BinaryOp>,
        value: ExprId,
    ) -> Ty {
        // Assigning to a function is already reported.
        let lt = match self.body.exprs[target].kind {
            ExprKind::Fn { .. } | ExprKind::AssocFn { .. } | ExprKind::TraitFn { .. } => Ty::Error,
            _ => self.infer(target),
        };
        // A local declared without a value is given one by `=` (`stmt.let.uninit.1`).
        let late = op.is_none()
            && matches!(self.body.exprs[target].kind, ExprKind::Local(l) if self.late.contains(&l));
        // `r += 1` through a borrow is refused below, for its missing `*`.
        let through = op.is_some() && matches!(self.norm(&lt), Ty::Ref(..));
        if !late && !through {
            self.check_mutable(target, "assigned to");
        }
        match op {
            None => {
                self.check(value, &lt);
            }
            Some(op) => self.compound_assign(e, op, &lt, value),
        }
        Ty::Unit
    }

    /// `target op= value`, `target` of type `lt`: defined for the numbers and `bool`, and for a
    /// quantity or a type with the operator's trait when what the operator gives can be stored
    /// back.
    fn compound_assign(&mut self, e: ExprId, op: crate::hir::BinaryOp, lt: &Ty, value: ExprId) {
        use crate::hir::BinaryOp as Op;
        let range = self.range(e);
        let lt = self.norm(lt);
        match lt {
            Ty::Int | Ty::Num(_) | Ty::Bool | Ty::Error | Ty::Never => {
                self.binary(e, range, op, &lt, None, value);
            }
            // A quantity keeps its unit: what is added is converted to it (`unit.op.add.1`).
            Ty::Quantity(..) => self.stored_back(e, op, &lt, value, Code::E0224),
            // Through its operator trait (`expr.assign.compound.2`): `x = x + y`.
            Ty::Adt(..) if matches!(op, Op::Add | Op::Sub | Op::Mul | Op::Div | Op::Rem) => {
                self.stored_back(e, op, &lt, value, Code::E0201);
            }
            Ty::Infer(_) if self.solver.table.lit_kind(&lt).is_some() => {
                self.binary(e, range, op, &lt, None, value);
            }
            // A write through a borrow is written with `*` (`borrow.deref.2`).
            Ty::Ref(..) => {
                self.infer(value);
                self.report(
                    Code::E0205,
                    range,
                    format!(
                        "`{}=` writes through a borrow only with `*`: `*r {}= …`",
                        op.symbol(),
                        op.symbol()
                    ),
                );
            }
            // What the operator gives is the base's, to be checked: `x = x - y` would store
            // an unchecked value too (`refine.base.1`).
            Ty::Refined(..) => {
                self.infer(value);
                let base = self.items.plain(&lt);
                let (lt, base) = (self.show(&lt), self.show(&base));
                self.report(
                    Code::E0205,
                    range,
                    format!(
                        "`{}=` is not defined for the refined type `{lt}`: what `x {} y` \
                         gives is of type `{base}`, which may not be a `{lt}`. Make the new \
                         value with `{lt}::new(x {} y)`, which checks it",
                        op.symbol(),
                        op.symbol(),
                        op.symbol()
                    ),
                );
            }
            _ => {
                self.infer(value);
                let lt = self.show(&lt);
                self.report(
                    Code::E0205,
                    range,
                    format!(
                        "`{}=` is defined only for `int` and `bool`, not `{lt}`: write `x = x {} y`",
                        op.symbol(),
                        op.symbol()
                    ),
                );
            }
        }
    }

    /// `target op= value` as `target = target op value`: what the operator gives is stored in
    /// `target`, of type `lt` (`code` if it cannot be).
    fn stored_back(
        &mut self,
        e: ExprId,
        op: crate::hir::BinaryOp,
        lt: &Ty,
        value: ExprId,
        code: Code,
    ) {
        let range = self.range(e);
        let t = self.binary(e, range, op, lt, None, value);
        if t != Ty::Error && !self.coerce(&t, lt) {
            let (want, got) = (self.show(lt), self.show(&t));
            self.report(
                code,
                range,
                format!(
                    "`{}=` gives a `{got}`, which cannot be stored in a `{want}`",
                    op.symbol()
                ),
            );
        }
    }

    fn break_expr(&mut self, range: TextRange, target: ExprId, value: Option<ExprId>) -> Ty {
        let t = match value {
            Some(v) => self.infer(v),
            None => Ty::Unit,
        };
        let Some(at) = self.loops.iter().position(|l| l.id == target) else {
            return Ty::Never;
        };
        if self.loops[at].is_while {
            if value.is_some() {
                self.report(
                    Code::E0212,
                    range,
                    "only `loop` can be left with a value; `while` has type `()`",
                );
            }
            return Ty::Never;
        }
        match self.loops[at].ty.clone() {
            None => self.loops[at].ty = Some(t),
            Some(prev) => match self.join(&prev, &t) {
                Some(j) => self.loops[at].ty = Some(j),
                None => {
                    let (prev, t) = (self.show(&prev), self.show(&t));
                    self.report(
                        Code::E0201,
                        value.map_or(range, |v| self.range(v)),
                        format!(
                            "this loop's earlier `break` gives a `{prev}`, but this one gives a \
                             `{t}`"
                        ),
                    );
                }
            },
        }
        Ty::Never
    }

    /// Checks that the value of `base`, of which `e` is a part, may be changed for the part to
    /// be: `what` says to what end.
    fn check_through(&mut self, e: ExprId, base: ExprId, what: &str) {
        if !self.out.field_derefs.contains(&e) {
            self.check_mutable(base, what);
        } else if let Ty::Ref(false, _) = self.norm(&self.out.expr(base)) {
            self.report(
                Code::E0302,
                self.range(e),
                format!("this is behind a shared borrow (`&`), so it cannot be {what}"),
            );
        } else {
            self.check_unique(base);
        }
    }

    /// Reports why the place `e` cannot be changed, if it cannot: a local not declared `mut`
    /// (E0301), or a place reached through a shared borrow (E0302). `what` is how it would be
    /// changed: "assigned to", "borrowed as `&mut`".
    pub(super) fn check_mutable(&mut self, e: ExprId, what: &str) {
        let range = self.range(e);
        match self.body.exprs[e].kind {
            ExprKind::Local(l) => {
                let data = &self.body.locals[l];
                if !data.mutable {
                    let d = Diagnostic::error(
                        Code::E0301,
                        range,
                        format!(
                            "`{}` is not declared `mut`, so it cannot be {what}",
                            data.name
                        ),
                    )
                    .with_label(data.range, "declared here");
                    self.out.diagnostics.push(d);
                }
            }
            // Changing an element through `IndexMut`, or a box's value through `DerefMut`: the
            // indexed or dereferenced value is borrowed `&mut`; and a range of a type sliced
            // through `Index<Range>`.
            ExprKind::Index { base, .. } | ExprKind::Deref(base) | ExprKind::Slice { base, .. }
                if matches!(self.out.index_calls.get(&e), Some(Callee::Trait { .. })) =>
            {
                let bt = self.out.expr(base);
                let mut bt = match self.norm(&bt) {
                    Ty::Ref(_, t) => (*t).clone(),
                    t => t,
                };
                while matches!(bt, Ty::Refined(..)) {
                    bt = self.norm(&self.items.base(&bt));
                }
                let (name, method, how) = match self.body.exprs[e].kind {
                    ExprKind::Deref(_) => (LangTrait::DerefMut, "deref_mut", "through `*`"),
                    ExprKind::Slice { .. } => (LangTrait::IndexMut, "index_mut", "by a range"),
                    _ => (LangTrait::IndexMut, "index_mut", "by index"),
                };
                // `IndexMut` takes the index type `Index` did (`Index<Key>`).
                let idx: Vec<Ty> = self.out.index_calls[&e]
                    .args()
                    .iter()
                    .skip(1)
                    .cloned()
                    .collect();
                if let Some((mut tr, func)) = self.op_trait(name, method) {
                    if !idx.is_empty() {
                        tr.args = idx.clone().into();
                    }
                    if self.solver.implements(&bt, &tr) == crate::traits::Answer::No {
                        let s = self.show(&bt);
                        self.report(
                            Code::E0205,
                            range,
                            format!(
                                "`{s}` cannot be {what} {how}: it does not implement `{}`",
                                name.name()
                            ),
                        );
                        return;
                    }
                    self.require(bt.clone(), tr, range);
                    let mut args = vec![bt];
                    args.extend(idx);
                    self.out.index_calls.insert(e, Callee::Trait { func, args });
                }
                self.check_through(e, base, what);
            }
            // A field changed through `DerefMut` (`expr.field.deref.1`): a `Box`'s, not an
            // `Rc`'s.
            ExprKind::Field { base, .. }
                if let Some((callee, target)) = self.out.derefs.field(e).cloned() =>
            {
                let bt = callee.args()[0].clone();
                if let Some((tr, func)) = self.op_trait(LangTrait::DerefMut, "deref_mut") {
                    if self.solver.implements(&bt, &tr) == crate::traits::Answer::No {
                        let s = self.show(&bt);
                        self.report(
                            Code::E0205,
                            range,
                            format!(
                                "a field of `{s}`'s value cannot be {what}: `{s}` does not \
                                 implement `DerefMut`"
                            ),
                        );
                        return;
                    }
                    self.require(bt.clone(), tr, range);
                    let callee = Callee::Trait {
                        func,
                        args: vec![bt],
                    };
                    self.out.derefs.set_field(e, callee, target);
                }
                self.check_through(e, base, what);
            }
            // Part of a `Vec` changed: through its `as_mut_slice` (`expr.slice.1`).
            ExprKind::Slice { base, .. } if self.out.index_calls.contains_key(&e) => {
                let bt = self.out.expr(base);
                let mut bt = match self.norm(&bt) {
                    Ty::Ref(_, t) => (*t).clone(),
                    t => t,
                };
                // A refined `Vec` is sliced as its base (`refine.base.3`).
                while matches!(bt, Ty::Refined(..)) {
                    bt = self.norm(&self.items.base(&bt));
                }
                if let Some((func, args)) = self.items.inherent_method(&bt, "as_mut_slice") {
                    self.out.index_calls.insert(e, Callee::Fn { func, args });
                }
                self.check_through(e, base, what);
            }
            ExprKind::Field { base, .. }
            | ExprKind::Index { base, .. }
            | ExprKind::Slice { base, .. }
                if !self.out.field_derefs.contains(&e) =>
            {
                self.check_mutable(base, what);
            }
            ExprKind::Field { base: x, .. }
            | ExprKind::Index { base: x, .. }
            | ExprKind::Slice { base: x, .. }
            | ExprKind::Deref(x) => {
                let t = self.out.expr(x);
                match self.norm(&t) {
                    Ty::Ref(false, _) => self.report(
                        Code::E0302,
                        range,
                        format!("this is behind a shared borrow (`&`), so it cannot be {what}"),
                    ),
                    Ty::Ptr(false, _) => self.report(
                        Code::E0302,
                        range,
                        format!("this is behind a `*const` pointer, so it cannot be {what}"),
                    ),
                    Ty::Ref(true, _) => self.check_unique(x),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// `e` is a place that holds a `&mut` borrow something is changed through: the place is
    /// borrowed `&mut` on the way to it wherever a method gives it, an element through
    /// `IndexMut` (`slots[0].push(x)` of a `Vec<&mut Vec<int>>`) and a box's value through
    /// `DerefMut`, so that no shared borrow is on the way (E0302). A local that holds the
    /// borrow need not be `mut`: the borrow is the only way to what it points to.
    pub(super) fn check_unique(&mut self, e: ExprId) {
        match self.body.exprs[e].kind {
            ExprKind::Index { .. } | ExprKind::Deref(_) | ExprKind::Slice { .. }
                if self.out.index_calls.contains_key(&e) =>
            {
                self.check_mutable(e, "borrowed as `&mut`");
            }
            ExprKind::Field { .. } if self.out.derefs.field(e).is_some() => {
                self.check_mutable(e, "borrowed as `&mut`");
            }
            ExprKind::Field { base, .. }
            | ExprKind::Index { base, .. }
            | ExprKind::Slice { base, .. }
            | ExprKind::Deref(base) => self.check_unique(base),
            _ => {}
        }
    }

    /// An array literal where another type is expected (`expr.array.from.1`): made by the
    /// expected type's `FromArrayLiteral`, `from_array` for `[a, b]` and `from_repeat` for
    /// `[x; n]`. `None` when it is not one, so it is checked as an array.
    pub(super) fn array_literal(&mut self, e: ExprId, expected: &Ty) -> Option<Ty> {
        let target = self.norm(expected);
        let is_literal = matches!(
            self.body.exprs[e].kind,
            ExprKind::Array(_) | ExprKind::Repeat(..) | ExprKind::RepeatN(..)
        );
        if !is_literal || !matches!(target, Ty::Adt(..) | Ty::Param(..)) {
            return None;
        }
        let elem = self.solver.fresh_n(1).remove(0);
        let tr = self.items.lang_ref(LangTrait::FromArrayLiteral)?;
        let tr = crate::ty::TraitRef {
            args: std::sync::Arc::from([elem.clone()]),
            ..tr
        };
        let range = self.range(e);
        // The element type the expected type's impl gives, if one impl applies: so `[1, 2]` as a
        // `Vec<u8>` is of `u8`s, not of `int`s first.
        let _ = self.solver.implements(&target, &tr);
        match self.body.exprs[e].kind.clone() {
            ExprKind::Array(xs) => {
                for &x in &xs {
                    self.check(x, &elem);
                }
                let (_, f) = self.op_trait(LangTrait::FromArrayLiteral, "from_array")?;
                self.out.literal_calls.insert(
                    e,
                    Callee::Trait {
                        func: f,
                        args: vec![target.clone(), elem.clone(), Ty::Len(xs.len().fit::<i64>())],
                    },
                );
            }
            ExprKind::Repeat(x, _) | ExprKind::RepeatN(x, _) => {
                self.check(x, &elem);
                if let ExprKind::RepeatN(_, n) = self.body.exprs[e].kind {
                    self.check(n, &Ty::Int);
                }
                if let Some(clone) = self.items.lang_ref(LangTrait::Clone) {
                    self.require(elem.clone(), clone, range);
                }
                let (_, f) = self.op_trait(LangTrait::FromArrayLiteral, "from_repeat")?;
                self.out.literal_calls.insert(
                    e,
                    Callee::Trait {
                        func: f,
                        args: vec![target.clone(), elem.clone()],
                    },
                );
            }
            _ => return None,
        }
        self.require(target.clone(), tr, range);
        self.out.expr_types[index(e)] = target.clone();
        Some(target)
    }

    /// An integer literal where a `Wrapping<T>` is expected (`num.wrap.3`): a `T`, wrapped.
    pub(super) fn wrapped_literal(&mut self, e: ExprId, expected: &Ty) -> Option<Ty> {
        let target = self.norm(expected);
        let Ty::Adt(a, _, args) = &target else {
            return None;
        };
        if self.items.lang(LangType::Wrapping) != Some(*a) {
            return None;
        }
        let literal = match &self.body.exprs[e].kind {
            ExprKind::Int(_) => true,
            ExprKind::Unary(crate::hir::UnaryOp::Neg, x) => {
                matches!(self.body.exprs[*x].kind, ExprKind::Int(_))
            }
            _ => false,
        };
        if !literal {
            return None;
        }
        let inner = args.first()?.clone();
        self.check(e, &inner);
        self.out.wrapped.insert(e, target.clone());
        Some(target)
    }

    /// A number literal where a type implementing `FromDecimalLiteral` is expected
    /// (`num.lit.3`): made by the prelude's `__decimal_literal`, which calls the type's
    /// `from_decimal` with the literal's exact value, `units` × 10^-`scale`; compiling checks
    /// the type holds it exactly. E0204 if its digits do not fit an `int`.
    pub(super) fn decimal_literal(&mut self, e: ExprId, expected: &Ty) -> Option<Ty> {
        let target = self.norm(expected);
        // A unit literal where a quantity of such a type in its unit is expected is made the
        // same way, and is in its unit (`unit.lit.2`): `let p: Fixed<4>[USD] = 101.2550[USD]`.
        let written = match &self.body.exprs[e].kind {
            ExprKind::Unary(crate::hir::UnaryOp::Neg, x) => self.body.units.get(x),
            _ => self.body.units.get(&e),
        }
        .cloned();
        let (target, unit) = match (target, written) {
            (Ty::Quantity(b, u), Some(w)) => {
                let (u, w) = (self.solver.resolve_units(&u), self.solver.resolve_units(&w));
                if u != w {
                    return None;
                }
                ((*b).clone(), Some(u))
            }
            (t, None) => (t, None),
            _ => return None,
        };
        if !matches!(target, Ty::Adt(..) | Ty::Param(..)) {
            return None;
        }
        let (m, exp) = match &self.body.exprs[e].kind {
            ExprKind::Unary(crate::hir::UnaryOp::Neg, x) => {
                let (m, exp) = exact(&self.body.exprs[*x].kind)?;
                (m.checked_neg()?, exp)
            }
            kind => exact(kind)?,
        };
        let tr = self.items.lang_ref(LangTrait::FromDecimalLiteral)?;
        if !matches!(
            self.solver.implements(&target, &tr),
            crate::traits::Answer::Yes(_)
        ) {
            return None;
        }
        let f = self.items.prelude_fn("__decimal_literal")?;
        if let ExprKind::Unary(_, x) = self.body.exprs[e].kind {
            self.infer(x);
        }
        let range = self.range(e);
        let parts = if exp >= 0 {
            10i128
                .checked_pow(exp.unsigned_abs())
                .and_then(|p| m.checked_mul(p))
                .map(|u| (u, 0))
        } else {
            Some((m, i128::from(exp.unsigned_abs())))
        };
        match parts.and_then(|(u, s)| Some((i64::try_from(u).ok()?, i64::try_from(s).ok()?))) {
            Some((units, scale)) => {
                self.out
                    .decimal_literals
                    .push((e, target.clone(), units, scale));
                self.out.literal_calls.insert(
                    e,
                    Callee::Fn {
                        func: f,
                        args: vec![target.clone()],
                    },
                );
            }
            None => {
                let shown = self.show(&target);
                self.report(
                    Code::E0204,
                    range,
                    format!("this literal has more digits than a `{shown}` is made from: an `int`"),
                );
            }
        }
        self.require(target.clone(), tr, range);
        let ty = match unit {
            Some(u) => Ty::quantity(target, u),
            None => target,
        };
        self.out.expr_types[index(e)] = ty.clone();
        Some(ty)
    }

    /// A literal where a refined type is expected (`refine.lit.1`): a value of the refinement,
    /// which compiling checks.
    pub(super) fn refined_literal(&mut self, e: ExprId, expected: &Ty) -> Option<Ty> {
        let target = self.norm(expected);
        let Ty::Refined(..) = &target else {
            return None;
        };
        let literal = match &self.body.exprs[e].kind {
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Bool(_)
            | ExprKind::TargetIs(_)
            | ExprKind::Char(_)
            | ExprKind::Str(_) => true,
            ExprKind::Unary(crate::hir::UnaryOp::Neg, x) => {
                matches!(
                    self.body.exprs[*x].kind,
                    ExprKind::Int(_) | ExprKind::Float(_)
                )
            }
            _ => false,
        };
        if !literal {
            return None;
        }
        let base = self.items.plain(&target);
        let found = self.infer(e);
        if !self.coerce(&found, &base) {
            return None;
        }
        self.out.refined_literals.push((e, target.clone()));
        self.out.expr_types[index(e)] = target.clone();
        Some(target)
    }

    /// `base[a..b]` (`expr.slice.1`), looking through a borrow: a `[T]` place of an array, a
    /// slice, or what a type's `as_slice` gives (a `Vec`'s), its ends `int`s; or, with `StrPos`
    /// ends, the text between them (`text.pos.1`).
    pub(super) fn slice(
        &mut self,
        e: ExprId,
        base: ExprId,
        start: Option<ExprId>,
        end: Option<ExprId>,
    ) -> Ty {
        let t = self.infer(base);
        let mut bt = self.norm(&t);
        if let Ty::Ref(_, inner) = &bt {
            self.out.field_derefs.insert(e);
            bt = self.norm(inner);
        }
        while matches!(bt, Ty::Refined(..)) {
            bt = self.norm(&self.items.base(&bt));
        }
        let ends = |cx: &mut Self, t: &Ty| {
            for x in [start, end].into_iter().flatten() {
                cx.check(x, t);
            }
        };
        let text = self.items.string_ty();
        match &bt {
            Ty::Error => Ty::Error,
            Ty::Infer(_) => self.unknown(self.range(base), "to slice it"),
            Ty::Array(t, _) | Ty::Slice(t) => {
                ends(self, &Ty::Int);
                Ty::Slice(t.clone())
            }
            Ty::Str => {
                let pos = self.strpos_ty();
                ends(self, &pos);
                Ty::Str
            }
            t if *t == text => {
                let pos = self.strpos_ty();
                ends(self, &pos);
                Ty::Str
            }
            // Through `Index<Range>` and the like, for a type with an impl taking the range
            // (`expr.index.trait.1`).
            t if self.range_indexed(t, e, start, end) => {
                ends(self, &Ty::Int);
                self.range_index(e, t, start, end).unwrap_or(Ty::Error)
            }
            t => match self.items.inherent_method(t, "as_slice") {
                // Through its `as_slice`, or `as_mut_slice` where it is changed.
                Some((func, args)) => {
                    ends(self, &Ty::Int);
                    let ret = self.items.fns[func].ret.subst(&args);
                    self.out.index_calls.insert(e, Callee::Fn { func, args });
                    match ret {
                        Ty::Ref(_, inner) => (*inner).clone(),
                        _ => Ty::Error,
                    }
                }
                None => {
                    let t = self.show(t);
                    self.report(
                        Code::E0205,
                        self.range(e),
                        format!(
                            "`{t}` cannot be sliced: only arrays, slices, a `Vec` and text can"
                        ),
                    );
                    Ty::Error
                }
            },
        }
    }

    /// `base[a..b]` on a type `t` with an impl of `Index` for the range's type (`Range`,
    /// `RangeInclusive`, `RangeFrom`): the element type, the call recorded; `None` if it has
    /// none, or the range has no such type (`..b`, `..`).
    fn range_index(
        &mut self,
        e: ExprId,
        t: &Ty,
        start: Option<ExprId>,
        end: Option<ExprId>,
    ) -> Option<Ty> {
        let range_ty = self.range_ty(e, start, end)?;
        let out = self.operator_with(
            e,
            self.range(e),
            "[]",
            t,
            Some(&range_ty),
            (LangTrait::Index, "index"),
        )?;
        if let Some(c) = self.out.calls.remove(&e) {
            self.out.index_calls.insert(e, c);
        }
        Some(out)
    }

    /// The type of the range in `base[a..b]` at `e`: `Range`, `RangeInclusive` or `RangeFrom`
    /// (`..b` and `..` have none).
    fn range_ty(&self, e: ExprId, start: Option<ExprId>, end: Option<ExprId>) -> Option<Ty> {
        let ExprKind::Slice { inclusive, .. } = self.body.exprs[e].kind else {
            return None;
        };
        let name = match (start.is_some(), end.is_some(), inclusive) {
            (true, true, false) => LangType::Range,
            (true, true, true) => LangType::RangeInclusive,
            (true, false, _) => LangType::RangeFrom,
            _ => return None,
        };
        let adt = self.items.lang(name)?;
        Some(Ty::Adt(adt, name.name().into(), Vec::new().into()))
    }

    /// Whether `t` has an impl of `Index` for the range in `base[a..b]` at `e`.
    fn range_indexed(
        &mut self,
        t: &Ty,
        e: ExprId,
        start: Option<ExprId>,
        end: Option<ExprId>,
    ) -> bool {
        let Some(range_ty) = self.range_ty(e, start, end) else {
            return false;
        };
        let Some((mut tr, _)) = self.op_trait(LangTrait::Index, "index") else {
            return false;
        };
        tr.args = vec![range_ty].into();
        self.solver.implements(t, &tr) != crate::traits::Answer::No
    }

    /// The prelude's `StrPos`, a position in text (`text.pos.1`).
    fn strpos_ty(&self) -> Ty {
        match self.items.lang(LangType::StrPos) {
            Some(a) => Ty::Adt(a, "StrPos".into(), Vec::new().into()),
            None => Ty::Error,
        }
    }

    /// `base[index]` on an array or a slice (`expr.index.1`), looking through a borrow.
    pub(super) fn index(&mut self, e: ExprId, base: ExprId, index: ExprId) -> Ty {
        let t = self.infer(base);
        let mut bt = self.norm(&t);
        if let Ty::Ref(_, inner) = &bt {
            self.out.field_derefs.insert(e);
            bt = self.norm(inner);
        }
        // A refined value is indexed as its base (`refine.base.1`): a write to an element
        // is one to a part of it, checked once made (`refine.base.3`).
        while matches!(bt, Ty::Refined(..)) {
            bt = self.norm(&self.items.base(&bt));
        }
        match &bt {
            Ty::Error | Ty::Infer(_) | Ty::Array(..) | Ty::Slice(_) => {
                self.check(index, &Ty::Int);
            }
            _ => {}
        }
        match &bt {
            Ty::Error => Ty::Error,
            Ty::Infer(_) => self.unknown(self.range(base), "to index it"),
            Ty::Array(t, _) | Ty::Slice(t) => (**t).clone(),
            // Through `Index` (`expr.index.trait.1`); `IndexMut` where it is changed. The index
            // is an `int` unless it is of a type the impl takes (`Index<Key>`).
            _ => {
                let mut it = self.index_type(index);
                // A refined index is its base's (`refine.base.1`), unless the type is indexed
                // by the refinement itself (`Index<Port>`).
                if matches!(it, Ty::Refined(..))
                    && let Some((mut tr, _)) = self.op_trait(LangTrait::Index, "index")
                {
                    tr.args = vec![it.clone()].into();
                    if self.solver.implements(&bt, &tr) == crate::traits::Answer::No {
                        it = self.items.plain(&it);
                    }
                }
                let r = self.range(e);
                match self.operator_with(e, r, "[]", &bt, Some(&it), (LangTrait::Index, "index")) {
                    Some(t) => {
                        if let Some(c) = self.out.calls.remove(&e) {
                            self.out.index_calls.insert(e, c);
                        }
                        t
                    }
                    None => Ty::Error,
                }
            }
        }
    }

    /// The type of `index`, indexing a type through `Index`: an integer literal's, and one whose
    /// type is still to be inferred, is `int`.
    fn index_type(&mut self, index: ExprId) -> Ty {
        if matches!(self.body.exprs[index].kind, ExprKind::Int(_)) {
            self.check(index, &Ty::Int);
            return Ty::Int;
        }
        let it = self.infer(index);
        let it = self.norm(&it);
        if matches!(it, Ty::Infer(_)) {
            if !self.coerce(&it, &Ty::Int) {
                self.mismatch(index, &Ty::Int, &it);
            }
            return Ty::Int;
        }
        it
    }

    pub(super) fn field(
        &mut self,
        e: ExprId,
        base: ExprId,
        name: &str,
        name_range: TextRange,
    ) -> Ty {
        let t = self.infer(base);
        self.solver.table.default_literal(&t);
        let mut bt = self.norm(&t);
        // A refinement of a borrow is its base (`refine.view.1`).
        if let b @ Ty::Ref(..) = self.items.plain(&bt) {
            bt = b;
        }
        // Field access looks through a borrow.
        if let Ty::Ref(_, inner) = &bt {
            self.out.field_derefs.insert(e);
            bt = self.norm(inner);
        }
        // A refined value's fields are read as its base's (`refine.field.1`). One written, or
        // lent by `&mut`, is a part of it changed: asked once that is done (`refine.base.3`).
        let whole = std::mem::replace(&mut bt, Ty::Error);
        bt = self.items.plain(&whole);
        let mut found = match &bt {
            Ty::Error => return Ty::Error,
            Ty::Infer(_) => return self.unknown(self.range(base), "to read a field of it"),
            _ => self.field_of(&bt, name),
        };
        // A field of what the base dereferences to, through `Deref`, if it has none of its own
        // (`expr.field.deref.1`): a `Box`'s or an `Rc`'s value.
        if found.is_none()
            && let Some((through, target)) = self.deref_target(&bt)
            && let Some(f) = self.field_of(&target, name)
            && let Some((trait_ref, func)) = self.op_trait(LangTrait::Deref, "deref")
        {
            self.require(through.clone(), trait_ref, self.range(base));
            let callee = Callee::Trait {
                func,
                args: vec![through],
            };
            self.out.derefs.set_field(e, callee, target.clone());
            bt = target;
            found = Some(f);
        }
        match found {
            Some((i, t)) => {
                if let Ty::Adt(a, ..) = &bt {
                    self.field_visible(*a, i, name_range);
                }
                self.out.field_indices.insert(e, i);
                t
            }
            None => {
                let hint = match &bt {
                    Ty::Adt(..) => ": an enum's fields are reached by matching it",
                    _ => "",
                };
                let bt = self.show(&whole);
                self.report(
                    Code::E0107,
                    name_range,
                    format!("`{bt}` has no field called `{name}`{hint}"),
                );
                Ty::Error
            }
        }
    }

    /// Field `name` of a struct or tuple of type `t`: its index and type.
    fn field_of(&self, t: &Ty, name: &str) -> Option<(u32, Ty)> {
        match t {
            Ty::Tuple(ts) => name
                .parse::<usize>()
                .ok()
                .filter(|&i| i < ts.len())
                .map(|i| (i.fit::<u32>(), ts[i].clone())),
            Ty::Adt(a, ..) if !self.items.adts[*a].is_enum => {
                let def = self.items.variant(*a, 0);
                def.field(name)
                    .map(|i| (i, self.items.field_types(t, 0)[i as usize].clone()))
            }
            _ => None,
        }
    }

    pub(super) fn if_expr(&mut self, cond: ExprId, then: ExprId, else_: Option<ExprId>) -> Ty {
        self.check(cond, &Ty::Bool);
        let t1 = self.infer(then);
        let Some(else_) = else_ else {
            if !self.coerce(&t1, &Ty::Unit) {
                let t1 = self.show(&t1);
                self.report(
                    Code::E0201,
                    self.range(then),
                    format!(
                        "an `if` without `else` has type `()`, but this branch has type `{t1}`"
                    ),
                );
            }
            return Ty::Unit;
        };
        let t2 = self.infer(else_);
        match self.join(&t1, &t2) {
            Some(t) => t,
            None => {
                let (s1, s2) = (self.show(&t1), self.show(&t2));
                let d = Diagnostic::error(
                    Code::E0201,
                    self.range(else_),
                    format!(
                        "the branches of an `if` must have the same type: expected `{s1}`, found \
                         `{s2}`"
                    ),
                )
                .with_label(self.range(then), format!("this branch has type `{s1}`"));
                self.out.diagnostics.push(d);
                t1
            }
        }
    }

    pub(super) fn match_expr(&mut self, e: ExprId, scrutinee: ExprId, arms: &[Arm]) -> Ty {
        let st = self.infer(scrutinee);
        let mut result: Option<(Ty, ExprId)> = None;
        let errors_before = self.out.diagnostics.len();
        let mut broken = false;
        for arm in arms {
            broken |= self.has_missing(arm.pat);
            self.check_pat(arm.pat, &st, None);
            broken |= self.out.diagnostics.len() > errors_before;
            if let Some(g) = arm.guard {
                self.check(g, &Ty::Bool);
            }
            let t = self.infer(arm.body);
            result = match result {
                None => Some((t, arm.body)),
                Some((prev, first)) => match self.join(&prev, &t) {
                    Some(j) => Some((j, first)),
                    None => {
                        let (sp, st2) = (self.show(&prev), self.show(&t));
                        let d = Diagnostic::error(
                            Code::E0201,
                            self.range(arm.body),
                            format!(
                                "the arms of a `match` must have the same type: expected \
                                 `{sp}`, found `{st2}`"
                            ),
                        )
                        .with_label(self.range(first), format!("this arm has type `{sp}`"));
                        self.out.diagnostics.push(d);
                        Some((prev, first))
                    }
                },
            };
        }
        // Patterns with errors would make the analysis report noise.
        if !broken {
            self.deferred.push(Deferred::Match(e, st, arms.to_vec()));
        }
        result.map_or(Ty::Never, |(t, _)| t)
    }
}

impl Checker<'_> {
    /// `select { p = op => body, … }` (`task.select.1`): each operation is one a `select` can
    /// wait on (E0217), each pattern matches every value of its result (E0209), and the arms'
    /// values have one type.
    fn select_expr(&mut self, arms: &[crate::hir::SelectArm]) -> Ty {
        let mut result: Option<Ty> = None;
        for arm in arms {
            let t = self.infer(arm.op);
            let call = match self.body.exprs[arm.op].kind {
                ExprKind::Question(x) => x,
                _ => arm.op,
            };
            if !self.selectable(call) {
                self.report(
                    Code::E0217,
                    self.range(arm.op),
                    "a `select` arm waits on `rx.recv()`, `tx.send(v)`, `t.join()`, \
                     `stop_requested()` or a `#[selectable]` function",
                );
            }
            self.check_pat(arm.pat, &t, None);
            self.deferred
                .push(Deferred::Irrefutable(arm.pat, "a `select` arm"));
            let b = self.infer(arm.body);
            result = Some(match result {
                None => b,
                Some(prev) => match self.join(&prev, &b) {
                    Some(j) => j,
                    None => {
                        let (sp, sb) = (self.show(&prev), self.show(&b));
                        self.report(
                            Code::E0201,
                            self.range(arm.body),
                            format!(
                                "the arms of a `select` must have the same type: expected \
                                 `{sp}`, found `{sb}`"
                            ),
                        );
                        prev
                    }
                },
            });
        }
        result.unwrap_or(Ty::Never)
    }

    /// Whether call `e` is of one of the operations a `select` can wait on.
    fn selectable(&self, e: ExprId) -> bool {
        let Some(callee) = self.out.calls.get(&e) else {
            return false;
        };
        let sig = &self.items.fns[callee.func()];
        if sig.selectable {
            return true;
        }
        if !sig.is_intrinsic() {
            return false;
        }
        // The prelude's built-in operations that wait: a method of a channel's end or a task,
        // or `stop_requested`.
        let of = |name: LangType| match sig.container {
            crate::items::Container::Impl(k) => {
                let owner = self.items.impls[k].self_ty.adt();
                owner.is_some() && owner == self.items.lang(name)
            }
            _ => false,
        };
        match sig.name.as_str() {
            "recv" => of(LangType::Receiver),
            "send" => of(LangType::Sender),
            "join" => of(LangType::Task),
            "stop_requested" => self.items.prelude_fn("stop_requested") == Some(callee.func()),
            _ => false,
        }
    }
}

/// A number literal's exact value, `m` × 10^`exp`: an integer, or a fractional literal as
/// written (`1.25`, `2e-3`, or folded, `125e-2`).
fn exact(kind: &ExprKind) -> Option<(i128, i32)> {
    match kind {
        ExprKind::Int(v) => Some((v.to_i128()?, 0)),
        ExprKind::Float(text) => {
            let (digits, exp) = match text.find(['e', 'E']) {
                Some(i) => (&text[..i], text[i + 1..].parse::<i32>().ok()?),
                None => (text.as_str(), 0),
            };
            let (int, frac) = digits.split_once('.').unwrap_or((digits, ""));
            let m: i128 = format!("{int}{frac}").replace('_', "").parse().ok()?;
            Some((m, exp.checked_sub(i32::try_from(frac.len()).ok()?)?))
        }
        _ => None,
    }
}
