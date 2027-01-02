//! Quantities in expressions (`unit.op.*`, `unit.conv.*`, `unit.affine.*`): the units of
//! arithmetic and comparisons, and the conversions between units of one dimension, recorded on
//! the expressions whose values are converted and computed once the units are known.

use crate::items::{LangTrait, LangType};
use moddil_syntax::TextRange;

use super::Checker;
use crate::hir::{BinaryOp, ExprId, ExprKind, PatId, PatKind};
use crate::units::{Factor, UnitAtom, UnitTy};
use crate::{Code, Ty, UnitId};
use moddil_syntax::ast::IntValue;

/// A conversion found while checking, of expression `expr`'s value (of type `base` in unit
/// `from`) to unit `to`: of a point (applying offsets) or of a difference.
pub(super) struct Pending {
    expr: ExprId,
    base: Ty,
    from: UnitTy,
    to: UnitTy,
    point: bool,
    range: TextRange,
}

impl Checker<'_> {
    /// Records that `e`'s value, of type `base` in unit `from`, is converted to unit `to`.
    fn convert_unit(&mut self, e: ExprId, base: &Ty, from: &UnitTy, to: &UnitTy, point: bool) {
        if from == to {
            return;
        }
        // A block's value is reported at its tail.
        let mut at = e;
        while let ExprKind::Block { tail: Some(t), .. } = &self.body.exprs[at].kind {
            at = *t;
        }
        let range = self.range(at);
        self.unit_pending.push(Pending {
            expr: e,
            base: base.clone(),
            from: from.clone(),
            to: to.clone(),
            point,
            range,
        });
    }

    /// The units' names, for messages.
    fn show_unit(&self, u: &UnitTy) -> String {
        let u = self.solver.resolve_units(u);
        if u.is_one() {
            "a plain number".to_string()
        } else {
            format!("`{u:?}`")
        }
    }

    /// Each unit given for a unit parameter bounded by a dimension is of it (`unit.param.3`):
    /// a parameter of the function being checked in it is of the dimension that bounds it.
    pub(super) fn check_dim_reqs(&mut self) {
        for (t, want, range) in std::mem::take(&mut self.dim_reqs) {
            let Ty::Units(u) = self.solver.deep(&t) else {
                continue;
            };
            let u = self.solver.resolve_units(&u);
            let own = match self.owner {
                crate::Item::Fn(f) => Some(f),
                _ => None,
            };
            let mut got = crate::units::Dim::new();
            let mut known = true;
            for (a, e) in u.parts() {
                let d = match a {
                    UnitAtom::Named(i, _) => Some(self.items.units[*i].dim.clone()),
                    UnitAtom::Param(i, _) => own.and_then(|f| {
                        self.items.fns[f]
                            .generics
                            .params
                            .get(i.index())
                            .and_then(|p| p.dim.clone())
                    }),
                    _ => None,
                };
                match d {
                    Some(d) if crate::units::dim_mul(&mut got, &d, *e).is_some() => {}
                    _ => known = false,
                }
            }
            let name = |d: &crate::units::Dim| {
                self.items
                    .dimensions
                    .iter()
                    .find(|x| x.dim == *d)
                    .map_or_else(
                        || "another dimension".to_string(),
                        |x| format!("`{}`", x.name),
                    )
            };
            if !known {
                let shown = self.show_unit(&u);
                self.report(
                    Code::E0224,
                    range,
                    format!(
                        "this unit parameter takes a unit of {}, and {shown} is of no dimension \
                         known here: bound its parameter by one (`<U: Length>`)",
                        name(&want)
                    ),
                );
            } else if got != want {
                let shown = self.show_unit(&u);
                let (w, g) = (name(&want), name(&got));
                let g = if u.is_one() { "none".to_string() } else { g };
                self.report(
                    Code::E0224,
                    range,
                    format!("this unit parameter takes a unit of {w}, and {shown} is of {g}"),
                );
            }
        }
    }

    /// E0224: `what` needs `a` and `b` in one dimension.
    fn dimensions_differ(&mut self, range: TextRange, what: &str, a: &UnitTy, b: &UnitTy) {
        let (a, b) = (self.show_unit(a), self.show_unit(b));
        self.report(
            Code::E0224,
            range,
            format!("{what} needs one dimension, and these are {a} and {b}"),
        );
    }

    /// Whether `u` is a dimension's affine unit (`unit.affine.1`).
    fn affine(&self, u: &UnitTy) -> bool {
        let u = self.solver.resolve_units(u);
        self.items.is_affine(&u)
    }

    /// The finer of two units of one dimension, both known: the smaller, or, of two the same
    /// size, the first in the units' own order, so the answer does not depend on which operand
    /// is which (`unit.op.add.1`).
    fn finer(&self, a: &UnitTy, b: &UnitTy) -> bool {
        let (sa, sb) = (
            self.items.scale_of(a).magnitude(),
            self.items.scale_of(b).magnitude(),
        );
        sa < sb || (sa == sb && a <= b)
    }

    /// The base unit of dimension `u`'s, if it has one: of scale one and not affine.
    fn base_unit(&self, u: &UnitTy) -> Option<UnitTy> {
        let d = self.items.dim_of(u)?;
        let i = self.items.units.iter().position(|x| {
            x.dim == d && x.offset.is_none() && x.scale == crate::units::Scale::ONE
        })?;
        let i = UnitId::new(i);
        let name = self.items.units[i].name.as_str();
        Some(UnitTy::atom(UnitAtom::Named(i, name.into())))
    }

    /// `l op r` where an operand is a quantity (`unit.op.*`).
    pub(super) fn quantity_binary(
        &mut self,
        e: ExprId,
        range: TextRange,
        op: BinaryOp,
        Operands { l, lt, r, rt }: Operands<'_>,
    ) -> Ty {
        let (lb, lu) = self.norm(lt).split_unit();
        let lb = self.norm(&lb);
        let (rb, ru) = match rt {
            Some(t) => self.norm(&t).split_unit(),
            None if self.plain_literal(r) => {
                // A plain literal: of the left's base, with no unit.
                self.check(r, &lb);
                (lb.clone(), UnitTy::one())
            }
            None => {
                let t = self.infer(r);
                let t = self.read_through(r, &t, true);
                self.norm(&t).split_unit()
            }
        };
        let rb = self.norm(&rb);
        let builtin =
            matches!(lb, Ty::Int | Ty::Num(_)) || self.solver.table.lit_kind(&lb).is_some();
        let names = match op {
            BinaryOp::Add => (LangTrait::Add, "add"),
            BinaryOp::Sub => (LangTrait::Sub, "sub"),
            BinaryOp::Mul => (LangTrait::Mul, "mul"),
            BinaryOp::Div => (LangTrait::Div, "div"),
            BinaryOp::Rem => (LangTrait::Rem, "rem"),
            _ => {
                self.report(
                    Code::E0227,
                    range,
                    format!("`{}` is not defined on a quantity", op.symbol()),
                );
                return Ty::Error;
            }
        };
        // The bases: one number type, or the base's own operator.
        let base = if builtin {
            if !self.coerce(&rb, &lb) {
                self.mismatch(r, &lb, &rb);
                return Ty::Error;
            }
            lb.clone()
        } else {
            match self.operator_with(e, range, op.symbol(), &lb, Some(&rb), names) {
                Some(Ty::Error) | None => return Ty::Error,
                Some(t) => t,
            }
        };
        let (lu, ru) = (
            self.solver.resolve_units(&lu),
            self.solver.resolve_units(&ru),
        );
        let (la, ra) = (self.affine(&lu), self.affine(&ru));
        let unit = match op {
            BinaryOp::Add | BinaryOp::Sub | BinaryOp::Rem => {
                if lu.has_infer() || ru.has_infer() {
                    if !self.solver.unify_units(&lu, &ru) {
                        self.dimensions_differ(range, &format!("`{}`", op.symbol()), &lu, &ru);
                        return Ty::Error;
                    }
                    self.solver.resolve_units(&lu)
                } else if !self.items.converts(&ru, &lu) {
                    self.dimensions_differ(range, &format!("`{}`", op.symbol()), &lu, &ru);
                    return Ty::Error;
                } else if la || ra {
                    // Points and differences (`unit.affine.1`).
                    match (op, la, ra) {
                        // A point and a difference: a point, the difference in its scale.
                        (BinaryOp::Add | BinaryOp::Sub, true, false) => {
                            self.convert_unit(r, &rb, &ru, &lu, false);
                            lu
                        }
                        (BinaryOp::Add, false, true) if l.is_some() => {
                            self.convert_unit(l.expect("left"), &lb, &lu, &ru, false);
                            ru
                        }
                        // Two points apart: a difference, in the dimension's base unit.
                        (BinaryOp::Sub, true, true) => {
                            let Some(b) = self.base_unit(&lu) else {
                                self.report(
                                    Code::E0228,
                                    range,
                                    "the difference of two points is in their dimension's base \
                                     unit, and this dimension has none",
                                );
                                return Ty::Error;
                            };
                            let Some(l) = l else {
                                self.affine_misuse(range, op);
                                return Ty::Error;
                            };
                            self.convert_unit(l, &lb, &lu, &b, true);
                            self.convert_unit(r, &rb, &ru, &b, true);
                            b
                        }
                        _ => {
                            self.affine_misuse(range, op);
                            return Ty::Error;
                        }
                    }
                } else if lu == ru {
                    lu
                } else if let Some(target) = self.add_target(e, &lu)
                    && let Some(l) = l
                {
                    // The unit the sum is wanted in (`unit.op.add.1`).
                    self.convert_unit(l, &lb, &lu, &target, false);
                    self.convert_unit(r, &rb, &ru, &target, false);
                    target
                } else {
                    match l {
                        Some(l) if !self.finer(&lu, &ru) => {
                            self.convert_unit(l, &lb, &lu, &ru, false);
                            ru
                        }
                        _ => {
                            self.convert_unit(r, &rb, &ru, &lu, false);
                            lu
                        }
                    }
                }
            }
            BinaryOp::Mul | BinaryOp::Div => {
                if la || ra {
                    self.affine_misuse(range, op);
                    return Ty::Error;
                }
                let div = op == BinaryOp::Div;
                // A quotient of one dimension: both in the finer unit, then a plain number.
                if div
                    && !lu.has_vars()
                    && !ru.has_vars()
                    && lu != ru
                    && !lu.is_one()
                    && self.items.converts(&lu, &ru)
                    && let Some(l) = l
                {
                    if self.finer(&lu, &ru) {
                        self.convert_unit(r, &rb, &ru, &lu, false);
                    } else {
                        self.convert_unit(l, &lb, &lu, &ru, false);
                    }
                    UnitTy::one()
                } else {
                    let u = if div { lu.div(&ru) } else { lu.mul(&ru) };
                    // A product with no dimension left: a plain number, its scale applied
                    // (`unit.op.mul.2`).
                    if !u.has_vars()
                        && !u.is_one()
                        && self.items.dim_of(&u).is_some_and(|d| d.is_empty())
                    {
                        self.convert_unit(e, &base, &u, &UnitTy::one(), false);
                        UnitTy::one()
                    } else {
                        u
                    }
                }
            }
            _ => unreachable!("an arithmetic operator"),
        };
        Ty::quantity(base, unit)
    }

    /// The unit sum `e` is wanted in, if a type says (`let x: f64[m] = a + b`) and it is one of
    /// the operands' dimension (unit `u`'s).
    fn add_target(&mut self, e: ExprId, u: &UnitTy) -> Option<UnitTy> {
        let t = self.hints.sum.get(e)?;
        let t = self.solver.resolve_units(t);
        (!t.has_vars() && self.items.converts(u, &t) && !self.items.is_affine(&t)).then_some(t)
    }

    fn affine_misuse(&mut self, range: TextRange, op: BinaryOp) {
        self.report(
            Code::E0228,
            range,
            format!(
                "`{}` is not defined on a point of an affine unit: a point and a difference add, \
                 and two points subtract",
                op.symbol()
            ),
        );
    }

    /// The right operand of `op` on a plain number of type `lt`, if it is a quantity, inferred
    /// (`2.0 * x`); `None` if it is better checked against `lt`, a literal without a unit.
    pub(super) fn quantity_right(&mut self, op: BinaryOp, r: ExprId) -> Option<Ty> {
        let arith = matches!(
            op,
            BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem
        );
        if !arith || self.plain_literal(r) {
            return None;
        }
        let t = self.infer(r);
        let t = self.read_through(r, &t, true);
        Some(self.norm(&t))
    }

    /// Each operand of a comparison chain whose types are `ts`, if one is a quantity
    /// (`unit.op.add.1`): all in one dimension, converted to the finest unit among them. The
    /// types become their bases.
    pub(super) fn compare_units(&mut self, xs: &[ExprId], ts: &mut [Ty], range: TextRange) {
        let split: Vec<(Ty, UnitTy)> = ts.iter().map(|t| self.norm(t).split_unit()).collect();
        if split.iter().all(|(_, u)| u.is_one()) {
            return;
        }
        let units: Vec<UnitTy> = split
            .iter()
            .map(|(_, u)| self.solver.resolve_units(u))
            .collect();
        let mut target = units[0].clone();
        if units.iter().any(UnitTy::has_infer) {
            for u in &units[1..] {
                if !self.solver.unify_units(&target, u) {
                    self.dimensions_differ(range, "a comparison", &target, u);
                    return;
                }
            }
        } else {
            for u in &units[1..] {
                if !self.items.converts(u, &target) {
                    self.dimensions_differ(range, "a comparison", &target, u);
                    return;
                }
                if self.finer(u, &target) {
                    target = u.clone();
                }
            }
            let point = units.iter().any(|u| self.items.is_affine(u));
            for (k, u) in units.iter().enumerate() {
                self.convert_unit(xs[k], &split[k].0, u, &target, point);
            }
        }
        for (t, (b, _)) in ts.iter_mut().zip(split) {
            *t = b;
        }
    }

    /// `e`'s value, of type `found`, where a quantity of type `expected` is wanted
    /// (`unit.conv.1`): converted if both are quantities of one dimension in different units,
    /// with the same base. Whether it was.
    pub(super) fn unit_coercion(&mut self, e: ExprId, found: &Ty, expected: &Ty) -> bool {
        let (Ty::Quantity(fb, fu), Ty::Quantity(xb, xu)) = (self.norm(found), self.norm(expected))
        else {
            return false;
        };
        let (fu, xu) = (
            self.solver.resolve_units(&fu),
            self.solver.resolve_units(&xu),
        );
        if fu == xu || fu.has_infer() || xu.has_infer() || !self.items.converts(&fu, &xu) {
            return false;
        }
        if !self.solver.unify(&fb, &xb) {
            return false;
        }
        let point = self.items.is_affine(&fu) || self.items.is_affine(&xu);
        self.convert_unit(e, &fb, &fu, &xu, point);
        true
    }

    /// Computes each conversion's factor now the units are known (`unit.conv.1`): an integer's
    /// must be whole (E0225), and a type with no built-in arithmetic converts only to a unit of
    /// the same scale (E0226).
    pub(super) fn finish_unit_convs(&mut self) {
        for p in std::mem::take(&mut self.unit_pending) {
            let from = self.solver.resolve_units(&p.from);
            let to = self.solver.resolve_units(&p.to);
            if from == to || from.has_infer() || to.has_infer() || !self.items.converts(&from, &to)
            {
                continue;
            }
            let base = self.solver.deep(&p.base);
            // A `Simd` converts lane by lane, as its lanes' type does (`unit.simd.1`).
            let base = self.items.simd_lane(&base).unwrap_or(base);
            let conv = self.items.conversion(&from, &to, p.point);
            let identity = conv.factor == Factor::Exact(1, 1) && conv.offset.is_none();
            if identity {
                continue;
            }
            let int = match &base {
                Ty::Int => Some((
                    i128::from(i64::MIN),
                    i128::from(i64::MAX),
                    "int".to_string(),
                )),
                Ty::Num(n) if !n.is_float() => {
                    let (lo, hi) = n.literal_range();
                    Some((lo, hi, n.name().to_string()))
                }
                Ty::Num(_) => None,
                Ty::Error => continue,
                t => {
                    let t = t.clone();
                    self.report(
                        Code::E0226,
                        p.range,
                        format!(
                            "`{t}` has no built-in arithmetic, so it converts only between units \
                             of one scale, not from {} to {}",
                            self.show_unit(&from),
                            self.show_unit(&to)
                        ),
                    );
                    continue;
                }
            };
            if let Some((lo, hi, name)) = int {
                let whole = |f: Factor| f.as_int().filter(|n| *n >= lo && *n <= hi);
                let ok =
                    whole(conv.factor).is_some() && conv.offset.is_none_or(|o| whole(o).is_some());
                if !ok {
                    self.report(
                        Code::E0225,
                        p.range,
                        format!(
                            "an `{name}` in {} is not always a whole number of {}: convert it with \
                             `.to_unit::<[…]>(Round::…)`, which says how to round",
                            self.show_unit(&from),
                            self.show_unit(&to)
                        ),
                    );
                    continue;
                }
            }
            self.out.quantities.set_conv(p.expr, conv);
        }
    }
}

