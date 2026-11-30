//! `Simd<T, N>` and `Mask<N>` (`simd.*`): each operation lane by lane, with each lane's scalar
//! rules (an integer lane traps as its scalar would), and reductions in the fixed tree order.

use moddil_mir::{BinOp, TrapClass, UnOp};
use moddil_sema::Ty;

use super::{Natives, pointer};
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
            adt: self.prelude_adt("Simd"),
            variant: 0,
            fields: vec![Value::Array(lanes)],
        }
    }

    fn mask_value(&self, lanes: Vec<bool>) -> Value {
        Value::Adt {
            adt: self.prelude_adt("Mask"),
            variant: 0,
            fields: vec![Value::Array(lanes.into_iter().map(Value::Bool).collect())],
        }
    }

    /// A `Simd`'s or `Mask`'s lanes, through any borrow.
    fn lanes_of(v: &Value, stack: &Stack<'_>) -> Vec<Value> {
        let v = match v {
            Value::Ref(..) => stack.deref(v),
            v => v.clone(),
        };
        match v {
            Value::Adt { fields, .. } => match fields.into_iter().next() {
                Some(Value::Array(xs)) => xs,
                other => unreachable!("lanes: {other:?}"),
            },
            other => unreachable!("a `Simd`: {other:?}"),
        }
    }

    /// The scalar float function `name` on a float lane.
    fn float_lane(name: &str, x: &Value, y: Option<&Value>) -> Value {
        let (n, a) = match x {
            Value::Num(n, a) => (*n, *a),
            other => unreachable!("a float lane: {other:?}"),
        };
        let b = match y {
            Some(Value::Num(_, b)) => crate::num::float(n, *b),
            _ => 0.0,
        };
        crate::num::float_fn(n, name, crate::num::float(n, a), b).expect("a float function")
    }

    fn is_float(x: &Value) -> bool {
        matches!(x, Value::Num(n, _) if n.is_float())
    }

    /// `Simd`'s and `Mask`'s built-in functions.
    pub(super) fn simd(
        &self,
        name: &str,
        mask: bool,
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
        // The operators' methods are the lane-wise ones, and a `Mask`'s `splat` and `!` its own.
        let name = match (name, mask) {
            ("add", _) => "lane_add",
            ("sub", _) => "lane_sub",
            ("mul", _) => "lane_mul",
            ("div", _) => "lane_div",
            ("rem", _) => "lane_rem",
            ("neg", _) => "lane_neg",
            ("splat", true) => "mask_splat",
            ("not", true) => "mask_not",
            (name, _) => name,
        };
        let bools = |i: usize, stack: &Stack<'_>| -> Vec<bool> {
            lanes(i, stack)
                .into_iter()
                .map(|b| b == Value::Bool(true))
                .collect()
        };
        Ok(match name {
            "mask_not" => self.mask_value(bools(0, stack).into_iter().map(|b| !b).collect()),
            "and" | "or" => {
                let (a, b) = (bools(0, stack), bools(1, stack));
                let and = name == "and";
                let out = a
                    .into_iter()
                    .zip(b)
                    .map(|(x, y)| if and { x && y } else { x || y })
                    .collect();
                self.mask_value(out)
            }
            "any" => Value::Bool(bools(0, stack).into_iter().any(|b| b)),
            "all" => Value::Bool(bools(0, stack).into_iter().all(|b| b)),
            "count" => Value::Int(bools(0, stack).into_iter().filter(|b| *b).count() as i64),
            "splat" => self.simd_value(vec![args[0].clone(); n]),
            "mask_splat" => self.mask_value(vec![args[0] == Value::Bool(true); n]),
            "from_slice" => {
                let xs = match stack.deref(&args[0]) {
                    Value::Array(xs) | Value::Buf(_, xs) => xs,
                    other => unreachable!("a slice: {other:?}"),
                };
                if xs.len() < n {
                    return Err(TrapClass::IndexOutOfBounds);
                }
                self.simd_value(xs[..n].to_vec())
            }
            "write_to" => {
                let src = lanes(0, stack);
                let p = pointer(&args[1]);
                let mut xs = match stack.deref(&args[1]) {
                    Value::Array(xs) | Value::Buf(_, xs) => xs,
                    other => unreachable!("a slice: {other:?}"),
                };
                if xs.len() < src.len() {
                    return Err(TrapClass::IndexOutOfBounds);
                }
                xs[..src.len()].clone_from_slice(&src);
                stack.store(&p, Value::Array(xs));
                Value::Unit
            }
            "lane_add" => map2(stack, &mut |x, y| lane(BinOp::Add, x, y, false))?,
            "lane_sub" => map2(stack, &mut |x, y| lane(BinOp::Sub, x, y, false))?,
            "lane_mul" => map2(stack, &mut |x, y| lane(BinOp::Mul, x, y, false))?,
            "lane_div" => map2(stack, &mut |x, y| lane(BinOp::Div, x, y, false))?,
            "lane_rem" => map2(stack, &mut |x, y| lane(BinOp::Rem, x, y, false))?,
            "wrapping_add" => map2(stack, &mut |x, y| lane(BinOp::Add, x, y, true))?,
            "wrapping_sub" => map2(stack, &mut |x, y| lane(BinOp::Sub, x, y, true))?,
            "wrapping_mul" => map2(stack, &mut |x, y| lane(BinOp::Mul, x, y, true))?,
            "min" | "max" => map2(stack, &mut |x, y| {
                if Self::is_float(&x) {
                    return Ok(Self::float_lane(name, &x, Some(&y)));
                }
                let less = crate::ops::binary(BinOp::Lt, x.clone(), y.clone()) == Value::Bool(true);
                Ok(if less == (name == "min") { x } else { y })
            })?,
            "lane_neg" | "abs" | "sqrt" | "floor" | "ceil" | "trunc" => {
                let mut out = Vec::new();
                for x in lanes(0, stack) {
                    out.push(if Self::is_float(&x) {
                        if name == "lane_neg" {
                            crate::ops::unary(UnOp::Neg, x)
                        } else {
                            Self::float_lane(name, &x, None)
                        }
                    } else {
                        match name {
                            "lane_neg" => {
                                if crate::ops::neg_overflows(&x) {
                                    return Err(TrapClass::Overflow);
                                }
                                crate::ops::unary(UnOp::Neg, x)
                            }
                            "abs" => {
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
            "eq" => cmp(stack, BinOp::Eq),
            "ne" => cmp(stack, BinOp::Ne),
            "lt" => cmp(stack, BinOp::Lt),
            "le" => cmp(stack, BinOp::Le),
            "gt" => cmp(stack, BinOp::Gt),
            "ge" => cmp(stack, BinOp::Ge),
            "sum" => tree(lanes(0, stack), &mut |x, y| lane(BinOp::Add, x, y, false))?,
            "product" => tree(lanes(0, stack), &mut |x, y| lane(BinOp::Mul, x, y, false))?,
            "and_lanes" => tree(lanes(0, stack), &mut |x, y| lane(BinOp::BitAnd, x, y, true))?,
            "or_lanes" => tree(lanes(0, stack), &mut |x, y| lane(BinOp::BitOr, x, y, true))?,
            "xor_lanes" => tree(lanes(0, stack), &mut |x, y| lane(BinOp::BitXor, x, y, true))?,
            "min_lane" | "max_lane" => {
                let min = name == "min_lane";
                tree(lanes(0, stack), &mut |x, y| {
                    if Self::is_float(&x) {
                        return Ok(Self::float_lane(
                            if min { "min" } else { "max" },
                            &x,
                            Some(&y),
                        ));
                    }
                    let less =
                        crate::ops::binary(BinOp::Lt, x.clone(), y.clone()) == Value::Bool(true);
                    Ok(if less == min { x } else { y })
                })?
            }
            "reverse" => {
                let mut xs = lanes(0, stack);
                xs.reverse();
                self.simd_value(xs)
            }
            "rotate_left" | "rotate_right" => {
                let xs = lanes(0, stack);
                let len = xs.len().max(1) as i64;
                let k = args[1].as_int().rem_euclid(len) as usize;
                let k = if name == "rotate_left" {
                    k
                } else {
                    (len as usize - k) % len as usize
                };
                let out = (0..xs.len())
                    .map(|i| xs[(i + k) % xs.len()].clone())
                    .collect();
                self.simd_value(out)
            }
            "interleave" | "deinterleave" => {
                let (a, b) = (lanes(0, stack), lanes(1, stack));
                let len = a.len();
                let all: Vec<Value> = if name == "interleave" {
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
            "blend" => {
                let m = lanes(0, stack);
                let (a, b) = (lanes(1, stack), lanes(2, stack));
                let out = m
                    .into_iter()
                    .zip(a.into_iter().zip(b))
                    .map(|(c, (x, y))| if c == Value::Bool(true) { x } else { y })
                    .collect();
                self.simd_value(out)
            }
            other => unreachable!("no built-in `{other}` for `Simd`"),
        })
    }
}
