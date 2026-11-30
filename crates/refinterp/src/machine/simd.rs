//! `Simd<T, N>` and `Mask<N>` (`simd.*`), lane by lane: each lane's scalar operation, with its
//! traps, and reductions in the fixed tree order. Written apart from the compiler's, as the
//! reference.
//!
//! The machine does not check types, so a `Simd::splat(x)` or `Simd::from_slice(s)` whose lane
//! count only the type around it says is kept as it is (a `Simd` of variant `Splat` or `Slice`),
//! and given its lanes where it meets a `Simd` of known length or a type that names one.

use moddil_syntax::ast::{self, AstNode};
use moddil_syntax::{SyntaxKind as K, TextRange};

use super::Machine;
use crate::value::{Head, Value};
use crate::{Eval, TrapClass, trap};

fn simd(lanes: Vec<Value>) -> Value {
    Value::Adt {
        ty: "Simd".to_string(),
        variant: "Simd".to_string(),
        fields: vec![Value::Array(lanes)],
    }
}

fn mask(lanes: Vec<bool>) -> Value {
    Value::Adt {
        ty: "Mask".to_string(),
        variant: "Mask".to_string(),
        fields: vec![Value::Array(lanes.into_iter().map(Value::Bool).collect())],
    }
}

/// A value of `Simd` or `Mask` whose lane count is still to come: `splat`'s or `from_slice`'s.
fn pending(ty: &str, variant: &str, x: Value) -> Value {
    Value::Adt {
        ty: ty.to_string(),
        variant: variant.to_string(),
        fields: vec![x],
    }
}

/// `xs`, each as a number of the lane type `lane`, if it names one.
fn lanes_as(xs: Vec<Value>, lane: Option<&Head>) -> Vec<Value> {
    match lane {
        Some(Head::Num(k)) => xs.into_iter().map(|x| crate::num::as_kind(x, *k)).collect(),
        _ => xs,
    }
}

/// How lane `a` orders against lane `b`, either one an untyped literal or not.
fn order(a: &Value, b: &Value) -> Option<std::cmp::Ordering> {
    let a2 = crate::units::settled_like(a.clone(), b);
    let b2 = crate::units::settled_like(b.clone(), &a2);
    let a2 = crate::units::settled_like(a2, &b2);
    match (&a2, &b2) {
        (Value::Int(x), Value::Int(y)) => Some(x.cmp(y)),
        (Value::Num(..), Value::Num(..)) => crate::num::compare(&a2, &b2),
        _ => None,
    }
}

fn is_float(v: &Value) -> bool {
    match v {
        Value::Num(k, _) => k.is_float(),
        Value::FloatLit(_) => true,
        _ => false,
    }
}

