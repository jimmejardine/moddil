//! `Simd<T, N>` and `Mask<N>` (`simd.*`), lowered lane by lane: each lane's scalar
//! operation, with its scalar checks (an integer lane traps as its scalar would), and
//! reductions in the fixed tree order. The value is in memory, its lanes at `i · size(T)`,
//! a mask's a byte each; making vectors of the lanes is LLVM's to do.

use moddil_mir::{BinOp, FloatOp, Operand, SimdOp, TrapClass};
use moddil_rt::RtFn;
use moddil_sema::{Num, Ty};
use moddil_syntax::TextRange;

use super::body::{Lower, PlaceRef, Val};
use super::place::{is_float, signed};
use crate::ffi::{self, Type, Value};

/// A `Simd`'s lane type and lane count, from the call's type arguments.
fn lane_type(targs: &[Ty]) -> Result<(Ty, usize), String> {
    let n = targs
        .iter()
        .find_map(|t| match t {
            Ty::Len(n) => Some(*n as usize),
            _ => None,
        })
        .ok_or("a `Simd` without its lane count")?;
    let t = targs
        .iter()
        .find(|t| !matches!(t, Ty::Len(_)))
        .cloned()
        .unwrap_or(Ty::Bool);
    Ok((t, n))
}

impl Lower<'_, '_> {
    /// The address of a `Simd` or `Mask` operand: its value's, or what a borrow of one
    /// points to.
    fn simd_addr(&mut self, o: &Operand) -> Result<Value, String> {
        match self.operand(o)? {
            Val::Mem(a) => Ok(a),
            Val::Scalar(p) => Ok(self.as_ptr(p)),
            Val::Unit => Err("a `Simd` with no lanes".to_string()),
        }
    }

    fn load_lane(&self, ty: Type, base: Value, at: u64) -> Value {
        let ir = &self.c.ir;
        ir.load(ty, ir.offset(base, at), 1)
    }

    fn store_lane(&self, v: Value, base: Value, at: u64) {
        let ir = &self.c.ir;
        ir.store(v, ir.offset(base, at), 1);
    }

    /// `c`, a comparison's result, as a mask's lane: a byte, 0 or 1.
    fn mask_lane(&self, c: Value) -> Value {
        let ir = &self.c.ir;
        if ir.width(ir.type_of(c)) == 1 {
            self.boolean(c)
        } else {
            c
        }
    }

    /// Lane `x op y` of type `t`, with the scalar's checks unless `wrapping`.
    fn lane_op(
        &mut self,
        op: BinOp,
        t: &Ty,
        x: Value,
        y: Value,
        wrapping: bool,
        range: TextRange,
    ) -> Result<Value, String> {
        if !is_float(t) {
            if matches!(op, BinOp::Div | BinOp::Rem) {
                let ir = &self.c.ir;
                let ok = ir.icmp(ffi::int::NE, y, ir.zero(ir.type_of(y)));
                self.check(ok, TrapClass::DivisionByZero, range)?;
            }
            if !wrapping
                && matches!(
                    op,
                    BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem
                )
            {
                let over =
                    self.overflows(if op == BinOp::Rem { BinOp::Div } else { op }, t, x, y)?;
                let ok = self.c.ir.not(self.truth(over));
                self.check(ok, TrapClass::Overflow, range)?;
            }
        }
        self.binary(op, t, x, y)
    }

    /// The runtime's scalar float function `op` of a float lane.
    fn float_lane(&mut self, n: Num, op: FloatOp, x: Value, y: Value) -> Result<Value, String> {
        let name = op.name();
        let Some(k) = moddil_rt::FLOAT_FNS.iter().position(|f| *f == name) else {
            return Err(format!("the float function `{name}`"));
        };
        let k = self.c.ir.i32(k as u32);
        let rt = if n == Num::F32 {
            RtFn::FloatFnF32
        } else {
            RtFn::FloatFn
        };
        Ok(self.rt_call(rt, &[k, x, y]).expect("a float"))
    }

    /// Lane `x`'s `min` or `max` with `y`: a float's by its scalar function, an integer's
    /// by comparing.
    fn lane_minmax(&mut self, t: &Ty, min: bool, x: Value, y: Value) -> Result<Value, String> {
        if let Ty::Num(n) = t
            && is_float(t)
        {
            return self.float_lane(*n, if min { FloatOp::Min } else { FloatOp::Max }, x, y);
        }
        let less = self.binary(BinOp::Lt, t, x, y)?;
        let less = self.truth(less);
        let ir = &self.c.ir;
        Ok(if min {
            ir.select(less, x, y)
        } else {
            ir.select(less, y, x)
        })
    }

