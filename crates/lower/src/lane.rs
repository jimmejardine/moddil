//! `Simd<T, N>` and `Mask<N>` (`simd.*`), lowered lane by lane where a backend has no vector
//! instructions of its own choosing ([`Emit::on_vectors`]): each lane's scalar operation, with
//! its scalar checks (an integer lane traps as its scalar would), and reductions in the fixed
//! tree order. The value is in memory, its lanes at `i · size(T)`, a mask's a byte each.

use moddil_layout::Scalar;
use moddil_mir::{BinOp, FloatOp, Operand, SimdOp, TrapClass};
use moddil_sema::Ty;
use moddil_syntax::TextRange;

use crate::{
    Cmp, Emit, FloatFn, Numbers, Operands, PlaceRef, Places, Val, is_float, signed, unsupported,
};

/// A `Simd`'s lane type and lane count, from the call's type arguments.
pub fn lane_type(targs: &[Ty]) -> Result<(Ty, usize), String> {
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

/// Lanes: `n` scalars `of`, one after the other.
#[derive(Clone, Copy)]
struct Row {
    of: Scalar,
    n: usize,
}

impl Row {
    /// Where lane `i` is, from the first.
    fn at(self, i: usize) -> u32 {
        self.of.bytes() * i as u32
    }

    /// The lanes at `base`.
    fn load<'a, 'db: 'a, E: Emit<'a, 'db>>(self, lw: &mut E, base: E::V) -> Vec<E::V> {
        (0..self.n)
            .map(|i| lw.load(self.of, base, self.at(i)))
            .collect()
    }

    /// Stores the lanes `vs` at `base`.
    fn store<'a, 'db: 'a, E: Emit<'a, 'db>>(self, lw: &mut E, vs: &[E::V], base: E::V) {
        for (i, v) in vs.iter().enumerate() {
            lw.store(*v, base, self.at(i));
        }
    }
}