/// What a base's method does to a quantity's unit (`unit.method.1`).
#[derive(Clone, Copy)]
enum MethodUnit {
    /// It keeps it, and takes its other operands in it: `abs`, `min`, `clamp`.
    Keep,
    /// Its result, a number of another type, has the unit: `round::<int>(mode)`.
    Convert,
    /// Its result is the unit to a power: `sqrt`, `powi`.
    Power,
    /// It takes an angle, as radians, and gives a plain number: `sin`.
    Angle,
    /// It takes another operand in the unit, and gives a plain number: `atan2`.
    Ratio,
    /// It gives something with no unit: `is_nan`.
    Plain,
}

fn method_unit(name: &str, simd: bool) -> Option<MethodUnit> {
    // A `Simd`'s own (`unit.simd.1`): a reduction or lane is in the unit, a comparison takes
    // the other side in it, and a shuffle keeps it.
    if simd {
        match name {
            "sum" | "min_lane" | "max_lane" => return Some(MethodUnit::Convert),
            "eq" | "ne" | "lt" | "le" | "gt" | "ge" => return Some(MethodUnit::Ratio),
            "reverse" | "rotate_left" | "rotate_right" | "wrapping_add" | "wrapping_sub" => {
                return Some(MethodUnit::Keep);
            }
            "fract" | "round" | "to" | "checked_to" | "truncate" | "saturate" | "wrap" | "powi"
            | "sin" | "cos" | "tan" | "atan2" | "is_nan" | "is_finite" | "signum" => {
                return None;
            }
            _ => {}
        }
    }
    Some(match name {
        "abs" | "floor" | "ceil" | "trunc" | "fract" | "min" | "max" | "clamp" => MethodUnit::Keep,
        "round" | "to" | "checked_to" | "truncate" | "saturate" | "wrap" => MethodUnit::Convert,
        "sqrt" | "powi" => MethodUnit::Power,
        "sin" | "cos" | "tan" => MethodUnit::Angle,
        "atan2" => MethodUnit::Ratio,
        "is_nan" | "is_finite" | "signum" => MethodUnit::Plain,
        _ => return None,
    })
}