    /// A `Mask`'s `!`, `and`, `or`, `any`, `all` or `count`, on its lanes' bytes (each 0 or
    /// 1).
    fn mask_op(
        &mut self,
        op: SimdOp,
        n: usize,
        args: &[Operand],
        d: &PlaceRef,
    ) -> Result<(), String> {
        let a = self.simd_addr(&args[0])?;
        let b = match op {
            SimdOp::MaskAnd | SimdOp::MaskOr => Some(self.simd_addr(&args[1])?),
            _ => None,
        };
        let ir = &self.c.ir;
        let mut acc: Option<Value> = None;
        let mut out = Vec::new();
        for i in 0..n as u64 {
            let x = self.load_lane(ir.i8, a, i);
            match op {
                SimdOp::MaskNot => out.push(ir.xor(x, ir.i8(1))),
                SimdOp::MaskAnd | SimdOp::MaskOr => {
                    let y = self.load_lane(ir.i8, b.expect("two masks"), i);
                    out.push(if op == SimdOp::MaskAnd {
                        ir.and(x, y)
                    } else {
                        ir.or(x, y)
                    });
                }
                SimdOp::MaskAny => acc = Some(acc.map_or(x, |s| ir.or(s, x))),
                SimdOp::MaskAll => acc = Some(acc.map_or(x, |s| ir.and(s, x))),
                _ => {
                    let c = ir.resize(x, ir.i64, false);
                    acc = Some(acc.map_or(c, |s| ir.add(s, c)));
                }
            }
        }
        match op {
            SimdOp::MaskAny | SimdOp::MaskAll | SimdOp::MaskCount => {
                // No lane: none holds, all hold, and none is counted.
                let none = match op {
                    SimdOp::MaskAll => ir.i8(1),
                    SimdOp::MaskAny => ir.i8(0),
                    _ => ir.i64(0),
                };
                self.write(d, Val::Scalar(acc.unwrap_or(none)))
            }
            _ => {
                let dst = self.addr_of(d)?;
                for (i, v) in out.into_iter().enumerate() {
                    self.store_lane(v, dst, i as u64);
                }
                Ok(())
            }
        }
    }

