//! What an assignment computes: each rvalue's value, if it has one.

use moddil_cast::{Fit, Low};
use moddil_mir::CompileError;
use moddil_mir::{AggregateKind, BinOp, Operand, Place, Projection, Rvalue, UnOp};
use moddil_sema::{Num, Ty};
use naga::{BinaryOperator, Expression, Handle, Literal, ScalarKind, UnaryOperator};

use super::caps::array_len;
use super::{Cap, FnLowering};
use crate::types::ERROR_TYPE;

/// An rvalue's value, or `None` for one with no value.
type Value = Result<Option<Handle<Expression>>, CompileError>;

impl FnLowering<'_, '_, '_> {
    /// The value of `rv`, assigned to a place of type `ty`.
    pub(super) fn rvalue(&mut self, rv: &Rvalue, ty: &Ty) -> Value {
        Ok(match rv {
            Rvalue::Use(op) => {
                let from = self.operand_ty(op);
                let v = self.operand(op)?;
                self.error_as(v, &from, ty)?
            }
            // A part of an array or slice, borrowed: a slice.
            Rvalue::Ref(_, place)
                if matches!(place.projection.last(), Some(Projection::Subslice(..))) =>
            {
                let Some((&Projection::Subslice(a, b), before)) = place.projection.split_last()
                else {
                    unreachable!("a subslice")
                };
                let base = Place {
                    local: place.local,
                    projection: before.to_vec(),
                };
                self.subslice(&base, a, b)?
            }
            Rvalue::Unsize(op, _) if self.l.types.slice_elem(ty).is_some() => {
                self.whole_slice(op, ty)?
            }
            Rvalue::Repeat(op, n) => {
                let Ty::Len(n) = n else {
                    return Err(CompileError::unsupported(
                        "an array of unknown length in a kernel",
                    ));
                };
                let Some(th) = self.l.types.ty(ty)? else {
                    return Ok(None);
                };
                let Some(v) = self.operand(op)? else {
                    return Ok(None);
                };
                Some(self.w.emit(Expression::Compose {
                    ty: th,
                    components: vec![v; (*n).low::<usize>()],
                }))
            }
            Rvalue::ConstArg(n) => {
                let Ty::Len(n) = n else {
                    return Err(CompileError::unsupported("a length not known in a kernel"));
                };
                Some(self.const_wide(*n)?)
            }
            Rvalue::Len(place) => {
                let n = self.len_of(place)?;
                Some(self.wide_of_i32(n)?)
            }
            Rvalue::Holds(_) => {
                return Err(CompileError::unsupported("a linear value in a kernel"));
            }
            // Whether the error is of struct or enum `adt`: an error of several types says
            // which it is, and one type's is what it is.
            Rvalue::ErrorIs(place, adt) => {
                let t = self.l.types.plain(&self.place_ty(place));
                Some(match (&t, self.place(place)?) {
                    (Ty::Errors(_), Some((p, _))) => {
                        let which = self.w.member(p, ERROR_TYPE);
                        let which = self.w.load(which);
                        let wanted = self.w.lit(Literal::U32(adt.raw()));
                        self.w.bin(BinaryOperator::Equal, which, wanted)
                    }
                    _ => self.w.lit(Literal::Bool(t.adt() == Some(*adt))),
                })
            }
            // A const's value (`comptime.static.1`): what its function gives, which a kernel
            // works out where it reads it. A borrow of it is the value.
            Rvalue::StaticRef(callee) => {
                let (func, targs) = (self.l.mono.constant(callee, &[]))
                    .ok_or("a trait's const for a type without it")?;
                let h = self.function(moddil_sema::Item::Fn(func), &targs, &[])?;
                if self.l.module.functions[h].result.is_none() {
                    return Ok(None);
                }
                Some(self.call_value(h, Vec::new()))
            }
            Rvalue::InBounds(i, place) => Some(self.in_bounds(i, place)?),
            Rvalue::SpanOk(a, b, place) => Some(self.span_ok(a, b, place)?),
            Rvalue::Ref(_, place) => self.place_value(place)?,
            Rvalue::Unary(op, a) => self.unary(*op, a)?,
            Rvalue::Binary(op, a, b) => Some(self.binary(*op, a, b)?),
            Rvalue::Overflows(op, a, b) => Some(self.overflows(*op, a, b)?),
            Rvalue::NegOverflows(a) => self.neg_overflows(a)?,
            Rvalue::Aggregate(kind, ops) => self.aggregate(kind, ops, ty)?,
            Rvalue::Discriminant(place) => {
                let Some((ptr, _)) = self.place(place)? else {
                    return Err(CompileError::unsupported("a variant of `()`"));
                };
                let tag = self.w.member(ptr, 0);
                let tag = self.w.load(tag);
                Some(self.wide_of_i32(tag)?)
            }
            Rvalue::Widen(op, to) => {
                let from = self.operand_ty(op);
                let Some(v) = self.operand(op)? else {
                    return Ok(None);
                };
                Some(self.widened(v, &from, to)?)
            }
            other => {
                return Err(CompileError::unsupported(format!(
                    "`{other:?}` in a kernel"
                )));
            }
        })
    }

    /// The error `v` of type `from` as type `to`, where one of them is an error set and the
    /// other a member of it or another set (`err.set.2`): the code's view of the errors, as the
    /// MIR gives it. A set says which type its error is of, and has a value of each member,
    /// those it is not being zero. Any other value is as it is.
    fn error_as(&mut self, v: Option<Handle<Expression>>, from: &Ty, to: &Ty) -> Value {
        let (from, to) = (self.l.types.plain(from), self.l.types.plain(to));
        match (&from, &to) {
            _ if from == to => Ok(v),
            (_, Ty::Errors(members)) => {
                let th = (self.l.types.ty(&to)?).ok_or("an error set with no value")?;
                let which = match (&from, v) {
                    (Ty::Errors(_), Some(v)) => self.w.member(v, ERROR_TYPE),
                    _ => {
                        let adt = from.adt().ok_or_else(|| {
                            CompileError::unsupported(format!("an error of type `{from}`"))
                        })?;
                        self.w.lit(Literal::U32(adt.raw()))
                    }
                };
                let mut parts = vec![which];
                for m in members.iter() {
                    let Some(mt) = self.l.types.ty(m)? else {
                        continue;
                    };
                    let had = match (&from, v) {
                        (Ty::Errors(have), Some(v)) => {
                            let k = have.iter().position(|h| h == m);
                            let index = match k {
                                Some(k) => self.l.types.error_member(&from, k)?,
                                None => None,
                            };
                            index.map(|index| self.w.member(v, index))
                        }
                        (_, v) => v.filter(|_| from == *m),
                    };
                    parts.push(had.unwrap_or_else(|| self.w.add(Expression::ZeroValue(mt))));
                }
                Ok(Some(self.w.emit(Expression::Compose {
                    ty: th,
                    components: parts,
                })))
            }
            (Ty::Errors(members), _) => {
                let k = (members.iter().position(|m| *m == to)).ok_or_else(|| {
                    CompileError::unsupported(format!("an error of `{from}` as a `{to}`"))
                })?;
                let index = self.l.types.error_member(&from, k)?;
                Ok(index.and_then(|index| v.map(|v| self.w.member(v, index))))
            }
            _ => Ok(v),
        }
    }

    /// The array `op` borrowed as a slice (of type `ty`): all of it.
    fn whole_slice(&mut self, op: &Operand, ty: &Ty) -> Value {
        let elem = self.l.types.slice_elem(ty).expect("a slice");
        let cap = array_len(&self.l.types.plain(&self.operand_ty(op)))
            .ok_or("a slice of other than an array or a `Vec`, in a kernel")?;
        let sty = self.l.types.slice(&elem, cap)?;
        let Some(v) = self.operand(op)? else {
            return Ok(None);
        };
        let zero = self.w.lit(Literal::I32(0));
        let n = self.w.lit(Literal::I32(cap.fit::<i32>()));
        Ok(Some(self.w.emit(Expression::Compose {
            ty: sty,
            components: vec![v, zero, n],
        })))
    }

    /// The length of the array or slice at `place`, as a `u32`.
    fn len_u32(&mut self, place: &Place) -> Result<Handle<Expression>, CompileError> {
        let n = self.len_of(place)?;
        Ok(self.w.bits_as(n, ScalarKind::Uint))
    }

    /// Whether `int` index `i` is in the bounds of the array or slice at `place`: its high word
    /// is 0 and its low below the length.
    fn in_bounds(
        &mut self,
        i: &Operand,
        place: &Place,
    ) -> Result<Handle<Expression>, CompileError> {
        let i = self.operand(i)?.ok_or("an index")?;
        let n = self.len_u32(place)?;
        let (lo, hi) = (self.w.member(i, 0), self.w.member(i, 1));
        let zero = self.w.lit(Literal::U32(0));
        let small = self.w.bin(BinaryOperator::Equal, hi, zero);
        let below = self.w.bin(BinaryOperator::Less, lo, n);
        Ok(self.w.bin(BinaryOperator::LogicalAnd, small, below))
    }

    /// Whether `a..b` is a span of the array or slice at `place`: both high words are 0, and
    /// `a <= b <= ` the length.
    fn span_ok(
        &mut self,
        a: &Operand,
        b: &Operand,
        place: &Place,
    ) -> Result<Handle<Expression>, CompileError> {
        let a = self.operand(a)?.ok_or("an index")?;
        let b = self.operand(b)?.ok_or("an index")?;
        let n = self.len_u32(place)?;
        let zero = self.w.lit(Literal::U32(0));
        let (alo, ahi) = (self.w.member(a, 0), self.w.member(a, 1));
        let (blo, bhi) = (self.w.member(b, 0), self.w.member(b, 1));
        let a0 = self.w.bin(BinaryOperator::Equal, ahi, zero);
        let b0 = self.w.bin(BinaryOperator::Equal, bhi, zero);
        let c1 = self.w.bin(BinaryOperator::LessEqual, alo, blo);
        let c2 = self.w.bin(BinaryOperator::LessEqual, blo, n);
        let x = self.w.bin(BinaryOperator::LogicalAnd, a0, b0);
        let y = self.w.bin(BinaryOperator::LogicalAnd, c1, c2);
        Ok(self.w.bin(BinaryOperator::LogicalAnd, x, y))
    }

    fn unary(&mut self, op: UnOp, a: &Operand) -> Value {
        let t = self.l.types.plain(&self.operand_ty(a));
        let Some(a) = self.operand(a)? else {
            return Ok(None);
        };
        if t == Ty::Int {
            let name = if op == UnOp::Neg {
                "wide_neg"
            } else {
                "wide_not"
            };
            return Ok(Some(self.call_wide(name, vec![a])?));
        }
        let op = match (op, &t) {
            (UnOp::Neg, _) => UnaryOperator::Negate,
            (UnOp::Not, Ty::Bool) => UnaryOperator::LogicalNot,
            (UnOp::Not, _) => UnaryOperator::BitwiseNot,
        };
        Ok(Some(self.w.emit(Expression::Unary { op, expr: a })))
    }

    /// The values of `a` and `b`, the operands of an operator, and their type.
    fn operands(
        &mut self,
        a: &Operand,
        b: &Operand,
    ) -> Result<(Ty, Handle<Expression>, Handle<Expression>), CompileError> {
        let t = self.l.types.plain(&self.operand_ty(a));
        let (Some(a), Some(b)) = (self.operand(a)?, self.operand(b)?) else {
            return Err(CompileError::unsupported("an operator on `()` in a kernel"));
        };
        Ok((t, a, b))
    }

    fn binary(
        &mut self,
        op: BinOp,
        a: &Operand,
        b: &Operand,
    ) -> Result<Handle<Expression>, CompileError> {
        let (t, a, b) = self.operands(a, b)?;
        if t == Ty::Int {
            return self.wide_binary(op, a, b);
        }
        if t == Ty::Str {
            return self.text_binary(op, a, b);
        }
        // A NaN differs from every float, itself too, as on the CPU: so `!=` is not `==`, a
        // GPU's own `!=` being false of what does not compare.
        if op == BinOp::Ne && t == Ty::Num(Num::F32) {
            let equal = self.w.bin(BinaryOperator::Equal, a, b);
            return Ok(self.w.emit(Expression::Unary {
                op: UnaryOperator::LogicalNot,
                expr: equal,
            }));
        }
        // A shift's amount is a `u32` in WGSL.
        let b = if matches!(op, BinOp::Shl | BinOp::Shr) {
            self.w.value_as(b, ScalarKind::Uint)
        } else {
            b
        };
        Ok(self.w.bin(binary_operator(op, t == Ty::Bool), a, b))
    }

    /// Whether `a op b` overflows: checked as on the CPU (`gpu.trap.1`).
    fn overflows(
        &mut self,
        op: BinOp,
        a: &Operand,
        b: &Operand,
    ) -> Result<Handle<Expression>, CompileError> {
        let (t, a, b) = self.operands(a, b)?;
        Ok(match t {
            Ty::Int => {
                let (name, args) = match op {
                    BinOp::Add => ("wide_add_overflows", vec![a, b]),
                    BinOp::Sub => ("wide_sub_overflows", vec![a, b]),
                    BinOp::Mul => ("wide_mul_overflows", vec![a, b]),
                    BinOp::Div => ("wide_div_overflows", vec![a, b]),
                    BinOp::Shl => ("wide_shl_overflows", vec![a, b]),
                    BinOp::Shr => ("wide_shift_overflows", vec![b]),
                    _ => return Ok(self.w.lit(Literal::Bool(false))),
                };
                self.call_wide(name, args)?
            }
            Ty::Num(n) if !n.is_float() => self.small_overflows(op, n, a, b),
            _ => self.w.lit(Literal::Bool(false)),
        })
    }

    /// Whether `-a` overflows.
    fn neg_overflows(&mut self, a: &Operand) -> Value {
        let t = self.l.types.plain(&self.operand_ty(a));
        let Some(a) = self.operand(a)? else {
            return Ok(None);
        };
        Ok(Some(match t {
            Ty::Int => self.call_wide("wide_neg_overflows", vec![a])?,
            Ty::Num(n) if n.is_signed() => {
                let least = self.w.lit(Literal::I32(n.int_range().0.low::<i32>()));
                self.w.bin(BinaryOperator::Equal, a, least)
            }
            _ => self.w.lit(Literal::Bool(false)),
        }))
    }

    /// A value of type `ty` made of `ops`: a tuple, a struct, an array, a closure (its
    /// captures), or an enum's variant.
    fn aggregate(&mut self, kind: &AggregateKind, ops: &[Operand], ty: &Ty) -> Value {
        let Some(th) = self.l.types.ty(ty)? else {
            return Ok(None);
        };
        // The types of the fields `ops` are: an error given as a field of another view of the
        // errors (`Err(e)`) is made that.
        let fields = match (kind, self.l.types.variants(ty)) {
            (AggregateKind::Adt { variant, .. }, Some(vs)) => vs.get(*variant as usize).cloned(),
            (AggregateKind::Array | AggregateKind::Closure(_), _) => None,
            _ => self.l.types.fields(ty),
        };
        let mut vals = Vec::new();
        for (k, op) in ops.iter().enumerate() {
            // A slice kept in a value is of the CPU's memory: one of an array is its array,
            // whose length the value's type does not say.
            if let Operand::Copy(p) | Operand::Move(p) = op
                && self.l.types.slice_elem(&self.operand_ty(op)).is_some()
                && self.cap_of(p) != Some(Cap::Memory)
            {
                return Err(CompileError::unsupported(
                    "a slice of an array kept in a value, in a kernel",
                ));
            }
            let v = self.operand(op)?;
            let v = match fields.as_ref().and_then(|fs| fs.get(k)) {
                Some(field) => {
                    let (from, to) = (self.operand_ty(op), self.concrete(field));
                    self.error_as(v, &from, &to)?
                }
                None => v,
            };
            vals.extend(v);
        }
        let components = match (kind, self.l.types.variants(ty)) {
            (AggregateKind::Adt { variant, .. }, Some(variants)) => {
                self.variant_members(*variant, &variants, vals)?
            }
            _ => vals,
        };
        Ok(Some(
            self.w.emit(Expression::Compose { ty: th, components }),
        ))
    }

    /// The members of an enum's value of variant `variant`, whose fields are `vals`: the tag,
    /// then every variant's fields, those of the others zero.
    fn variant_members(
        &mut self,
        variant: u32,
        variants: &[Vec<Ty>],
        vals: Vec<Handle<Expression>>,
    ) -> Result<Vec<Handle<Expression>>, CompileError> {
        let mut members = vec![self.w.lit(Literal::I32(variant.fit::<i32>()))];
        let mut vals = vals.into_iter();
        for (v, fields) in variants.iter().enumerate() {
            for f in fields {
                // A field with no value is no member.
                let Some(ft) = self.l.types.ty(f)? else {
                    continue;
                };
                if v.fit::<u32>() == variant {
                    members.push(vals.next().ok_or("a variant's field")?);
                } else {
                    members.push(self.w.add(Expression::ZeroValue(ft)));
                }
            }
        }
        Ok(members)
    }
}

