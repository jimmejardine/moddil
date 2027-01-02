//! Expressions and statements: each HIR expression kind as blocks and statements.

use moddil_cast::Fit;
use moddil_sema::hir::{
    Align, Arm, BinaryOp, ExprId, ExprKind, FmtPiece, Halt, Handler, LocalId, LogicOp, PatKind,
    Radix, Spec, Stmt, UnaryOp,
};
use moddil_sema::{AdtId, Callee, Container, Evidence, FnId, Home, Item, ItemTree, ParamId, Ty};
use moddil_sema::{LangTrait, LangType};
use moddil_syntax::TextRange;

use super::patterns::inside;
use super::places::Found;
use super::scopes::{LoopCx, ScopeItem};
use super::{Builder, fn_name};
use crate::{
    AggregateKind, AssertPart, BinOp, Const, Local, Operand, Place, Rvalue, Statement, Terminator,
    TrapClass, UnOp,
};

/// What a call of a trait's function may leave that is not of its type (`refine.base.2`).
#[derive(Clone)]
struct Inherited {
    /// `Self`: a refinement that has the trait from its base, or a type that may be one.
    ty: Ty,
    /// What the function may change: a place lent by `&mut`, of the type the trait declares
    /// it, which holds a `Self`.
    changed: Vec<(Place, Ty)>,
    /// The result's type as the trait declares it, if it holds a `Self`.
    result: Option<Ty>,
    /// The errors it fails with as the trait declares them, if one holds a `Self`.
    error: Option<Ty>,
    /// The call's type arguments, which the declared types are of.
    targs: Vec<Ty>,
}

/// What a call was lent, asked a refinement's predicate where the call is left by unwinding
/// (`refine.base.3`).
pub(super) struct Asked {
    /// The call's source.
    range: TextRange,
    /// The refined values lent as their bases, each with its type.
    lent: Vec<(Ty, Place)>,
    /// What a function of the base's trait may have changed (`refine.base.2`).
    inherited: Option<Inherited>,
}