    /// `Simd`'s and `Mask`'s built-in functions.
    pub(super) fn simd(
        &mut self,
        op: SimdOp,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef,
        range: TextRange,
    ) -> Result<(), String> {
        let (t, n) = lane_type(targs)?;
        if matches!(
            op,
            SimdOp::MaskNot
                | SimdOp::MaskAnd
                | SimdOp::MaskOr
                | SimdOp::MaskAny
                | SimdOp::MaskAll
                | SimdOp::MaskCount
        ) {
            return self.mask_op(op, n, args, d);
        }
        let lt = self.scalar_ty(&t)?;
        let size = u64::from(self.layout(&t)?.size);
        let at = |i: usize| i as u64 * size;
        let lanes = |this: &Self, base: Value| -> Vec<Value> {
            (0..n).map(|i| this.load_lane(lt, base, at(i))).collect()
        };
        let put = |this: &Self, d: &PlaceRef, out: Vec<Value>| -> Result<(), String> {
            let dst = this.addr_of(d)?;
            for (i, v) in out.into_iter().enumerate() {
                this.store_lane(v, dst, at(i));
            }
            Ok(())
        };
        match op {
            SimdOp::MaskSplat => {
                let x = self.value(&args[0])?;
                let out = self.addr_of(d)?;
                for i in 0..n {
                    self.store_lane(x, out, i as u64);
                }
            }
            SimdOp::Splat => {
                let x = self.value(&args[0])?;
                let x = self.as_type(x, lt);
                put(self, d, vec![x; n])?;
            }
            SimdOp::FromSlice | SimdOp::WriteTo => {
                let slice = if op == SimdOp::FromSlice {
                    &args[0]
                } else {
                    &args[1]
                };
                let (p, len) = self.text(slice)?;
                let ok = self.c.ir.icmp(ffi::int::SGE, len, self.c.ir.i64(n as i64));
                self.check(ok, TrapClass::IndexOutOfBounds, range)?;
                let (from, to) = if op == SimdOp::FromSlice {
                    (p, self.addr_of(d)?)
                } else {
                    (self.simd_addr(&args[0])?, p)
                };
                for (i, x) in lanes(self, from).into_iter().enumerate() {
                    self.store_lane(x, to, at(i));
                }
            }
            SimdOp::Add
            | SimdOp::Sub
            | SimdOp::Mul
            | SimdOp::Div
            | SimdOp::Rem
            | SimdOp::WrappingAdd
            | SimdOp::WrappingSub
            | SimdOp::WrappingMul
            | SimdOp::Min
            | SimdOp::Max => {
                let (a, b) = (self.simd_addr(&args[0])?, self.simd_addr(&args[1])?);
                let (xs, ys) = (lanes(self, a), lanes(self, b));
                let mut out = Vec::new();
                for (x, y) in xs.into_iter().zip(ys) {
                    out.push(match op {
                        SimdOp::Min | SimdOp::Max => {
                            self.lane_minmax(&t, op == SimdOp::Min, x, y)?
                        }
                        _ => {
                            let (op, wrapping) = match op {
                                SimdOp::Add => (BinOp::Add, false),
                                SimdOp::Sub => (BinOp::Sub, false),
                                SimdOp::Mul => (BinOp::Mul, false),
                                SimdOp::Div => (BinOp::Div, false),
                                SimdOp::Rem => (BinOp::Rem, false),
                                SimdOp::WrappingAdd => (BinOp::Add, true),
                                SimdOp::WrappingSub => (BinOp::Sub, true),
                                _ => (BinOp::Mul, true),
                            };
                            self.lane_op(op, &t, x, y, wrapping, range)?
                        }
                    });
                }
                put(self, d, out)?;
            }
            SimdOp::Neg
            | SimdOp::Abs
            | SimdOp::Sqrt
            | SimdOp::Floor
            | SimdOp::Ceil
            | SimdOp::Trunc => {
                let a = self.simd_addr(&args[0])?;
                let xs = lanes(self, a);
                let mut out = Vec::new();
                for x in xs {
                    out.push(match op {
                        SimdOp::Neg if is_float(&t) => self.c.ir.fneg(x),
                        // Exact, or correctly rounded: the instruction's bits are the
                        // scalar function's.
                        _ if is_float(&t) => self.float_fn(
                            match op {
                                SimdOp::Abs => "fabs",
                                SimdOp::Sqrt => "sqrt",
                                SimdOp::Floor => "floor",
                                SimdOp::Ceil => "ceil",
                                _ => "trunc",
                            },
                            x,
                        ),
                        SimdOp::Neg | SimdOp::Abs => {
                            let zero = self.c.ir.zero(lt);
                            if signed(&t) {
                                let min = self.min(&t)?;
                                let ir = &self.c.ir;
                                let neg = ir.neg(x);
                                let ok = ir.icmp(ffi::int::NE, x, min);
                                if op == SimdOp::Neg {
                                    self.check(ok, TrapClass::Overflow, range)?;
                                    neg
                                } else {
                                    self.check(ok, TrapClass::Overflow, range)?;
                                    let ir = &self.c.ir;
                                    let below = ir.icmp(ffi::int::SLT, x, zero);
                                    ir.select(below, neg, x)
                                }
                            } else if op == SimdOp::Neg {
                                // An unsigned lane's negation overflows unless it is zero.
                                let ok = self.c.ir.icmp(ffi::int::EQ, x, zero);
                                self.check(ok, TrapClass::Overflow, range)?;
                                x
                            } else {
                                x
                            }
                        }
                        _ => x,
                    });
                }
                put(self, d, out)?;
            }
            SimdOp::Eq | SimdOp::Ne | SimdOp::Lt | SimdOp::Le | SimdOp::Gt | SimdOp::Ge => {
                let op = match op {
                    SimdOp::Eq => BinOp::Eq,
                    SimdOp::Ne => BinOp::Ne,
                    SimdOp::Lt => BinOp::Lt,
                    SimdOp::Le => BinOp::Le,
                    SimdOp::Gt => BinOp::Gt,
                    _ => BinOp::Ge,
                };
                let (a, b) = (self.simd_addr(&args[0])?, self.simd_addr(&args[1])?);
                let (xs, ys) = (lanes(self, a), lanes(self, b));
                let dst = self.addr_of(d)?;
                for (i, (x, y)) in xs.into_iter().zip(ys).enumerate() {
                    let c = self.binary(op, &t, x, y)?;
                    self.store_lane(self.mask_lane(c), dst, i as u64);
                }
            }
            SimdOp::Sum
            | SimdOp::Product
            | SimdOp::MinLane
            | SimdOp::MaxLane
            | SimdOp::AndLanes
            | SimdOp::OrLanes
            | SimdOp::XorLanes => {
                let a = self.simd_addr(&args[0])?;
                let mut xs = lanes(self, a);
                // The fixed tree order (`simd.reduce.1`).
                while xs.len() > 1 {
                    let h = xs.len() / 2;
                    let mut next = Vec::with_capacity(h + 1);
                    for i in 0..h {
                        let (x, y) = (xs[i], xs[i + h]);
                        next.push(match op {
                            SimdOp::Sum => self.lane_op(BinOp::Add, &t, x, y, false, range)?,
                            SimdOp::Product => self.lane_op(BinOp::Mul, &t, x, y, false, range)?,
                            SimdOp::MinLane => self.lane_minmax(&t, true, x, y)?,
                            SimdOp::MaxLane => self.lane_minmax(&t, false, x, y)?,
                            SimdOp::AndLanes => self.c.ir.and(x, y),
                            SimdOp::OrLanes => self.c.ir.or(x, y),
                            _ => self.c.ir.xor(x, y),
                        });
                    }
                    if xs.len() % 2 == 1 {
                        next.push(xs[xs.len() - 1]);
                    }
                    xs = next;
                }
                let first = *xs.first().ok_or("a `Simd` with no lanes")?;
                self.write(d, Val::Scalar(first))?;
            }
            SimdOp::Reverse => {
                let a = self.simd_addr(&args[0])?;
                let mut xs = lanes(self, a);
                xs.reverse();
                put(self, d, xs)?;
            }
            SimdOp::RotateLeft | SimdOp::RotateRight => {
                let a = self.simd_addr(&args[0])?;
                let k = self.value(&args[1])?;
                let dst = self.addr_of(d)?;
                let ir = &self.c.ir;
                let len = ir.i64(n as i64);
                // `k` modulo `N`, as a non-negative number of lanes to the left.
                let r = ir.srem(k, len);
                let neg = ir.icmp(ffi::int::SLT, r, ir.i64(0));
                let r = ir.select(neg, ir.add(r, len), r);
                let r = if op == SimdOp::RotateLeft {
                    r
                } else {
                    ir.urem(ir.sub(len, r), len)
                };
                let mut out = Vec::new();
                for i in 0..n {
                    let j = ir.urem(ir.add(r, ir.i64(i as i64)), len);
                    let off = ir.mul(j, ir.i64(size as i64));
                    out.push(ir.load(lt, ir.index(a, off), 1));
                }
                for (i, x) in out.into_iter().enumerate() {
                    self.store_lane(x, dst, at(i));
                }
            }
            SimdOp::Interleave | SimdOp::Deinterleave => {
                let (a, b) = (self.simd_addr(&args[0])?, self.simd_addr(&args[1])?);
                let (xs, ys) = (lanes(self, a), lanes(self, b));
                let all: Vec<Value> = if op == SimdOp::Interleave {
                    xs.into_iter().zip(ys).flat_map(|(x, y)| [x, y]).collect()
                } else {
                    let both: Vec<Value> = xs.into_iter().chain(ys).collect();
                    let evens = both.iter().step_by(2).copied();
                    let odds = both.iter().skip(1).step_by(2).copied();
                    evens.chain(odds).collect()
                };
                // A pair of two `Simd`s of one type: the second after the first.
                put(self, d, all)?;
            }
            SimdOp::Blend => {
                let m = self.simd_addr(&args[0])?;
                let (a, b) = (self.simd_addr(&args[1])?, self.simd_addr(&args[2])?);
                let (xs, ys) = (lanes(self, a), lanes(self, b));
                let mut out = Vec::new();
                for (i, (x, y)) in xs.into_iter().zip(ys).enumerate() {
                    let c = self.load_lane(self.c.ir.i8, m, i as u64);
                    out.push(self.c.ir.select(self.truth(c), x, y));
                }
                put(self, d, out)?;
            }
            // A `Mask`'s, on its lanes' bytes.
            SimdOp::MaskNot
            | SimdOp::MaskAnd
            | SimdOp::MaskOr
            | SimdOp::MaskAny
            | SimdOp::MaskAll
            | SimdOp::MaskCount => return self.mask_op(op, n, args, d),
        }
        Ok(())
    }
}
