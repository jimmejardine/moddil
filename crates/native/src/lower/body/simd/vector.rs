//! The operations of `Simd` that use 128-bit vector instructions (`simd.*`): loads and stores,
//! `splat`, float `+ - * /`, `-`, `abs`, `sqrt`, `floor`, `ceil` and `trunc`, integer `+ -`
//! and `*` (checked, or wrapping; a checked `*` of 64-bit lanes is lane by lane), `min` and
//! `max`, comparisons and `blend`, shuffles, and the first steps of `sum` and `product`. Each
//! gives the bits the lane-by-lane meaning gives: an integer lane's overflow is found in the
//! vector and traps, and a reduction combines the same lanes, in the same order. Lanes past the
//! last whole 128 bits are done one by one.
//!
//! A `Mask` local a comparison writes or a `blend` reads is kept in vector variables, a lane of
//! all ones for each `true`, as wide as its `Simd`'s lanes: comparisons, `blend` and the
//! mask's own operations use it as it is. It is a byte a lane only where it goes to memory.

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{self, InstBuilder, types};
use cranelift_frontend::Variable;
use moddil_lower::{
    Emit, Home, Lanes as _, Numbers, Operands, PlaceRef, Places, Val, is_float, signed,
};
use moddil_mir::{BinOp, Operand, SimdOp, TrapClass};
use moddil_sema::Ty;
use moddil_syntax::TextRange;

use super::super::{Kept, Loc, Lower};
use crate::backend::Target;

/// The 128-bit vector of lanes of type `lt`.
pub(in super::super) fn vector_of(lt: ir::Type) -> Option<ir::Type> {
    Some(match lt {
        types::I8 => types::I8X16,
        types::I16 => types::I16X8,
        types::I32 => types::I32X4,
        types::I64 => types::I64X2,
        types::F32 => types::F32X4,
        types::F64 => types::F64X2,
        _ => return None,
    })
}

/// Flags of a `bitcast` between vectors of different lanes: their bytes, in little-endian order.
fn little() -> ir::MemFlagsData {
    ir::MemFlagsData::new().with_endianness(ir::Endianness::Little)
}

/// Memory flags of a vector load or store: the lanes are aligned as one lane is, not as the
/// vector.
fn flags() -> ir::MemFlagsData {
    ir::MemFlagsData::new().with_notrap()
}

/// Where a `Simd`'s lanes are: in memory, or in vector variables, a 128-bit chunk each.
enum Lanes {
    Mem(ir::Value),
    Vars(Vec<Variable>),
}

impl<M: Target> Lower<'_, '_, '_, M> {
    /// Where operand `o`'s lanes are.
    fn lanes_in(&mut self, o: &Operand) -> Result<Lanes, String> {
        if let Operand::Copy(p) | Operand::Move(p) = o
            && p.projection.is_empty()
            && let Loc::Vecs { vars, .. } = &self.locs[p.local.index()]
        {
            return Ok(Lanes::Vars(vars.clone()));
        }
        Ok(Lanes::Mem(self.simd_addr(o)?))
    }

    /// Where the lanes written to `d` go.
    fn lanes_out(&mut self, d: &PlaceRef<Self>) -> Result<Lanes, String> {
        if let Home::Kept(Kept::Vecs(i)) = d.home
            && let Loc::Vecs { vars, .. } = &self.locs[i]
        {
            return Ok(Lanes::Vars(vars.clone()));
        }
        Ok(Lanes::Mem(self.addr_of(d)?))
    }

    /// Chunk `j` of `l`, a vector of `vt`.
    fn chunk(&mut self, l: &Lanes, vt: ir::Type, j: usize) -> ir::Value {
        match l {
            Lanes::Vars(vs) => self.b.use_var(vs[j]),
            Lanes::Mem(a) => self.b.ins().load(vt, flags(), *a, (j * 16) as i32),
        }
    }

    fn put_chunk(&mut self, l: &Lanes, j: usize, v: ir::Value) {
        match l {
            Lanes::Vars(vs) => self.b.def_var(vs[j], v),
            Lanes::Mem(a) => {
                self.b.ins().store(flags(), v, *a, (j * 16) as i32);
            }
        }
    }

    /// Lane `i` of `l`, whose chunks are vectors of `vt`.
    fn lane_at(&mut self, l: &Lanes, vt: ir::Type, i: usize) -> ir::Value {
        let per = vt.lane_count() as usize;
        match l {
            Lanes::Vars(vs) => {
                let c = self.b.use_var(vs[i / per]);
                self.b.ins().extractlane(c, (i % per) as u8)
            }
            Lanes::Mem(a) => {
                let lt = vt.lane_type();
                self.load_lane(lt, *a, (i as u32 * lt.bytes()) as i32)
            }
        }
    }

    fn put_lane(&mut self, l: &Lanes, vt: ir::Type, i: usize, v: ir::Value) {
        let per = vt.lane_count() as usize;
        match l {
            Lanes::Vars(vs) => {
                let c = self.b.use_var(vs[i / per]);
                let c = self.b.ins().insertlane(c, v, (i % per) as u8);
                self.b.def_var(vs[i / per], c);
            }
            Lanes::Mem(a) => {
                let lt = vt.lane_type();
                self.store_lane(v, *a, (i as u32 * lt.bytes()) as i32);
            }
        }
    }
}