impl Builder<'_> {
    /// Evaluates `e` and stores its value in `dest`. A part of an `assert`'s condition is
    /// evaluated into its own local first, and marked as evaluated.
    pub(super) fn eval_into(&mut self, dest: Local, e: ExprId) {
        // A value converted to another unit (`unit.conv.1`).
        if let Some(conv) = self.unit_conv(e) {
            self.eval_converted(dest, e, conv);
            return;
        }
        // A number literal made by its type's `FromDecimalLiteral` (`num.lit.3`):
        // `__decimal_literal::<T>(units, scale)`.
        if let Some((units, scale)) = self.types.decimal_literal(e) {
            let callee = self.types.literal_callee(e).expect("checked").clone();
            let range = self.range(e);
            let args = vec![
                Operand::Const(Const::Int(units)),
                Operand::Const(Const::Int(scale)),
            ];
            self.call_into(None, callee, Place::local(dest), args, range);
            return;
        }
        // An integer literal taken as a `Wrapping<T>` (`num.wrap.3`): the `T`, wrapped.
        if self.uncoerced != Some(e)
            && let Some(Ty::Adt(adt, ..)) = self.types.wrapped(e).cloned()
        {
            let t = self.temp(self.ty(e));
            let outer = self.uncoerced.replace(e);
            self.eval_into(t, e);
            self.uncoerced = outer;
            let path = self.items.adts[adt].path(0);
            self.cfg.assign(
                dest,
                Rvalue::Aggregate(
                    AggregateKind::Adt {
                        adt,
                        variant: 0,
                        path,
                    },
                    vec![Operand::Move(Place::local(t))],
                ),
            );
            return;
        }
        // A function named where a C function pointer is wanted: its address, not a closure.
        if let Some(f) = self.types.fn_ptr(e) {
            self.cfg.assign(dest, Rvalue::FnPtr(f));
            return;
        }
        // A borrow used as a borrow of what it dereferences to: through `deref` or `deref_mut`
        // (`type.deref.coerce.1`).
        if self.uncoerced != Some(e)
            && let Some((callee, _)) = self.types.deref_coercion(e).cloned()
        {
            let ty = self.ty(e);
            let t = self.cfg.new_local(ty.clone(), None);
            let outer = self.uncoerced.replace(e);
            self.eval_dyn_part(t, e);
            self.uncoerced = outer;
            let mutable = self
                .items
                .fns
                .get(callee.func())
                .is_some_and(|f| f.name == "deref_mut");
            let pointee = match &ty {
                Ty::Ref(_, inner) => (**inner).clone(),
                other => other.clone(),
            };
            let b = self.temp(Ty::reference(mutable, pointee));
            self.cfg
                .assign(b, Rvalue::Ref(mutable, Place::local(t).deref()));
            let range = self.range(e);
            self.call_into(
                None,
                callee,
                Place::local(dest),
                vec![Operand::Move(Place::local(b))],
                range,
            );
            return;
        }
        // A borrow used as a `dyn` borrow is converted.
        if let Some(target) = self.coercion(e) {
            let ty = self.ty(e);
            let t = self.cfg.new_local(ty.clone(), None);
            let outer = self.uncoerced.replace(e);
            self.eval_dyn_part(t, e);
            self.uncoerced = outer;
            let op = self.use_place(Place::local(t), &ty);
            let sliced = matches!(target.strip_ref(), Ty::Slice(_) | Ty::Str);
            let from = match ty {
                // A refined array or text as its base's slice or `&str`; as a `dyn` value it
                // is the refinement, whose methods ask its predicate (`refine.base.2`).
                Ty::Ref(_, inner) if sliced => self.items.plain(&inner),
                Ty::Ref(_, inner) => (*inner).clone(),
                t => t,
            };
            // A number widened (`num.widen.1`).
            if matches!(target, Ty::Int | Ty::Num(_)) {
                self.cfg.assign(dest, Rvalue::Widen(op, target));
                return;
            }
            // A member of an error set, or a smaller set, as the set (`err.set.2`).
            if matches!(target, Ty::Errors(_)) {
                self.cfg.assign(dest, Rvalue::Use(op));
                return;
            }
            // A `&String` as a `&str`: its `as_str` (`text.coerce.1`). As a `dyn` borrow it is
            // converted as any other borrow is.
            if from == self.items.string_ty() && matches!(&target, Ty::Ref(_, t) if **t == Ty::Str)
            {
                let func = self
                    .items
                    .builtin_method(&from, "as_str")
                    .expect("the prelude's `String::as_str`");
                let callee = Callee::Fn {
                    func,
                    args: Vec::new(),
                };
                let range = self.range(e);
                self.call_into(None, callee, Place::local(dest), vec![op], range);
                return;
            }
            debug_assert!(matches!(target, Ty::Ref(..) | Ty::Adt(..)));
            // A `dyn Trait + Owned` as a `dyn Trait`: the same value (`type.box.dyn.owned.1`).
            if self.types.expr(e).is_but_for_owned(&target) {
                self.cfg.assign(dest, Rvalue::Use(op));
                return;
            }
            self.cfg.assign(dest, Rvalue::Unsize(op, from));
            return;
        }
        self.eval_dyn_part(dest, e);
    }

    /// [`Builder::eval_into`], once any conversion to a `dyn` borrow is done.
    fn eval_dyn_part(&mut self, dest: Local, e: ExprId) {
        // Each part is built once, so it leaves the table as it is built.
        if let Some((v, flag)) = self.shown.take(e) {
            self.eval_plain(v, e);
            self.cfg
                .assign(flag, Rvalue::Use(Operand::Const(Const::Bool(true))));
            if dest != v {
                let ty = self.ty(e);
                let op = self.use_part(e, v, &ty);
                self.cfg.assign(dest, Rvalue::Use(op));
            }
            return;
        }
        self.eval_plain(dest, e);
    }

    /// If `e` is a part of the `assert` being built and a place, borrowed where it lives (a
    /// method's receiver), it is shown from there, as are the places it is a field of: they are
    /// not computed, so not copied, and stay where they are.
    fn part_in_place(&mut self, e: ExprId) {
        let Some((_, evaluated)) = self.shown.awaited(e) else {
            return;
        };
        let Some(place) = self.place_of(e) else {
            return;
        };
        self.cfg
            .assign(evaluated, Rvalue::Use(Operand::Const(Const::Bool(true))));
        let mark = self.cfg.mark();
        self.shown.in_place(e, place, mark);
        if let ExprKind::Field { base, .. } = self.hir.exprs[e].kind {
            self.part_in_place(base);
        }
    }

    /// The parts of an `assert`'s condition whose values a failure shows: every sub-expression
    /// that is not a literal, through operators, calls, fields, tuples and struct expressions.
    fn assert_parts(&self, e: ExprId, out: &mut Vec<ExprId>) {
        let kind = &self.hir.exprs[e].kind;
        if !matches!(
            kind,
            ExprKind::Int(_)
                | ExprKind::Float(_)
                | ExprKind::Bool(_)
                | ExprKind::TargetIs(_)
                | ExprKind::Unit
        ) {
            out.push(e);
        }
        let children: Vec<ExprId> = match kind {
            ExprKind::Unary(_, x) | ExprKind::Field { base: x, .. } | ExprKind::Deref(x) => {
                vec![*x]
            }
            ExprKind::Binary(_, l, r) | ExprKind::Logic(_, l, r) => vec![*l, *r],
            ExprKind::Compare { first, rest } => std::iter::once(*first)
                .chain(rest.iter().map(|&(_, x)| x))
                .collect(),
            ExprKind::Call { args, .. } | ExprKind::Tuple(args) => args.clone(),
            ExprKind::MethodCall { receiver, args, .. } => std::iter::once(*receiver)
                .chain(args.iter().copied())
                .collect(),
            ExprKind::Adt { fields, .. } => fields.iter().map(|&(_, x)| x).collect(),
            _ => Vec::new(),
        };
        for c in children {
            self.assert_parts(c, out);
        }
    }

    fn eval_plain(&mut self, dest: Local, e: ExprId) {
        let span = self.range(e);
        let outer = self.cfg.set_span(span);
        self.eval_kind(dest, e);
        self.cfg.set_span(outer);
    }

    /// Evaluates `e`, as the kind of expression it is, into `dest`.
    fn eval_kind(&mut self, dest: Local, e: ExprId) {
        let range = self.range(e);
        match self.hir.exprs[e].kind.clone() {
            ExprKind::Missing
            | ExprKind::Fn { .. }
            | ExprKind::AssocFn { .. }
            | ExprKind::TraitFn { .. } => {
                unreachable!("MIR is only built for bodies without errors")
            }
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Bool(_)
            | ExprKind::TargetIs(_)
            | ExprKind::Unit
            | ExprKind::Char(_)
            | ExprKind::Str(_)
            | ExprKind::Local(_) => {
                let op = self.operand(e, &[]);
                self.cfg.assign(dest, Rvalue::Use(op));
            }
            ExprKind::Field { .. }
            | ExprKind::Index { .. }
            | ExprKind::Slice { .. }
            | ExprKind::Deref(_) => self.place_into(dest, e),
            // `&N` of a const item borrows its static value.
            ExprKind::Ref {
                mutable: false,
                expr,
            } if self.static_const(expr).is_some() => {
                let c = self.static_const(expr).expect("a const");
                self.cfg.assign(dest, Rvalue::StaticRef(c));
            }
            // `&s[a..b]` of text: the prelude's `between` (`text.pos.1`).
            ExprKind::Ref { expr, .. }
                if matches!(self.hir.exprs[expr].kind, ExprKind::Slice { .. })
                    && self.ty(expr) == Ty::Str =>
            {
                self.text_slice(dest, expr);
            }
            ExprKind::Ref { mutable, expr } => {
                let mut place = self.place(expr);
                // A `for` loop's borrow of a lender it was given by `&mut` is of the lender.
                if self.types.field_through_borrow(e) {
                    place = place.deref();
                }
                self.cfg.assign(dest, Rvalue::Ref(mutable, place));
            }
            // A `const { }` block computed when compiling, if its value can be copied out of
            // its static data (`comptime.block.2`).
            ExprKind::ConstBlock(_)
                if self.frozen_block(e).is_some() && self.is_copy(&self.ty(e)) =>
            {
                self.place_into(dest, e);
            }
            // One whose value is `Clone`: each use a clone of its static data, so it is
            // computed once, when compiling (`comptime.block.3`).
            ExprKind::ConstBlock(_)
                if self.frozen_block(e).is_some() && self.clone_fn(&self.ty(e)).is_some() =>
            {
                self.clone_frozen_block(dest, e, range);
            }
            // A wrapper's argument is static data whatever its type (`attr.around.args.1`): one
            // neither `Copy` nor `Clone` is moved out of it, which the ownership check refuses
            // (E1009).
            ExprKind::ConstBlock(_)
                if self.hir.wrapper_args.contains(&e) && self.frozen_block(e).is_some() =>
            {
                self.place_into(dest, e);
            }
            // Any other `const { }` block is evaluated where it is; a refined value is its
            // base's, as it is.
            ExprKind::ConstBlock(x) | ExprKind::Refine(x, _) => self.eval_into(dest, x),
            ExprKind::Fmt(pieces) => self.fmt(dest, &pieces, range),
            ExprKind::Array(_) | ExprKind::Repeat(..) | ExprKind::RepeatN(..)
                if self.types.literal_callee(e).is_some() =>
            {
                self.literal_into(e, dest);
            }
            ExprKind::Array(xs) => {
                let ops = self.operands(&xs);
                self.cfg
                    .assign(dest, Rvalue::Aggregate(AggregateKind::Array, ops));
            }
            ExprKind::Repeat(x, n) => self.repeat(dest, e, x, n, range),
            ExprKind::RepeatN(..) => unreachable!("a checked `[x; n]` makes a value of a type"),
            ExprKind::ConstParam(i) => {
                // Substitution goes by index, so the name is only for printing.
                self.cfg
                    .assign(dest, Rvalue::ConstArg(Ty::Param(i, "const".into())));
            }
            ExprKind::Tuple(xs) => {
                let ops = self.operands(&xs);
                self.cfg
                    .assign(dest, Rvalue::Aggregate(AggregateKind::Tuple, ops));
            }
            ExprKind::Adt {
                adt,
                variant,
                fields,
                ..
            } => self.adt_value(dest, e, adt, variant, &fields, range),
            ExprKind::Block {
                stmts,
                tail,
                observe_tail,
            } => self.block(dest, &stmts, tail, observe_tail, range),
            ExprKind::If { cond, then, else_ } => self.if_else(dest, cond, then, else_),
            ExprKind::Let { pat, init } => {
                let place = self.scrutinee(init);
                let fail = self.cfg.new_block();
                let join = self.cfg.new_block();
                self.match_pat(pat, &place, fail);
                self.cfg
                    .assign(dest, Rvalue::Use(Operand::Const(Const::Bool(true))));
                self.cfg.terminate_into(Terminator::Goto(join), fail);
                self.cfg
                    .assign(dest, Rvalue::Use(Operand::Const(Const::Bool(false))));
                self.cfg.terminate_into(Terminator::Goto(join), join);
            }
            ExprKind::Select(arms) => self.select(e, dest, &arms),
            ExprKind::Match { scrutinee, arms } => self.match_arms(dest, scrutinee, &arms),
            ExprKind::Loop { body } => self.loop_forever(dest, e, body),
            ExprKind::While { cond, body } => self.while_loop(dest, e, cond, body),
            ExprKind::Break { target, value } => self.break_loop(target, value),
            ExprKind::Continue { target } => {
                let cx = self.scopes.loop_cx(target);
                let (header, depth) = (cx.header, cx.depth);
                self.leave_scopes(depth);
                self.cfg.terminate(Terminator::Goto(header));
            }
            ExprKind::Question(x) => self.question(e, x, dest, None),
            // A wrapper's call (`attr.around.1`): its errors pass on, if it has any.
            ExprKind::Pass(x) => {
                if self.types.propagated(e).is_some() {
                    self.question(e, x, dest, None);
                } else {
                    self.eval_into(dest, x);
                }
            }
            ExprKind::Bang(x, reason) => self.question(e, x, dest, Some(&reason)),
            ExprKind::Fail(x) => {
                let ty = self.ty(x);
                let op = self.operand(x, &[]);
                // The error is raised here: its trace starts (`err.trace.1`).
                self.raise_step(self.range(e));
                self.raise(op, &ty);
            }
            ExprKind::Discard(x) => {
                let t = self.temp(self.ty(x));
                self.eval_into(t, x);
                self.cfg
                    .assign(dest, Rvalue::Use(Operand::Const(Const::Unit)));
            }
            ExprKind::Try { body, catch: None } => {
                let option = matches!(
                    self.ty(e),
                    Ty::Adt(a, ..) if Some(a) == self.items.lang(LangType::Option)
                );
                self.try_block(dest, body, option);
            }
            ExprKind::Try {
                body,
                catch: Some(arms),
            } => self.try_catch(e, dest, body, &arms),
            ExprKind::With { handlers, body } => self.with_into(e, dest, &handlers, body),
            ExprKind::Escape { value, slot } => self.escape(value, slot),
            ExprKind::Return(v) => {
                match v {
                    Some(v) => self.eval_into(Local::RETURN, v),
                    None => self
                        .cfg
                        .assign(Local::RETURN, Rvalue::Use(Operand::Const(Const::Unit))),
                }
                self.leave_scopes(0);
                self.cfg.terminate(Terminator::Return);
            }
            ExprKind::Halt(halt, reason) => {
                let class = match halt {
                    Halt::Unreachable => TrapClass::Unreachable,
                    Halt::Todo => TrapClass::Unimplemented,
                };
                self.cfg.terminate(Terminator::Trap(class, reason));
            }
            ExprKind::Assert(cond) => self.assert(dest, cond, range),
            ExprKind::Unary(_, x) if self.types.callee(e).is_some() => {
                let a = self.read_operand(x, &[]);
                self.call(e, dest, vec![a]);
            }
            ExprKind::Binary(_, l, r) if self.types.callee(e).is_some() => {
                let a = self.read_operand(l, &[r]);
                let b = self.read_operand(r, &[]);
                self.call(e, dest, vec![a, b]);
            }
            ExprKind::Unary(op, x) => self.unary(dest, e, op, x, range),
            ExprKind::Binary(op, l, r) => {
                let a = self.read_operand(l, &[r]);
                let b = self.read_operand(r, &[]);
                let ty = self.read_ty(l);
                self.arith(Place::local(dest), op, &ty, a, b, range);
            }
            ExprKind::Logic(op, l, r) => self.logic(dest, op, l, r),
            ExprKind::Compare { first, rest } => {
                self.compare(e, dest, first, &rest);
            }
            ExprKind::Assign { target, op, value } => {
                self.assignment(dest, e, target, op, value, range);
            }
            // A const item computed when compiling (`comptime.static.1`): read from its static
            // data, copied if it is `Copy` (a move of it is refused, E1009).
            ExprKind::Call { .. } if self.frozen_const(e).is_some() => self.place_into(dest, e),
            ExprKind::Call { callee, args } => {
                if let Some(func) = self.closure_call(e, callee) {
                    self.call_closure(e, func, dest, callee, &args);
                    return;
                }
                let ops = self.operands(&args);
                self.call(e, dest, ops);
            }
            ExprKind::Closure { .. } => self.closure_value(dest, e),
            ExprKind::AnonImpl { methods, .. } => {
                // What its methods capture, once: each method's closure has these captures
                // (`expr.anon-impl.2`), so the value is any of theirs.
                match methods.first() {
                    Some(&(_, c)) => self.closure_value(dest, c),
                    None => self
                        .cfg
                        .assign(dest, Rvalue::Aggregate(AggregateKind::Tuple, Vec::new())),
                }
            }
            // A quantity's conversion (`unit.to.1`): its receiver's value, or rescaled.
            ExprKind::MethodCall { receiver, args, .. }
                if self.types.unit_passthrough(e).is_some()
                    || self.types.unit_rescale(e).is_some() =>
            {
                self.unit_method(dest, e, receiver, &args);
            }
            ExprKind::MethodCall { receiver, .. } if self.types.unit_parse(e).is_some() => {
                self.parse_quantity(dest, e, receiver);
            }
            ExprKind::MethodCall { receiver, args, .. } if self.types.method_deref(e).is_some() => {
                self.method_call_through_deref(dest, e, receiver, &args);
            }
            ExprKind::MethodCall { args, .. } if self.log_event(e).is_some() => {
                let level = self.log_event(e).expect("a log event");
                self.log_event_into(dest, e, level, &args, range);
            }
            ExprKind::MethodCall { receiver, .. } if self.fmt_sink(e).is_some() => {
                let pieces = self.fmt_sink(e).expect("a `fmt` literal");
                let sink = self.text_sink(receiver);
                self.fmt_into(Sink::Dyn(sink), &pieces, range);
                self.cfg
                    .assign(dest, Rvalue::Use(Operand::Const(Const::Unit)));
            }
            ExprKind::MethodCall { receiver, args, .. } => {
                self.method_call(dest, e, receiver, &args);
            }
        }
    }

    /// The value of the place `e` is, read into `dest`: copied if its type is `Copy`, else
    /// moved.
    fn place_into(&mut self, dest: Local, e: ExprId) {
        let place = self.place(e);
        let ty = self.ty(e);
        let op = self.use_place(place, &ty);
        self.cfg.assign(dest, Rvalue::Use(op));
    }

    /// A clone of the static data of `const { }` block `e`, whose value is `Clone`
    /// (`comptime.block.3`).
    fn clone_frozen_block(&mut self, dest: Local, e: ExprId, range: TextRange) {
        let ty = self.ty(e);
        let func = self.clone_fn(&ty).expect("a clone");
        let p = self.place(e);
        let r = self.temp(Ty::reference(false, ty.clone()));
        self.cfg.assign(r, Rvalue::Ref(false, p));
        self.call_into(
            None,
            Callee::Trait {
                func,
                args: vec![ty],
            },
            Place::local(dest),
            vec![Operand::Move(Place::local(r))],
            range,
        );
    }

    /// `[x; n]` (expression `e`): `n` copies of `x`, or clones of one that is not `Copy`
    /// (`expr.array.repeat.1`).
    fn repeat(&mut self, dest: Local, e: ExprId, x: ExprId, n: Ty, range: TextRange) {
        let t = self.ty(x);
        let op = self.operand(x, &[]);
        if self.is_copy(&t) {
            self.cfg.assign(dest, Rvalue::Repeat(op, n));
        } else {
            let callee = Callee::Fn {
                func: self.prelude_fn("repeat_array"),
                args: vec![t, n],
            };
            self.call_into(Some(e), callee, Place::local(dest), vec![op], range);
        }
    }

    /// A struct or variant (expression `e`) from its fields' values: evaluated in source order,
    /// stored in field order. A struct with invariants holds them once made
    /// (`contract.invariant.1`).
    fn adt_value(
        &mut self,
        dest: Local,
        e: ExprId,
        adt: AdtId,
        variant: u32,
        fields: &[(u32, ExprId)],
        range: TextRange,
    ) {
        let values: Vec<ExprId> = fields.iter().map(|&(_, x)| x).collect();
        let ops = self.operands(&values);
        let mut ordered = vec![Operand::Const(Const::Unit); fields.len()];
        for (&(i, _), op) in fields.iter().zip(ops) {
            ordered[i as usize] = op;
        }
        let path = self.items.adts[adt].path(variant);
        self.cfg.assign(
            dest,
            Rvalue::Aggregate(AggregateKind::Adt { adt, variant, path }, ordered),
        );
        let ty = self.ty(e);
        self.invariant(Place::local(dest), &ty, range);
    }

    /// `{ stmts; tail }`: each statement, its temporaries dropped after it, then the tail's
    /// value (reported to a test first, if a `// =>` follows it), or `()`; then the block's
    /// scope is left.
    ///
    /// A statement's temporaries are dropped at the statement, and the block's locals at its
    /// end (its closing `}`), which is where a value left in one is reported (E0318).
    fn block(
        &mut self,
        dest: Local,
        stmts: &[Stmt],
        tail: Option<ExprId>,
        observe_tail: bool,
        range: TextRange,
    ) {
        self.scopes.open();
        self.cfg.open_scope(range);
        for s in stmts {
            let mark = self.scopes.mark();
            self.stmt(s);
            let at = match s {
                Stmt::Expr { expr, .. } => Some(self.range(*expr)),
                Stmt::Let { init: Some(e), .. } => Some(self.range(*e)),
                _ => None,
            };
            let outer = at.map(|r| self.cfg.set_span(r));
            self.drop_temps(mark);
            if let Some(outer) = outer {
                self.cfg.set_span(outer);
            }
        }
        match tail {
            Some(t) if observe_tail => {
                let place = self.place(t);
                self.cfg.push(Statement::Observe {
                    range: self.range(t),
                    value: Operand::Copy(place.clone()),
                });
                let ty = self.ty(t);
                let op = self.use_place(place, &ty);
                self.cfg.assign(dest, Rvalue::Use(op));
            }
            Some(t) => self.eval_into(dest, t),
            None => self
                .cfg
                .assign(dest, Rvalue::Use(Operand::Const(Const::Unit))),
        }
        let depth = self.scopes.depth() - 1;
        let end = (!range.is_empty())
            .then(|| self.cfg.set_span(TextRange::new(range.end - 1, range.end)));
        self.leave_scopes(depth);
        if let Some(outer) = end {
            self.cfg.set_span(outer);
        }
        self.scopes.close();
        self.cfg.close_scope();
        self.cfg.node = self.scopes.node();
    }

    /// `if cond { then } else { else_ }`: a branch to each, joined after; without an `else`,
    /// `()` where the condition does not hold.
    fn if_else(&mut self, dest: Local, cond: ExprId, then: ExprId, else_: Option<ExprId>) {
        let c = self.operand(cond, &[]);
        let then_bb = self.cfg.new_block();
        let join = self.cfg.new_block();
        let else_bb = match else_ {
            Some(_) => self.cfg.new_block(),
            None => {
                self.cfg
                    .assign(dest, Rvalue::Use(Operand::Const(Const::Unit)));
                join
            }
        };
        self.cfg.terminate_into(
            Terminator::SwitchBool {
                cond: c,
                then: then_bb,
                else_: else_bb,
            },
            then_bb,
        );
        self.eval_into(dest, then);
        self.cfg.terminate_into(Terminator::Goto(join), else_bb);
        if let Some(x) = else_ {
            self.eval_into(dest, x);
            self.cfg.terminate_into(Terminator::Goto(join), join);
        }
        self.cfg.continue_in(join);
    }

    /// `match scrutinee { arms }`: each arm's pattern tested in order, then its guard; the
    /// first arm that matches gives the value.
    fn match_arms(&mut self, dest: Local, scrutinee: ExprId, arms: &[Arm]) {
        let place = self.scrutinee(scrutinee);
        let join = self.cfg.new_block();
        for arm in arms {
            let next = self.cfg.new_block();
            // While a guard runs, the matched value is borrowed, so the guard cannot change it.
            // The borrow is the arm's own: a guard that fails moves back what its pattern moved
            // out, which the next arm's guard finds whole.
            let fake = arm.guard.map(|_| {
                let t = self.temp(Ty::reference(false, self.ty(scrutinee)));
                self.cfg.assign(t, Rvalue::Ref(false, place.clone()));
                t
            });
            let moved = self.match_pat(arm.pat, &place, next);
            if let Some(g) = arm.guard {
                let c = self.operand(g, &[]);
                if let Some(f) = fake {
                    self.cfg.push(Statement::Read(Place::local(f)));
                }
                self.guard_branch(c, &moved, next, self.range(g));
            }
            self.eval_into(dest, arm.body);
            self.cfg.terminate_into(Terminator::Goto(join), next);
        }
        // The arms are exhaustive, so control never gets past the last one.
        self.cfg.terminate_into(Terminator::Unreachable, join);
    }

    /// `loop { body }` (expression `e`): the body again and again; a `break` gives `dest` the
    /// loop's value and goes to its exit.
    fn loop_forever(&mut self, dest: Local, e: ExprId, body: ExprId) {
        let header = self.cfg.new_block();
        let exit = self.cfg.new_block();
        self.cfg.terminate_into(Terminator::Goto(header), header);
        self.scopes.enter_loop(LoopCx {
            id: e,
            exit,
            header,
            dest,
            depth: self.scopes.depth(),
        });
        let t = self.temp(Ty::Unit);
        self.eval_into(t, body);
        self.scopes.exit_loop();
        self.cfg.terminate_into(Terminator::Goto(header), exit);
    }

    /// `while cond { body }` (expression `e`): the condition, then the body, again and again
    /// until the condition does not hold; its value is `()`.
    fn while_loop(&mut self, dest: Local, e: ExprId, cond: ExprId, body: ExprId) {
        let header = self.cfg.new_block();
        let exit = self.cfg.new_block();
        self.cfg.terminate_into(Terminator::Goto(header), header);
        // The condition's `let` bindings live for one iteration.
        self.scopes.open();
        self.cfg.open_scope(self.range(e));
        let c = self.operand(cond, &[]);
        let body_bb = self.cfg.new_block();
        let leave = self.cfg.new_block();
        self.cfg.terminate_into(
            Terminator::SwitchBool {
                cond: c,
                then: body_bb,
                else_: leave,
            },
            body_bb,
        );
        self.scopes.enter_loop(LoopCx {
            id: e,
            exit,
            header,
            dest,
            depth: self.scopes.depth() - 1,
        });
        let t = self.temp(Ty::Unit);
        self.eval_into(t, body);
        self.scopes.exit_loop();
        let depth = self.scopes.depth() - 1;
        self.leave_scopes(depth);
        self.cfg.terminate_into(Terminator::Goto(header), leave);
        self.leave_scopes(depth);
        self.scopes.close();
        self.cfg.close_scope();
        self.cfg.node = self.scopes.node();
        self.cfg.terminate_into(Terminator::Goto(exit), exit);
        self.cfg
            .assign(dest, Rvalue::Use(Operand::Const(Const::Unit)));
    }

    /// `break value` out of loop `target`: the loop's value (`()` for a `loop` left without
    /// one; a `while`'s is given at its exit), then the scopes inside the loop are left.
    fn break_loop(&mut self, target: ExprId, value: Option<ExprId>) {
        let cx = self.scopes.loop_cx(target);
        let (exit, loop_dest, depth) = (cx.exit, cx.dest, cx.depth);
        let is_while = matches!(self.hir.exprs[target].kind, ExprKind::While { .. });
        match value {
            Some(v) => self.eval_into(loop_dest, v),
            None if !is_while => {
                self.cfg
                    .assign(loop_dest, Rvalue::Use(Operand::Const(Const::Unit)));
            }
            None => {}
        }
        self.leave_scopes(depth);
        self.cfg.terminate(Terminator::Goto(exit));
    }

    /// `escape value` in a closure (`expr.escape.1`): `Some(value)` into the function's slot,
    /// then unwinding as far as the function.
    fn escape(&mut self, value: ExprId, slot: LocalId) {
        let slot_ty = self.types.local(slot);
        let inner = match &slot_ty {
            Ty::Adt(_, _, args) => args.first().cloned().unwrap_or(Ty::Error),
            _ => Ty::Error,
        };
        let v = self.temp(inner);
        self.eval_into(v, value);
        let some = self.temp(slot_ty);
        self.wrap(
            some,
            LangType::Option,
            1,
            vec![Operand::Move(Place::local(v))],
        );
        let slot = self.local_place(slot);
        self.cfg.terminate(Terminator::Escape {
            slot,
            value: Operand::Move(Place::local(some)),
        });
    }

    /// `assert(cond)`: the condition, each part of it that a failure shows evaluated into a
    /// local of its own and marked as evaluated, then the check.
    fn assert(&mut self, dest: Local, cond: ExprId, range: TextRange) {
        let mut exprs = Vec::new();
        self.assert_parts(cond, &mut exprs);
        let mut parts = Vec::new();
        for &x in &exprs {
            let value = self.temp(self.ty(x));
            let evaluated = self.temp(Ty::Bool);
            self.cfg
                .assign(evaluated, Rvalue::Use(Operand::Const(Const::Bool(false))));
            self.shown.await_part(x, value, evaluated);
            let part = AssertPart {
                range: self.range(x),
                value: Place::local(value),
                evaluated,
            };
            parts.push((x, part));
        }
        let c = self.operand(cond, &[]);
        let kept = self.shown.finish(parts, &self.cfg);
        self.cfg.push(Statement::Assert {
            cond: c,
            expected: true,
            trap: TrapClass::Assertion,
            range,
            parts: kept,
        });
        self.cfg
            .assign(dest, Rvalue::Use(Operand::Const(Const::Unit)));
    }

    /// `-x` or `!x` (expression `e`) of a built-in type: an integer's negation is checked for
    /// overflow first.
    fn unary(&mut self, dest: Local, e: ExprId, op: UnaryOp, x: ExprId, range: TextRange) {
        let a = self.read_operand(x, &[]);
        let float = matches!(self.ty(e), Ty::Num(n) if n.is_float());
        if op == UnaryOp::Neg && !float {
            let t = self.temp(Ty::Bool);
            self.cfg.assign(t, Rvalue::NegOverflows(a.clone()));
            self.check(t, TrapClass::Overflow, range);
        }
        let op = match op {
            UnaryOp::Neg => UnOp::Neg,
            UnaryOp::Not => UnOp::Not,
        };
        self.cfg.assign(dest, Rvalue::Unary(op, a));
    }

    /// `l && r` or `l || r`: `r` is evaluated only if `l` does not decide the value.
    fn logic(&mut self, dest: Local, op: LogicOp, l: ExprId, r: ExprId) {
        let a = self.operand(l, &[]);
        let rhs = self.cfg.new_block();
        let short = self.cfg.new_block();
        let join = self.cfg.new_block();
        let (then, else_, value) = match op {
            LogicOp::And => (rhs, short, false),
            LogicOp::Or => (short, rhs, true),
        };
        self.cfg.terminate_into(
            Terminator::SwitchBool {
                cond: a,
                then,
                else_,
            },
            short,
        );
        self.cfg
            .assign(dest, Rvalue::Use(Operand::Const(Const::Bool(value))));
        self.cfg.terminate_into(Terminator::Goto(join), rhs);
        self.eval_into(dest, r);
        self.cfg.terminate_into(Terminator::Goto(join), join);
    }

    /// `target = value` or `target op= value` (expression `e`): the place is given its new
    /// value, then the structs it is a field of check their invariants; the expression's value
    /// is `()`.
    fn assignment(
        &mut self,
        dest: Local,
        e: ExprId,
        target: ExprId,
        op: Option<BinaryOp>,
        value: ExprId,
        range: TextRange,
    ) {
        let ty = self.ty(target);
        let changed = match op {
            None => {
                // The value as it is used: converted to a `dyn` value, or to the borrow it
                // dereferences to, as a `let` with a type converts it.
                let t = self.temp(self.value_ty(value));
                self.eval_into(t, value);
                let place = self.place(target);
                // The old value is dropped before the new one is stored.
                self.drop_place(place.clone(), &ty, false);
                let op = self.use_place(Place::local(t), &ty);
                self.cfg.assign(place.clone(), Rvalue::Use(op));
                place
            }
            // Through its operator trait (`expr.assign.compound.2`): `x = x + y`.
            Some(_) if self.types.callee(e).is_some() => {
                let place = self.place(target);
                let b = self.read_operand(value, &[]);
                let a = self.use_place(place.clone(), &ty);
                let t = self.temp(ty.clone());
                self.call(e, t, vec![a, b]);
                let op = self.use_place(Place::local(t), &ty);
                self.cfg.assign(place.clone(), Rvalue::Use(op));
                place
            }
            Some(op) => {
                let place = self.place(target);
                let a = if self.assigns(value) {
                    let t = self.temp(ty.clone());
                    self.cfg
                        .assign(t, Rvalue::Use(Operand::Copy(place.clone())));
                    Operand::Copy(Place::local(t))
                } else {
                    Operand::Copy(place.clone())
                };
                let b = self.read_operand(value, &[]);
                self.arith(place.clone(), op, &ty, a, b, range);
                place
            }
        };
        // A field changed in place: the invariants of the structs it is in
        // (`contract.invariant.1`).
        self.changed_in_place(&changed, range);
        self.written_in_place(&changed, range);
        self.cfg
            .assign(dest, Rvalue::Use(Operand::Const(Const::Unit)));
    }

    /// Text read as a quantity (`unit.parse.1`, method call `e`), by the prelude, with its
    /// units' table.
    fn parse_quantity(&mut self, dest: Local, e: ExprId, receiver: ExprId) {
        use moddil_sema::ParseAs;
        let (table, how) = self.types.unit_parse(e).cloned().expect("checked");
        let text = self.operand(receiver, &[]);
        let table = Operand::Const(self.cfg.str_const(&table));
        let (func, args) = match how {
            ParseAs::Int(None) => ("__parse_quantity_int", Vec::new()),
            ParseAs::Float(None) => ("__parse_quantity_f64", Vec::new()),
            ParseAs::Int(Some(t)) => ("__parse_quantity_int_as", vec![t]),
            ParseAs::Float(Some(t)) => ("__parse_quantity_f64_as", vec![t]),
            ParseAs::Decimal(t) => ("__parse_quantity_decimal", vec![t]),
        };
        let callee = Callee::Fn {
            func: self.prelude_fn(func),
            args,
        };
        let range = self.range(e);
        self.call_into(
            Some(e),
            callee,
            Place::local(dest),
            vec![text, table],
            range,
        );
    }

    /// Method call `e` through `Deref` (`expr.method.deref.1`): the receiver is what `deref`
    /// (or `deref_mut`) gives.
    fn method_call_through_deref(
        &mut self,
        dest: Local,
        e: ExprId,
        receiver: ExprId,
        args: &[ExprId],
    ) {
        let adjust = self.types.adjust(e);
        let callee = self.types.method_deref(e).expect("checked").clone();
        let mutable = self
            .items
            .fns
            .get(callee.func())
            .is_some_and(|f| f.name == "deref_mut");
        self.part_in_place(receiver);
        let mut place = self.place(receiver);
        let mut base = self.ty(receiver);
        while let Ty::Ref(_, inner) = base.clone() {
            place = place.deref();
            base = (*inner).clone();
        }
        let target = match self.types.callee(e) {
            Some(c) => {
                let f = &self.items.fns[c.func()];
                match f.params.first().map(|p| p.ty.subst(c.args())) {
                    Some(Ty::Ref(_, t)) => (*t).clone(),
                    Some(t) => t,
                    None => base.clone(),
                }
            }
            None => base.clone(),
        };
        // What the dereference gives, if that is of a refinement the method's base is lent
        // as (`b.clear()`, `b` a `Box` of a refined `Vec`): the call checks it
        // (`refine.base.3`).
        let given = (self.items.fns.get(callee.func()))
            .map(|f| self.solver.deep(&f.ret.subst(callee.args())));
        let target = match given {
            Some(Ty::Ref(_, t)) if matches!(&*t, Ty::Refined(..)) => (*t).clone(),
            _ => target,
        };
        let b = self.temp(Ty::reference(mutable, base));
        self.cfg.assign(b, Rvalue::Ref(mutable, place));
        let r = self.temp(Ty::reference(mutable, target.clone()));
        let range = self.range(e);
        self.placing = mutable;
        self.call_into(
            None,
            callee,
            Place::local(r),
            vec![Operand::Move(Place::local(b))],
            range,
        );
        let inner = Place::local(r).deref();
        let recv = match adjust.autoref {
            Some(m) => {
                let t = self.temp(Ty::reference(m, target));
                self.cfg.assign(t, Rvalue::Ref(m, inner));
                Operand::Move(Place::local(t))
            }
            None => self.use_place(inner, &target),
        };
        let mut ops = vec![recv];
        ops.extend(self.operands(args));
        self.call(e, dest, ops);
    }

    /// Method call `e`: the receiver as its method takes it (borrowed, dereferenced or as it
    /// is), then the arguments.
    fn method_call(&mut self, dest: Local, e: ExprId, receiver: ExprId, args: &[ExprId]) {
        let adjust = self.types.adjust(e);
        let recv = match adjust.autoref {
            Some(m) => {
                self.part_in_place(receiver);
                let mut place = self.place(receiver);
                if adjust.deref {
                    place = place.deref();
                }
                let inner = match self.ty(receiver) {
                    Ty::Ref(_, t) if adjust.deref => (*t).clone(),
                    t => t,
                };
                let t = self.temp(Ty::reference(m, inner));
                if m {
                    // Two-phase (`expr.method.twophase.1`): the receiver's place first, its
                    // `&mut` borrow once the arguments are evaluated, so they may read it
                    // (`v.push(v.len())`).
                    let rest = self.operands(args);
                    self.cfg.assign(t, Rvalue::Ref(m, place));
                    let mut ops = vec![Operand::Move(Place::local(t))];
                    ops.extend(rest);
                    self.call(e, dest, ops);
                    return;
                }
                self.cfg.assign(t, Rvalue::Ref(m, place));
                Operand::Move(Place::local(t))
            }
            None if adjust.deref => {
                let place = self.place(receiver).deref();
                let inner = match self.ty(receiver) {
                    Ty::Ref(_, t) => (*t).clone(),
                    t => t,
                };
                self.use_place(place, &inner)
            }
            None => match self.found(receiver, args) {
                Found::Value(o) => o,
                // Two-phase for a receiver that is a `&mut` borrow already: it is lent again
                // once the arguments are evaluated (`c.add(c.get())`).
                Found::Place(place) => {
                    let rest = self.operands(args);
                    let ty = self.ty(receiver);
                    let mut ops = vec![self.use_place(place, &ty)];
                    ops.extend(rest);
                    self.call(e, dest, ops);
                    return;
                }
            },
        };
        let mut ops = vec![recv];
        ops.extend(self.operands(args));
        self.call(e, dest, ops);
    }

    /// The named arguments call `e` gives its function's `#[rest]` parameter
    /// (`expr.call.rest.1`), as the `Vec<(&str, T)>` it is passed: each, taken from `taken`
    /// (the call's arguments, already evaluated in the order written), with its name, made a
    /// `T` by its `Into::into` if it is not one.
    fn rest_list(&mut self, e: ExprId, taken: &mut [Option<Operand>], range: TextRange) -> Local {
        let given = self.types.rest_args(e).expect("a checked call").clone();
        let list = self.temp(given.ty.clone());
        let new = Callee::Fn {
            func: self.prelude_fn("__rest_new"),
            args: vec![given.elem.clone()],
        };
        self.call_into(None, new, Place::local(list), Vec::new(), range);
        for (name, i, convert) in given.args {
            let mut value = taken[i].take().expect("an argument passed once");
            if let Some(into) = convert {
                let made = self.temp(given.elem.clone());
                self.call_into(None, into, Place::local(made), vec![value], range);
                value = Operand::Move(Place::local(made));
            }
            let out = self.temp(Ty::reference(true, given.ty.clone()));
            self.cfg.assign(out, Rvalue::Ref(true, Place::local(list)));
            let name = self.cfg.str_const(&name);
            let done = self.temp(Ty::Unit);
            let push = Callee::Fn {
                func: self.prelude_fn("__rest_push"),
                args: vec![given.elem.clone()],
            };
            self.call_into(
                None,
                push,
                Place::local(done),
                vec![
                    Operand::Move(Place::local(out)),
                    Operand::Const(name),
                    value,
                ],
                range,
            );
        }
        list
    }

    /// Calls what `e` (a call, method call or operator) runs, with `args`, into `dest`.
    pub(super) fn call(&mut self, e: ExprId, dest: Local, mut args: Vec<Operand>) {
        let callee = self.types.callee(e).expect("a checked call").clone();
        // Named and left-out arguments (`expr.call.named.1`): the written ones, evaluated in
        // the order written, are passed in the parameters' order, and a default fills each gap.
        if let Some(order) = self.types.arg_order(e).map(<[_]>::to_vec) {
            let written = match &self.hir.exprs[e].kind {
                ExprKind::Call { args, .. } | ExprKind::MethodCall { args, .. } => args.len(),
                _ => 0,
            };
            let offset = args.len().saturating_sub(written);
            let mut taken: Vec<Option<Operand>> =
                args.split_off(offset).into_iter().map(Some).collect();
            let range = self.range(e);
            for slot in order {
                match slot {
                    moddil_sema::ArgSlot::Arg(i) => {
                        args.push(taken[i].take().expect("an argument passed once"));
                    }
                    moddil_sema::ArgSlot::Default(d) => {
                        let given = self.items.default_args(d, callee.func(), callee.args());
                        let ty = self.items.fns[d].ret.subst(&given);
                        let generic = !given.is_empty();
                        let callee = Callee::Fn {
                            func: d,
                            args: given,
                        };
                        // One that can be copied is read from static data, as a const item
                        // is (`comptime.static.1`): a borrow it is (`fields: &[T] = &[]`) is
                        // then of that, not of a temporary of the call that computed it.
                        if (generic || self.items.is_frozen_const(d)) && self.is_copy(&ty) {
                            let at = self.temp(Ty::reference(false, ty));
                            self.cfg.assign(at, Rvalue::StaticRef(callee));
                            args.push(Operand::Copy(Place::local(at).deref()));
                            continue;
                        }
                        let t = self.temp(ty);
                        self.call_into(None, callee, Place::local(t), Vec::new(), range);
                        args.push(Operand::Move(Place::local(t)));
                    }
                    moddil_sema::ArgSlot::Rest => {
                        let list = self.rest_list(e, &mut taken, range);
                        args.push(Operand::Move(Place::local(list)));
                    }
                }
            }
        }
        // The handlers it needs, after its arguments.
        for ev in self.types.evidence(e).to_vec() {
            let local = self.evidence_place(ev);
            args.push(Operand::Copy(local));
        }
        let range = self.range(e);
        self.call_into(Some(e), callee, Place::local(dest), args, range);
    }

    /// `place` has been changed in place: if it is a field, each struct it is a field of, through
    /// the fields it ends in (`r.span.lo`: `r.span`, then `r`), that has invariants checks them,
    /// unless this is a method of that struct's own impls, which may break them for a while
    /// (`contract.invariant.1`).
    fn changed_in_place(&mut self, place: &Place, range: TextRange) {
        for (ty, parent) in self.structs_of(place) {
            self.invariant(parent, &ty, range);
        }
    }

    /// The structs with invariants `place` is a field of, through the fields it ends in,
    /// innermost first, each with its type: not the struct whose own impl's function is
    /// being built, which is asked when that is left, unless the place is a refined one of it
    /// (`type Q = P where …`), which is not.
    fn structs_of(&mut self, place: &Place) -> Vec<(Ty, Place)> {
        let mut found = Vec::new();
        // Whether `place` is reached from here by fields alone.
        let mut fields = true;
        for k in (0..place.projection.len()).rev() {
            fields &= matches!(place.projection[k], crate::Projection::Field(_));
            let parent = Place {
                local: place.local,
                projection: place.projection[..k].to_vec(),
            };
            let of = self.cfg.place_ty(self.items, &parent);
            let ty = self.items.plain(&of);
            let Ty::Adt(adt, ..) = &ty else { continue };
            // A refined struct is asked whatever way the place is reached (`q.items[0].n`), as
            // its predicate is.
            if of == ty && (!fields || self.own_method_of(*adt)) {
                continue;
            }
            if !self.has_invariant(&ty) {
                continue;
            }
            found.push((ty, parent));
        }
        found
    }

    /// Whether the body being built is a method of an impl of struct `adt`.
    pub(super) fn own_method_of(&self, adt: AdtId) -> bool {
        let Item::Fn(f) = self.base else {
            return false;
        };
        match self.items.fns[f].container {
            Container::Impl(k) => self.items.impls[k].self_ty.adt() == Some(adt),
            _ => false,
        }
    }

    /// `&s[a..b]` of text, `s` a `str` or a `String` (through borrows): `s.between(a, b)`, with
    /// `s.start()` or `s.end()` for an end not written (`text.pos.1`).
    pub(super) fn text_slice(&mut self, dest: Local, e: ExprId) {
        let ExprKind::Slice {
            base, start, end, ..
        } = self.hir.exprs[e].kind.clone()
        else {
            unreachable!("a slice")
        };
        let range = self.range(e);
        let method = |b: &Self, name: &str| {
            b.items
                .builtin_method(&Ty::Str, name)
                .expect("the prelude's text positions")
        };
        // The text, as a `&str`.
        let string = self.items.string_ty();
        let mut bt = self.ty(base);
        let mut p = self.place(base);
        while let Ty::Ref(_, inner) = bt.clone() {
            if *inner == Ty::Str {
                break;
            }
            p = p.deref();
            bt = (*inner).clone();
        }
        let text = self.temp(Ty::reference(false, Ty::Str));
        if bt == string {
            let func = self
                .items
                .builtin_method(&string, "as_str")
                .expect("the prelude's `String::as_str`");
            let b = self.temp(Ty::reference(false, string));
            self.cfg.assign(b, Rvalue::Ref(false, p));
            self.call_into(
                None,
                Callee::Fn {
                    func,
                    args: Vec::new(),
                },
                Place::local(text),
                vec![Operand::Move(Place::local(b))],
                range,
            );
        } else if bt == Ty::Str {
            self.cfg.assign(text, Rvalue::Ref(false, p));
        } else {
            let op = self.use_place(p, &bt);
            self.cfg.assign(text, Rvalue::Use(op));
        }
        let mut ends = Vec::new();
        for (x, name) in [(start, "start"), (end, "end")] {
            let t = self.temp(self.items.fns[method(self, name)].ret.clone());
            match x {
                Some(x) => self.eval_into(t, x),
                None => {
                    let func = method(self, name);
                    self.call_into(
                        None,
                        Callee::Fn {
                            func,
                            args: Vec::new(),
                        },
                        Place::local(t),
                        vec![Operand::Copy(Place::local(text))],
                        range,
                    );
                }
            }
            ends.push(Operand::Move(Place::local(t)));
        }
        let func = method(self, "between");
        let mut args = vec![Operand::Copy(Place::local(text))];
        args.extend(ends);
        self.call_into(
            None,
            Callee::Fn {
                func,
                args: Vec::new(),
            },
            Place::local(dest),
            args,
            range,
        );
    }

    /// `with E = value, … { body }`: each handler is evaluated, then the block runs with them
    /// installed. A handler that is a value lives until the block ends, then is dropped; each
    /// installed handler is a borrow (as `dyn`, for a trait).
    fn with_into(&mut self, e: ExprId, dest: Local, handlers: &[Handler], body: ExprId) {
        self.scopes.open();
        self.cfg.open_scope(self.range(e));
        let mut allocs = Vec::new();
        for (k, h) in handlers.iter().enumerate() {
            let ty = self.ty(h.value);
            let borrow = match self.solver.norm(&ty) {
                Ty::Ref(_, inner) => {
                    let op = self.operand(h.value, &[]);
                    (op, (*inner).clone())
                }
                t => {
                    // Named for what it is, in errors about what borrows it.
                    let what = match &h.effect {
                        Ty::Dyn(tr, _) => tr.name.to_string(),
                        e => format!("{e:?}"),
                    };
                    let held = self
                        .cfg
                        .new_local(t.clone(), Some(format!("the `{what}` handler")));
                    self.scopes.push(ScopeItem::Local(held));
                    self.cfg.node = self.scopes.node();
                    self.eval_into(held, h.value);
                    let r = self.temp(Ty::reference(false, t.clone()));
                    self.cfg.assign(r, Rvalue::Ref(false, Place::local(held)));
                    (Operand::Move(Place::local(r)), t)
                }
            };
            let installed = self
                .cfg
                .new_local(Ty::reference(false, h.effect.clone()), None);
            self.scopes.push(ScopeItem::Local(installed));
            self.cfg.node = self.scopes.node();
            let value = match &h.effect {
                Ty::Dyn(..) => Rvalue::Unsize(borrow.0, borrow.1),
                _ => Rvalue::Use(borrow.0),
            };
            self.cfg.assign(installed, value);
            // A runtime takes over before the body runs (`task.runtime.1`).
            if matches!(&h.effect, Ty::Adt(a, ..) if Some(*a) == self.items.lang(LangType::Runtime))
            {
                let unit = self.temp(Ty::Unit);
                let callee = Callee::Fn {
                    func: self.prelude_fn("__runtime_install"),
                    args: Vec::new(),
                };
                let rt = Operand::Copy(Place::local(installed));
                self.call_into(None, callee, Place::local(unit), vec![rt], h.range);
            }
            // An allocator, in scope for the block (`alloc.with.1`): pushed now, and popped
            // however the block is left.
            if matches!(&h.effect, Ty::Dyn(tr, _) if Some(tr.trait_) == self.items.lang(LangTrait::Alloc))
            {
                let unit = self.temp(Ty::Unit);
                let callee = Callee::Fn {
                    func: self.prelude_fn("__alloc_push"),
                    args: Vec::new(),
                };
                let a = Operand::Copy(Place::local(installed));
                self.call_into(None, callee, Place::local(unit), vec![a], h.range);
                self.scopes.push(ScopeItem::AllocPop);
                self.cfg.node = self.scopes.node();
                allocs.push(installed);
            }
            // A logger, taking the log's events in the block (`obs.log.2`): pushed now, and
            // popped however the block is left.
            if matches!(&h.effect, Ty::Dyn(tr, _) if Some(tr.trait_) == self.items.lang(LangTrait::Logger))
            {
                let unit = self.temp(Ty::Unit);
                let callee = Callee::Fn {
                    func: self.prelude_fn("__logger_push"),
                    args: Vec::new(),
                };
                let l = Operand::Copy(Place::local(installed));
                self.call_into(None, callee, Place::local(unit), vec![l], h.range);
                self.scopes.push(ScopeItem::LoggerPop);
                self.cfg.node = self.scopes.node();
            }
            // A tracer, told of the spans begun in the block (`obs.span.2`), as a logger is of
            // the log's events.
            if matches!(&h.effect, Ty::Dyn(tr, _) if Some(tr.trait_) == self.items.lang(LangTrait::Tracer))
            {
                let unit = self.temp(Ty::Unit);
                let callee = Callee::Fn {
                    func: self.prelude_fn("__tracer_push"),
                    args: Vec::new(),
                };
                let t = Operand::Copy(Place::local(installed));
                self.call_into(None, callee, Place::local(unit), vec![t], h.range);
                self.scopes.push(ScopeItem::TracerPop);
                self.cfg.node = self.scopes.node();
            }
            // A meter, given the measurements made in the block (`obs.metric.2`).
            if matches!(&h.effect, Ty::Dyn(tr, _) if Some(tr.trait_) == self.items.lang(LangTrait::Meter))
            {
                let unit = self.temp(Ty::Unit);
                let callee = Callee::Fn {
                    func: self.prelude_fn("__meter_push"),
                    args: Vec::new(),
                };
                let t = Operand::Copy(Place::local(installed));
                self.call_into(None, callee, Place::local(unit), vec![t], h.range);
                self.scopes.push(ScopeItem::MeterPop);
                self.cfg.node = self.scopes.node();
            }
            (self.handlers).put(Evidence::Install(e, k), Place::local(installed));
        }
        // What the block allocates is a view of its allocator (`alloc.view.1`).
        let outer = self.cfg.alloc_in.len();
        self.cfg.alloc_in.extend(allocs);
        self.eval_into(dest, body);
        self.cfg.alloc_in.truncate(outer);
        let depth = self.scopes.depth() - 1;
        self.leave_scopes(depth);
        self.scopes.close();
        self.cfg.close_scope();
        self.cfg.node = self.scopes.node();
    }

    /// The item of `const { }` block `e`, if it is computed when compiling (`comptime.block.2`).
    pub(super) fn frozen_block(&self, e: ExprId) -> Option<Item> {
        let ExprKind::ConstBlock(_) = self.hir.exprs[e].kind else {
            return None;
        };
        let item = match self.base {
            Item::Fn(i) => Item::Closure(Home::Fn(i), super::idx(e).fit::<u32>()),
            Item::Test(i) => Item::Closure(Home::Test(i), super::idx(e).fit::<u32>()),
            Item::Closure(..) => return None,
        };
        self.items
            .freezes_block(self.base, self.hir, e, &self.ty(e))
            .then_some(item)
    }

    /// The const item `e` uses, if its value is read from static data computed when compiling
    /// (`comptime.static.1`): one without type arguments; or a generic or trait's const whose
    /// type is `Copy`, one static for each instance (one that is not is computed where it is
    /// used, so each use owns its value).
    pub(super) fn frozen_const(&mut self, e: ExprId) -> Option<Callee> {
        let c = self.static_const(e)?;
        let frozen = match &c {
            Callee::Fn { func, args } if args.is_empty() => self.items.is_frozen_const(*func),
            _ => {
                let ty = self.ty(e);
                self.is_copy(&ty)
            }
        };
        frozen.then_some(c)
    }

    /// The call of a const item `e` is, with its type arguments, if it is one.
    fn static_const(&mut self, e: ExprId) -> Option<Callee> {
        let ExprKind::Call { args, .. } = &self.hir.exprs[e].kind else {
            return None;
        };
        // A default that cannot be copied is computed where it is used, each time
        // (`item.struct.default.1`): a call as any other.
        if let Some(Callee::Fn { func, .. }) = self.types.callee(e)
            && self.items.fns[*func].is_default()
        {
            let ty = self.ty(e);
            if !self.is_copy(&ty) {
                return None;
            }
        }
        match self.types.callee(e) {
            Some(c @ (Callee::Fn { func, .. } | Callee::Trait { func, .. }))
                if args.is_empty() && self.items.fns[*func].is_const_item() =>
            {
                Some(c.clone())
            }
            _ => None,
        }
    }

    /// An array literal made into the type its context expects (`expr.array.from.1`):
    /// `FromArrayLiteral::from_array([a, b])`, or `from_repeat(x, n)` for `[x; n]`.
    fn literal_into(&mut self, e: ExprId, dest: Local) {
        let callee = self.types.literal_callee(e).expect("checked").clone();
        let range = self.range(e);
        let args = match self.hir.exprs[e].kind.clone() {
            ExprKind::Array(xs) => {
                let elem = callee.args()[1].clone();
                let n = callee.args()[2].clone();
                let ops = self.operands(&xs);
                let a = self.temp(Ty::array(elem, n));
                self.cfg
                    .assign(a, Rvalue::Aggregate(AggregateKind::Array, ops));
                vec![Operand::Move(Place::local(a))]
            }
            ExprKind::Repeat(x, n) => {
                let op = self.operand(x, &[]);
                let k = self.temp(Ty::Int);
                self.cfg.assign(k, Rvalue::ConstArg(n));
                vec![op, Operand::Copy(Place::local(k))]
            }
            ExprKind::RepeatN(x, n) => self.operands(&[x, n]),
            _ => unreachable!("an array literal"),
        };
        self.call_into(None, callee, Place::local(dest), args, range);
    }

    /// `fmt"…"`: a new `String`, then each piece in order: text is pushed onto it, and each
    /// hole is borrowed and written by its `Display::fmt` (or `Debug::fmt`). A hole with a width
    /// or a precision is written into a `String` of its own first, which is then cut and padded
    /// onto it (`expr.fmt.spec.1`).
    fn fmt(&mut self, dest: Local, pieces: &[FmtPiece], range: TextRange) {
        let new = self.string_method("new");
        self.call_into(None, new, Place::local(dest), Vec::new(), range);
        self.fmt_into(Sink::String(dest), pieces, range);
    }

    /// The level of the log event `e` is, if it is a call of one of the prelude's `Log`'s
    /// four (`obs.log.1`).
    fn log_event(&self, e: ExprId) -> Option<i64> {
        let ExprKind::MethodCall { .. } = &self.hir.exprs[e].kind else {
            return None;
        };
        crate::events::level(self.items, self.types.callee(e)?.func())
    }

    /// A log event (`obs.log.3`, `obs.log.4`). One below the mod's `LOG_LEVEL` is nothing:
    /// neither its text nor its fields are evaluated. One whose text is a `fmt"…"` literal
    /// written there is interned: its number, the literal with `{}` for each hole, and the
    /// holes' values (an `int`, an `f64` and a `bool` as they are, any other as its text) go
    /// to the prelude's `__log_event`, and no text is made here. Any other is the call it is.
    fn log_event_into(
        &mut self,
        dest: Local,
        e: ExprId,
        level: i64,
        args: &[ExprId],
        range: TextRange,
    ) {
        let unit = |b: &mut Self| {
            b.cfg.assign(dest, Rvalue::Use(Operand::Const(Const::Unit)));
        };
        let (mod_name, floor) = crate::events::mod_of(self.items, self.base);
        if level < floor {
            return unit(self);
        }
        let ExprKind::MethodCall { receiver, .. } = self.hir.exprs[e].kind.clone() else {
            unreachable!("a log event is a method call");
        };
        // The message first, as written, and the fields after it if they are given: by name
        // or not, they are the second parameter.
        let pieces = match args.first().map(|a| &self.hir.exprs[*a].kind) {
            Some(ExprKind::Fmt(pieces)) => pieces.clone(),
            _ => return self.method_call(dest, e, receiver, args),
        };
        // What the fields are: an argument, or the named ones the parameter takes
        // (`expr.call.rest.1`), which may be none.
        let order = self.types.arg_order(e).map(<[_]>::to_vec);
        let fields = match order.as_deref() {
            None if args.len() == 2 => moddil_sema::ArgSlot::Arg(1),
            Some([moddil_sema::ArgSlot::Arg(0), fields]) => *fields,
            _ => return self.method_call(dest, e, receiver, args),
        };
        let template = crate::events::template(&pieces);
        let made = self.prelude_fn("__event_args");
        let values_ty = self.items.fns[made].ret.clone();
        let values = self.temp(values_ty.clone());
        let call = |func: FnId| Callee::Fn {
            func,
            args: Vec::new(),
        };
        self.call_into(None, call(made), Place::local(values), Vec::new(), range);
        for p in &pieces {
            let FmtPiece::Hole(h, spec) = p else {
                continue;
            };
            let typed = match self.ty(*h) {
                Ty::Int => Some("__event_int"),
                Ty::Num(moddil_sema::Num::F64) => Some("__event_float"),
                Ty::Bool => Some("__event_bool"),
                _ => None,
            }
            .filter(|_| spec.is_plain() && self.types.fmt_unit(*h).is_none());
            let (push, value) = match typed {
                Some(push) => (push, self.operand(*h, &[])),
                None => {
                    let text = self.temp(self.items.string_ty());
                    self.fmt(text, std::slice::from_ref(p), range);
                    ("__event_text", Operand::Move(Place::local(text)))
                }
            };
            let out = self.temp(Ty::reference(true, values_ty.clone()));
            self.cfg
                .assign(out, Rvalue::Ref(true, Place::local(values)));
            let done = self.temp(Ty::Unit);
            let push = self.prelude_fn(push);
            self.call_into(
                None,
                call(push),
                Place::local(done),
                vec![Operand::Move(Place::local(out)), value],
                range,
            );
        }
        let id = crate::events::id(&mod_name, level, &template);
        let text = self.cfg.str_const(&template);
        let mut ops = vec![
            Operand::Const(Const::Int(level)),
            Operand::Const(Const::Int(id)),
            Operand::Const(text),
            Operand::Move(Place::local(values)),
        ];
        // The arguments after the text, evaluated in the order written.
        let mut taken: Vec<Option<Operand>> = vec![None];
        taken.extend(self.operands(&args[1..]).into_iter().map(Some));
        let to = match fields {
            moddil_sema::ArgSlot::Arg(i) => {
                ops.push(taken[i].take().expect("an argument passed once"));
                "__log_event_with"
            }
            moddil_sema::ArgSlot::Rest
                if self.types.rest_args(e).is_some_and(|r| !r.args.is_empty()) =>
            {
                let list = self.rest_list(e, &mut taken, range);
                ops.push(Operand::Move(Place::local(list)));
                "__log_event_with"
            }
            _ => "__log_event",
        };
        let to = self.prelude_fn(to);
        self.call_into(None, call(to), Place::local(dest), ops, range);
    }

    /// `w.write_fmt(fmt"…")`'s literal (`text.write.2`), if `e` is that call: its pieces, which
    /// are written straight onto `w`.
    fn fmt_sink(&self, e: ExprId) -> Option<Vec<FmtPiece>> {
        let ExprKind::MethodCall { args, .. } = &self.hir.exprs[e].kind else {
            return None;
        };
        let [arg] = args.as_slice() else {
            return None;
        };
        let ExprKind::Fmt(pieces) = &self.hir.exprs[*arg].kind else {
            return None;
        };
        let sig = &self.items.fns[self.types.callee(e)?.func()];
        let tw = self.items.lang(LangTrait::TextWrite)?;
        let of_text_write = match sig.container {
            Container::Trait(t) => t == tw,
            Container::Impl(k) => self.items.impls[k]
                .trait_ref
                .as_ref()
                .is_some_and(|t| t.trait_ == tw),
            _ => false,
        };
        (sig.name == "write_fmt" && of_text_write).then(|| pieces.clone())
    }

    /// The receiver of `w.write_fmt(…)`, `w` or a `&mut` borrow of one, as a local holding a
    /// `&mut dyn TextWrite`.
    fn text_sink(&mut self, receiver: ExprId) -> Local {
        let (place, inner) = match self.ty(receiver) {
            Ty::Ref(true, t) => (self.place(receiver).deref(), (*t).clone()),
            t => (self.place(receiver), t),
        };
        let tw = self
            .items
            .lang_ref(LangTrait::TextWrite)
            .expect("the prelude's `TextWrite`");
        let r = self.temp(Ty::reference(true, inner.clone()));
        self.cfg.assign(r, Rvalue::Ref(true, place));
        if matches!(inner, Ty::Dyn(..)) {
            return r;
        }
        let out = self.temp(Ty::reference(true, Ty::dyn_of(tw)));
        self.cfg
            .assign(out, Rvalue::Unsize(Operand::Move(Place::local(r)), inner));
        out
    }

    /// A `&mut` borrow of what `sink` writes to, for one call: the `String`, or a reborrow
    /// of the `&mut dyn TextWrite`.
    fn sink_ref(&mut self, sink: Sink) -> Operand {
        match sink {
            Sink::String(s) => {
                let string = self.items.string_ty();
                let borrow = self.temp(Ty::reference(true, string.clone()));
                self.cfg.assign(borrow, Rvalue::Ref(true, Place::local(s)));
                let tw = self
                    .items
                    .lang_ref(LangTrait::TextWrite)
                    .expect("the prelude's `TextWrite`");
                let out = self.temp(Ty::reference(true, Ty::dyn_of(tw)));
                self.cfg.assign(
                    out,
                    Rvalue::Unsize(Operand::Move(Place::local(borrow)), string),
                );
                Operand::Move(Place::local(out))
            }
            Sink::Dyn(d) => {
                let tw = self
                    .items
                    .lang_ref(LangTrait::TextWrite)
                    .expect("the prelude's `TextWrite`");
                let out = self.temp(Ty::reference(true, Ty::dyn_of(tw)));
                self.cfg
                    .assign(out, Rvalue::Ref(true, Place::local(d).deref()));
                Operand::Move(Place::local(out))
            }
        }
    }

    /// Text `s`, a `&str`, written onto `sink`: pushed onto the `String`, or through the
    /// sink's `write_str`.
    fn sink_str(&mut self, sink: Sink, s: Operand, range: TextRange) {
        match sink {
            Sink::String(dest) => self.push_str(dest, s, range),
            Sink::Dyn(_) => {
                let tw = self
                    .items
                    .lang_ref(LangTrait::TextWrite)
                    .expect("the prelude's `TextWrite`");
                let func = self.items.traits[tw.trait_]
                    .methods
                    .iter()
                    .copied()
                    .find(|&m| self.items.fns[m].name == "write_str")
                    .expect("`TextWrite::write_str`");
                let out = self.sink_ref(sink);
                let unit = self.temp(Ty::Unit);
                let callee = Callee::Trait {
                    func,
                    args: vec![Ty::dyn_of(tw)],
                };
                self.call_into(None, callee, Place::local(unit), vec![out, s], range);
            }
        }
    }

    /// `fmt"…"`'s pieces written onto `sink` (`expr.fmt.1`, `text.write.2`).
    fn fmt_into(&mut self, sink: Sink, pieces: &[FmtPiece], range: TextRange) {
        for p in pieces {
            match p {
                FmtPiece::Lit(s) => {
                    let c = self.cfg.str_const(s);
                    self.sink_str(sink, Operand::Const(c), range);
                }
                FmtPiece::Hole(h, spec) if spec.is_plain() => self.write_hole(*h, sink),
                FmtPiece::Hole(h, spec) => match sink {
                    Sink::String(dest) => self.padded_piece(*h, spec, dest, range),
                    Sink::Dyn(_) => self.padded_hole(*h, spec, sink, range),
                },
            }
            // `{x:[_]}`: its unit after it (`unit.fmt.2`).
            if let FmtPiece::Hole(h, _) = p
                && let Some(unit) = self.types.fmt_unit(*h)
            {
                let c = self.cfg.str_const(unit);
                self.sink_str(sink, Operand::Const(c), range);
            }
        }
    }

    /// How hole `h` with spec `spec` gets its text, its precision in `precision` if it has one.
    fn hole_text(&self, h: ExprId, spec: &Spec, precision: Option<&Operand>) -> HoleText {
        let base = match self.ty(h) {
            Ty::Ref(_, t) => (*t).clone(),
            t => t,
        };
        let base = self.items.plain(&base);
        let is_float = matches!(base, Ty::Num(n) if n.is_float());
        let float = match (precision, spec.exponent) {
            (_, Some(upper)) if is_float => self.items.builtin_method(&base, "exp_text").map(|f| {
                let digits = precision.cloned().unwrap_or(Operand::Const(Const::Int(-1)));
                (f, vec![digits, Operand::Const(Const::Bool(upper))])
            }),
            (Some(digits), None) if is_float => self
                .items
                .builtin_method(&base, "fixed_text")
                .map(|f| (f, vec![digits.clone()])),
            _ => None,
        };
        let radix = spec.radix.and_then(|r| {
            let tr = self.items.lang(LangTrait::RadixText)?;
            let func = self.items.traits[tr]
                .methods
                .iter()
                .copied()
                .find(|&m| self.items.fns[m].name == "write_radix")?;
            Some((r, func))
        });
        HoleText { base, radix, float }
    }

    /// Hole `h`'s text, before it is padded, written onto `sink`: `this` is the borrow of its
    /// value, and `text` how it is written.
    fn write_hole_text(
        &mut self,
        h: ExprId,
        this: Operand,
        text: &HoleText,
        spec: &Spec,
        sink: Sink,
        range: TextRange,
    ) {
        match (&text.radix, &text.float) {
            (Some((r, func)), _) => {
                let out = self.sink_ref(sink);
                let unit = self.temp(Ty::Unit);
                let callee = Callee::Trait {
                    func: *func,
                    args: vec![text.base.clone()],
                };
                let args = vec![
                    this,
                    out,
                    Operand::Const(Const::Int(r.bits())),
                    Operand::Const(Const::Bool(*r == Radix::UpperHex)),
                    Operand::Const(Const::Bool(spec.prefix)),
                ];
                self.call_into(None, callee, Place::local(unit), args, self.range(h));
            }
            (None, Some((func, rest))) => {
                let s = self.temp(Ty::reference(false, Ty::Str));
                let callee = Callee::Fn {
                    func: *func,
                    args: Vec::new(),
                };
                let mut args = vec![this];
                args.extend(rest.iter().cloned());
                self.call_into(None, callee, Place::local(s), args, self.range(h));
                self.sink_str(sink, Operand::Move(Place::local(s)), range);
            }
            (None, None) => self.write_hole_of(h, this, sink),
        }
    }

    /// A hole with a spec in a `fmt"…"` that makes a `String` (`expr.fmt.spec.1`): its text is
    /// written into a `String` of its own, which is then cut and padded onto the one in `dest`.
    fn padded_piece(&mut self, h: ExprId, spec: &Spec, dest: Local, range: TextRange) {
        let piece = self.temp(self.items.string_ty());
        let new = self.string_method("new");
        self.call_into(None, new, Place::local(piece), Vec::new(), range);
        // The precision, written or named (`.name$`), as an operand.
        let precision = match (spec.precision, spec.precision_arg) {
            (_, Some(x)) => Some(self.operand(x, &[])),
            (Some(k), None) => Some(Operand::Const(Const::Int(i64::from(k)))),
            (None, None) => None,
        };
        let text = self.hole_text(h, spec, precision.as_ref());
        let this = self.hole_ref(h);
        self.write_hole_text(h, this, &text, spec, Sink::String(piece), range);
        if spec.plus {
            let out = self.temp(Ty::reference(true, self.items.string_ty()));
            self.cfg.assign(out, Rvalue::Ref(true, Place::local(piece)));
            let unit = self.temp(Ty::Unit);
            let plus = self.string_method("sign_plus");
            let args = vec![Operand::Move(Place::local(out))];
            self.call_into(None, plus, Place::local(unit), args, range);
        }
        let keep = match precision {
            Some(k) if text.cuts(self.items, spec) => k,
            _ => Operand::Const(Const::Int(-1)),
        };
        // The width, written or named (`name$`).
        let width = match spec.width_arg {
            Some(x) => self.operand(x, &[]),
            None => Operand::Const(Const::Int(spec.width.map_or(0, i64::from))),
        };
        let out = self.temp(Ty::reference(true, self.items.string_ty()));
        self.cfg.assign(out, Rvalue::Ref(true, Place::local(dest)));
        let unit = self.temp(Ty::Unit);
        let args = vec![
            Operand::Move(Place::local(out)),
            Operand::Move(Place::local(piece)),
            Operand::Const(Const::Char(spec.fill.unwrap_or(' '))),
            Operand::Const(Const::Int(text.align(spec))),
            width,
            Operand::Const(Const::Bool(spec.zero)),
            keep,
        ];
        let padded = self.string_method("push_padded");
        self.call_into(None, padded, Place::local(unit), args, range);
    }

    /// A hole with a spec written onto the `&mut dyn TextWrite` sink of `w.write_fmt(…)`
    /// with no `String` made for it (`text.write.2`): its text written once into a `Measure`
    /// to count it, then once more onto the sink through a `Padded`, which adds the fill or the
    /// zeros, the `+`, and cuts it to a precision. The hole's value is taken once.
    fn padded_hole(&mut self, h: ExprId, spec: &Spec, sink: Sink, range: TextRange) {
        // The value's borrow, the precision and the width, each in a local, used twice.
        let this_ty = match self.ty(h) {
            t @ Ty::Ref(..) => t,
            t => Ty::reference(false, t),
        };
        let this_op = self.hole_ref(h);
        let this = self.temp(this_ty);
        self.cfg.assign(this, Rvalue::Use(this_op));
        let this = Operand::Copy(Place::local(this));
        let int_local = |b: &mut Self, op: Operand| {
            let t = b.temp(Ty::Int);
            b.cfg.assign(t, Rvalue::Use(op));
            Operand::Copy(Place::local(t))
        };
        let precision = match (spec.precision, spec.precision_arg) {
            (_, Some(x)) => {
                let op = self.operand(x, &[]);
                Some(int_local(self, op))
            }
            (Some(k), None) => Some(int_local(self, Operand::Const(Const::Int(i64::from(k))))),
            (None, None) => None,
        };
        let width = match spec.width_arg {
            Some(x) => self.operand(x, &[]),
            None => Operand::Const(Const::Int(spec.width.map_or(0, i64::from))),
        };
        let width = int_local(self, width);
        let text = self.hole_text(h, spec, precision.as_ref());
        // First counted.
        let measure_new = self.prelude_fn("measure_new");
        let measure_ty = self.items.fns[measure_new].ret.clone();
        let m = self.temp(measure_ty.clone());
        let callee = Callee::Fn {
            func: measure_new,
            args: Vec::new(),
        };
        self.call_into(None, callee, Place::local(m), Vec::new(), range);
        let counting = self.dyn_sink(m, &measure_ty);
        self.write_hole_text(h, this.clone(), &text, spec, Sink::Dyn(counting), range);
        // Then written, padded.
        let keep = match precision {
            Some(k) if text.cuts(self.items, spec) => k,
            _ => Operand::Const(Const::Int(-1)),
        };
        let start = self.prelude_fn("padded_start");
        let padded_ty = self.items.fns[start].ret.clone();
        let p = self.temp(padded_ty.clone());
        let out = self.sink_ref(sink);
        let m_ref = self.temp(Ty::reference(false, measure_ty));
        self.cfg.assign(m_ref, Rvalue::Ref(false, Place::local(m)));
        let args = vec![
            out,
            Operand::Move(Place::local(m_ref)),
            Operand::Const(Const::Char(spec.fill.unwrap_or(' '))),
            Operand::Const(Const::Int(text.align(spec))),
            width,
            Operand::Const(Const::Bool(spec.zero)),
            keep,
            Operand::Const(Const::Bool(spec.plus)),
        ];
        let callee = Callee::Fn {
            func: start,
            args: Vec::new(),
        };
        self.call_into(None, callee, Place::local(p), args, range);
        let writing = self.dyn_sink(p, &padded_ty);
        self.write_hole_text(h, this, &text, spec, Sink::Dyn(writing), range);
        let finish = self
            .items
            .builtin_method(&padded_ty, "finish")
            .expect("the prelude's `Padded::finish`");
        let r = self.temp(Ty::reference(true, padded_ty));
        self.cfg.assign(r, Rvalue::Ref(true, Place::local(p)));
        let unit = self.temp(Ty::Unit);
        let callee = Callee::Fn {
            func: finish,
            args: Vec::new(),
        };
        self.call_into(
            None,
            callee,
            Place::local(unit),
            vec![Operand::Move(Place::local(r))],
            range,
        );
    }

    /// A local holding a `&mut dyn TextWrite` of the value in `local`, of type `ty`.
    fn dyn_sink(&mut self, local: Local, ty: &Ty) -> Local {
        let tw = self
            .items
            .lang_ref(LangTrait::TextWrite)
            .expect("the prelude's `TextWrite`");
        let r = self.temp(Ty::reference(true, ty.clone()));
        self.cfg.assign(r, Rvalue::Ref(true, Place::local(local)));
        let out = self.temp(Ty::reference(true, Ty::dyn_of(tw)));
        self.cfg.assign(
            out,
            Rvalue::Unsize(Operand::Move(Place::local(r)), ty.clone()),
        );
        out
    }

    /// The prelude's `String` method `name`.
    fn string_method(&self, name: &str) -> Callee {
        let func = self
            .items
            .builtin_method(&self.items.string_ty(), name)
            .expect("the prelude's `String`");
        Callee::Fn {
            func,
            args: Vec::new(),
        }
    }

    /// `s`, a `&str`, pushed onto the `String` in `dest`.
    fn push_str(&mut self, dest: Local, s: Operand, range: TextRange) {
        let out = self.temp(Ty::reference(true, self.items.string_ty()));
        self.cfg.assign(out, Rvalue::Ref(true, Place::local(dest)));
        let unit = self.temp(Ty::Unit);
        let push_str = self.string_method("push_str");
        self.call_into(
            None,
            push_str,
            Place::local(unit),
            vec![Operand::Move(Place::local(out)), s],
            range,
        );
    }

    /// A borrow of hole `h`'s value: the value itself if it is a borrow, which is written as what
    /// it points to.
    fn hole_ref(&mut self, h: ExprId) -> Operand {
        match self.ty(h) {
            Ty::Ref(..) => self.operand(h, &[]),
            t => {
                let place = self.place(h);
                let r = self.temp(Ty::reference(false, t));
                self.cfg.assign(r, Rvalue::Ref(false, place));
                Operand::Move(Place::local(r))
            }
        }
    }

    /// Hole `h` written onto `sink` by the `fmt` its check chose, which writes to it as a
    /// `&mut dyn TextWrite` (`text.write.1`).
    fn write_hole(&mut self, h: ExprId, sink: Sink) {
        let this = self.hole_ref(h);
        self.write_hole_of(h, this, sink);
    }

    /// Hole `h`, whose value's borrow is `this`, written onto `sink` by its checked `fmt`.
    fn write_hole_of(&mut self, h: ExprId, this: Operand, sink: Sink) {
        let out = self.sink_ref(sink);
        let unit = self.temp(Ty::Unit);
        let callee = self
            .types
            .fmt_callee(h)
            .expect("a checked `fmt` hole")
            .clone();
        self.call_into(
            None,
            callee,
            Place::local(unit),
            vec![this, out],
            self.range(h),
        );
    }

    /// A call of `callee` with `args`, its result into `dest`; if the function can fail, its
    /// error edge goes where the `?` or `?!` around call `e` says.
    pub(super) fn call_into(
        &mut self,
        e: Option<ExprId>,
        callee: Callee,
        dest: Place,
        args: Vec<Operand>,
        range: TextRange,
    ) {
        let name = fn_name(self.items, callee.func());
        let dest_taint = dest.clone();
        let mut args = args;
        self.lent_whole(&callee, &args, range);
        let inherited = self.inherited(&callee, &mut args);
        let mut lent = self.lent_as_base(&callee, &mut args);
        let placing = std::mem::take(&mut self.placing);
        let fails = self.fx.fns[callee.func()].fails.subst(callee.args());
        let fails = self.solver.deep(&fails);
        let edge = self.error_edge(e, &fails);
        // With an error edge, the call's place is given a value of the function's result.
        let made = edge.is_some().then(|| self.made(&callee)).flatten();
        let from_c = self.given_by_c(&callee);
        // A `scope` whose call is not marked is not isolated, the checker found
        // (`task.isolate.1`): the call says so itself, whatever gave `isolate` its value.
        if edge.is_none()
            && self.items.prelude_fn("scope") == Some(callee.func())
            && let Some(isolate) = args.get_mut(crate::SCOPE_ISOLATE)
        {
            *isolate = Operand::Const(Const::Bool(false));
        }
        // What the call was lent is asked however it is left: where it returns and where it
        // fails, below, and where it unwinds (an `escape` through it, its task cancelled), by
        // the cleanup of an item the scope holds for the call alone.
        let asked = !placing
            && !self.cfg.cleanup
            && (!lent.is_empty() || inherited.as_ref().is_some_and(|i| !i.changed.is_empty()));
        if asked {
            self.lent_asked.push(Asked {
                range,
                lent: lent.clone(),
                inherited: inherited.clone(),
            });
            (self.scopes).push(ScopeItem::Lent(self.lent_asked.len().fit::<u32>() - 1));
            self.cfg.node = self.scopes.node();
        }
        let target = self.cfg.new_block();
        let error_bb = edge.as_ref().map(|_| self.cfg.new_block());
        let on_error = edge
            .as_ref()
            .zip(error_bb)
            .map(|((err, _), b)| (Place::local(*err), b));
        self.cfg.terminate_into(
            Terminator::Call {
                callee,
                name,
                args,
                dest,
                target,
                on_error,
                range,
            },
            target,
        );
        if asked {
            self.scopes.pop();
            self.cfg.node = self.scopes.node();
        }
        self.cfg.alloc_result(&dest_taint);
        if let (Some((err, action)), Some(b)) = (edge, error_bb) {
            self.cfg.continue_in(b);
            self.cfg.alloc_result(&Place::local(err));
            // A call that fails may have changed what it was lent before it did: that is
            // asked on this way out too.
            if !placing {
                if let Some(this) = &inherited {
                    for (of, declared) in &this.changed {
                        self.kept_in(this, of.clone(), declared, range, &mut Vec::new());
                    }
                }
                self.kept_each(lent.clone(), range);
                // And the error itself, where the trait declares one that holds `Self`.
                if let Some(this) = &inherited
                    && let Some(declared) = &this.error
                {
                    self.kept_in(this, Place::local(err), declared, range, &mut Vec::new());
                }
            }
            self.on_error_block(err, action);
            self.cfg.continue_in(target);
        }
        // What C gives is asked what its type says of it (`ffi.refine.1`).
        if let Some(ty) = from_c {
            self.ask_given(&dest_taint, &ty, range);
        }
        // Where a refinement's `new` gives a value, its predicate held of it.
        if let Some(ty) = made {
            self.mark(&ty, dest_taint.clone(), range);
        }
        // A call that gives a place to write (`v[i]`'s `index_mut`) has changed nothing yet:
        // what it was lent is asked once the place is written (`refine.base.3`).
        if placing {
            if let Some(this) = inherited {
                let whole = |d: &Ty| matches!(d, Ty::Param(ParamId::SELF, _));
                lent.extend(
                    (this.changed.into_iter())
                        .filter(|(_, d)| whole(d))
                        .map(|(of, _)| (this.ty.clone(), of)),
                );
            }
            if !lent.is_empty() {
                self.lent_on.insert(dest_taint.local, lent);
            }
            return;
        }
        if let Some(this) = inherited {
            for (of, declared) in &this.changed {
                self.kept_in(&this, of.clone(), declared, range, &mut Vec::new());
            }
            if let Some(declared) = &this.result {
                self.kept_in(&this, dest_taint, declared, range, &mut Vec::new());
            }
        }
        // What the call was lent as its base is asked now (`refine.base.3`).
        self.kept_each(lent, range);
    }

    /// Asks what call `k` of [`Builder::lent_asked`] was lent: its cleanup, where the call is
    /// left by unwinding.
    pub(super) fn ask_lent(&mut self, k: u32) {
        let Asked {
            range,
            lent,
            inherited,
        } = &self.lent_asked[k as usize];
        let (range, lent, inherited) = (*range, lent.clone(), inherited.clone());
        if let Some(this) = &inherited {
            for (of, declared) in &this.changed {
                self.kept_in(this, of.clone(), declared, range, &mut Vec::new());
            }
        }
        self.kept_each(lent, range);
    }

    /// The refined values a call of `callee` with `args` is lent as less than they are, each
    /// with its type, innermost first (`refine.base.3`): what an argument that is a `&mut`
    /// borrow points to, if that is a refined value where the function takes its base's; each
    /// refined value the place borrowed is a part of; and the ones a borrow the place is
    /// reached through was lent (`v[i].push(x)`). An argument that borrows one and is not a
    /// borrow just taken is lent again for the call, so that the value can be read after it.
    fn lent_as_base(&mut self, callee: &Callee, args: &mut [Operand]) -> Vec<(Ty, Place)> {
        let items = self.items;
        let sig = &items.fns[callee.func()];
        let params: Vec<Option<Ty>> = (0..args.len())
            .map(|k| {
                let param = sig.params.get(k)?;
                Some(self.solver.deep(&param.ty.subst(callee.args())))
            })
            .collect();
        self.lent_for(&params, args)
    }

    /// [`Builder::lent_as_base`] of `args`, given for parameters of the types `params`: a
    /// function's, or those of a closure, whose call gives them as one tuple.
    pub(super) fn lent_for(
        &mut self,
        params: &[Option<Ty>],
        args: &mut [Operand],
    ) -> Vec<(Ty, Place)> {
        let items = self.items;
        let mut lent = Vec::new();
        for (arg, param) in args.iter_mut().zip(params) {
            let (Operand::Copy(p) | Operand::Move(p)) = &*arg else {
                continue;
            };
            if !p.projection.is_empty() {
                continue;
            }
            let local = p.local;
            let of = match self.cfg.mut_borrow_of(local) {
                Some(of) => of,
                None => {
                    // A view given whole (`it.for_each(f)`, `it` an iterator over a refined
                    // value's parts) lends what it was lent.
                    if let Some(on) = self.lent_on.get(&local) {
                        lent.extend(on.iter().cloned());
                    }
                    let ty = self.cfg.place_ty(items, &Place::local(local));
                    let Ty::Ref(true, inner) = self.solver.deep(&ty) else {
                        continue;
                    };
                    let as_base = matches!(&*inner, Ty::Refined(..))
                        && !matches!(param, Some(Ty::Ref(_, t)) if **t == *inner);
                    if !as_base {
                        continue;
                    }
                    let Some(param) = param.clone() else { continue };
                    let again = self.temp(param);
                    let of = Place::local(local).deref();
                    self.cfg.assign(again, Rvalue::Ref(true, of.clone()));
                    *arg = Operand::Move(Place::local(again));
                    of
                }
            };
            for n in (0..=of.projection.len()).rev() {
                let part = Place {
                    local: of.local,
                    projection: of.projection[..n].to_vec(),
                };
                let ty = self.solver.deep(&self.cfg.place_ty(items, &part));
                if !matches!(ty, Ty::Refined(..)) {
                    continue;
                }
                // Lent as what it is, the function keeps it so.
                let whole = n == of.projection.len();
                if whole && matches!(param, Some(Ty::Ref(_, t)) if **t == ty) {
                    continue;
                }
                lent.push((ty, part));
            }
            // A field given by `&mut` (`p.items.push(x)`, `grow(&mut p.items)`) is changed
            // in place by the call: its structs' invariants (`contract.invariant.1`).
            lent.extend(self.structs_of(&of));
            if let Some(on) = self.lent_on.get(&of.local) {
                lent.extend(on.iter().cloned());
            }
        }
        lent
    }

    /// The value at `place` has been written in place (`v[i] = x`): each refined value it is
    /// a part of, innermost first, and each one a borrow it is reached through was lent, is
    /// asked its predicate (`refine.base.3`).
    fn written_in_place(&mut self, place: &Place, range: TextRange) {
        let mut lent = Vec::new();
        for n in (0..place.projection.len()).rev() {
            let part = Place {
                local: place.local,
                projection: place.projection[..n].to_vec(),
            };
            let ty = self.solver.deep(&self.cfg.place_ty(self.items, &part));
            if matches!(ty, Ty::Refined(..)) {
                lent.push((ty, part));
            }
        }
        if let Some(on) = self.lent_on.get(&place.local) {
            lent.extend(on.iter().cloned());
        }
        self.kept_each(lent, range);
    }

    /// The value at `place` has been moved back there, after a guard that may have changed it:
    /// each refined value and each struct with invariants it is, or is a part of, is asked
    /// again, innermost first, but one that a place of `missing` is still moved out of.
    pub(super) fn put_back(&mut self, place: &Place, missing: &[&Place], range: TextRange) {
        for n in (0..=place.projection.len()).rev() {
            // A value seen as one of its variants is asked as what it is.
            if n > 0 && matches!(place.projection[n - 1], crate::Projection::Downcast(_)) {
                continue;
            }
            let whole = Place {
                local: place.local,
                projection: place.projection[..n].to_vec(),
            };
            if missing.iter().any(|p| inside(p, &whole)) {
                return;
            }
            self.ask_again(whole, range);
        }
    }

    /// Asks the value at `place`, which may have been changed, what its type says of it: its
    /// predicate, and that of each refinement under it, or its invariants (but those of the
    /// struct whose own impl's function is being built, where it is not a refined one).
    fn ask_again(&mut self, place: Place, range: TextRange) {
        let ty = self.solver.deep(&self.cfg.place_ty(self.items, &place));
        let base = self.items.plain(&ty);
        if let Ty::Adt(adt, ..) = &base
            && !(ty == base && self.own_method_of(*adt))
            && self.has_invariant(&base)
        {
            self.invariant(place.clone(), &base, range);
        }
        if matches!(ty, Ty::Refined(..)) {
            self.kept(&ty, vec![place], range);
        }
    }

    /// [`Builder::kept`] of each of `lent`, a place with its type.
    fn kept_each(&mut self, lent: Vec<(Ty, Place)>, range: TextRange) {
        for (ty, place) in lent {
            match ty {
                Ty::Adt(..) => self.invariant(place, &ty, range),
                _ => self.kept(&ty, vec![place], range),
            }
        }
    }

    /// The refinement a call of `callee` makes a value of, where it gives one: its `new`
    /// (`refine.new.1`), or `Refined::refine`, which is that (`refine.trait.1`).
    fn made(&mut self, callee: &Callee) -> Option<Ty> {
        let items = self.items;
        match callee {
            Callee::Fn { func, args } => {
                let sig = &items.fns[*func];
                matches!(sig.refine(), Some((_, true))).then(|| sig.ret.subst(args))
            }
            Callee::Trait { func, args } => {
                let refined = items.lang(LangTrait::Refined)?;
                let sig = &items.fns[*func];
                let is_refine =
                    sig.name == "refine" && items.traits[refined].methods.contains(func);
                let this = args.first().filter(|_| is_refine)?;
                Some(self.solver.deep(this))
            }
        }
    }

    /// The type of what a call of `callee` gives, if C gives it and it is asked something
    /// (`ffi.refine.1`): a C function's result, or a `fn` value's, which may be one.
    fn given_by_c(&mut self, callee: &Callee) -> Option<Ty> {
        let items = self.items;
        let ret = match callee {
            Callee::Fn { func, .. } => {
                let sig = &items.fns[*func];
                sig.is_c().then(|| sig.ret.clone())?
            }
            Callee::Trait { func, args } => {
                let calls = [LangTrait::Fn, LangTrait::FnMut, LangTrait::FnOnce];
                let of = items.trait_of(*func)?;
                if !calls.iter().any(|&l| items.lang(l) == Some(of)) {
                    return None;
                }
                match self.solver.deep(args.first()?) {
                    Ty::FnPtr(_, ret) => (*ret).clone(),
                    _ => return None,
                }
            }
        };
        items.asked_of_c(&ret).then_some(ret)
    }

    /// Asks the value of `ty` at `place`, which C gave, the predicate of each refined value in
    /// it and the invariants of each struct, those inside first (`ffi.refine.1`).
    fn ask_given(&mut self, place: &Place, ty: &Ty, range: TextRange) {
        match ty {
            Ty::Refined(..) => self.kept(ty, vec![place.clone()], range),
            Ty::Adt(..) => {
                for (i, t) in self.items.field_types(ty, 0).iter().enumerate() {
                    self.ask_given(&place.field(i.fit::<u32>()), t, range);
                }
                self.invariant(place.clone(), ty, range);
            }
            _ => {}
        }
    }

    /// Marks the value at `place` as one the predicate of `ty` holds of (`crate::marks`),
    /// where the body has just seen that it does: a borrow of the place, a call of the
    /// predicate for the mark alone, and an `Assume` of what it gives. `ty` is a refinement,
    /// or a type parameter that is one in every instance (`T: Refined`); of any other type
    /// nothing is marked.
    pub(super) fn mark(&mut self, ty: &Ty, place: Place, range: TextRange) {
        // None in cleanup code (a `defer`'s body as unwinding runs it): no check is removed
        // there, and a call there would need its own way to unwind.
        if self.cfg.cleanup {
            return;
        }
        let items = self.items;
        let callee = match ty {
            Ty::Refined(k, _, args) => {
                let Some(r) = items.types[*k].refinement.as_ref() else {
                    return;
                };
                Callee::Fn {
                    func: r.check,
                    args: args.to_vec(),
                }
            }
            Ty::Param(..) => {
                let keeps = items.lang(LangTrait::Refined).and_then(|t| {
                    (items.traits[t].methods.iter())
                        .copied()
                        .find(|&m| items.fns[m].name == "__keeps")
                });
                let Some(func) = keeps else {
                    return;
                };
                Callee::Trait {
                    func,
                    args: vec![ty.clone()],
                }
            }
            _ => return,
        };
        let r = self.temp(Ty::reference(false, ty.clone()));
        self.cfg.assign(r, Rvalue::Ref(false, place));
        let ok = self.temp(Ty::Bool);
        let target = self.cfg.new_block();
        self.cfg.terminate_into(
            Terminator::Call {
                name: fn_name(items, callee.func()),
                callee,
                args: vec![Operand::Move(Place::local(r))],
                dest: Place::local(ok),
                target,
                on_error: None,
                range,
            },
            target,
        );
        self.cfg.push(Statement::Assume {
            cond: Operand::Copy(Place::local(ok)),
            ty: ty.clone(),
            range,
        });
    }

    /// What a call of `callee` may leave that is not of its type (`refine.base.2`): `Self`,
    /// if it may be a refinement that has the trait from its base, with what the function
    /// may change of it (what an argument the trait declares a `&mut` borrow of a type that
    /// holds `Self` borrows, with that type as declared) and whether its result holds one.
    fn inherited(&mut self, callee: &Callee, args: &mut [Operand]) -> Option<Inherited> {
        let Callee::Trait { func, args: targs } = callee else {
            return None;
        };
        let items = self.items;
        let sig = &items.fns[*func];
        let holds = |t: &Ty| t.any(&|t| matches!(t, Ty::Param(ParamId::SELF, _)));
        let changed: Vec<(usize, Ty)> = (0..sig.params.len().min(args.len()))
            .filter_map(|k| match &sig.params[k].ty {
                Ty::Ref(true, t) if holds(t) => Some((k, (**t).clone())),
                _ => None,
            })
            .collect();
        if !holds(&sig.ret) && !holds(&sig.fails) && changed.is_empty() {
            return None;
        }
        let tr = items.trait_ref_of(*func, targs)?;
        // A copy is the value it is of, `refine` checks what it makes, and no refinement is
        // of a closure.
        let exempt = [
            LangTrait::Copy,
            LangTrait::Refined,
            LangTrait::Fn,
            LangTrait::FnMut,
            LangTrait::FnOnce,
        ];
        if exempt.iter().any(|&l| items.lang(l) == Some(tr.trait_)) {
            return None;
        }
        let ty = self.solver.deep(targs.first()?);
        let may = match &ty {
            Ty::Refined(..) => self.solver.inherits(&ty, &tr),
            Ty::Param(..) | Ty::Assoc(_) | Ty::Opaque(_) => true,
            _ => false,
        };
        if !may {
            return None;
        }
        // A clone is the value it is of where the base's `clone` is the compiler's or the
        // prelude's all the way down; one written by hand gives what it will.
        if items.lang(LangTrait::Clone) == Some(tr.trait_)
            && matches!(ty, Ty::Refined(..))
            && self.clones_as_it_is(&ty, &mut Vec::new())
        {
            return None;
        }
        let mut borrows = Vec::new();
        for (k, declared) in changed {
            if let Some(of) = self.lent_place(&mut args[k]) {
                borrows.push((of, declared));
            }
        }
        Some(Inherited {
            ty,
            changed: borrows,
            result: holds(&sig.ret).then(|| sig.ret.clone()),
            error: holds(&sig.fails).then(|| sig.fails.clone()),
            targs: targs.clone(),
        })
    }

    /// Whether a clone of a value of type `ty` is the value: its `Clone` is derived or the
    /// prelude's, and so is that of each type it holds. Not a type not known here.
    fn clones_as_it_is(&mut self, ty: &Ty, within: &mut Vec<Ty>) -> bool {
        let items = self.items;
        match ty {
            Ty::Refined(..) => {
                let base = items.base(ty);
                self.clones_as_it_is(&base, within)
            }
            Ty::Tuple(ts) => ts.iter().all(|t| self.clones_as_it_is(t, within)),
            Ty::Array(t, _) | Ty::Slice(t) | Ty::Buf(t) => self.clones_as_it_is(t, within),
            Ty::Adt(_, _, targs) => {
                if within.contains(ty) {
                    return true;
                }
                within.push(ty.clone());
                let Some(tr) = items.lang_ref(LangTrait::Clone) else {
                    return false;
                };
                let method = items.traits[tr.trait_].methods.first().copied();
                let found = method.and_then(|m| self.solver.impl_method(m, ty, &tr));
                let Some((f, _)) = found else { return false };
                let sig = &items.fns[f];
                let own = sig.origin.is_some() || sig.src == moddil_sema::Src::Prelude;
                let fields = (0..items.adts[ty.adt().expect("an adt")].variants.len())
                    .flat_map(|v| items.field_types(ty, v.fit::<u32>()))
                    .collect::<Vec<_>>();
                own && targs.iter().all(|t| self.clones_as_it_is(t, within))
                    && fields.iter().all(|t| self.clones_as_it_is(t, within))
            }
            Ty::Param(..) | Ty::Assoc(_) | Ty::Opaque(_) | Ty::Dyn(..) | Ty::Closure(_) => false,
            // A number, a `bool`, a `char`, `()`, a function pointer, a raw pointer.
            _ => true,
        }
    }

    /// The place the `&mut` borrow `arg`, an argument of a call about to be made, lends: what
    /// it was just made a borrow of, or what it points to, the borrow then lent again for the
    /// call so that the place can be read once the call returns. `None` if `arg` is no local
    /// holding a `&mut` borrow.
    fn lent_place(&mut self, arg: &mut Operand) -> Option<Place> {
        let (Operand::Copy(p) | Operand::Move(p)) = &*arg else {
            return None;
        };
        if !p.projection.is_empty() {
            return None;
        }
        let local = p.local;
        if let Some(of) = self.cfg.mut_borrow_of(local) {
            return Some(of);
        }
        let ty = self.cfg.place_ty(self.items, &Place::local(local));
        let Ty::Ref(true, _) = self.solver.norm(&ty) else {
            return None;
        };
        let again = self.temp(ty);
        let of = Place::local(local).deref();
        self.cfg.assign(again, Rvalue::Ref(true, of.clone()));
        *arg = Operand::Move(Place::local(again));
        Some(of)
    }

    /// Asks each `Self` in the value at `place`, of type `declared` as the trait's function
    /// declares it (`Option<Self>`, `(Self, int)`, `Vec<Self>`), whether it is a `ty`
    /// (`refine.base.2`): the walk drop glue makes of the type, through a tuple's and a
    /// struct's fields, the variant an enum holds, an array's, a slice's and a `Buf`'s
    /// elements and a borrow. A type it cannot enter (a closure, a `dyn` value, an `impl
    /// Trait`, an associated type, a raw pointer, a type inside itself) is left unasked.
    fn kept_in(
        &mut self,
        this: &Inherited,
        place: Place,
        declared: &Ty,
        range: TextRange,
        within: &mut Vec<Ty>,
    ) {
        if !declared.any(&|t| matches!(t, Ty::Param(ParamId::SELF, _))) {
            return;
        }
        let items = self.items;
        match declared {
            Ty::Param(ParamId::SELF, _) => self.kept(&this.ty, vec![place], range),
            Ty::Tuple(ts) => {
                for (i, t) in ts.iter().enumerate() {
                    self.kept_in(this, place.field(i.fit::<u32>()), t, range, within);
                }
            }
            Ty::Ref(_, t) => self.kept_in(this, place.deref(), t, range, within),
            Ty::Array(t, _) | Ty::Slice(t) => self.kept_in_each(this, &place, t, range, within),
            Ty::Buf(t) => {
                let as_slice = items.fns.ids().find(|&f| {
                    items.fns[f].name == "as_slice"
                        && matches!(
                            crate::intrinsic::intrinsic(items, f),
                            Some(crate::Intrinsic::Buf(_))
                        )
                });
                let Some(func) = as_slice else { return };
                let elem = self.solver.deep(&t.subst(&this.targs));
                let buf = self.temp(Ty::reference(
                    false,
                    Ty::Buf(std::sync::Arc::new(elem.clone())),
                ));
                self.cfg.assign(buf, Rvalue::Ref(false, place));
                let all = self.temp(Ty::reference(
                    false,
                    Ty::Slice(std::sync::Arc::new(elem.clone())),
                ));
                self.call_into(
                    None,
                    Callee::Fn {
                        func,
                        args: vec![elem],
                    },
                    Place::local(all),
                    vec![Operand::Move(Place::local(buf))],
                    range,
                );
                self.kept_in_each(this, &Place::local(all).deref(), t, range, within);
            }
            // A refinement that holds `Self` (`NE<Self>`): its base is walked, and then it
            // is asked its own predicate, which may be of what the elements are.
            Ty::Refined(..) => {
                let base = items.base(declared);
                self.kept_in(this, place.clone(), &base, range, within);
                let whole = self.solver.deep(&declared.subst(&this.targs));
                self.kept(&whole, vec![place], range);
            }
            // The members of an error set that hold one: the error is one of them.
            Ty::Errors(members) => {
                let set = self.solver.deep(&self.cfg.place_ty(items, &place));
                if !matches!(set, Ty::Errors(_)) {
                    if let [only] = &members[..] {
                        self.kept_in(this, place, only, range, within);
                    }
                    return;
                }
                let join = self.cfg.new_block();
                for (k, member) in members.iter().enumerate() {
                    let Some(adt) = member.adt() else { continue };
                    if !member.any(&|t| matches!(t, Ty::Param(ParamId::SELF, _))) {
                        continue;
                    }
                    let is = self.temp(Ty::Bool);
                    self.cfg.assign(is, Rvalue::ErrorIs(place.clone(), adt));
                    let other = self.cfg.new_block();
                    self.cfg.branch(Operand::Copy(Place::local(is)), other);
                    self.kept_in(this, place.downcast(k.fit::<u32>()), member, range, within);
                    self.cfg.terminate_into(Terminator::Goto(join), other);
                }
                self.cfg.terminate_into(Terminator::Goto(join), join);
            }
            // (A type inside itself, as a list's next node is, is entered once.)
            Ty::Adt(a, ..) if !within.contains(declared) && !items.is_packed(declared) => {
                within.push(declared.clone());
                let def = &items.adts[*a];
                if def.is_enum {
                    let d = self.temp(Ty::Int);
                    self.cfg.assign(d, Rvalue::Discriminant(place.clone()));
                    let join = self.cfg.new_block();
                    for v in 0..def.variants.len().fit::<u32>() {
                        let fields = items.field_types(declared, v);
                        if !fields
                            .iter()
                            .any(|t| t.any(&|t| matches!(t, Ty::Param(ParamId::SELF, _))))
                        {
                            continue;
                        }
                        let is = self.temp(Ty::Bool);
                        self.cfg.assign(
                            is,
                            Rvalue::Binary(
                                BinOp::Eq,
                                Operand::Copy(Place::local(d)),
                                Operand::Const(Const::Int(i64::from(v))),
                            ),
                        );
                        let other = self.cfg.new_block();
                        self.cfg.branch(Operand::Copy(Place::local(is)), other);
                        let held = place.downcast(v);
                        for (i, t) in fields.iter().enumerate() {
                            self.kept_in(this, held.field(i.fit::<u32>()), t, range, within);
                        }
                        self.cfg.terminate_into(Terminator::Goto(join), other);
                    }
                    self.cfg.terminate_into(Terminator::Goto(join), join);
                } else {
                    for (i, t) in items.field_types(declared, 0).iter().enumerate() {
                        self.kept_in(this, place.field(i.fit::<u32>()), t, range, within);
                    }
                }
                within.pop();
            }
            _ => {}
        }
    }

    /// [`Builder::kept_in`] of each element, of declared type `elem`, of the array or slice
    /// at `all`: a loop over an index.
    fn kept_in_each(
        &mut self,
        this: &Inherited,
        all: &Place,
        elem: &Ty,
        range: TextRange,
        within: &mut Vec<Ty>,
    ) {
        let n = self.temp(Ty::Int);
        self.cfg.assign(n, Rvalue::Len(all.clone()));
        let i = self.temp(Ty::Int);
        self.cfg
            .assign(i, Rvalue::Use(Operand::Const(Const::Int(0))));
        let head = self.cfg.new_block();
        self.cfg.terminate_into(Terminator::Goto(head), head);
        let more = self.temp(Ty::Bool);
        self.cfg.assign(
            more,
            Rvalue::Binary(
                BinOp::Lt,
                Operand::Copy(Place::local(i)),
                Operand::Copy(Place::local(n)),
            ),
        );
        let done = self.cfg.new_block();
        self.cfg.branch(Operand::Copy(Place::local(more)), done);
        self.kept_in(this, all.index(i), elem, range, within);
        self.cfg.assign(
            i,
            Rvalue::Binary(
                BinOp::Add,
                Operand::Copy(Place::local(i)),
                Operand::Const(Const::Int(1)),
            ),
        );
        self.cfg.terminate_into(Terminator::Goto(head), done);
    }

    /// Traps unless each of `borrows` points to a value of `ty` (`refine.base.2`): the
    /// prelude's `__inherited` of it, which is its predicate if it is a refinement. What
    /// passes is marked as of the refinement ([`Builder::mark`]).
    fn kept(&mut self, ty: &Ty, places: Vec<Place>, range: TextRange) {
        let Some(func) = self.items.prelude_fn("__inherited") else {
            return;
        };
        for place in places {
            let checked = place.clone();
            let r = self.temp(Ty::reference(false, ty.clone()));
            self.cfg.assign(r, Rvalue::Ref(false, place));
            let ok = self.temp(Ty::Bool);
            self.call_into(
                None,
                Callee::Fn {
                    func,
                    args: vec![ty.clone()],
                },
                Place::local(ok),
                vec![Operand::Move(Place::local(r))],
                range,
            );
            self.cfg.push(Statement::Assert {
                cond: Operand::Copy(Place::local(ok)),
                expected: true,
                trap: TrapClass::Refinement,
                range,
                parts: Vec::new(),
            });
            // Past the check, the predicate of the refinement holds of it, and that of each
            // refinement it is of: the check asked them all. (Not where the type is a type
            // parameter, which need not be a refinement.)
            let mut of = ty.clone();
            while matches!(of, Ty::Refined(..)) && !self.cfg.cleanup {
                self.mark(&of, checked.clone(), range);
                of = self.items.base(&of);
            }
        }
    }

    pub(super) fn stmt(&mut self, s: &Stmt) {
        match *s {
            Stmt::Let {
                pat, init, else_, ..
            } => {
                let Some(init) = init else {
                    // `let x;`: declared, and given its value by an assignment
                    // (`stmt.let.uninit.1`).
                    if let PatKind::Bind { local, sub: None } = self.hir.pats[pat].kind {
                        let named = self.local(local);
                        let mutable = self.hir.locals[local].mutable;
                        self.cfg.late(named, mutable);
                    }
                    return;
                };
                if let PatKind::Bind { local, sub: None } = self.hir.pats[pat].kind {
                    // Declared after its initialiser is evaluated: `let x = x + 1` reads the
                    // outer `x`.
                    let t = self.temp(self.types.local(local));
                    self.eval_into(t, init);
                    let named = self.local(local);
                    let ty = self.types.local(local);
                    let op = self.use_place(Place::local(t), &ty);
                    self.cfg.assign(named, Rvalue::Use(op));
                    return;
                }
                let place = self.scrutinee(init);
                let fail = self.cfg.new_block();
                self.match_pat(pat, &place, fail);
                if let Some(x) = else_ {
                    let matched = self.cfg.current();
                    self.cfg.continue_in(fail);
                    // The `else` block diverges.
                    let ignored = self.temp(Ty::Never);
                    self.eval_into(ignored, x);
                    self.cfg.terminate_into(Terminator::Unreachable, matched);
                }
            }
            Stmt::Defer(body) => {
                self.scopes.push(ScopeItem::Defer(body));
                self.cfg.node = self.scopes.node();
            }
            Stmt::ErrDefer(body) => self.errdefer(body),
            Stmt::Expr {
                expr,
                observe: true,
                ..
            } => {
                // Observing reads the value; a place keeps it.
                let place = self.place(expr);
                self.cfg.push(Statement::Observe {
                    range: self.range(expr),
                    value: Operand::Copy(place),
                });
            }
            Stmt::Expr { expr, .. } => {
                // A place whose value is discarded is read, not moved, as `let _ = p` would.
                if let Some(place) = self.place_of(expr) {
                    let at = self.range(expr);
                    let outer = self.cfg.set_span(at);
                    self.cfg.push(Statement::Read(place));
                    self.cfg.set_span(outer);
                } else {
                    let t = self.temp(self.ty(expr));
                    self.eval_into(t, expr);
                }
            }
        }
    }
}

