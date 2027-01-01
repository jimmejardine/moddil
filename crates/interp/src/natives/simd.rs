//! `Simd<T, N>` and `Mask<N>` (`simd.*`): each operation lane by lane, with each lane's scalar
//! rules (an integer lane traps as its scalar would), and reductions in the fixed tree order.

use moddil_cast::{Fit, Low};
use moddil_mir::{BinOp, LanePair, Lanewise, MathFn, SimdOp, TrapClass, UnOp, tree};
use moddil_sema::Ty;

use super::{Natives, pointer};
use crate::cmem::CMEM;
use crate::stack::Stack;
use crate::value::Value;

/// Lanes `a` and `b` as `pair` says, an integer's checked as its scalar operator is.
fn lane(pair: LanePair, a: Value, b: Value) -> Result<Value, TrapClass> {
    let op = match pair {
        LanePair::Min => return Ok(least(MathFn::Min, a, b)),
        LanePair::Max => return Ok(least(MathFn::Max, a, b)),
        LanePair::Checked(op) | LanePair::Wrapping(op) => op,
    };
    if !is_float(&a) && pair == LanePair::Checked(op) {
        let zero = match &b {
            Value::Num(_, x) => *x == 0,
            v => v.as_int() == 0,
        };
        if zero && matches!(op, BinOp::Div | BinOp::Rem) {
            return Err(TrapClass::DivisionByZero);
        }
        if crate::ops::overflows(op, &a, &b) {
            return Err(TrapClass::Overflow);
        }
    }
    Ok(crate::ops::binary(op, a, b))
}

/// Whether `a` is less than `b`.
fn less(a: &Value, b: &Value) -> bool {
    crate::ops::binary(BinOp::Lt, a.clone(), b.clone()) == Value::Bool(true)
}

/// The lesser (`op` is `Min`) or the greater (`Max`) of lanes `a` and `b`.
fn least(op: MathFn, a: Value, b: Value) -> Value {
    if is_float(&a) {
        float_lane(op, &a, Some(&b))
    } else if less(&a, &b) == (op == MathFn::Min) {
        a
    } else {
        b
    }
}

fn is_float(x: &Value) -> bool {
    matches!(x, Value::Num(n, _) if n.is_float())
}

/// The scalar float function `op` on a float lane.
fn float_lane(op: MathFn, x: &Value, y: Option<&Value>) -> Value {
    let (n, a) = match x {
        Value::Num(n, a) => (*n, *a),
        other => unreachable!("a float lane: {other:?}"),
    };
    let b = match y {
        Some(Value::Num(_, b)) => crate::num::float(n, *b),
        _ => 0.0,
    };
    crate::num::float_fn(n, op, crate::num::float(n, a), b)
}

/// Lane `x` negated, an integer's checked.
fn negated(x: Value) -> Result<Value, TrapClass> {
    if !is_float(&x) && crate::ops::neg_overflows(&x) {
        return Err(TrapClass::Overflow);
    }
    Ok(crate::ops::unary(UnOp::Neg, x))
}

/// The float function `f` of lane `x`; of an integer's, `abs` is checked and the others give it
/// as it is.
fn each(f: MathFn, x: Value) -> Result<Value, TrapClass> {
    if is_float(&x) {
        return Ok(float_lane(f, &x, None));
    }
    let zero = match &x {
        Value::Num(k, _) => crate::num::int(*k, 0),
        _ => Value::Int(0),
    };
    if f == MathFn::Abs && less(&x, &zero) {
        negated(x)
    } else {
        Ok(x)
    }
}