impl Checker<'_> {
    /// The unit argument of `name::<[u]>`, which it takes one of.
    fn unit_arg(
        &mut self,
        name: &str,
        name_range: TextRange,
        given: Option<&[Ty]>,
    ) -> Option<UnitTy> {
        if let Some([t]) = given {
            match self.norm(t) {
                Ty::Units(v) => return Some(self.solver.resolve_units(&v)),
                Ty::Error => return None,
                _ => {}
            }
        }
        self.report(
            Code::E0202,
            name_range,
            format!("`{name}` takes a unit: `{name}::<[cm]>`"),
        );
        None
    }

    /// A method call on a quantity, or a quantity's method on a number (`unit.method.*`): its
    /// type, or `None` if it is an ordinary method call (a trait's, `clone`).
    pub(super) fn quantity_method(
        &mut self,
        MethodCall {
            e,
            receiver,
            name,
            name_range,
            given,
            args,
        }: MethodCall<'_>,
        rt: &Ty,
    ) -> Option<Ty> {
        let rn = self.norm(rt);
        let through = matches!(rn, Ty::Ref(..));
        let inner = self.norm(rn.strip_ref());
        let (b, u) = inner.split_unit();
        self.solver.table.default_literal(&b);
        let b = self.norm(&b);
        let u = self.solver.resolve_units(&u);
        let call = QuantityCall {
            e,
            receiver,
            rt: &rn,
            name,
            name_range,
            given,
            args,
            through,
            b: &b,
            u: &u,
        };
        match name {
            // A plain number given a unit (`unit.with.1`): it is the same number.
            "with_unit" if u.is_one() && matches!(b, Ty::Int | Ty::Num(_) | Ty::Adt(..)) => {
                let Some(v) = self.unit_arg(name, name_range, given) else {
                    return Some(Ty::Error);
                };
                self.no_args(args);
                self.out.quantities.set_passthrough(e, through);
                Some(Ty::quantity(b, v))
            }
            "blend" if u.is_one() && self.items.mask_len(&b).is_some() => self.blend(&call),
            _ if u.is_one() => None,
            "to_unit" | "value_in" => {
                let Some(v) = self.unit_arg(name, name_range, given) else {
                    return Some(Ty::Error);
                };
                Some(self.in_unit(&call, &v))
            }
            "per_radian" => {
                self.no_args(args);
                Some(self.per_radian(&call))
            }
            _ => self.numbers_method(&call),
        }
    }

    /// A mask's `blend` (`unit.simd.1`): its operands are of the first's type, a quantity's unit
    /// included, so the second converts to the first's unit.
    fn blend(&mut self, call: &QuantityCall<'_>) -> Option<Ty> {
        let &QuantityCall {
            e,
            name,
            args,
            through,
            b,
            ..
        } = call;
        let [first, second] = args else {
            return None;
        };
        let t = self.infer(*first);
        let t = self.norm(&t);
        let (lanes, _) = t.split_unit();
        // As many lanes as the mask.
        if let (Ty::Adt(_, _, xs), Some(n)) = (&lanes, self.items.mask_len(b))
            && let Some(len) = xs.get(1)
        {
            self.solver.unify(len, &n);
        }
        let t = self.norm(&t);
        self.check(*second, &t);
        let (func, mut targs) = self.items.inherent_method(b, name)?;
        targs.push(self.items.simd_lane(&lanes).unwrap_or(Ty::Error));
        self.out
            .calls
            .insert(e, crate::check::Callee::Fn { func, args: targs });
        self.out.adjusts.insert(
            e,
            crate::traits::Adjust {
                deref: through,
                autoref: None,
            },
        );
        Some(t)
    }

    /// A quantity converted to the unit `v` (`to_unit`, `unit.to.1`), or its number in it
    /// (`value_in`, `unit.with.1`).
    fn in_unit(&mut self, call: &QuantityCall<'_>, v: &UnitTy) -> Ty {
        let &QuantityCall {
            e,
            receiver,
            name,
            args,
            through,
            b,
            u,
            ..
        } = call;
        let range = self.range(e);
        if !self.items.converts(u, v) {
            self.dimensions_differ(range, &format!("`{name}`"), u, v);
            return Ty::Error;
        }
        let point = self.items.is_affine(u) || self.items.is_affine(v);
        let result = if name == "to_unit" {
            Ty::quantity(b.clone(), v.clone())
        } else {
            b.clone()
        };
        // With a rounding mode, an `int`'s (`unit.to.1`).
        if let [mode] = args {
            let mode_ty = self.round_ty();
            self.check(*mode, &mode_ty);
            let integer = matches!(b, Ty::Num(n) if !n.is_float());
            if *b != Ty::Int && !(integer && super::widens(b, &Ty::Int)) {
                let why = if integer {
                    format!(
                        "a rounding mode converts a quantity of `int` or of an integer type an \
                         `int` holds, and `{}` is not one",
                        self.show(b)
                    )
                } else {
                    "a float converts without a rounding mode".to_string()
                };
                self.report(Code::E0226, range, why);
                return Ty::Error;
            }
            let conv = self.items.conversion(u, v, point);
            let Factor::Exact(n, d) = conv.factor else {
                self.report(
                    Code::E0225,
                    range,
                    "this conversion is not by a ratio of whole numbers",
                );
                return Ty::Error;
            };
            if conv.offset.is_some() {
                self.report(
                    Code::E0228,
                    range,
                    "a point of an affine unit converts without a rounding mode",
                );
                return Ty::Error;
            }
            let sized = (*b != Ty::Int).then(|| b.clone());
            self.out.quantities.set_rescale(e, (n, d), through, sized);
            return result;
        }
        self.no_args(args);
        // Through a borrow, the value read is converted, not the borrow.
        let at = if through { e } else { receiver };
        self.convert_unit(at, b, u, v, point);
        self.out.quantities.set_passthrough(e, through);
        result
    }

    /// An angle-bearing quantity's number per radian (`unit.angle.2`).
    fn per_radian(&mut self, call: &QuantityCall<'_>) -> Ty {
        let &QuantityCall {
            e,
            receiver,
            through,
            b,
            u,
            ..
        } = call;
        let (Some(angle), Some(rad)) = (self.items.angle(), self.items.radian()) else {
            return Ty::Error;
        };
        let one_angle = crate::units::Dim::from([(angle, crate::units::Ratio::ONE)]);
        let mut rest = UnitTy::one();
        let mut k = crate::units::Ratio::ZERO;
        for (a, x) in u.parts() {
            let is_angle = matches!(a, UnitAtom::Named(i, _)
                if self.items.units[*i].dim == one_angle);
            if is_angle {
                k = k.add(*x).unwrap_or(k);
            } else {
                rest = rest.mul(&UnitTy::atom(a.clone()).pow(*x));
            }
        }
        if k.is_zero() {
            self.report(
                Code::E0227,
                self.range(e),
                "`per_radian` takes a quantity with an angle in its unit",
            );
            return Ty::Error;
        }
        let rad = UnitTy::atom(UnitAtom::Named(rad, "rad".into())).pow(k);
        let at = if through { e } else { receiver };
        self.convert_unit(at, b, u, &rest.mul(&rad), false);
        self.out.quantities.set_passthrough(e, through);
        Ty::quantity(b.clone(), rest)
    }

    /// Reports `why` a quantity's method call is refused, its arguments checked for their own
    /// errors.
    fn refused(&mut self, call: &QuantityCall<'_>, code: Code, why: String) {
        for &a in call.args {
            self.infer(a);
        }
        self.report(code, call.name_range, why);
    }

    /// A call of a method of the quantity's number, whose result keeps or changes its unit;
    /// `None` if it is a trait's.
    fn numbers_method(&mut self, call: &QuantityCall<'_>) -> Option<Ty> {
        let &QuantityCall {
            e,
            name,
            name_range,
            given,
            args,
            through,
            b,
            u,
            ..
        } = call;
        let range = self.range(e);
        let simd = self.items.simd_lane(b).is_some();
        let Some(kind) = method_unit(name, simd) else {
            // A trait's method (`clone`, `cmp`) is the ordinary call's.
            let found = self.solver.lookup_method(call.rt, name);
            if found.is_ok_and(|p| p.is_some()) {
                return None;
            }
            let why = format!(
                "`{}` has no `{name}`: a quantity has the methods that keep or change its unit \
                 sensibly, and its number in a unit is `value_in::<[u]>()`",
                self.show(call.rt)
            );
            self.refused(call, Code::E0227, why);
            return Some(Ty::Error);
        };
        if self.items.is_affine(u) {
            let why = format!("`{name}` is not defined on a point of an affine unit");
            self.refused(call, Code::E0228, why);
            return Some(Ty::Error);
        }
        // A number's method, or a `Simd`'s with the `Simd`'s own arguments first.
        let found = if simd {
            self.items.inherent_method(b, name)
        } else {
            self.items.builtin_method(b, name).map(|f| (f, Vec::new()))
        };
        let Some((func, parent)) = found else {
            let why = format!("`{}` has no `{name}`", self.show(call.rt));
            self.refused(call, Code::E0227, why);
            return Some(Ty::Error);
        };
        let sig = &self.items.fns[func];
        let own = sig.generics.params.len() - sig.generics.parent as usize;
        let self_kind = sig.self_kind;
        let mut targs = parent;
        targs.extend(self.own_args(given, own, name_range, name));
        let (params, ret) = self.instantiate_sig(func, &targs, range);
        let Some((rest, ret)) = self.with_units(call, kind, params.get(1..).unwrap_or(&[]), ret)
        else {
            return Some(Ty::Error);
        };
        let autoref = match self_kind {
            Some(crate::items::SelfKind::Ref) if !through => Some(false),
            Some(crate::items::SelfKind::RefMut) => Some(true),
            _ => None,
        };
        let deref = through && !matches!(self_kind, Some(crate::items::SelfKind::Ref));
        self.out
            .adjusts
            .insert(e, crate::traits::Adjust { deref, autoref });
        self.out.calls.insert(
            e,
            crate::check::Callee::Fn {
                func,
                args: targs.clone(),
            },
        );
        self.args(e, range, func, &rest, args);
        self.fallible_call(e, func, &targs, range);
        Some(self.norm(&ret))
    }

    /// The types of a method's arguments after the receiver, `others` as the number's method has
    /// them, and of its result, `ret`, with the units `kind` gives them. `None` once it has
    /// reported why the quantity's unit is not one the method takes.
    fn with_units(
        &mut self,
        call: &QuantityCall<'_>,
        kind: MethodUnit,
        others: &[Ty],
        ret: Ty,
    ) -> Option<(Vec<Ty>, Ty)> {
        let &QuantityCall { name, b, u, .. } = call;
        let lift = |t: &Ty| match t == b {
            true => Ty::quantity(b.clone(), u.clone()),
            false => t.clone(),
        };
        let plain = others.to_vec();
        Some(match kind {
            MethodUnit::Keep => (others.iter().map(lift).collect(), lift(&ret)),
            MethodUnit::Convert => (plain, Ty::quantity(ret, u.clone())),
            MethodUnit::Plain => (plain, ret),
            MethodUnit::Ratio => (others.iter().map(lift).collect(), ret),
            MethodUnit::Angle => {
                let rad = self
                    .items
                    .radian()
                    .map(|r| UnitTy::atom(UnitAtom::Named(r, "rad".into())))
                    .filter(|rad| self.items.converts(u, rad));
                let Some(rad) = rad else {
                    let what = self.show_unit(u);
                    let why = format!("`{name}` takes an angle, and this is {what}");
                    self.refused(call, Code::E0227, why);
                    return None;
                };
                if call.through {
                    let why =
                        format!("`{name}` of an angle behind a borrow is written `(*x).{name}()`");
                    self.refused(call, Code::E0227, why);
                    return None;
                }
                self.convert_unit(call.receiver, b, u, &rad, false);
                (plain, ret)
            }
            MethodUnit::Power => {
                let literal = call.args.first().map(|a| &self.body.exprs[*a].kind);
                let k = match literal {
                    _ if name == "sqrt" => crate::units::Ratio::new(1, 2),
                    Some(ExprKind::Int(v)) => v.to_i128().map(crate::units::Ratio::int),
                    _ => None,
                };
                let Some(k) = k else {
                    let why = "`powi` of a quantity takes a literal exponent, its unit's power";
                    self.refused(call, Code::E0227, why.to_string());
                    return None;
                };
                let Some(powered) = u.pow_checked(k) else {
                    let why = format!(
                        "a unit's power is at most {} either way, and this gives more",
                        crate::units::Ratio::MAX_POWER
                    );
                    self.refused(call, Code::E0227, why);
                    return None;
                };
                (plain, Ty::quantity(ret, powered))
            }
        })
    }

    /// The prelude's `Round`, as a type.
    fn round_ty(&self) -> Ty {
        self.prelude_adt(LangType::Round, Vec::new())
    }

    /// Infers `args`, which a call takes none of (E0202 if there are some).
    fn no_args(&mut self, args: &[ExprId]) {
        for &a in args {
            self.infer(a);
            self.report(Code::E0202, self.range(a), "this takes no arguments");
        }
    }
}

