//! `Simd<T, N>` and `Mask<N>` (`simd.*`): each operation lane by lane, with each lane's scalar
//! rules (an integer lane traps as its scalar would), and reductions in the fixed tree order.

use moddil_mir::{BinOp, FloatOp, SimdOp, TrapClass, UnOp};
use moddil_sema::Ty;

use super::{Natives, pointer};
use crate::cmem::CMEM;
use crate::stack::Stack;
use crate::value::Value;

/// Lane `a op b`, checked as the scalar operator is unless `wrapping`.
fn lane(op: BinOp, a: Value, b: Value, wrapping: bool) -> Result<Value, TrapClass> {
    let int = !matches!(a, Value::Num(n, _) if n.is_float());
    if int && matches!(op, BinOp::Div | BinOp::Rem) {
        let zero = match &b {
            Value::Num(_, x) => *x == 0,
            v => v.as_int() == 0,
        };
        if zero {
            return Err(TrapClass::DivisionByZero);
        }
    }
    if int && !wrapping && crate::ops::overflows(op, &a, &b) {
        return Err(TrapClass::Overflow);
    }
    Ok(crate::ops::binary(op, a, b))
}

/// `xs` combined in the fixed tree order (`simd.reduce.1`): the first half's lanes with the
/// second half's, lane by lane, an odd lane out carried to the end, until one is left.
pub(crate) fn tree(
    mut xs: Vec<Value>,
    f: &mut dyn FnMut(Value, Value) -> Result<Value, TrapClass>,
) -> Result<Value, TrapClass> {
    while xs.len() > 1 {
        let h = xs.len() / 2;
        let mut next = Vec::with_capacity(h + 1);
        for i in 0..h {
            next.push(f(xs[i].clone(), xs[i + h].clone())?);
        }
        if xs.len() % 2 == 1 {
            next.push(xs[xs.len() - 1].clone());
        }
        xs = next;
    }
    Ok(xs.pop().unwrap_or(Value::Unit))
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

    /// The scalar float function `op` on a float lane.
    fn float_lane(op: FloatOp, x: &Value, y: Option<&Value>) -> Value {
        let (n, a) = match x {
            Value::Num(n, a) => (*n, *a),
            other => unreachable!("a float lane: {other:?}"),
        };
        let b = match y {
            Some(Value::Num(_, b)) => crate::num::float(n, *b),
            _ => 0.0,
        };
        crate::num::float_fn(n, op, crate::num::float(n, a), b).expect("a float function")
    }

    fn is_float(x: &Value) -> bool {
        matches!(x, Value::Num(n, _) if n.is_float())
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
            Some(Ty::Len(n)) => *n as usize,
            _ => type_args
                .iter()
                .find_map(|t| match t {
                    Ty::Len(n) => Some(*n as usize),
                    _ => None,
                })
                .unwrap_or(0),
        };
        let lanes = |i: usize, stack: &Stack<'_>| Self::lanes_of(&args[i], stack);
        let map2 = |stack: &Stack<'_>,
                    f: &mut dyn FnMut(Value, Value) -> Result<Value, TrapClass>|
         -> Result<Value, TrapClass> {
            let (a, b) = (lanes(0, stack), lanes(1, stack));
            let out: Result<Vec<Value>, TrapClass> =
                a.into_iter().zip(b).map(|(x, y)| f(x, y)).collect();
            Ok(self.simd_value(out?))
        };
        let cmp = |stack: &Stack<'_>, op: BinOp| {
            let (a, b) = (lanes(0, stack), lanes(1, stack));
            let out: Vec<bool> = a
                .into_iter()
                .zip(b)
                .map(|(x, y)| crate::ops::binary(op, x, y) == Value::Bool(true))
                .collect();
            self.mask_value(out)
        };
        let bools = |i: usize, stack: &Stack<'_>| -> Vec<bool> {
            lanes(i, stack)
                .into_iter()
                .map(|b| b == Value::Bool(true))
                .collect()
        };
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
            SimdOp::MaskCount => {
                Value::Int(bools(0, stack).into_iter().filter(|b| *b).count() as i64)
            }
            SimdOp::Splat => self.simd_value(vec![args[0].clone(); n]),
            SimdOp::MaskSplat => self.mask_value(vec![args[0] == Value::Bool(true); n]),
            SimdOp::FromSlice => {
                // The slice's first lanes only: the rest of it is not copied.
                let mut p = pointer(&args[0]);
                if stack.len_at(&p) < n {
                    return Err(TrapClass::IndexOutOfBounds);
                }
                if p.frame != CMEM {
                    p.span = Some((p.span.map_or(0, |(start, _)| start), n as u32));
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
                    p.span = Some((p.span.map_or(0, |(start, _)| start), src.len() as u32));
                    stack.store(&p, Value::Array(src));
                }
                Value::Unit
            }
            SimdOp::Add => map2(stack, &mut |x, y| lane(BinOp::Add, x, y, false))?,
            SimdOp::Sub => map2(stack, &mut |x, y| lane(BinOp::Sub, x, y, false))?,
            SimdOp::Mul => map2(stack, &mut |x, y| lane(BinOp::Mul, x, y, false))?,
            SimdOp::Div => map2(stack, &mut |x, y| lane(BinOp::Div, x, y, false))?,
            SimdOp::Rem => map2(stack, &mut |x, y| lane(BinOp::Rem, x, y, false))?,
            SimdOp::WrappingAdd => map2(stack, &mut |x, y| lane(BinOp::Add, x, y, true))?,
            SimdOp::WrappingSub => map2(stack, &mut |x, y| lane(BinOp::Sub, x, y, true))?,
            SimdOp::WrappingMul => map2(stack, &mut |x, y| lane(BinOp::Mul, x, y, true))?,
            SimdOp::Min | SimdOp::Max => map2(stack, &mut |x, y| {
                if Self::is_float(&x) {
                    let of = if op == SimdOp::Min {
                        FloatOp::Min
                    } else {
                        FloatOp::Max
                    };
                    return Ok(Self::float_lane(of, &x, Some(&y)));
                }
                let less = crate::ops::binary(BinOp::Lt, x.clone(), y.clone()) == Value::Bool(true);
                Ok(if less == (op == SimdOp::Min) { x } else { y })
            })?,
            SimdOp::Neg
            | SimdOp::Abs
            | SimdOp::Sqrt
            | SimdOp::Floor
            | SimdOp::Ceil
            | SimdOp::Trunc => {
                let mut out = Vec::new();
                for x in lanes(0, stack) {
                    out.push(if Self::is_float(&x) {
                        if op == SimdOp::Neg {
                            crate::ops::unary(UnOp::Neg, x)
                        } else {
                            let of = match op {
                                SimdOp::Abs => FloatOp::Abs,
                                SimdOp::Sqrt => FloatOp::Sqrt,
                                SimdOp::Floor => FloatOp::Floor,
                                SimdOp::Ceil => FloatOp::Ceil,
                                _ => FloatOp::Trunc,
                            };
                            Self::float_lane(of, &x, None)
                        }
                    } else {
                        match op {
                            SimdOp::Neg => {
                                if crate::ops::neg_overflows(&x) {
                                    return Err(TrapClass::Overflow);
                                }
                                crate::ops::unary(UnOp::Neg, x)
                            }
                            SimdOp::Abs => {
                                let zero = match &x {
                                    Value::Num(k, _) => crate::num::int(*k, 0),
                                    _ => Value::Int(0),
                                };
                                if crate::ops::binary(BinOp::Lt, x.clone(), zero)
                                    == Value::Bool(true)
                                {
                                    if crate::ops::neg_overflows(&x) {
                                        return Err(TrapClass::Overflow);
                                    }
                                    crate::ops::unary(UnOp::Neg, x)
                                } else {
                                    x
                                }
                            }
                            _ => x,
                        }
                    });
                }
                self.simd_value(out)
            }
            SimdOp::Eq => cmp(stack, BinOp::Eq),
            SimdOp::Ne => cmp(stack, BinOp::Ne),
            SimdOp::Lt => cmp(stack, BinOp::Lt),
            SimdOp::Le => cmp(stack, BinOp::Le),
            SimdOp::Gt => cmp(stack, BinOp::Gt),
            SimdOp::Ge => cmp(stack, BinOp::Ge),
            SimdOp::Sum => tree(lanes(0, stack), &mut |x, y| lane(BinOp::Add, x, y, false))?,
            SimdOp::Product => tree(lanes(0, stack), &mut |x, y| lane(BinOp::Mul, x, y, false))?,
            SimdOp::AndLanes => tree(lanes(0, stack), &mut |x, y| lane(BinOp::BitAnd, x, y, true))?,
            SimdOp::OrLanes => tree(lanes(0, stack), &mut |x, y| lane(BinOp::BitOr, x, y, true))?,
            SimdOp::XorLanes => tree(lanes(0, stack), &mut |x, y| lane(BinOp::BitXor, x, y, true))?,
            SimdOp::MinLane | SimdOp::MaxLane => {
                let min = op == SimdOp::MinLane;
                tree(lanes(0, stack), &mut |x, y| {
                    if Self::is_float(&x) {
                        return Ok(Self::float_lane(
                            if min { FloatOp::Min } else { FloatOp::Max },
                            &x,
                            Some(&y),
                        ));
                    }
                    let less =
                        crate::ops::binary(BinOp::Lt, x.clone(), y.clone()) == Value::Bool(true);
                    Ok(if less == min { x } else { y })
                })?
            }
            SimdOp::Reverse => {
                let mut xs = lanes(0, stack);
                xs.reverse();
                self.simd_value(xs)
            }
            SimdOp::RotateLeft | SimdOp::RotateRight => {
                let xs = lanes(0, stack);
                let len = xs.len().max(1) as i64;
                let k = args[1].as_int().rem_euclid(len) as usize;
                let k = if op == SimdOp::RotateLeft {
                    k
                } else {
                    (len as usize - k) % len as usize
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
        })
    }
}