/// Where `fmt"…"` writes (`text.write.2`): the `String` it makes, or a local holding the
/// `&mut dyn TextWrite` of `w.write_fmt(…)`.
#[derive(Clone, Copy)]
enum Sink {
    String(Local),
    Dyn(Local),
}

/// How a hole with a spec gets its text, before it is padded.
struct HoleText {
    /// The type written: what a borrow points to, and a refinement's base.
    base: Ty,
    /// For a spec with a base (`expr.fmt.spec.4`): the base, and `RadixText::write_radix`,
    /// which writes an integer's digits in it.
    radix: Option<(Radix, FnId)>,
    /// For a float with fixed digits (`expr.fmt.spec.3`) or in exponent form
    /// (`expr.fmt.spec.5`): its `fixed_text` or `exp_text`, and the arguments after the float.
    float: Option<(FnId, Vec<Operand>)>,
}

impl HoleText {
    /// Where the text goes in its width, as the prelude's padding takes it: 0 for the left, 1
    /// for the centre, 2 for the right, where a number goes unless the spec says.
    fn align(&self, spec: &Spec) -> i64 {
        match spec.align {
            Some(Align::Center) => 1,
            Some(Align::Right) => 2,
            None if matches!(self.base, Ty::Int | Ty::Num(_)) => 2,
            Some(Align::Left) | None => 0,
        }
    }

    /// Whether a precision cuts the text: it does for text, unless written as `Debug` shows
    /// it.
    fn cuts(&self, items: &ItemTree, spec: &Spec) -> bool {
        (self.base == Ty::Str || self.base == items.string_ty()) && !spec.debug
    }
}
