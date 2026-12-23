//! `Simd<T, N>` and `Mask<N>` (`simd.*`), lowered lane by lane: each lane's scalar operation,
//! with its scalar checks (an integer lane traps as its scalar would), and reductions in the
//! fixed tree order. The value stays in memory, its lanes at `i · size(T)`.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{self, InstBuilder, types};
use moddil_sema::Lang;
use std::collections::{HashMap, HashSet};

use moddil_mir::{
    BinOp, FloatOp, FnKind, Intrinsic, Operand, Place, Rvalue, SimdOp, Statement, Terminator,
    TrapClass,
};
use moddil_rt::RtFn;
use moddil_sema::{Num, Ty};
use moddil_syntax::TextRange;

use super::{Lower, PlaceRef, Val};
use crate::backend::Target;
use crate::lower::abi::{clif_type, is_float, signed};

mod vector;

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

impl<M: Target> Lower<'_, '_, '_, M> {
    /// For a `Simd` whose lanes fill 128-bit vectors exactly: the vector type, and how many.
    fn vector_shape(&self, ty: &Ty) -> Option<(ir::Type, usize)> {
        let Ty::Adt(a, _, args) = ty else {
            return None;
        };
        if self.c.items.lang(Lang::Simd) != Some(*a) {
            return None;
        }
        let (t, n) = lane_type(args).ok()?;
        let vt = vector::vector_of(clif_type(&t, self.ptr()).ok()??)?;
        let per = vt.lane_count() as usize;
        (n > 0 && n % per == 0).then_some((vt, n / per))
    }

    /// A call to one of `Simd`'s or `Mask`'s built-in functions: which, and the lane type
    /// of the `Simd` it works on (`bool` for a `Mask`'s own).
    fn simd_call(&self, callee: &moddil_sema::Callee) -> Option<(SimdOp, Ty)> {
        let moddil_sema::Callee::Fn { func, args } = callee else {
            return None;
        };
        let FnKind::Intrinsic(Intrinsic::Simd(op)) = self.c.mono.kind(*func) else {
            return None;
        };
        let (t, _) = lane_type(args).ok()?;
        Some((op, t))
    }

    /// The `Mask` locals whose lanes have one width: those a comparison of a `Simd` writes,
    /// or a `blend` of one reads, all of `Simd`s whose lanes are as wide. Each, as the vector
    /// of that width's lanes it is kept in, and how many (`simd.mask.1`).
    fn mask_shapes(&self) -> HashMap<usize, (ir::Type, usize)> {
        let mut width: HashMap<usize, Option<ir::Type>> = HashMap::new();
        let see =
            |width: &mut HashMap<usize, Option<ir::Type>>, local: usize, lane: Option<ir::Type>| {
                let w = width.entry(local).or_insert(lane);
                if *w != lane {
                    *w = None;
                }
            };
        // The masks a `Mask`'s `!`, `and` or `or` makes and reads: all of one width.
        let mut joined: Vec<Vec<usize>> = Vec::new();
        let is_mask = |i: usize| matches!(&self.body.locals[i].ty, Ty::Adt(a, ..) if self.c.items.lang(Lang::Mask) == Some(*a));
        for bb in &self.body.blocks {
            // A mask copied whole to another: of one width.
            for st in &bb.statements {
                if let Statement::Assign(to, Rvalue::Use(Operand::Copy(from) | Operand::Move(from))) =
                    st
                    && to.projection.is_empty()
                    && from.projection.is_empty()
                    && is_mask(to.local.index())
                {
                    joined.push(vec![to.local.index(), from.local.index()]);
                }
            }
            let Terminator::Call {
                callee, args, dest, ..
            } = &bb.terminator
            else {
                continue;
            };
            let Some((op, t)) = self.simd_call(callee) else {
                continue;
            };
            let lane = clif_type(&t, self.ptr()).ok().flatten().map(|l| l.as_int());
            match op {
                SimdOp::Eq | SimdOp::Ne | SimdOp::Lt | SimdOp::Le | SimdOp::Gt | SimdOp::Ge
                    if dest.projection.is_empty() =>
                {
                    see(&mut width, dest.local.index(), lane);
                }
                SimdOp::Blend => {
                    if let Some(Operand::Copy(p) | Operand::Move(p)) = args.first()
                        && p.projection.is_empty()
                    {
                        see(&mut width, p.local.index(), lane);
                    }
                }
                SimdOp::MaskNot | SimdOp::MaskAnd | SimdOp::MaskOr
                    if t == Ty::Bool && dest.projection.is_empty() =>
                {
                    let mut group = vec![dest.local.index()];
                    for a in args {
                        if let Operand::Copy(p) | Operand::Move(p) = a
                            && p.projection.is_empty()
                        {
                            group.push(p.local.index());
                        }
                    }
                    joined.push(group);
                }
                _ => {}
            }
        }
        // A width known for one of a group is the others'.
        let mut changed = true;
        while changed {
            changed = false;
            for group in &joined {
                let known: Vec<Option<ir::Type>> =
                    group.iter().filter_map(|l| width.get(l).copied()).collect();
                let Some(&first) = known.first() else {
                    continue;
                };
                let w = if known.iter().all(|k| *k == first) {
                    first
                } else {
                    None
                };
                for l in group {
                    if width.get(l) != Some(&w) {
                        width.insert(*l, w);
                        changed = true;
                    }
                }
            }
        }
        let mut out = HashMap::new();
        for (i, lane) in width {
            let Ty::Adt(a, _, targs) = &self.body.locals[i].ty else {
                continue;
            };
            if self.c.items.lang(Lang::Mask) != Some(*a) || i <= self.body.arg_count {
                continue;
            }
            let (Some(vt), Ok((_, n))) = (lane.and_then(vector::vector_of), lane_type(targs))
            else {
                continue;
            };
            let per = vt.lane_count() as usize;
            if n > 0 && n % per == 0 {
                out.insert(i, (vt, n / per));
            }
        }
        out
    }

    /// The `Simd` and `Mask` locals kept in vector variables: those whose lanes fill whole
    /// vectors (a `Mask`'s as wide as the `Simd`s it is compared from or blends), that are not
    /// the result, and that are only ever used whole: never borrowed, projected into, dropped,
    /// or assigned but by a copy or a call. Each, with its vectors' type, how many, and whether
    /// it is a `Mask`.
    pub(super) fn vector_locals(
        &self,
        borrowed: &HashSet<u32>,
    ) -> HashMap<usize, (ir::Type, usize, bool)> {
        let mut out = HashMap::new();
        for i in 1..self.body.locals.len() {
            if !borrowed.contains(&(i as u32))
                && !(self.closure && i == 1)
                && let Some((vt, chunks)) = self.vector_shape(&self.body.locals[i].ty)
            {
                out.insert(i, (vt, chunks, false));
            }
        }
        for (i, (vt, chunks)) in self.mask_shapes() {
            if !borrowed.contains(&(i as u32)) && !(self.closure && i == 1) {
                out.insert(i, (vt, chunks, true));
            }
        }
        if out.is_empty() {
            return out;
        }
        let mut bad: HashSet<usize> = HashSet::new();
        let part = |p: &Place, bad: &mut HashSet<usize>| {
            if !p.projection.is_empty() {
                bad.insert(p.local.index());
            }
        };
        let operand = |o: &Operand, bad: &mut HashSet<usize>| {
            if let Operand::Copy(p) | Operand::Move(p) = o {
                part(p, bad);
            }
        };
        for bb in &self.body.blocks {
            for st in &bb.statements {
                match st {
                    Statement::Assign(p, r) => {
                        part(p, &mut bad);
                        if !matches!(r, Rvalue::Use(_)) {
                            bad.insert(p.local.index());
                        }
                        r.each_operand(&mut |o| operand(o, &mut bad));
                        match r {
                            Rvalue::Discriminant(q)
                            | Rvalue::ErrorIs(q, _)
                            | Rvalue::Ref(_, q)
                            | Rvalue::InBounds(_, q)
                            | Rvalue::Len(q)
                            | Rvalue::SpanOk(_, _, q) => {
                                bad.insert(q.local.index());
                            }
                            _ => {}
                        }
                    }
                    Statement::Assert { cond, parts, .. } => {
                        operand(cond, &mut bad);
                        for p in parts {
                            part(&p.value, &mut bad);
                        }
                    }
                    Statement::Observe { value, .. } | Statement::Suppressed(value) => {
                        operand(value, &mut bad);
                    }
                    Statement::Read(p) | Statement::AllocTaint { place: p, .. } => {
                        bad.insert(p.local.index());
                    }
                    Statement::StorageDead(_)
                    | Statement::Destructure(_)
                    | Statement::Trace { .. } => {}
                }
            }
            match &bb.terminator {
                Terminator::SwitchBool { cond, .. } => operand(cond, &mut bad),
                Terminator::Fail(o) => operand(o, &mut bad),
                Terminator::Call {
                    args,
                    dest,
                    on_error,
                    ..
                } => {
                    for a in args {
                        operand(a, &mut bad);
                    }
                    part(dest, &mut bad);
                    if let Some((p, _)) = on_error {
                        bad.insert(p.local.index());
                    }
                }
                Terminator::Drop { place, .. } => {
                    bad.insert(place.local.index());
                }
                Terminator::Select { arms, .. } => {
                    for arm in arms {
                        operand(&arm.handle, &mut bad);
                    }
                }
                _ => {}
            }
        }
        out.retain(|i, _| !bad.contains(i));
        out
    }

    /// The address of a `Simd` or `Mask` operand: its value's, or what a borrow of one points
    /// to.
    fn simd_addr(&mut self, o: &Operand) -> Result<ir::Value, String> {
        match self.operand(o)? {
            Val::Mem(a) => Ok(a),
            Val::Scalar(p) => Ok(p),
            Val::Unit => Err("a `Simd` with no lanes".to_string()),
        }
    }

    fn load_lane(&mut self, ty: ir::Type, base: ir::Value, at: i32) -> ir::Value {
        let flags = ir::MemFlagsData::trusted();
        self.b.ins().load(ty, flags, base, at)
    }

    fn store_lane(&mut self, v: ir::Value, base: ir::Value, at: i32) {
        let flags = ir::MemFlagsData::trusted();
        self.b.ins().store(flags, v, base, at);
    }

    /// Lane `x op y` of type `t`, with the scalar's checks unless `wrapping`.
    fn lane_op(
        &mut self,
        op: BinOp,
        t: &Ty,
        x: ir::Value,
        y: ir::Value,
        wrapping: bool,
        range: TextRange,
    ) -> Result<ir::Value, String> {
        if !is_float(t) {
            if matches!(op, BinOp::Div | BinOp::Rem) {
                let ok = self.b.ins().icmp_imm_s(IntCC::NotEqual, y, 0);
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
                let ok = self.b.ins().icmp_imm_s(IntCC::Equal, over, 0);
                self.check(ok, TrapClass::Overflow, range)?;
            }
        }
        self.binary(op, t, x, y)
    }

    /// The scalar float function `op` of a float lane.
    fn float_lane(
        &mut self,
        n: Num,
        op: FloatOp,
        x: ir::Value,
        y: ir::Value,
    ) -> Result<ir::Value, String> {
        let name = op.name();
        let Some(k) = moddil_rt::FLOAT_FNS.iter().position(|f| *f == name) else {
            return Err(format!("the float function `{name}`"));
        };
        let k = self.b.ins().iconst(types::I32, k as i64);
        let rt = if n == Num::F32 {
            RtFn::FloatFnF32
        } else {
            RtFn::FloatFn
        };
        Ok(self.rt_call(rt, &[k, x, y]).expect("a float"))
    }

    /// Lane `x`'s `min` or `max` with `y`: a float's by its scalar function, an integer's by
    /// comparing.
    fn lane_minmax(
        &mut self,
        t: &Ty,
        min: bool,
        x: ir::Value,
        y: ir::Value,
    ) -> Result<ir::Value, String> {
        if let Ty::Num(n) = t
            && n.is_float()
        {
            return self.float_lane(*n, if min { FloatOp::Min } else { FloatOp::Max }, x, y);
        }
        let less = self.binary(BinOp::Lt, t, x, y)?;
        Ok(if min {
            self.b.ins().select(less, x, y)
        } else {
            self.b.ins().select(less, y, x)
        })
    }

    /// A `Mask`'s `!`, `and`, `or`, `any`, `all` or `count`, on its lanes' bytes (each 0 or 1)
    /// eight at a time.
    fn mask_words(
        &mut self,
        op: SimdOp,
        n: usize,
        args: &[Operand],
        d: &PlaceRef,
    ) -> Result<(), String> {
        let mut words = Vec::new();
        let mut at = 0;
        while n - at >= 8 {
            words.push((at as i32, types::I64));
            at += 8;
        }
        for (w, t) in [(4, types::I32), (2, types::I16), (1, types::I8)] {
            if n - at >= w {
                words.push((at as i32, t));
                at += w;
            }
        }
        // A word whose every byte is 1.
        let ones = |t: ir::Type| (0x0101_0101_0101_0101u64 >> (64 - t.bits())) as i64;
        let a = self.simd_addr(&args[0])?;
        let b = match op {
            SimdOp::MaskAnd | SimdOp::MaskOr => Some(self.simd_addr(&args[1])?),
            _ => None,
        };
        let mut acc: Option<ir::Value> = None;
        let mut out = Vec::new();
        for (off, t) in words {
            let x = self.load_lane(t, a, off);
            match op {
                SimdOp::MaskNot => {
                    let k = self.b.ins().iconst(t, ones(t));
                    out.push((off, self.b.ins().bxor(x, k)));
                }
                SimdOp::MaskAnd | SimdOp::MaskOr => {
                    let y = self.load_lane(t, b.expect("two masks"), off);
                    let v = if op == SimdOp::MaskAnd {
                        self.b.ins().band(x, y)
                    } else {
                        self.b.ins().bor(x, y)
                    };
                    out.push((off, v));
                }
                SimdOp::MaskAny => {
                    let x = if t == types::I64 {
                        x
                    } else {
                        self.b.ins().uextend(types::I64, x)
                    };
                    acc = Some(match acc {
                        Some(s) => self.b.ins().bor(s, x),
                        None => x,
                    });
                }
                SimdOp::MaskAll => {
                    let full = self.b.ins().icmp_imm_s(IntCC::Equal, x, ones(t));
                    acc = Some(match acc {
                        Some(s) => self.b.ins().band(s, full),
                        None => full,
                    });
                }
                _ => {
                    let c = self.b.ins().popcnt(x);
                    let c = if t == types::I64 {
                        c
                    } else {
                        self.b.ins().uextend(types::I64, c)
                    };
                    acc = Some(match acc {
                        Some(s) => self.b.ins().iadd(s, c),
                        None => c,
                    });
                }
            }
        }
        match op {
            SimdOp::MaskAny => {
                let s = acc.expect("a lane");
                let v = self.b.ins().icmp_imm_s(IntCC::NotEqual, s, 0);
                self.write(d, Val::Scalar(v))
            }
            SimdOp::MaskAll | SimdOp::MaskCount => self.write(d, Val::Scalar(acc.expect("a lane"))),
            _ => {
                let dst = self.addr_of(d)?;
                for (off, v) in out {
                    self.store_lane(v, dst, off);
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
        let lt = clif_type(&t, self.ptr())?.ok_or("a lane without a value")?;
        let size = lt.bytes() as i32;
        let at = |i: usize| i as i32 * size;
        let lanes = |this: &mut Self, base: ir::Value| -> Vec<ir::Value> {
            (0..n).map(|i| this.load_lane(lt, base, at(i))).collect()
        };
        if matches!(
            op,
            SimdOp::MaskNot
                | SimdOp::MaskAnd
                | SimdOp::MaskOr
                | SimdOp::MaskAny
                | SimdOp::MaskAll
                | SimdOp::MaskCount
        ) {
            if self.mask_vectors(op, args, d)? {
                return Ok(());
            }
            return self.mask_words(op, n, args, d);
        }
        if self.simd_vector(op, &t, lt, n, args, d, range)? {
            return Ok(());
        }
        match op {
            SimdOp::MaskSplat => {
                let x = self.value(&args[0])?;
                let out = self.addr_of(d)?;
                for i in 0..n {
                    self.store_lane(x, out, i as i32);
                }
            }
            SimdOp::Splat => {
                let x = self.value(&args[0])?;
                let out = self.addr_of(d)?;
                for i in 0..n {
                    self.store_lane(x, out, at(i));
                }
            }
            SimdOp::FromSlice | SimdOp::WriteTo => {
                let slice = if op == SimdOp::FromSlice {
                    &args[0]
                } else {
                    &args[1]
                };
                let (p, len) = self.text(slice)?;
                let ok = self
                    .b
                    .ins()
                    .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, len, n as i64);
                self.check(ok, TrapClass::IndexOutOfBounds, range)?;
                let (from, to) = if op == SimdOp::FromSlice {
                    (p, self.addr_of(d)?)
                } else {
                    (self.simd_addr(&args[0])?, p)
                };
                for i in 0..n {
                    let x = self.load_lane(lt, from, at(i));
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
                let xs = lanes(self, a);
                let ys = lanes(self, b);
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
                let dst = self.addr_of(d)?;
                for (i, v) in out.into_iter().enumerate() {
                    self.store_lane(v, dst, at(i));
                }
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
                    out.push(match (&t, op) {
                        (Ty::Num(k), SimdOp::Neg) if k.is_float() => self.b.ins().fneg(x),
                        (Ty::Num(k), _) if k.is_float() => {
                            let of = match op {
                                SimdOp::Abs => FloatOp::Abs,
                                SimdOp::Sqrt => FloatOp::Sqrt,
                                SimdOp::Floor => FloatOp::Floor,
                                SimdOp::Ceil => FloatOp::Ceil,
                                _ => FloatOp::Trunc,
                            };
                            self.float_lane(*k, of, x, x)?
                        }
                        (_, SimdOp::Neg | SimdOp::Abs) => {
                            let neg = self.b.ins().ineg(x);
                            if signed(&t) {
                                let min = self.min(&t)?;
                                let ok = self.b.ins().icmp(IntCC::NotEqual, x, min);
                                if op == SimdOp::Neg {
                                    self.check(ok, TrapClass::Overflow, range)?;
                                    neg
                                } else {
                                    let below =
                                        self.b.ins().icmp_imm_s(IntCC::SignedLessThan, x, 0);
                                    let need = self.b.ins().band(below, below);
                                    let fine = self.b.ins().bor_not(ok, need);
                                    self.check(fine, TrapClass::Overflow, range)?;
                                    self.b.ins().select(below, neg, x)
                                }
                            } else if op == SimdOp::Neg {
                                // An unsigned lane's negation overflows unless it is zero.
                                let ok = self.b.ins().icmp_imm_s(IntCC::Equal, x, 0);
                                self.check(ok, TrapClass::Overflow, range)?;
                                x
                            } else {
                                x
                            }
                        }
                        _ => x,
                    });
                }
                let dst = self.addr_of(d)?;
                for (i, v) in out.into_iter().enumerate() {
                    self.store_lane(v, dst, at(i));
                }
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
                let xs = lanes(self, a);
                let ys = lanes(self, b);
                let dst = self.addr_of(d)?;
                for (i, (x, y)) in xs.into_iter().zip(ys).enumerate() {
                    let c = self.binary(op, &t, x, y)?;
                    self.store_lane(c, dst, i as i32);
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
                            SimdOp::AndLanes => self.b.ins().band(x, y),
                            SimdOp::OrLanes => self.b.ins().bor(x, y),
                            _ => self.b.ins().bxor(x, y),
                        });
                    }
                    if xs.len() % 2 == 1 {
                        next.push(xs[xs.len() - 1]);
                    }
                    xs = next;
                }
                self.write(d, Val::Scalar(xs[0]))?;
            }
            SimdOp::Reverse => {
                let a = self.simd_addr(&args[0])?;
                let xs = lanes(self, a);
                let dst = self.addr_of(d)?;
                for (i, x) in xs.into_iter().rev().enumerate() {
                    self.store_lane(x, dst, at(i));
                }
            }
            SimdOp::RotateLeft | SimdOp::RotateRight => {
                let a = self.simd_addr(&args[0])?;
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
                let dst = self.addr_of(d)?;
                for i in 0..n {
                    let j = self.b.ins().iadd_imm_s(r, i as i64);
                    let j = self.b.ins().urem(j, len);
                    let off = self.b.ins().imul_imm_s(j, i64::from(size));
                    let off = self.word_of(off);
                    let p = self.b.ins().iadd(a, off);
                    let x = self.load_lane(lt, p, 0);
                    self.store_lane(x, dst, at(i));
                }
            }
            SimdOp::Interleave | SimdOp::Deinterleave => {
                let (a, b) = (self.simd_addr(&args[0])?, self.simd_addr(&args[1])?);
                let xs = lanes(self, a);
                let ys = lanes(self, b);
                let all: Vec<ir::Value> = if op == SimdOp::Interleave {
                    xs.into_iter().zip(ys).flat_map(|(x, y)| [x, y]).collect()
                } else {
                    let both: Vec<ir::Value> = xs.into_iter().chain(ys).collect();
                    let evens = both.iter().step_by(2).copied();
                    let odds = both.iter().skip(1).step_by(2).copied();
                    evens.chain(odds).collect()
                };
                // A pair of two `Simd`s of one type: the second after the first.
                let dst = self.addr_of(d)?;
                for (i, x) in all.into_iter().enumerate() {
                    self.store_lane(x, dst, at(i));
                }
            }
            SimdOp::Blend => {
                let m = self.simd_addr(&args[0])?;
                let (a, b) = (self.simd_addr(&args[1])?, self.simd_addr(&args[2])?);
                let xs = lanes(self, a);
                let ys = lanes(self, b);
                let dst = self.addr_of(d)?;
                for (i, (x, y)) in xs.into_iter().zip(ys).enumerate() {
                    let c = self.load_lane(types::I8, m, i as i32);
                    let v = self.b.ins().select(c, x, y);
                    self.store_lane(v, dst, at(i));
                }
            }
            // A `Mask`'s, on its lanes' bytes.
            SimdOp::MaskNot
            | SimdOp::MaskAnd
            | SimdOp::MaskOr
            | SimdOp::MaskAny
            | SimdOp::MaskAll
            | SimdOp::MaskCount => return self.mask_words(op, n, args, d),
        }
        Ok(())
    }
}