/// WGSL's operator for `op`, on `bool`s (`bools`) or numbers.
fn binary_operator(op: BinOp, bools: bool) -> BinaryOperator {
    match op {
        BinOp::Add => BinaryOperator::Add,
        BinOp::Sub => BinaryOperator::Subtract,
        BinOp::Mul => BinaryOperator::Multiply,
        BinOp::Div => BinaryOperator::Divide,
        BinOp::Rem => BinaryOperator::Modulo,
        BinOp::BitAnd if bools => BinaryOperator::LogicalAnd,
        BinOp::BitOr if bools => BinaryOperator::LogicalOr,
        BinOp::BitAnd => BinaryOperator::And,
        BinOp::BitOr => BinaryOperator::InclusiveOr,
        BinOp::BitXor => BinaryOperator::ExclusiveOr,
        BinOp::Shl => BinaryOperator::ShiftLeft,
        BinOp::Shr => BinaryOperator::ShiftRight,
        BinOp::Eq => BinaryOperator::Equal,
        BinOp::Ne => BinaryOperator::NotEqual,
        BinOp::Lt => BinaryOperator::Less,
        BinOp::Le => BinaryOperator::LessEqual,
        BinOp::Gt => BinaryOperator::Greater,
        BinOp::Ge => BinaryOperator::GreaterEqual,
    }
}