impl Checker<'_> {
    /// Hole `h`, of type `t`, written in unit `u` (`unit.fmt.1`): a quantity of `u`'s dimension,
    /// converted to it.
    pub(super) fn fmt_in_unit(&mut self, h: ExprId, t: &Ty, u: &UnitTy) {
        let range = self.range(h);
        let t = self.norm(t);
        if let Ty::Ref(..) = t {
            self.report(
                Code::E0227,
                range,
                "a quantity written in a unit is written by value: `{*x:[u]}`",
            );
            return;
        }
        let (b, from) = t.split_unit();
        let from = self.solver.resolve_units(&from);
        if from.has_infer() {
            self.solver.unify_units(&from, u);
            return;
        }
        if !self.items.converts(&from, u) {
            self.dimensions_differ(range, "writing it in a unit", &from, u);
            return;
        }
        let point = self.items.is_affine(&from) || self.items.is_affine(u);
        self.convert_unit(h, &b, &from, u, point);
    }
}

impl Checker<'_> {
    /// The unit of each hole written with its own (`{x:[_]}`, `unit.fmt.2`), now its type is
    /// known: the text written after it, or E0227 if the unit is not one known here.
    pub(super) fn finish_own_units(&mut self) {
        for (h, t) in std::mem::take(&mut self.own_units) {
            let t = match self.solver.deep(&t) {
                Ty::Ref(_, x) => (*x).clone(),
                t => t,
            };
            let (_, u) = t.split_unit();
            let u = self.solver.resolve_units(&u);
            if u.has_vars() {
                self.report(
                    Code::E0227,
                    self.range(h),
                    format!("its unit, `{u:?}`, is not known here: name one, `{{x:[m]}}`"),
                );
            } else if !u.is_one() {
                self.out.quantities.set_hole(h, format!(" {u:?}"));
            }
        }
    }
}