impl Natives<'_> {
    fn simd_value(&self, lanes: Vec<Value>) -> Value {
        Value::Adt {
            adt: self.prelude.simd,
            variant: 0,
            fields: vec![Value::Array(lanes)],
        }
    }

    fn mask_value(&self, lanes: Vec<bool>) -> Value {
        Value::Adt {
            adt: self.prelude.mask,
            variant: 0,
            fields: vec![Value::Array(lanes.into_iter().map(Value::Bool).collect())],
        }
    }

    /// A `Simd`'s or `Mask`'s lanes, through any borrow.
    fn lanes_of(v: &Value, stack: &Stack<'_>) -> Vec<Value> {
        let lanes = |v: &Value| match v {
            Value::Adt { fields, .. } => match fields.first() {
                Some(Value::Array(xs)) => xs.clone(),
                other => unreachable!("lanes: {other:?}"),
            },
            other => unreachable!("a `Simd`: {other:?}"),
        };
        // Read where it is: only the lanes are copied.
        match v {
            Value::Ref(p, _) => match stack.at_ref(p) {
                Some(v) => lanes(v),
                None => lanes(&stack.deref(v)),
            },
            v => lanes(v),
        }
    }

    /// `Simd`'s and `Mask`'s built-in functions.
    pub(super) fn simd(
        &self,
        op: SimdOp,
        args: &[Value],
        type_args: &[Ty],
        stack: &mut Stack<'_>,
    ) -> Result<Value, TrapClass> {
        let n = match type_args.get(1).or(type_args.first()) {
            Some(Ty::Len(n)) => (*n).low::<usize>(),
            _ => type_args
                .iter()
                .find_map(|t| match t {
                    Ty::Len(n) => Some((*n).low::<usize>()),
                    _ => None,
                })
                .unwrap_or(0),
        };
        let lanes = |i: usize, stack: &Stack<'_>| Self::lanes_of(&args[i], stack);
        let bools = |i: usize, stack: &Stack<'_>| -> Vec<bool> {
            lanes(i, stack)
                .into_iter()
                .map(|b| b == Value::Bool(true))
                .collect()
        };
        match op.lanewise() {
            Lanewise::Pairs(pair) => {
                let (a, b) = (lanes(0, stack), lanes(1, stack));
                let out: Result<Vec<Value>, TrapClass> = a
                    .into_iter()
                    .zip(b)
                    .map(|(x, y)| lane(pair, x, y))
                    .collect();
                return Ok(self.simd_value(out?));
            }
            Lanewise::Negates => {
                let out: Result<Vec<Value>, TrapClass> =
                    lanes(0, stack).into_iter().map(negated).collect();
                return Ok(self.simd_value(out?));
            }
            Lanewise::Each(f) => {
                let out: Result<Vec<Value>, TrapClass> =
                    lanes(0, stack).into_iter().map(|x| each(f, x)).collect();
                return Ok(self.simd_value(out?));
            }
            Lanewise::Compares(by) => {
                let (a, b) = (lanes(0, stack), lanes(1, stack));
                let pairs = a.into_iter().zip(b);
                let holds = |(x, y)| crate::ops::binary(by, x, y) == Value::Bool(true);
                return Ok(self.mask_value(pairs.map(holds).collect()));
            }
            Lanewise::Reduces(pair) => {
                let all = tree(lanes(0, stack), |x, y| lane(pair, x, y))?;
                return Ok(all.unwrap_or(Value::Unit));
            }
            Lanewise::Moves => {}
        }
        Ok(match op {
            SimdOp::MaskNot => self.mask_value(bools(0, stack).into_iter().map(|b| !b).collect()),
            SimdOp::MaskAnd | SimdOp::MaskOr => {
                let (a, b) = (bools(0, stack), bools(1, stack));
                let and = op == SimdOp::MaskAnd;
                let out = a
                    .into_iter()
                    .zip(b)
                    .map(|(x, y)| if and { x && y } else { x || y })
                    .collect();
                self.mask_value(out)
            }
            SimdOp::MaskAny => Value::Bool(bools(0, stack).into_iter().any(|b| b)),
            SimdOp::MaskAll => Value::Bool(bools(0, stack).into_iter().all(|b| b)),
            SimdOp::MaskCount => Value::Int(
                bools(0, stack)
                    .into_iter()
                    .filter(|b| *b)
                    .count()
                    .fit::<i64>(),
            ),
            SimdOp::Splat => self.simd_value(vec![args[0].clone(); n]),
            SimdOp::MaskSplat => self.mask_value(vec![args[0] == Value::Bool(true); n]),
            SimdOp::FromSlice => {
                // The slice's first lanes only: the rest of it is not copied.
                let mut p = pointer(&args[0]);
                if stack.len_at(&p) < n {
                    return Err(TrapClass::IndexOutOfBounds);
                }
                if p.frame != CMEM {
                    p.span = Some((p.span.map_or(0, |(start, _)| start), n.fit::<u32>()));
                }
                match stack.load(&p) {
                    Value::Array(mut xs) | Value::Buf(_, mut xs) => {
                        xs.truncate(n);
                        self.simd_value(xs)
                    }
                    other => unreachable!("a slice: {other:?}"),
                }
            }
            SimdOp::WriteTo => {
                // The slice's first lanes only are written.
                let src = lanes(0, stack);
                let mut p = pointer(&args[1]);
                if stack.len_at(&p) < src.len() {
                    return Err(TrapClass::IndexOutOfBounds);
                }
                if p.frame == CMEM {
                    // C's memory is written as the whole array it is.
                    let mut xs = match stack.load(&p) {
                        Value::Array(xs) | Value::Buf(_, xs) => xs,
                        other => unreachable!("a slice: {other:?}"),
                    };
                    xs[..src.len()].clone_from_slice(&src);
                    stack.store(&p, Value::Array(xs));
                } else {
                    p.span = Some((p.span.map_or(0, |(start, _)| start), src.len().fit::<u32>()));
                    stack.store(&p, Value::Array(src));
                }
                Value::Unit
            }
            SimdOp::Reverse => {
                let mut xs = lanes(0, stack);
                xs.reverse();
                self.simd_value(xs)
            }
            SimdOp::RotateLeft | SimdOp::RotateRight => {
                let xs = lanes(0, stack);
                let len = xs.len().max(1).fit::<i64>();
                let k = args[1].as_int().rem_euclid(len).fit::<usize>();
                let k = if op == SimdOp::RotateLeft {
                    k
                } else {
                    (len.low::<usize>() - k) % len.low::<usize>()
                };
                let out = (0..xs.len())
                    .map(|i| xs[(i + k) % xs.len()].clone())
                    .collect();
                self.simd_value(out)
            }
            SimdOp::Interleave | SimdOp::Deinterleave => {
                let (a, b) = (lanes(0, stack), lanes(1, stack));
                let len = a.len();
                let all: Vec<Value> = if op == SimdOp::Interleave {
                    a.into_iter().zip(b).flat_map(|(x, y)| [x, y]).collect()
                } else {
                    let both: Vec<Value> = a.into_iter().chain(b).collect();
                    let evens = both.iter().step_by(2).cloned();
                    let odds = both.iter().skip(1).step_by(2).cloned();
                    evens.chain(odds).collect()
                };
                let (x, y) = all.split_at(len);
                crate::calls::tuple(vec![
                    self.simd_value(x.to_vec()),
                    self.simd_value(y.to_vec()),
                ])
            }
            SimdOp::Blend => {
                let m = lanes(0, stack);
                let (a, b) = (lanes(1, stack), lanes(2, stack));
                let out = m
                    .into_iter()
                    .zip(a.into_iter().zip(b))
                    .map(|(c, (x, y))| if c == Value::Bool(true) { x } else { y })
                    .collect();
                self.simd_value(out)
            }
            op => unreachable!("`{}` is lane by lane", op.name()),
        })
    }
}