impl Machine<'_> {
    /// `v`, a `Simd` or `Mask`, with its lanes: `n` of them if it is still to get them.
    fn lanes_n(&mut self, v: &Value, n: Option<usize>, range: TextRange) -> Eval<Vec<Value>> {
        match self.target(v.clone()) {
            Value::Adt {
                variant, fields, ..
            } if variant == "Splat" => match n {
                Some(n) => Ok(vec![fields[0].clone(); n]),
                None => Err(trap(TrapClass::Unimplemented, range)),
            },
            Value::Adt {
                variant, fields, ..
            } if variant == "Slice" => {
                let Some(n) = n else {
                    return Err(trap(TrapClass::Unimplemented, range));
                };
                let xs = match self.target(fields[0].clone()) {
                    Value::Array(xs) | Value::Buf(_, xs) => xs,
                    other => unreachable!("a slice: {other:?}"),
                };
                if xs.len() < n {
                    return Err(trap(TrapClass::IndexOutOfBounds, range));
                }
                Ok(xs[..n].to_vec())
            }
            Value::Adt { fields, .. } => match fields.into_iter().next() {
                Some(Value::Array(xs)) => Ok(xs),
                other => unreachable!("lanes: {other:?}"),
            },
            other => unreachable!("a `Simd`: {other:?}"),
        }
    }

    /// The lane count `v` has, if it has one yet.
    fn known_len(&self, v: &Value) -> Option<usize> {
        match self.target(v.clone()) {
            Value::Adt { variant, .. } if variant == "Splat" || variant == "Slice" => None,
            Value::Adt { fields, .. } => match fields.first() {
                Some(Value::Array(xs)) => Some(xs.len()),
                _ => None,
            },
            _ => None,
        }
    }

    /// `args`, with a `Simd` whose lane count is still to come given another's.
    pub(super) fn simd_settle(&mut self, args: Vec<Value>) -> Vec<Value> {
        let pending = |v: &Value| {
            matches!(v, Value::Adt { ty, variant, .. }
                if (ty == "Simd" || ty == "Mask") && (variant == "Splat" || variant == "Slice"))
        };
        if !args.iter().any(pending) {
            return args;
        }
        let Some(n) = args.iter().find_map(|a| self.known_len(a)) else {
            return args;
        };
        args.into_iter()
            .map(|a| {
                if !pending(&a) {
                    return a;
                }
                let ty = match &a {
                    Value::Adt { ty, .. } => ty.clone(),
                    _ => unreachable!(),
                };
                match self.lanes_n(&a, Some(n), TextRange::default()) {
                    Ok(xs) => Value::Adt {
                        variant: ty.clone(),
                        ty,
                        fields: vec![Value::Array(xs)],
                    },
                    Err(_) => a,
                }
            })
            .collect()
    }

    /// Where type `t` (`Simd<f32, 4>`) names a lane type and count: `v` with that many lanes,
    /// each of that type.
    pub(super) fn simd_typed(&mut self, v: Value, t: &ast::Type) -> Value {
        let Value::Adt { ty, .. } = &v else {
            return v;
        };
        let ty = ty.clone();
        let args: Vec<_> = t
            .syntax()
            .descendants()
            .into_iter()
            .find(|c| c.kind() == K::GENERIC_ARGS)
            .map(|g| {
                g.children()
                    .filter(|c| matches!(c.kind(), K::TYPE_ARG | K::CONST_ARG))
                    .collect()
            })
            .unwrap_or_default();
        let n = args.last().and_then(|a| {
            let text = a.text().to_string();
            let text = text.trim();
            text.parse::<i64>()
                .ok()
                .or_else(|| match self.memory.type_of(text) {
                    Some(Head::Len(n)) => Some(n),
                    _ => None,
                })
        });
        let lane = if ty == "Simd" && args.len() == 2 {
            args[0]
                .children()
                .find_map(ast::Type::cast)
                .map(|t| self.head_of(&t))
        } else {
            None
        };
        let n = n.map(|n| n as usize).or_else(|| self.known_len(&v));
        let Ok(xs) = self.lanes_n(&v, n, TextRange::default()) else {
            return v;
        };
        let xs = lanes_as(xs, lane.as_ref());
        Value::Adt {
            variant: ty.clone(),
            ty,
            fields: vec![Value::Array(xs)],
        }
    }

    /// Lane `a op b`, trapping as the scalar operator does unless `wrapping`.
    fn simd_op(&mut self, sym: &str, a: Value, b: Value, wrapping: bool, range: TextRange) -> Eval {
        let sym = if wrapping {
            match sym {
                "+" => "+%",
                "-" => "-%",
                "*" => "*%",
                s => s,
            }
        } else {
            sym
        };
        if crate::num::is_num(&a, &b) {
            return crate::num::arith(sym, a, b, range);
        }
        let k = match sym {
            "+" => K::PLUS,
            "-" => K::MINUS,
            "*" => K::STAR,
            "/" => K::SLASH,
            "%" => K::PERCENT,
            "&" => K::AMP,
            "|" => K::PIPE,
            "^" => K::CARET,
            "+%" => K::PLUS_PERCENT,
            "-%" => K::MINUS_PERCENT,
            _ => K::STAR_PERCENT,
        };
        super::ops::arith(k, a, b, range)
    }

    fn simd_minmax(&mut self, min: bool, a: Value, b: Value) -> Value {
        if is_float(&a) || is_float(&b) {
            let k = match (&a, &b) {
                (Value::Num(k, _), _) | (_, Value::Num(k, _)) => *k,
                _ => crate::num::Kind::F64,
            };
            return crate::num::float_fn(k, if min { "min" } else { "max" }, &a, Some(&b))
                .expect("a float function");
        }
        let less = order(&a, &b) == Some(std::cmp::Ordering::Less);
        if less == min { a } else { b }
    }

    /// The lane count `N` this call names, if it does (a turbofish, or a generic caller's).
    fn simd_len(&self) -> Option<usize> {
        match self.memory.type_of("N") {
            Some(Head::Len(n)) => Some(n as usize),
            _ => None,
        }
    }

    /// `Simd`'s and `Mask`'s built-in function `name` on `args`.
    pub(super) fn simd_intrinsic(
        &mut self,
        name: &str,
        is_mask: bool,
        args: &[Value],
        range: TextRange,
    ) -> Eval {
        // An operator's method is the lane-wise operation; a `Mask`'s `splat` and `!` are its
        // own.
        let name = match (name, is_mask) {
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
        let n_here = self.simd_len();
        let lane = self.memory.type_of("T");
        // Both operands' lanes, the one of known length giving the other's.
        let pair = |m: &mut Self| -> Eval<(Vec<Value>, Vec<Value>)> {
            let n = m.known_len(&args[0]).or(m.known_len(&args[1])).or(n_here);
            let (a, b) = (
                m.lanes_n(&args[0], n, range)?,
                m.lanes_n(&args[1], n, range)?,
            );
            Ok((lanes_as(a, lane.as_ref()), lanes_as(b, lane.as_ref())))
        };
        let one = |m: &mut Self| -> Eval<Vec<Value>> {
            let n = m.known_len(&args[0]).or(n_here);
            Ok(lanes_as(m.lanes_n(&args[0], n, range)?, lane.as_ref()))
        };
        let truths = |xs: Vec<Value>| -> Vec<bool> {
            xs.into_iter().map(|b| b == Value::Bool(true)).collect()
        };
        Ok(match name {
            "mask_not" => mask(truths(one(self)?).into_iter().map(|b| !b).collect()),
            "and" | "or" => {
                let (xs, ys) = pair(self)?;
                let and = name == "and";
                mask(
                    truths(xs)
                        .into_iter()
                        .zip(truths(ys))
                        .map(|(x, y)| if and { x && y } else { x || y })
                        .collect(),
                )
            }
            "any" => Value::Bool(truths(one(self)?).into_iter().any(|b| b)),
            "all" => Value::Bool(truths(one(self)?).into_iter().all(|b| b)),
            "count" => Value::Int(truths(one(self)?).into_iter().filter(|b| *b).count() as i64),
            "splat" => match n_here {
                Some(n) => simd(vec![args[0].clone(); n]),
                None => pending("Simd", "Splat", args[0].clone()),
            },
            "from_slice" => match n_here {
                Some(n) => simd(self.lanes_n(
                    &pending("Simd", "Slice", args[0].clone()),
                    Some(n),
                    range,
                )?),
                None => pending("Simd", "Slice", args[0].clone()),
            },
            "write_to" => {
                let xs = one(self)?;
                let Value::Ref(p, _) = args[1].clone() else {
                    unreachable!("a slice borrow")
                };
                let mut ys = match self.memory.load(&p) {
                    Value::Array(ys) | Value::Buf(_, ys) => ys,
                    other => unreachable!("a slice: {other:?}"),
                };
                if ys.len() < xs.len() {
                    return Err(trap(TrapClass::IndexOutOfBounds, range));
                }
                ys[..xs.len()].clone_from_slice(&xs);
                self.memory.store(&p, Value::Array(ys));
                Value::Unit
            }
            "lane_add" | "lane_sub" | "lane_mul" | "lane_div" | "lane_rem" | "wrapping_add"
            | "wrapping_sub" | "wrapping_mul" => {
                let (xs, ys) = pair(self)?;
                let sym = match name {
                    "lane_add" | "wrapping_add" => "+",
                    "lane_sub" | "wrapping_sub" => "-",
                    "lane_mul" | "wrapping_mul" => "*",
                    "lane_div" => "/",
                    _ => "%",
                };
                let wrapping = name.starts_with("wrapping");
                let mut out = Vec::new();
                for (x, y) in xs.into_iter().zip(ys) {
                    out.push(self.simd_op(sym, x, y, wrapping, range)?);
                }
                simd(out)
            }
            "min" | "max" => {
                let (xs, ys) = pair(self)?;
                let out = xs
                    .into_iter()
                    .zip(ys)
                    .map(|(x, y)| self.simd_minmax(name == "min", x, y))
                    .collect();
                simd(out)
            }
            "lane_neg" | "abs" | "sqrt" | "floor" | "ceil" | "trunc" => {
                let xs = one(self)?;
                let mut out = Vec::new();
                for x in xs {
                    let x = crate::units::settled(x);
                    out.push(match (&x, name) {
                        (_, "lane_neg") => {
                            crate::num::unary(true, x.clone(), range).or_else(|_| {
                                super::ops::arith(K::MINUS, Value::Int(0), x.clone(), range)
                            })?
                        }
                        (Value::Num(k, _), _) if k.is_float() => {
                            crate::num::float_fn(*k, name, &x, None).expect("a float function")
                        }
                        (_, "abs") => {
                            let negative =
                                order(&x, &Value::Int(0)) == Some(std::cmp::Ordering::Less);
                            if negative {
                                crate::num::unary(true, x.clone(), range).or_else(|_| {
                                    super::ops::arith(K::MINUS, Value::Int(0), x.clone(), range)
                                })?
                            } else {
                                x
                            }
                        }
                        _ => x,
                    });
                }
                simd(out)
            }
            "eq" | "ne" | "lt" | "le" | "gt" | "ge" => {
                let (xs, ys) = pair(self)?;
                let out = xs
                    .into_iter()
                    .zip(ys)
                    .map(|(x, y)| {
                        use std::cmp::Ordering::{Equal, Greater, Less};
                        let c = order(&x, &y);
                        match name {
                            "eq" => c == Some(Equal),
                            "ne" => c != Some(Equal),
                            "lt" => c == Some(Less),
                            "le" => matches!(c, Some(Less | Equal)),
                            "gt" => c == Some(Greater),
                            _ => matches!(c, Some(Greater | Equal)),
                        }
                    })
                    .collect();
                mask(out)
            }
            "sum" | "product" | "min_lane" | "max_lane" | "and_lanes" | "or_lanes"
            | "xor_lanes" => {
                let mut xs = one(self)?;
                // The fixed tree order (`simd.reduce.1`).
                while xs.len() > 1 {
                    let h = xs.len() / 2;
                    let mut next = Vec::new();
                    for i in 0..h {
                        let (x, y) = (xs[i].clone(), xs[i + h].clone());
                        next.push(match name {
                            "sum" => self.simd_op("+", x, y, false, range)?,
                            "product" => self.simd_op("*", x, y, false, range)?,
                            "min_lane" => self.simd_minmax(true, x, y),
                            "max_lane" => self.simd_minmax(false, x, y),
                            "and_lanes" => self.simd_op("&", x, y, false, range)?,
                            "or_lanes" => self.simd_op("|", x, y, false, range)?,
                            _ => self.simd_op("^", x, y, false, range)?,
                        });
                    }
                    if xs.len() % 2 == 1 {
                        next.push(xs[xs.len() - 1].clone());
                    }
                    xs = next;
                }
                crate::units::settled(xs.pop().expect("a lane"))
            }
            "reverse" => {
                let mut xs = one(self)?;
                xs.reverse();
                simd(xs)
            }
            "rotate_left" | "rotate_right" => {
                let xs = one(self)?;
                let len = xs.len() as i64;
                let k = match self.target(args[1].clone()) {
                    Value::Int(k) => k,
                    other => unreachable!("an `int`: {other:?}"),
                };
                let k = k.rem_euclid(len.max(1)) as usize;
                let k = if name == "rotate_left" {
                    k
                } else {
                    (xs.len() - k) % xs.len().max(1)
                };
                simd(
                    (0..xs.len())
                        .map(|i| xs[(i + k) % xs.len()].clone())
                        .collect(),
                )
            }
            "interleave" | "deinterleave" => {
                let (xs, ys) = pair(self)?;
                let len = xs.len();
                let all: Vec<Value> = if name == "interleave" {
                    xs.into_iter().zip(ys).flat_map(|(x, y)| [x, y]).collect()
                } else {
                    let both: Vec<Value> = xs.into_iter().chain(ys).collect();
                    let evens: Vec<Value> = both.iter().step_by(2).cloned().collect();
                    let odds: Vec<Value> = both.iter().skip(1).step_by(2).cloned().collect();
                    evens.into_iter().chain(odds).collect()
                };
                let (a, b) = all.split_at(len);
                Value::Tuple(vec![simd(a.to_vec()), simd(b.to_vec())])
            }
            "blend" => {
                // Quantities (`unit.simd.1`): the second in the first's unit, and the result.
                let (a, ua) = crate::units::split(self.target(args[1].clone()));
                let (b, ub) = crate::units::split(self.target(args[2].clone()));
                let b = crate::units::convert(self.program, b, &ub, &ua, false, range)?;
                let n = self
                    .known_len(&args[0])
                    .or(self.known_len(&a))
                    .or(self.known_len(&b))
                    .or(n_here);
                let m = self.lanes_n(&args[0], n, range)?;
                let xs = self.lanes_n(&a, n, range)?;
                let ys = self.lanes_n(&b, n, range)?;
                let out = m
                    .into_iter()
                    .zip(xs.into_iter().zip(ys))
                    .map(|(c, (x, y))| if c == Value::Bool(true) { x } else { y })
                    .collect();
                crate::units::quantity(simd(out), ua)
            }
            "mask_splat" => match n_here {
                Some(n) => mask(vec![args[0] == Value::Bool(true); n]),
                None => pending("Mask", "Splat", args[0].clone()),
            },
            other => unreachable!("no built-in `{other}` for `Simd`"),
        })
    }
}