/// `Simd` and `Mask`, lane by lane.
pub trait Lanes<'a, 'db: 'a>: Emit<'a, 'db> {
    /// The address of a `Simd` or `Mask` operand: its value's, or what a borrow of one points
    /// to.
    fn simd_addr(&mut self, o: &Operand) -> Result<Self::V, String> {
        match self.operand(o)? {
            Val::Mem(a) => Ok(a),
            Val::Scalar(p) => Ok(self.as_ptr(p)),
            Val::Unit => Err("a `Simd` with no lanes".to_string()),
        }
    }

    /// Lane `x op y` of type `t`, with the scalar's checks unless `wrapping`.
    fn lane_op(
        &mut self,
        op: BinOp,
        t: &Ty,
        x: Self::V,
        y: Self::V,
        wrapping: bool,
        range: TextRange,
    ) -> Result<Self::V, String> {
        if !is_float(t) {
            let divides = matches!(op, BinOp::Div | BinOp::Rem);
            if divides {
                let ok = self.cmp_int(Cmp::Ne, y, 0);
                self.check(ok, TrapClass::DivisionByZero, range);
            }
            if !wrapping && (divides || matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul)) {
                let over = self.overflows(if divides { BinOp::Div } else { op }, t, x, y)?;
                let ok = self.negated(over);
                self.check(ok, TrapClass::Overflow, range);
            }
        }
        self.binary(op, t, x, y)
    }

    /// Lane `x`'s `min` or `max` with `y`: a float's by its scalar function, an integer's by
    /// comparing.
    fn lane_minmax(
        &mut self,
        t: &Ty,
        min: bool,
        x: Self::V,
        y: Self::V,
    ) -> Result<Self::V, String> {
        if let Ty::Num(n) = t
            && is_float(t)
        {
            let op = if min { FloatOp::Min } else { FloatOp::Max };
            return self.host_float_fn(*n, op, x, y);
        }
        let less = self.binary(BinOp::Lt, t, x, y)?;
        let less = self.truth(less);
        Ok(if min {
            self.pick(less, x, y)
        } else {
            self.pick(less, y, x)
        })
    }

    /// Lane `x`'s `-`, `abs` or float function `op`.
    fn lane_unary(
        &mut self,
        op: SimdOp,
        t: &Ty,
        x: Self::V,
        range: TextRange,
    ) -> Result<Self::V, String> {
        if is_float(t) {
            let f = match op {
                SimdOp::Neg => FloatFn::Neg,
                SimdOp::Abs => FloatFn::Abs,
                SimdOp::Sqrt => FloatFn::Sqrt,
                SimdOp::Floor => FloatFn::Floor,
                SimdOp::Ceil => FloatFn::Ceil,
                _ => FloatFn::Trunc,
            };
            return Ok(self.float_fn(f, x));
        }
        match op {
            SimdOp::Neg | SimdOp::Abs if signed(t) => {
                let min = self.min(t)?;
                let ok = self.cmp(Cmp::Ne, x, min);
                self.check(ok, TrapClass::Overflow, range);
                let neg = self.neg(x);
                if op == SimdOp::Neg {
                    return Ok(neg);
                }
                let below = self.cmp_int(Cmp::Slt, x, 0);
                Ok(self.pick(below, neg, x))
            }
            // An unsigned lane's negation overflows unless it is zero.
            SimdOp::Neg => {
                let ok = self.cmp_int(Cmp::Eq, x, 0);
                self.check(ok, TrapClass::Overflow, range);
                Ok(x)
            }
            _ => Ok(x),
        }
    }

    /// A `Mask`'s `!`, `and`, `or`, `any`, `all` or `count`, on its lanes' bytes (each 0 or 1).
    fn mask_op(
        &mut self,
        op: SimdOp,
        n: usize,
        args: &[Operand],
        d: &PlaceRef<Self>,
    ) -> Result<(), String> {
        let bytes = Row { of: Scalar::I8, n };
        let a = self.simd_addr(&args[0])?;
        let xs = bytes.load(self, a);
        let out: Vec<Self::V> = match op {
            SimdOp::MaskNot => {
                let one = self.byte(1);
                xs.into_iter().map(|x| self.xor(x, one)).collect()
            }
            SimdOp::MaskAnd | SimdOp::MaskOr => {
                let b = self.simd_addr(&args[1])?;
                let ys = bytes.load(self, b);
                let each = |(x, y)| match op {
                    SimdOp::MaskAnd => self.and(x, y),
                    _ => self.or(x, y),
                };
                xs.into_iter().zip(ys).map(each).collect()
            }
            // No lane: none holds, all hold, and none is counted.
            SimdOp::MaskAny => {
                let none = self.byte(0);
                let any = xs.into_iter().reduce(|s, x| self.or(s, x));
                return self.write(d, Val::Scalar(any.unwrap_or(none)));
            }
            SimdOp::MaskAll => {
                let none = self.byte(1);
                let all = xs.into_iter().reduce(|s, x| self.and(s, x));
                return self.write(d, Val::Scalar(all.unwrap_or(none)));
            }
            _ => {
                let mut count = self.int(0);
                for x in xs {
                    let x = self.resize(x, Scalar::I64, false);
                    count = self.add(count, x);
                }
                return self.write(d, Val::Scalar(count));
            }
        };
        let to = self.addr_of(d)?;
        bytes.store(self, &out, to);
        Ok(())
    }

    /// `Simd`'s and `Mask`'s built-in functions.
    fn simd(
        &mut self,
        op: SimdOp,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef<Self>,
        range: TextRange,
    ) -> Result<(), String> {
        let (t, n) = lane_type(targs)?;
        if self.on_vectors(op, &t, n, args, d, range)? {
            return Ok(());
        }
        let of = self.scalar(&t)?;
        let row = Row { of, n };
        // The lanes of the operation's argument `k`.
        let lanes = |lw: &mut Self, k: usize| -> Result<Vec<Self::V>, String> {
            let a = lw.simd_addr(&args[k])?;
            Ok(row.load(lw, a))
        };
        let out: Vec<Self::V> = match op {
            SimdOp::MaskNot
            | SimdOp::MaskAnd
            | SimdOp::MaskOr
            | SimdOp::MaskAny
            | SimdOp::MaskAll
            | SimdOp::MaskCount => return self.mask_op(op, n, args, d),
            SimdOp::MaskSplat => {
                let x = self.value(&args[0])?;
                let to = self.addr_of(d)?;
                Row { of: Scalar::I8, n }.store(self, &vec![x; n], to);
                return Ok(());
            }
            SimdOp::Splat => {
                let x = self.value(&args[0])?;
                vec![self.as_scalar(x, &t, of); n]
            }
            SimdOp::FromSlice | SimdOp::WriteTo => {
                let reads = op == SimdOp::FromSlice;
                let (p, len) = self.text(&args[usize::from(!reads)])?;
                let ok = self.cmp_int(Cmp::Sge, len, n as i64);
                self.check(ok, TrapClass::IndexOutOfBounds, range);
                if reads {
                    row.load(self, p)
                } else {
                    let xs = lanes(self, 0)?;
                    row.store(self, &xs, p);
                    return Ok(());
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
                let (xs, ys) = (lanes(self, 0)?, lanes(self, 1)?);
                let mut out = Vec::with_capacity(n);
                for (x, y) in xs.into_iter().zip(ys) {
                    let (op, wrapping) = match op {
                        SimdOp::Min | SimdOp::Max => {
                            out.push(self.lane_minmax(&t, op == SimdOp::Min, x, y)?);
                            continue;
                        }
                        SimdOp::Add => (BinOp::Add, false),
                        SimdOp::Sub => (BinOp::Sub, false),
                        SimdOp::Mul => (BinOp::Mul, false),
                        SimdOp::Div => (BinOp::Div, false),
                        SimdOp::Rem => (BinOp::Rem, false),
                        SimdOp::WrappingAdd => (BinOp::Add, true),
                        SimdOp::WrappingSub => (BinOp::Sub, true),
                        _ => (BinOp::Mul, true),
                    };
                    out.push(self.lane_op(op, &t, x, y, wrapping, range)?);
                }
                out
            }
            SimdOp::Neg
            | SimdOp::Abs
            | SimdOp::Sqrt
            | SimdOp::Floor
            | SimdOp::Ceil
            | SimdOp::Trunc => {
                let mut out = Vec::with_capacity(n);
                for x in lanes(self, 0)? {
                    out.push(self.lane_unary(op, &t, x, range)?);
                }
                out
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
                let (xs, ys) = (lanes(self, 0)?, lanes(self, 1)?);
                let mut out = Vec::with_capacity(n);
                for (x, y) in xs.into_iter().zip(ys) {
                    out.push(self.binary(op, &t, x, y)?);
                }
                let to = self.addr_of(d)?;
                Row { of: Scalar::I8, n }.store(self, &out, to);
                return Ok(());
            }
            SimdOp::Sum
            | SimdOp::Product
            | SimdOp::MinLane
            | SimdOp::MaxLane
            | SimdOp::AndLanes
            | SimdOp::OrLanes
            | SimdOp::XorLanes => {
                let mut xs = lanes(self, 0)?;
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
                            SimdOp::AndLanes => self.and(x, y),
                            SimdOp::OrLanes => self.or(x, y),
                            _ => self.xor(x, y),
                        });
                    }
                    if xs.len() % 2 == 1 {
                        next.push(xs[xs.len() - 1]);
                    }
                    xs = next;
                }
                let first = *xs.first().ok_or("a `Simd` with no lanes")?;
                return self.write(d, Val::Scalar(first));
            }
            SimdOp::Reverse => {
                let mut xs = lanes(self, 0)?;
                xs.reverse();
                xs
            }
            SimdOp::RotateLeft | SimdOp::RotateRight => {
                let a = self.simd_addr(&args[0])?;
                let k = self.value(&args[1])?;
                let len = self.int(n as i64);
                // `k` modulo `N`, as a non-negative number of lanes to the left.
                let r = self.rem(k, len, true);
                let neg = self.cmp_int(Cmp::Slt, r, 0);
                let up = self.add(r, len);
                let mut r = self.pick(neg, up, r);
                if op == SimdOp::RotateRight {
                    let back = self.sub(len, r);
                    r = self.rem(back, len, false);
                }
                (0..n)
                    .map(|i| {
                        let j = self.add_int(r, i as i64);
                        let j = self.rem(j, len, false);
                        let off = self.mul_int(j, i64::from(of.bytes()));
                        let at = self.index(a, off);
                        self.load(of, at, 0)
                    })
                    .collect()
            }
            // A pair of two `Simd`s of one type: the second after the first.
            SimdOp::Interleave => {
                let (xs, ys) = (lanes(self, 0)?, lanes(self, 1)?);
                xs.into_iter().zip(ys).flat_map(|(x, y)| [x, y]).collect()
            }
            SimdOp::Deinterleave => {
                let mut both = lanes(self, 0)?;
                both.extend(lanes(self, 1)?);
                let evens = both.iter().step_by(2);
                evens
                    .chain(both.iter().skip(1).step_by(2))
                    .copied()
                    .collect()
            }
            SimdOp::Blend => {
                let m = self.simd_addr(&args[0])?;
                let cs = Row { of: Scalar::I8, n }.load(self, m);
                let (xs, ys) = (lanes(self, 1)?, lanes(self, 2)?);
                let mut out = Vec::with_capacity(n);
                for (c, (x, y)) in cs.into_iter().zip(xs.into_iter().zip(ys)) {
                    let c = self.truth(c);
                    out.push(self.pick(c, x, y));
                }
                out
            }
        };
        if out.is_empty() {
            return unsupported(op.name());
        }
        let to = self.addr_of(d)?;
        row.store(self, &out, to);
        Ok(())
    }
}

impl<'a, 'db: 'a, E: Emit<'a, 'db>> Lanes<'a, 'db> for E {}