impl<M: Target> Lower<'_, '_, '_, M> {
    /// Local `i`'s vector variables, if it is a `Mask` kept in vectors of `vt`'s shape.
    pub(in super::super) fn mask_local(&mut self, i: usize, vt: ir::Type) -> Option<Vec<Variable>> {
        let Loc::Vecs {
            vars, mask: true, ..
        } = &self.locs[i]
        else {
            return None;
        };
        let vars = vars.clone();
        (self.var_type(vars[0]) == vt.as_int()).then_some(vars)
    }

    /// The vector variables `d` is, if it is a whole `Mask` kept in vectors of `vt`'s shape.
    fn mask_kept(&mut self, d: &PlaceRef<Self>, vt: ir::Type) -> Option<Vec<Variable>> {
        match d.home {
            Home::Kept(Kept::Vecs(i)) => self.mask_local(i, vt),
            _ => None,
        }
    }

    /// The type of variable `v`'s values.
    pub(in super::super) fn var_type(&mut self, v: Variable) -> ir::Type {
        let x = self.b.use_var(v);
        self.b.func.dfg.value_type(x)
    }

    /// Operand `o`'s vector variables, if it is a whole `Mask` kept in vectors of `vt`'s shape.
    fn mask_vars(&mut self, o: &Operand, vt: ir::Type) -> Option<Vec<Variable>> {
        match o {
            Operand::Copy(p) | Operand::Move(p) if p.projection.is_empty() => {
                self.mask_local(p.local.index(), vt)
            }
            _ => None,
        }
    }
}