impl Checker<'_> {
    /// The prelude's struct or enum `name`, with type arguments `args`.
    fn prelude_adt(&self, name: LangType, args: Vec<Ty>) -> Ty {
        match self.items.lang(name) {
            Some(a) => self.items.adts[a].ty_with(a, args),
            None => Ty::Error,
        }
    }

    /// `s.parse_quantity::<f64[m]>()` on a `&str` (`unit.parse.1`): the text as a quantity of
    /// that type, in any declared unit of its dimension, or `UnitParseError`. The units and how
    /// each converts are a table the call is given; `None` if the receiver is not text.
    pub(super) fn parse_quantity(
        &mut self,
        e: ExprId,
        rt: &Ty,
        name_range: TextRange,
        given: Option<&[Ty]>,
        args: &[ExprId],
    ) -> Option<Ty> {
        let text = Ty::reference(false, Ty::Str);
        if !self.solver.can_unify(rt, &text) {
            return None;
        }
        self.no_args(args);
        let range = self.range(e);
        let q = match given {
            Some([t]) => self.norm(t),
            _ => {
                self.report(
                    Code::E0202,
                    name_range,
                    "`parse_quantity` takes the quantity type: `parse_quantity::<f64[m]>()`",
                );
                return Some(Ty::Error);
            }
        };
        let (b, to) = q.split_unit();
        let to = self.solver.resolve_units(&to);
        let decimal = self
            .items
            .lang_ref(LangTrait::FromDecimalLiteral)
            .is_some_and(|tr| {
                matches!(b, Ty::Adt(..))
                    && matches!(
                        self.solver.implements(&b, &tr),
                        crate::traits::Answer::Yes(_)
                    )
            });
        let how = match &b {
            Ty::Int => ParseAs::Int(None),
            Ty::Num(crate::Num::F64) => ParseAs::Float(None),
            Ty::Num(n) if n.is_float() => ParseAs::Float(Some(b.clone())),
            Ty::Num(_) => ParseAs::Int(Some(b.clone())),
            _ if decimal => ParseAs::Decimal(b.clone()),
            _ => {
                self.report(
                    Code::E0226,
                    range,
                    "`parse_quantity` gives a quantity of a number type, or of a type made from \
                     a decimal literal (`FromDecimalLiteral`)",
                );
                return Some(Ty::Error);
            }
        };
        let int = matches!(how, ParseAs::Int(_));
        let Some(dim) = self.items.dim_of(&to).filter(|_| !to.is_one()) else {
            self.report(
                Code::E0227,
                range,
                "`parse_quantity` gives a quantity of a unit written out",
            );
            return Some(Ty::Error);
        };
        let mut table = String::new();
        let mut seen = std::collections::HashSet::new();
        for (i, def) in self.items.units.entries() {
            if def.dim != dim || !seen.insert(def.name.clone()) {
                continue;
            }
            let from = UnitTy::atom(UnitAtom::Named(i, def.name.as_str().into()));
            let conv = self.items.conversion(&from, &to, true);
            // A type without built-in arithmetic converts between units of one scale only
            // (`unit.conv.3`).
            if matches!(how, ParseAs::Decimal(_))
                && (conv.offset.is_some() || !matches!(conv.factor, Factor::Exact(1, 1)))
            {
                continue;
            }
            let line = parse_line(&def.name, conv, int);
            if let Some(l) = line {
                table.push_str(&l);
            }
        }
        let err = self.prelude_adt(LangType::UnitParseError, Vec::new());
        self.out.quantities.set_parse(e, table, how);
        Some(self.prelude_adt(LangType::Result, vec![q, err]))
    }
}

