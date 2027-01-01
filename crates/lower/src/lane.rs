//! `Simd<T, N>` and `Mask<N>` (`simd.*`), lowered lane by lane where a backend has no vector
//! instructions of its own choosing ([`Emit::on_vectors`]): each lane's scalar operation, with
//! its scalar checks (an integer lane traps as its scalar would), and reductions in the fixed
//! tree order. The value is in memory, its lanes at `i · size(T)`, a mask's a byte each.

use moddil_cast::{Fit, Low};
use moddil_layout::Scalar;
use moddil_mir::CompileError;
use moddil_mir::{BinOp, LanePair, Lanewise, MathFn, Operand, SimdOp, TrapClass, tree};
use moddil_sema::Ty;
use moddil_syntax::TextRange;

use crate::{
    Cmp, Emit, FloatFn, Numbers, Operands, PlaceRef, Places, Val, is_float, signed, unsupported,
};

/// A `Simd`'s lane type and lane count, from the call's type arguments.
pub fn lane_type(targs: &[Ty]) -> Result<(Ty, usize), CompileError> {
    let n = targs
        .iter()
        .find_map(|t| match t {
            Ty::Len(n) => Some((*n).low::<usize>()),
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
pub struct Row {
    of: Scalar,
    n: usize,
}

impl Row {
    /// Where lane `i` is, from the first.
    fn at(self, i: usize) -> u32 {
        self.of.bytes() * i.fit::<u32>()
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
    fn simd_addr(&mut self, o: &Operand) -> Result<Self::V, CompileError> {
        match self.operand(o)? {
            Val::Mem(a) => Ok(a),
            Val::Scalar(p) => Ok(self.as_ptr(p)),
            Val::Unit => Err(CompileError::unsupported("a `Simd` with no lanes")),
        }
    }

    /// Lanes `x` and `y` of type `t` as `pair` says, an integer's with its scalar's checks.
    fn lane_pair(
        &mut self,
        pair: LanePair,
        t: &Ty,
        x: Self::V,
        y: Self::V,
        range: TextRange,
    ) -> Result<Self::V, CompileError> {
        let op = match pair {
            LanePair::Min => return self.lane_least(t, MathFn::Min, x, y),
            LanePair::Max => return self.lane_least(t, MathFn::Max, x, y),
            LanePair::Wrapping(op) => op,
            LanePair::Checked(op) => {
                if !is_float(t) {
                    if matches!(op, BinOp::Div | BinOp::Rem) {
                        let ok = self.cmp_int(Cmp::Ne, y, 0);
                        self.check(ok, TrapClass::DivisionByZero, range);
                    }
                    let over = self.overflows(op, t, x, y)?;
                    let ok = self.negated(over);
                    self.check(ok, TrapClass::Overflow, range);
                }
                op
            }
        };
        self.binary(op, t, x, y)
    }

    /// How many lanes to the left `op`, a rotation by `k`, turns a `Simd` of `n`: from 0 to
    /// `n - 1`.
    fn lanes_turned(&mut self, op: SimdOp, k: Self::V, n: usize) -> Self::V {
        let len = self.int(n.fit::<i64>());
        let r = self.rem(k, len, true);
        let neg = self.cmp_int(Cmp::Slt, r, 0);
        let up = self.add(r, len);
        let r = self.pick(neg, up, r);
        if op == SimdOp::RotateLeft {
            return r;
        }
        let back = self.sub(len, r);
        self.rem(back, len, false)
    }

    /// The lesser (`op` is `Min`) or the greater (`Max`) of lanes `x` and `y`: a float's by its
    /// scalar function, an integer's by comparing.
    fn lane_least(
        &mut self,
        t: &Ty,
        op: MathFn,
        x: Self::V,
        y: Self::V,
    ) -> Result<Self::V, CompileError> {
        if let Ty::Num(n) = t
            && is_float(t)
        {
            return Ok(self.host_float_fn(*n, op, x, y));
        }
        let less = self.binary(BinOp::Lt, t, x, y)?;
        let less = self.truth(less);
        Ok(if op == MathFn::Min {
            self.pick(less, x, y)
        } else {
            self.pick(less, y, x)
        })
    }

    /// Lane `x` negated (`f` is none) or its float function `f`.
    fn lane_each(
        &mut self,
        f: Option<MathFn>,
        t: &Ty,
        x: Self::V,
        range: TextRange,
    ) -> Result<Self::V, CompileError> {
        if is_float(t) {
            let f = match f {
                None => FloatFn::Neg,
                Some(f) => FloatFn::of(f).ok_or("a lane's float function")?,
            };
            return Ok(self.float_fn(f, x));
        }
        match f {
            None | Some(MathFn::Abs) if signed(t) => {
                let min = self.min(t)?;
                let ok = self.cmp(Cmp::Ne, x, min);
                self.check(ok, TrapClass::Overflow, range);
                let neg = self.neg(x);
                if f.is_none() {
                    return Ok(neg);
                }
                let below = self.cmp_int(Cmp::Slt, x, 0);
                Ok(self.pick(below, neg, x))
            }
            // An unsigned lane's negation overflows unless it is zero.
            None => {
                let ok = self.cmp_int(Cmp::Eq, x, 0);
                self.check(ok, TrapClass::Overflow, range);
                Ok(x)
            }
            Some(_) => Ok(x),
        }
    }

    /// A `Mask`'s `!`, `and`, `or`, `any`, `all` or `count`, on its lanes' bytes (each 0 or 1).
    fn mask_op(
        &mut self,
        op: SimdOp,
        n: usize,
        args: &[Operand],
        d: &PlaceRef<Self>,
    ) -> Result<(), CompileError> {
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
    ) -> Result<(), CompileError> {
        let (t, n) = lane_type(targs)?;
        if self.on_vectors(op, &t, n, args, d, range)? {
            return Ok(());
        }
        let of = self.scalar(&t)?;
        let row = Row { of, n };
        // The lanes of the operation's argument `k`.
        let lanes = |lw: &mut Self, k: usize| -> Result<Vec<Self::V>, CompileError> {
            let a = lw.simd_addr(&args[k])?;
            Ok(row.load(lw, a))
        };
        let mut out = Vec::with_capacity(n);
        match op.lanewise() {
            Lanewise::Pairs(pair) => {
                let (xs, ys) = (lanes(self, 0)?, lanes(self, 1)?);
                for (x, y) in xs.into_iter().zip(ys) {
                    out.push(self.lane_pair(pair, &t, x, y, range)?);
                }
            }
            Lanewise::Negates => {
                for x in lanes(self, 0)? {
                    out.push(self.lane_each(None, &t, x, range)?);
                }
            }
            Lanewise::Each(f) => {
                for x in lanes(self, 0)? {
                    out.push(self.lane_each(Some(f), &t, x, range)?);
                }
            }
            Lanewise::Compares(by) => {
                let (xs, ys) = (lanes(self, 0)?, lanes(self, 1)?);
                for (x, y) in xs.into_iter().zip(ys) {
                    out.push(self.binary(by, &t, x, y)?);
                }
                let to = self.addr_of(d)?;
                Row { of: Scalar::I8, n }.store(self, &out, to);
                return Ok(());
            }
            Lanewise::Reduces(pair) => {
                let xs = lanes(self, 0)?;
                let all = tree(xs, |x, y| self.lane_pair(pair, &t, x, y, range))?;
                return self.write(d, Val::Scalar(all.ok_or("a `Simd` with no lanes")?));
            }
            Lanewise::Moves => match self.moved_lanes(op, row, &t, args, d, range)? {
                Some(moved) => out = moved,
                None => return Ok(()),
            },
        }
        if out.is_empty() {
            return unsupported(op.name());
        }
        let to = self.addr_of(d)?;
        row.store(self, &out, to);
        Ok(())
    }

    /// The lanes of an operation that makes, moves or chooses whole ones, of type `t`, each in a
    /// row such as `row`; `None` if it has written its result itself.
    fn moved_lanes(
        &mut self,
        op: SimdOp,
        row: Row,
        t: &Ty,
        args: &[Operand],
        d: &PlaceRef<Self>,
        range: TextRange,
    ) -> Result<Option<Vec<Self::V>>, CompileError> {
        let Row { of, n } = row;
        // The lanes of the operation's argument `k`.
        let lanes = |lw: &mut Self, k: usize| -> Result<Vec<Self::V>, CompileError> {
            let a = lw.simd_addr(&args[k])?;
            Ok(row.load(lw, a))
        };
        Ok(Some(match op {
            SimdOp::MaskNot
            | SimdOp::MaskAnd
            | SimdOp::MaskOr
            | SimdOp::MaskAny
            | SimdOp::MaskAll
            | SimdOp::MaskCount => {
                self.mask_op(op, n, args, d)?;
                return Ok(None);
            }
            SimdOp::MaskSplat => {
                let x = self.value(&args[0])?;
                let to = self.addr_of(d)?;
                Row { of: Scalar::I8, n }.store(self, &vec![x; n], to);
                return Ok(None);
            }
            SimdOp::Splat => {
                let x = self.value(&args[0])?;
                vec![self.as_scalar(x, t, of); n]
            }
            SimdOp::FromSlice | SimdOp::WriteTo => {
                let reads = op == SimdOp::FromSlice;
                let (p, len) = self.text(&args[usize::from(!reads)])?;
                let ok = self.cmp_int(Cmp::Sge, len, n.fit::<i64>());
                self.check(ok, TrapClass::IndexOutOfBounds, range);
                if reads {
                    row.load(self, p)
                } else {
                    let xs = lanes(self, 0)?;
                    row.store(self, &xs, p);
                    return Ok(None);
                }
            }
            SimdOp::Reverse => {
                let mut xs = lanes(self, 0)?;
                xs.reverse();
                xs
            }
            SimdOp::RotateLeft | SimdOp::RotateRight => {
                let a = self.simd_addr(&args[0])?;
                let k = self.value(&args[1])?;
                let len = self.int(n.fit::<i64>());
                let r = self.lanes_turned(op, k, n);
                (0..n)
                    .map(|i| {
                        let j = self.add_int(r, i.fit::<i64>());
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
            _ => return unsupported(op.name()),
        }))
    }
}

impl<'a, 'db: 'a, E: Emit<'a, 'db>> Lanes<'a, 'db> for E {}