impl<M: Target> Lower<'_, '_, '_, M> {
    /// Whether any lane of integer vector `ov` (of `vt`) is negative: its sign bit set.
    fn any_negative(&mut self, vt: ir::Type, ov: ir::Value) -> ir::Value {
        let zero = self.b.ins().iconst(vt.lane_type(), 0);
        let zero = self.b.ins().splat(vt, zero);
        let neg = self.b.ins().icmp(IntCC::SignedLessThan, ov, zero);
        self.b.ins().vany_true(neg)
    }

    /// `a + b` or `a - b` of integer vectors of `vt`, trapping if a lane overflows unless
    /// `wrapping`.
    #[allow(clippy::too_many_arguments)]
    fn vector_int(
        &mut self,
        op: BinOp,
        t: &Ty,
        vt: ir::Type,
        a: ir::Value,
        b: ir::Value,
        wrapping: bool,
        range: TextRange,
    ) -> Result<ir::Value, String> {
        let r = if op == BinOp::Add {
            self.b.ins().iadd(a, b)
        } else {
            self.b.ins().isub(a, b)
        };
        if wrapping {
            return Ok(r);
        }
        let any = if signed(t) {
            // A signed lane overflows when the result's sign differs from what the operands'
            // signs make it: `(a ^ r) & (b ^ r)` for `+`, `(a ^ b) & (a ^ r)` for `-`.
            let ar = self.b.ins().bxor(a, r);
            let other = if op == BinOp::Add {
                self.b.ins().bxor(b, r)
            } else {
                self.b.ins().bxor(a, b)
            };
            let ov = self.b.ins().band(ar, other);
            self.any_negative(vt, ov)
        } else {
            // An unsigned lane overflows when `a + b < a`, or `a < b` for `a - b`: compared
            // with the sign bits flipped, as signed numbers.
            let lane = vt.lane_type();
            let min = self
                .b
                .ins()
                .iconst(lane, (1i64 << (lane.bits() - 1)).wrapping_neg());
            let min = self.b.ins().splat(vt, min);
            let (x, y) = if op == BinOp::Add { (r, a) } else { (a, b) };
            let x = self.b.ins().bxor(x, min);
            let y = self.b.ins().bxor(y, min);
            let below = self.b.ins().icmp(IntCC::SignedLessThan, x, y);
            self.b.ins().vany_true(below)
        };
        let ok = self.b.ins().icmp_imm_s(IntCC::Equal, any, 0);
        self.check(ok, TrapClass::Overflow, range);
        Ok(r)
    }

    /// The halves of integer vector `x`, each lane widened to twice its bits: by its sign if
    /// `signed`.
    fn widened(&mut self, x: ir::Value, signed: bool) -> (ir::Value, ir::Value) {
        if signed {
            (self.b.ins().swiden_low(x), self.b.ins().swiden_high(x))
        } else {
            (self.b.ins().uwiden_low(x), self.b.ins().uwiden_high(x))
        }
    }

    /// `a * b` of integer vectors of `vt`, trapping if a lane overflows unless `wrapping`: the
    /// overflow is found in the products of the lanes widened to twice their bits (`vt`'s lanes
    /// are 8, 16 or 32 bits then), and 8-bit lanes, which have no vector product, are multiplied
    /// so.
    #[allow(clippy::too_many_arguments)]
    fn vector_mul(
        &mut self,
        t: &Ty,
        vt: ir::Type,
        a: ir::Value,
        b: ir::Value,
        wrapping: bool,
        range: TextRange,
    ) -> Result<ir::Value, String> {
        let bits = vt.lane_bits();
        let s = signed(t);
        let wide = if bits == 8 || !wrapping {
            let (al, ah) = self.widened(a, s);
            let (bl, bh) = self.widened(b, s);
            Some((self.b.ins().imul(al, bl), self.b.ins().imul(ah, bh)))
        } else {
            None
        };
        let r = match wide {
            Some((lo, hi)) if bits == 8 => {
                // Each product's low byte, narrowed without saturating.
                let wt = self.b.func.dfg.value_type(lo);
                let low = self.b.ins().iconst(wt.lane_type(), 0xff);
                let low = self.b.ins().splat(wt, low);
                let lo = self.b.ins().band(lo, low);
                let hi = self.b.ins().band(hi, low);
                self.b.ins().unarrow(lo, hi)
            }
            _ => self.b.ins().imul(a, b),
        };
        if let (Some((lo, hi)), false) = (wide, wrapping) {
            // A product fits its lane when, offset by the lane's least (if signed), no bit
            // above the lane's is set.
            let wt = self.b.func.dfg.value_type(lo);
            let lane = wt.lane_type();
            let ones = if lane.bits() == 64 {
                -1
            } else {
                (1i64 << lane.bits()) - 1
            };
            let above = self.b.ins().iconst(lane, ((-1i64) << bits) & ones);
            let above = self.b.ins().splat(wt, above);
            let mut any = None;
            for p in [lo, hi] {
                let p = if s {
                    let half = self.b.ins().iconst(lane, 1i64 << (bits - 1));
                    let half = self.b.ins().splat(wt, half);
                    self.b.ins().iadd(p, half)
                } else {
                    p
                };
                let over = self.b.ins().band(p, above);
                any = Some(match any {
                    Some(o) => self.b.ins().bor(o, over),
                    None => over,
                });
            }
            let over = self.b.ins().vany_true(any.expect("two halves"));
            let ok = self.b.ins().icmp_imm_s(IntCC::Equal, over, 0);
            self.check(ok, TrapClass::Overflow, range);
        }
        Ok(r)
    }

    /// Lanes `x op y` of vectors of `vt` compared: an integer vector of `vt`'s shape whose lanes
    /// are all ones where the comparison holds.
    fn vector_cmp(
        &mut self,
        op: BinOp,
        t: &Ty,
        vt: ir::Type,
        x: ir::Value,
        y: ir::Value,
    ) -> ir::Value {
        if is_float(t) {
            let cc = match op {
                BinOp::Eq => FloatCC::Equal,
                BinOp::Ne => FloatCC::NotEqual,
                BinOp::Lt => FloatCC::LessThan,
                BinOp::Le => FloatCC::LessThanOrEqual,
                BinOp::Gt => FloatCC::GreaterThan,
                _ => FloatCC::GreaterThanOrEqual,
            };
            return self.b.ins().fcmp(cc, x, y);
        }
        let mut s = signed(t);
        let (mut x, mut y) = (x, y);
        if !s && vt.lane_bits() == 64 && !matches!(op, BinOp::Eq | BinOp::Ne) {
            // WASM orders 64-bit lanes only as signed numbers: unsigned ones are ordered as
            // signed with their sign bits flipped.
            let min = self.b.ins().iconst(types::I64, i64::MIN);
            let min = self.b.ins().splat(vt, min);
            x = self.b.ins().bxor(x, min);
            y = self.b.ins().bxor(y, min);
            s = true;
        }
        let cc = match op {
            BinOp::Eq => IntCC::Equal,
            BinOp::Ne => IntCC::NotEqual,
            BinOp::Lt if s => IntCC::SignedLessThan,
            BinOp::Le if s => IntCC::SignedLessThanOrEqual,
            BinOp::Gt if s => IntCC::SignedGreaterThan,
            BinOp::Ge if s => IntCC::SignedGreaterThanOrEqual,
            BinOp::Lt => IntCC::UnsignedLessThan,
            BinOp::Le => IntCC::UnsignedLessThanOrEqual,
            BinOp::Gt => IntCC::UnsignedGreaterThan,
            _ => IntCC::UnsignedGreaterThanOrEqual,
        };
        self.b.ins().icmp(cc, x, y)
    }

    /// Lanes `x min y` (or `max`) of vectors of `vt`, as the scalar's: an integer's by
    /// comparing, a float's as `fmin` and `fmax` choose (`y` is NaN or `x < y` gives `x`; `x` is
    /// NaN or `x < y` gives `y`).
    fn vector_minmax(
        &mut self,
        t: &Ty,
        vt: ir::Type,
        min: bool,
        x: ir::Value,
        y: ir::Value,
    ) -> ir::Value {
        let less = self.vector_cmp(BinOp::Lt, t, vt, x, y);
        let (pick, a, b) = if !is_float(t) {
            (less, x, y)
        } else {
            let nan = if min { y } else { x };
            let nan = self.b.ins().fcmp(FloatCC::NotEqual, nan, nan);
            (self.b.ins().bor(less, nan), x, y)
        };
        let pick = if is_float(t) {
            self.b.ins().bitcast(vt, ir::MemFlagsData::new(), pick)
        } else {
            pick
        };
        if min {
            self.b.ins().bitselect(pick, a, b)
        } else {
            self.b.ins().bitselect(pick, b, a)
        }
    }

    /// Lane mask `c` (an integer vector whose lanes are all ones or zero) as a mask's bytes,
    /// each 0 or 1, written at `dst + off`.
    pub(in super::super) fn store_mask(&mut self, c: ir::Value, dst: ir::Value, off: i32) {
        let vt = self.b.func.dfg.value_type(c);
        match vt.lane_bits() {
            8 => {
                let ones = self.b.ins().ineg(c);
                self.b.ins().store(flags(), ones, dst, off);
            }
            16 => {
                let ones = self.b.ins().ineg(c);
                let bytes = self.b.ins().snarrow(ones, ones);
                let w = self.b.ins().bitcast(types::I64X2, little(), bytes);
                let w = self.b.ins().extractlane(w, 0);
                self.b.ins().store(flags(), w, dst, off);
            }
            32 => {
                let ones = self.b.ins().ineg(c);
                let halves = self.b.ins().snarrow(ones, ones);
                let bytes = self.b.ins().snarrow(halves, halves);
                let w = self.b.ins().bitcast(types::I32X4, little(), bytes);
                let w = self.b.ins().extractlane(w, 0);
                self.b.ins().store(flags(), w, dst, off);
            }
            _ => {
                // WASM cannot narrow 64-bit lanes: their sign bits, `0b_ba`, spread to the
                // bytes `0b_a` and `0b_b`.
                let bits = self.b.ins().vhigh_bits(types::I32, c);
                let lo = self.b.ins().band_imm_u(bits, 1);
                let hi = self.b.ins().band_imm_u(bits, 2);
                let hi = self.b.ins().ishl_imm_u(hi, 7);
                let w = self.b.ins().bor(lo, hi);
                let w = self.b.ins().ireduce(types::I16, w);
                self.b.ins().store(flags(), w, dst, off);
            }
        }
    }

    /// A mask's bytes at `m + off`, one for each lane of `vt`, as an integer
    /// vector of `vt`'s shape whose lanes are all ones where the byte is 1.
    pub(in super::super) fn vector_mask(
        &mut self,
        vt: ir::Type,
        m: ir::Value,
        off: i32,
    ) -> ir::Value {
        let bytes = match vt.lane_bits() {
            8 => self.b.ins().load(types::I8X16, flags(), m, off),
            16 => {
                let w = self.b.ins().load(types::I64, flags(), m, off);
                let v = self.b.ins().splat(types::I64X2, w);
                self.b.ins().bitcast(types::I8X16, little(), v)
            }
            64 => {
                let w = self.b.ins().load(types::I16, flags(), m, off);
                let v = self.b.ins().splat(types::I16X8, w);
                self.b.ins().bitcast(types::I8X16, little(), v)
            }
            _ => {
                let w = self.b.ins().load(types::I32, flags(), m, off);
                let v = self.b.ins().splat(types::I32X4, w);
                self.b.ins().bitcast(types::I8X16, little(), v)
            }
        };
        let wide = match vt.lane_bits() {
            8 => bytes,
            16 => self.b.ins().swiden_low(bytes),
            32 => {
                let h = self.b.ins().swiden_low(bytes);
                self.b.ins().swiden_low(h)
            }
            _ => {
                let h = self.b.ins().swiden_low(bytes);
                let w = self.b.ins().swiden_low(h);
                self.b.ins().swiden_low(w)
            }
        };
        self.b.ins().ineg(wide)
    }

    /// Vectors `x` and `y` of `vt` shuffled: lane `k` of the result is lane `lanes[k]` of the
    /// two, `y`'s numbered after `x`'s.
    fn shuffled(&mut self, vt: ir::Type, x: ir::Value, y: ir::Value, lanes: &[usize]) -> ir::Value {
        let size = vt.lane_bits() as usize / 8;
        let bytes: Vec<u8> = lanes
            .iter()
            .flat_map(|l| (0..size).map(move |b| (l * size + b) as u8))
            .collect();
        let mask = self
            .b
            .func
            .dfg
            .immediates
            .push(ir::ConstantData::from(bytes.as_slice()));
        let x = self.b.ins().bitcast(types::I8X16, little(), x);
        let y = self.b.ins().bitcast(types::I8X16, little(), y);
        let v = self.b.ins().shuffle(x, y, mask);
        self.b.ins().bitcast(vt, little(), v)
    }

    /// `reverse`, `rotate_left`, `rotate_right`, `interleave` or `deinterleave` of a `Simd`
    /// of `chunks` whole vectors of `vt` (`simd.shuffle.1`).
    fn vector_shuffle(
        &mut self,
        op: SimdOp,
        vt: ir::Type,
        chunks: usize,
        args: &[Operand],
        d: &PlaceRef<Self>,
    ) -> Result<(), String> {
        let per = vt.lane_count() as usize;
        let a = self.lanes_in(&args[0])?;
        let xs: Vec<ir::Value> = (0..chunks).map(|j| self.chunk(&a, vt, j)).collect();
        match op {
            SimdOp::Reverse => {
                let back: Vec<usize> = (0..per).rev().collect();
                let out: Vec<ir::Value> = (0..chunks)
                    .map(|j| {
                        let x = xs[chunks - 1 - j];
                        self.shuffled(vt, x, x, &back)
                    })
                    .collect();
                let dst = self.lanes_out(d)?;
                for (j, v) in out.into_iter().enumerate() {
                    self.put_chunk(&dst, j, v);
                }
            }
            SimdOp::RotateLeft | SimdOp::RotateRight => {
                // The lanes twice over, in memory: the rotation is the `N` lanes from lane `r`.
                let n = chunks * per;
                let ptr = self.ptr();
                let twice =
                    crate::lower::abi::stack_slot(&mut self.b, (2 * chunks * 16) as u32, 16, ptr);
                for (j, x) in xs.iter().enumerate() {
                    self.b.ins().store(flags(), *x, twice, (j * 16) as i32);
                    self.b
                        .ins()
                        .store(flags(), *x, twice, ((chunks + j) * 16) as i32);
                }
                let k = self.value(&args[1])?;
                let len = self.b.ins().iconst(types::I64, n as i64);
                // `k` modulo `N`, as a non-negative number of lanes to the left.
                let r = self.b.ins().srem(k, len);
                let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, r, 0);
                let up = self.b.ins().iadd(r, len);
                let r = self.b.ins().select(neg, up, r);
                let r = if op == SimdOp::RotateLeft {
                    r
                } else {
                    let back = self.b.ins().isub(len, r);
                    self.b.ins().urem(back, len)
                };
                let off = self.b.ins().imul_imm_s(r, i64::from(vt.lane_bits() / 8));
                let off = self.word_of(off);
                let from = self.b.ins().iadd(twice, off);
                let out: Vec<ir::Value> = (0..chunks)
                    .map(|j| self.b.ins().load(vt, flags(), from, (j * 16) as i32))
                    .collect();
                let dst = self.lanes_out(d)?;
                for (j, v) in out.into_iter().enumerate() {
                    self.put_chunk(&dst, j, v);
                }
            }
            _ => {
                let b = self.lanes_in(&args[1])?;
                let ys: Vec<ir::Value> = (0..chunks).map(|j| self.chunk(&b, vt, j)).collect();
                let h = per / 2;
                let mut out = Vec::with_capacity(2 * chunks);
                if op == SimdOp::Interleave {
                    // `a₀ b₀ a₁ b₁ …`: each pair of chunks gives two, from its low lanes and
                    // its high ones.
                    let low: Vec<usize> = (0..per).map(|k| k / 2 + (k % 2) * per).collect();
                    let high: Vec<usize> = low.iter().map(|l| l + h).collect();
                    for j in 0..chunks {
                        out.push(self.shuffled(vt, xs[j], ys[j], &low));
                        out.push(self.shuffled(vt, xs[j], ys[j], &high));
                    }
                } else {
                    // The even lanes of `a` then `b`, then the odd ones: each pair of
                    // neighbouring chunks gives a chunk of each.
                    let all: Vec<ir::Value> = xs.into_iter().chain(ys).collect();
                    let even: Vec<usize> = (0..per).map(|k| 2 * k).collect();
                    let odd: Vec<usize> = (0..per).map(|k| 2 * k + 1).collect();
                    let mut odds = Vec::with_capacity(chunks);
                    for m in 0..chunks {
                        let (x, y) = (all[2 * m], all[2 * m + 1]);
                        out.push(self.shuffled(vt, x, y, &even));
                        odds.push(self.shuffled(vt, x, y, &odd));
                    }
                    out.extend(odds);
                }
                // A pair of two `Simd`s of one type: the second after the first.
                let dst = self.addr_of(d)?;
                for (j, v) in out.into_iter().enumerate() {
                    self.b.ins().store(flags(), v, dst, (j * 16) as i32);
                }
            }
        }
        Ok(())
    }

    /// A `Mask`'s `!`, `and`, `or`, `any`, `all` or `count`, if its masks are kept in vector
    /// variables of one shape: whether they were.
    pub(in super::super) fn mask_vectors(
        &mut self,
        op: SimdOp,
        args: &[Operand],
        d: &PlaceRef<Self>,
    ) -> Result<bool, String> {
        let Some(Operand::Copy(p) | Operand::Move(p)) = args.first() else {
            return Ok(false);
        };
        if !p.projection.is_empty() {
            return Ok(false);
        }
        let Loc::Vecs {
            vars, mask: true, ..
        } = &self.locs[p.local.index()]
        else {
            return Ok(false);
        };
        let xs = vars.clone();
        let vt = self.var_type(xs[0]);
        let ys = match op {
            SimdOp::MaskAnd | SimdOp::MaskOr => match self.mask_vars(&args[1], vt) {
                Some(ys) => Some(ys),
                None => return Ok(false),
            },
            _ => None,
        };
        let per = vt.lane_count() as usize;
        let mut acc: Option<ir::Value> = None;
        let mut out = Vec::new();
        for (j, x) in xs.iter().enumerate() {
            let x = self.b.use_var(*x);
            match op {
                SimdOp::MaskNot => out.push(self.b.ins().bnot(x)),
                SimdOp::MaskAnd | SimdOp::MaskOr => {
                    let y = self.b.use_var(ys.as_ref().expect("two masks")[j]);
                    out.push(if op == SimdOp::MaskAnd {
                        self.b.ins().band(x, y)
                    } else {
                        self.b.ins().bor(x, y)
                    });
                }
                SimdOp::MaskAny | SimdOp::MaskAll => {
                    acc = Some(match (acc, op) {
                        (None, _) => x,
                        (Some(a), SimdOp::MaskAny) => self.b.ins().bor(a, x),
                        (Some(a), _) => self.b.ins().band(a, x),
                    });
                }
                _ => {
                    let bits = self.b.ins().vhigh_bits(types::I64, x);
                    let c = self.b.ins().popcnt(bits);
                    acc = Some(match acc {
                        Some(a) => self.b.ins().iadd(a, c),
                        None => c,
                    });
                }
            }
        }
        match op {
            SimdOp::MaskAny => {
                let v = self.b.ins().vany_true(acc.expect("a chunk"));
                self.write(d, Val::Scalar(v))?;
            }
            SimdOp::MaskAll => {
                let v = self.b.ins().vall_true(acc.expect("a chunk"));
                self.write(d, Val::Scalar(v))?;
            }
            SimdOp::MaskCount => self.write(d, Val::Scalar(acc.expect("a chunk")))?,
            _ => match self.mask_kept(d, vt) {
                Some(to) => {
                    for (v, x) in to.into_iter().zip(out) {
                        self.b.def_var(v, x);
                    }
                }
                None => {
                    let dst = self.addr_of(d)?;
                    for (j, x) in out.into_iter().enumerate() {
                        self.store_mask(x, dst, (j * per) as i32);
                    }
                }
            },
        }
        Ok(true)
    }

    /// `op` in vector instructions, if it is one of those that use them: whether it was.
    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn simd_vector(
        &mut self,
        op: SimdOp,
        t: &Ty,
        lt: ir::Type,
        n: usize,
        args: &[Operand],
        d: &PlaceRef<Self>,
        range: TextRange,
    ) -> Result<bool, String> {
        let Some(vt) = vector_of(lt) else {
            return Ok(false);
        };
        let float = is_float(t);
        let per = vt.lane_count() as usize;
        let chunks = n / per;
        let binary = match op {
            SimdOp::Add if float => Some((BinOp::Add, false)),
            SimdOp::Sub if float => Some((BinOp::Sub, false)),
            SimdOp::Mul if float => Some((BinOp::Mul, false)),
            SimdOp::Div if float => Some((BinOp::Div, false)),
            SimdOp::Add => Some((BinOp::Add, false)),
            SimdOp::Sub => Some((BinOp::Sub, false)),
            SimdOp::WrappingAdd if !float => Some((BinOp::Add, true)),
            SimdOp::WrappingSub if !float => Some((BinOp::Sub, true)),
            SimdOp::WrappingMul if !float => Some((BinOp::Mul, true)),
            // A checked product of 64-bit lanes has no wider lanes to be found in.
            SimdOp::Mul if lt.bits() < 64 => Some((BinOp::Mul, false)),
            _ => None,
        };
        let unary = float
            && matches!(
                op,
                SimdOp::Neg
                    | SimdOp::Abs
                    | SimdOp::Sqrt
                    | SimdOp::Floor
                    | SimdOp::Ceil
                    | SimdOp::Trunc
            );
        let reduce = match op {
            SimdOp::Sum => Some(BinOp::Add),
            SimdOp::Product if float || lt.bits() < 64 => Some(BinOp::Mul),
            _ => None,
        };
        let compare = match op {
            SimdOp::Eq => Some(BinOp::Eq),
            SimdOp::Ne => Some(BinOp::Ne),
            SimdOp::Lt => Some(BinOp::Lt),
            SimdOp::Le => Some(BinOp::Le),
            SimdOp::Gt => Some(BinOp::Gt),
            SimdOp::Ge => Some(BinOp::Ge),
            _ => None,
        };
        if matches!(
            op,
            SimdOp::Reverse
                | SimdOp::Interleave
                | SimdOp::Deinterleave
                | SimdOp::RotateLeft
                | SimdOp::RotateRight
        ) {
            // A shuffle moves whole lanes between whole chunks.
            if chunks == 0 || !n.is_multiple_of(per) {
                return Ok(false);
            }
            self.vector_shuffle(op, vt, chunks, args, d)?;
            return Ok(true);
        }
        let masked = compare.is_some() || op == SimdOp::Blend;
        let minmax = matches!(op, SimdOp::Min | SimdOp::Max);
        if chunks == 0
            || (binary.is_none()
                && !unary
                && reduce.is_none()
                && !masked
                && !minmax
                && op != SimdOp::Splat)
        {
            return Ok(false);
        }
        if minmax {
            let min = op == SimdOp::Min;
            let a = self.lanes_in(&args[0])?;
            let b = self.lanes_in(&args[1])?;
            let mut out = Vec::new();
            for j in 0..chunks {
                let x = self.chunk(&a, vt, j);
                let y = self.chunk(&b, vt, j);
                out.push(self.vector_minmax(t, vt, min, x, y));
            }
            let mut tail = Vec::new();
            for i in chunks * per..n {
                let x = self.lane_at(&a, vt, i);
                let y = self.lane_at(&b, vt, i);
                tail.push((i, self.lane_minmax(t, min, x, y)?));
            }
            let dst = self.lanes_out(d)?;
            for (j, v) in out.into_iter().enumerate() {
                self.put_chunk(&dst, j, v);
            }
            for (i, v) in tail {
                self.put_lane(&dst, vt, i, v);
            }
            return Ok(true);
        }
        if masked {
            let (m, a, b) = if op == SimdOp::Blend {
                // A mask in vector variables of `vt`'s shape is used as it is; any other is
                // read as its bytes.
                let m = match self.mask_vars(&args[0], vt) {
                    Some(vars) => Lanes::Vars(vars),
                    None => Lanes::Mem(self.simd_addr(&args[0])?),
                };
                (Some(m), self.lanes_in(&args[1])?, self.lanes_in(&args[2])?)
            } else {
                (None, self.lanes_in(&args[0])?, self.lanes_in(&args[1])?)
            };
            // A comparison into a mask kept in vector variables of `vt`'s shape gives them.
            let into = match compare {
                Some(_) => self.mask_kept(d, vt),
                None => None,
            };
            let mut out = Vec::new();
            for j in 0..chunks {
                let x = self.chunk(&a, vt, j);
                let y = self.chunk(&b, vt, j);
                match (compare, &m) {
                    (Some(op), _) => {
                        let c = self.vector_cmp(op, t, vt, x, y);
                        if let Some(vars) = &into {
                            self.b.def_var(vars[j], c);
                        } else {
                            let dst = self.addr_of(d)?;
                            self.store_mask(c, dst, (j * per) as i32);
                        }
                    }
                    (None, Some(m)) => {
                        let mask = match m {
                            Lanes::Vars(vs) => self.b.use_var(vs[j]),
                            Lanes::Mem(at) => self.vector_mask(vt, *at, (j * per) as i32),
                        };
                        let mask = if vt.lane_type().is_float() {
                            self.b.ins().bitcast(vt, ir::MemFlagsData::new(), mask)
                        } else {
                            mask
                        };
                        out.push(self.b.ins().bitselect(mask, x, y));
                    }
                    _ => unreachable!("a comparison or a blend"),
                }
            }
            let mut tail = Vec::new();
            for i in chunks * per..n {
                let x = self.lane_at(&a, vt, i);
                let y = self.lane_at(&b, vt, i);
                match (compare, &m) {
                    (Some(op), _) => {
                        let c = self.binary(op, t, x, y)?;
                        let dst = self.addr_of(d)?;
                        self.store_lane(c, dst, i as i32);
                    }
                    (None, Some(Lanes::Mem(m))) => {
                        let c = self.load_lane(types::I8, *m, i as i32);
                        tail.push((i, self.b.ins().select(c, x, y)));
                    }
                    _ => unreachable!("a comparison or a blend"),
                }
            }
            if m.is_some() {
                let dst = self.lanes_out(d)?;
                for (j, v) in out.into_iter().enumerate() {
                    self.put_chunk(&dst, j, v);
                }
                for (i, v) in tail {
                    self.put_lane(&dst, vt, i, v);
                }
            }
            return Ok(true);
        }
        if op == SimdOp::Splat {
            let x = self.value(&args[0])?;
            let v = self.b.ins().splat(vt, x);
            let dst = self.lanes_out(d)?;
            for j in 0..chunks {
                self.put_chunk(&dst, j, v);
            }
            for i in chunks * per..n {
                self.put_lane(&dst, vt, i, x);
            }
            return Ok(true);
        }
        if let Some(op) = reduce {
            if !n.is_multiple_of(per) {
                return Ok(false);
            }
            let a = self.lanes_in(&args[0])?;
            let mut vs: Vec<ir::Value> = (0..chunks).map(|j| self.chunk(&a, vt, j)).collect();
            // While the chunks pair off, the tree's step pairs whole chunks: lane `i` with lane
            // `i + N/2` is chunk `j`'s with chunk `j + chunks/2`'s (`simd.reduce.1`).
            while vs.len() > 1 && vs.len().is_multiple_of(2) {
                let h = vs.len() / 2;
                let mut next = Vec::with_capacity(h);
                for j in 0..h {
                    let (x, y) = (vs[j], vs[j + h]);
                    next.push(match (op, float) {
                        (BinOp::Add, true) => self.b.ins().fadd(x, y),
                        (BinOp::Mul, true) => self.b.ins().fmul(x, y),
                        (BinOp::Mul, false) => self.vector_mul(t, vt, x, y, false, range)?,
                        _ => self.vector_int(BinOp::Add, t, vt, x, y, false, range)?,
                    });
                }
                vs = next;
            }
            // The rest of the tree, lane by lane.
            let mut xs = Vec::new();
            for v in vs {
                for l in 0..per {
                    xs.push(self.b.ins().extractlane(v, l as u8));
                }
            }
            while xs.len() > 1 {
                let h = xs.len() / 2;
                let mut next = Vec::with_capacity(h + 1);
                for i in 0..h {
                    next.push(self.lane_op(op, t, xs[i], xs[i + h], false, range)?);
                }
                if xs.len() % 2 == 1 {
                    next.push(xs[xs.len() - 1]);
                }
                xs = next;
            }
            self.write(d, Val::Scalar(xs[0]))?;
            return Ok(true);
        }
        let a = self.lanes_in(&args[0])?;
        let b = match binary {
            Some(_) => Some(self.lanes_in(&args[1])?),
            None => None,
        };
        let mut out = Vec::with_capacity(chunks);
        for j in 0..chunks {
            let x = self.chunk(&a, vt, j);
            let v = match (binary, &b) {
                (Some((op, wrapping)), Some(b)) => {
                    let y = self.chunk(b, vt, j);
                    match (op, float) {
                        (BinOp::Add, true) => self.b.ins().fadd(x, y),
                        (BinOp::Sub, true) => self.b.ins().fsub(x, y),
                        (BinOp::Mul, true) => self.b.ins().fmul(x, y),
                        (BinOp::Div, true) => self.b.ins().fdiv(x, y),
                        (BinOp::Mul, _) => self.vector_mul(t, vt, x, y, wrapping, range)?,
                        (op, _) => self.vector_int(op, t, vt, x, y, wrapping, range)?,
                    }
                }
                _ => match op {
                    SimdOp::Neg => self.b.ins().fneg(x),
                    SimdOp::Abs => self.b.ins().fabs(x),
                    SimdOp::Floor => self.b.ins().floor(x),
                    SimdOp::Ceil => self.b.ins().ceil(x),
                    SimdOp::Trunc => self.b.ins().trunc(x),
                    _ => self.b.ins().sqrt(x),
                },
            };
            out.push(v);
        }
        // The lanes past the last whole chunk, one by one.
        let mut tail = Vec::new();
        for i in chunks * per..n {
            let x = self.lane_at(&a, vt, i);
            let v = match (binary, &b) {
                (Some((op, wrapping)), Some(b)) => {
                    let y = self.lane_at(b, vt, i);
                    self.lane_op(op, t, x, y, wrapping, range)?
                }
                _ => match op {
                    SimdOp::Neg => self.b.ins().fneg(x),
                    SimdOp::Abs => self.b.ins().fabs(x),
                    SimdOp::Floor => self.b.ins().floor(x),
                    SimdOp::Ceil => self.b.ins().ceil(x),
                    SimdOp::Trunc => self.b.ins().trunc(x),
                    _ => self.b.ins().sqrt(x),
                },
            };
            tail.push((i, v));
        }
        let dst = self.lanes_out(d)?;
        for (j, v) in out.into_iter().enumerate() {
            self.put_chunk(&dst, j, v);
        }
        for (i, v) in tail {
            self.put_lane(&dst, vt, i, v);
        }
        Ok(true)
    }
}