/// How `parse_quantity` reads a quantity's number (`unit.parse.1`): as an `int` or an `f64`,
/// converted to a sized type if one is given, or made by a `FromDecimalLiteral` type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseAs {
    /// An `int`, by whole factors; then `checked_to` the type given.
    Int(Option<Ty>),
    /// An `f64`; then `checked_to` the type given.
    Float(Option<Ty>),
    /// Made by the type's `from_decimal`, in a unit of the quantity's scale.
    Decimal(Ty),
}

/// A unit's line of a `parse_quantity` table (`name,kind,factor,offset`): its value multiplied
/// (`m`) or divided (`d`) by a whole factor, or multiplied by a float (`f`), then the offset, if
/// any, added; as the conversion does (`unit.conv.2`). An `int`'s, only if it converts by a
/// whole factor and offset.
fn parse_line(name: &str, conv: crate::units::UnitConv, int: bool) -> Option<String> {
    let (kind, factor) = match conv.factor {
        Factor::Exact(n, 1) => ("m", n.to_string()),
        _ if int => return None,
        Factor::Exact(1, d) => ("d", d.to_string()),
        f => ("f", format!("{:?}", f.to_f64())),
    };
    let offset = match conv.offset {
        None => String::new(),
        Some(o) if int => o.as_int()?.to_string(),
        Some(o) => format!("{:?}", o.to_f64()),
    };
    Some(format!("{name},{kind},{factor},{offset}\n"))
}

impl Checker<'_> {
    /// Pattern `p`, an integer literal or range, where a value of type `expected` is matched,
    /// either written with a unit (`unit.pat.1`): a quantity's pattern is written with a unit
    /// of its dimension (E0224), its value converted to the quantity's by a whole factor
    /// (E0225), and checked against its base.
    pub(super) fn quantity_pat(&mut self, p: PatId, expected: &Ty) {
        let range = self.body.pats[p].range;
        let (b, su) = self.norm(expected).split_unit();
        let su = self.solver.resolve_units(&su);
        let (lo, hi, inclusive) = match self.body.pats[p].kind {
            PatKind::Int(v) => (v, None, true),
            PatKind::Range {
                lo, hi, inclusive, ..
            } => (lo, hi, inclusive),
            _ => return,
        };
        let (lu, hu) = self.body.pat_units.get(&p).cloned().unwrap_or((None, None));
        let (lu, hu) = (
            lu.unwrap_or_else(UnitTy::one),
            hu.unwrap_or_else(UnitTy::one),
        );
        let convert = |this: &mut Self, v: IntValue, u: &UnitTy| -> Option<IntValue> {
            if *u == su {
                return Some(v);
            }
            if !this.items.converts(u, &su) || su.has_vars() {
                let (a, b) = (this.show_unit(u), this.show_unit(&su));
                let hint = if u.is_one() {
                    format!(": a pattern of it is written with a unit, `{v}[{su:?}]`")
                } else {
                    String::new()
                };
                this.report(
                    Code::E0224,
                    range,
                    format!("this pattern is {a}, and what it matches is {b}{hint}"),
                );
                return None;
            }
            let point = this.items.is_affine(u) || this.items.is_affine(&su);
            let conv = this.items.conversion(u, &su, point);
            let n = conv.factor.as_int();
            let o = conv.offset.map_or(Some(0), Factor::as_int);
            let x = v.to_i128();
            match (n, o, x) {
                (Some(n), Some(o), Some(x)) => {
                    match x.checked_mul(n).and_then(|y| y.checked_add(o)) {
                        Some(y) => Some(IntValue::from(y)),
                        None => {
                            this.report(Code::E0204, range, "this pattern's value is too large");
                            None
                        }
                    }
                }
                _ => {
                    let (a, b) = (this.show_unit(u), this.show_unit(&su));
                    this.report(
                        Code::E0225,
                        range,
                        format!("this pattern in {a} is not a whole number of {b}"),
                    );
                    None
                }
            }
        };
        let Some(lo) = convert(self, lo, &lu) else {
            return;
        };
        let hi = match hi {
            Some(h) => match convert(self, h, &hu) {
                Some(h) => Some(h),
                None => return,
            },
            None => None,
        };
        let b = self.norm(&b);
        let int = matches!(b, Ty::Int)
            || matches!(b, Ty::Num(n) if !n.is_float())
            || self.solver.table.lit_kind(&b).is_some();
        if !int {
            let t = self.show(expected);
            self.report(
                Code::E0201,
                range,
                format!("expected `{t}`, but this pattern matches an integer"),
            );
            return;
        }
        if let Some(h) = hi
            && (h < lo || (h == lo && !inclusive))
        {
            self.report(
                Code::E0214,
                range,
                "this range is empty, so the pattern matches nothing",
            );
        }
        self.out.quantities.set_pattern(p, lo, hi);
    }
}

/// The operands of an operator on a quantity.
pub(super) struct Operands<'c> {
    /// The left one, which may be converted: not in a compound assignment, where the right one
    /// is converted to it.
    pub(super) l: Option<ExprId>,
    /// Its type.
    pub(super) lt: &'c Ty,
    pub(super) r: ExprId,
    /// The right one's type, if it was inferred already.
    pub(super) rt: Option<Ty>,
}

/// A method call as it is written: `receiver.name::<given>(args)`.
#[derive(Clone, Copy)]
pub(super) struct MethodCall<'c> {
    pub(super) e: ExprId,
    pub(super) receiver: ExprId,
    pub(super) name: &'c str,
    pub(super) name_range: TextRange,
    pub(super) given: Option<&'c [Ty]>,
    pub(super) args: &'c [ExprId],
}

/// A method call on a quantity, or on a number of a quantity's method.
#[derive(Clone, Copy)]
struct QuantityCall<'c> {
    e: ExprId,
    receiver: ExprId,
    /// The receiver's type.
    rt: &'c Ty,
    name: &'c str,
    name_range: TextRange,
    given: Option<&'c [Ty]>,
    args: &'c [ExprId],
    /// Whether the receiver is a borrow of the quantity.
    through: bool,
    /// The type of its number.
    b: &'c Ty,
    /// Its unit.
    u: &'c UnitTy,
}
