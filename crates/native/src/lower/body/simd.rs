//! `Simd<T, N>` and `Mask<N>` (`simd.*`) in 128-bit vectors: which locals are kept in vector
//! variables, and the operations done with vector instructions. The rest are lowered lane by
//! lane ([`moddil_lower::Lanes`]).

use moddil_cast::Fit;
use moddil_mir::CompileError;
use std::collections::HashMap;

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{self, InstBuilder, types};
use moddil_lower::{Emit, Lanes, PlaceRef, Places, Val, lane_type};
use moddil_mir::{Operand, SimdOp};
use moddil_sema::{LangType, Ty};
use moddil_syntax::TextRange;

use super::{Loc, Lower};
use crate::backend::Target;
use crate::lower::abi::clif_type;
use crate::lower::clif;

mod vector;

impl<M: Target> Lower<'_, '_, '_, M> {
    /// For a `Simd` whose lanes fill 128-bit vectors exactly: the vector type, and how many.
    fn vector_shape(&self, ty: &Ty) -> Option<(ir::Type, usize)> {
        let Ty::Adt(a, _, args) = ty else {
            return None;
        };
        if self.c.items.lang(LangType::Simd) != Some(*a) {
            return None;
        }
        let (t, n) = lane_type(args).ok()?;
        let vt = vector::vector_of(clif_type(&t, self.ptr()).ok()??)?;
        let per = vt.lane_count() as usize;
        (n > 0 && n % per == 0).then_some((vt, n / per))
    }

    /// The `Mask` locals kept as vectors: those whose lanes have one width, as the body says
    /// ([`moddil_mir::Mono::mask_lanes`]), that are not arguments and whose lanes fill whole
    /// vectors of that width. Each, as the vector type it is kept in, and how many
    /// (`simd.mask.1`).
    fn mask_shapes(&self) -> HashMap<usize, (ir::Type, usize)> {
        let mut out = HashMap::new();
        for (i, bits) in self.c.mono.mask_lanes(self.cx.body, self.c.layouts.word()) {
            let Ty::Adt(_, _, targs) = &self.cx.body.locals[i].ty else {
                continue;
            };
            if i <= self.cx.body.arg_count {
                continue;
            }
            let lane = match bits {
                8 => types::I8,
                16 => types::I16,
                32 => types::I32,
                64 => types::I64,
                _ => continue,
            };
            let (Some(vt), Ok((_, n))) = (vector::vector_of(lane), lane_type(targs)) else {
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
    /// the result, and that are only ever used whole, as the body says ([`Body::used_whole`]):
    /// never borrowed, projected into, dropped, or assigned but by a copy or a call. Each,
    /// with its vectors' type, how many, and whether it is a `Mask`.
    pub(super) fn vector_locals(&self) -> HashMap<usize, (ir::Type, usize, bool)> {
        let whole = self.cx.body.used_whole();
        let kept = |i: usize| whole[i] && !(self.cx.closure && i == 1);
        let mut out = HashMap::new();
        for i in 1..self.cx.body.locals.len() {
            if kept(i)
                && let Some((vt, chunks)) = self.vector_shape(&self.cx.body.locals[i].ty)
            {
                out.insert(i, (vt, chunks, false));
            }
        }
        for (i, (vt, chunks)) in self.mask_shapes() {
            if kept(i) {
                out.insert(i, (vt, chunks, true));
            }
        }
        out
    }

    fn load_lane(&mut self, ty: ir::Type, base: ir::Value, at: i32) -> ir::Value {
        let flags = ir::MemFlagsData::trusted();
        self.b.ins().load(ty, flags, base, at)
    }

    fn store_lane(&mut self, v: ir::Value, base: ir::Value, at: i32) {
        let flags = ir::MemFlagsData::trusted();
        self.b.ins().store(flags, v, base, at);
    }

    /// A `Mask`'s `!`, `and`, `or`, `any`, `all` or `count`, on its lanes' bytes (each 0 or 1)
    /// eight at a time.
    fn mask_words(
        &mut self,
        op: SimdOp,
        n: usize,
        args: &[Operand],
        d: &PlaceRef<Self>,
    ) -> Result<(), CompileError> {
        let mut words = Vec::new();
        let mut at = 0;
        while n - at >= 8 {
            words.push((at.fit::<i32>(), types::I64));
            at += 8;
        }
        for (w, t) in [(4, types::I32), (2, types::I16), (1, types::I8)] {
            if n - at >= w {
                words.push((at.fit::<i32>(), t));
                at += w;
            }
        }
        // A word whose every byte is 1.
        let ones = |t: ir::Type| (0x0101_0101_0101_0101u64 >> (64 - t.bits())).cast_signed();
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

    /// `op` with vector instructions, or a mask's on eight lanes' bytes at a time: whether it is
    /// one of those done so. The others are done lane by lane ([`moddil_lower::Lanes`]).
    pub(super) fn with_vectors(
        &mut self,
        op: SimdOp,
        t: &Ty,
        n: usize,
        args: &[Operand],
        d: &PlaceRef<Self>,
        range: TextRange,
    ) -> Result<bool, CompileError> {
        if matches!(
            op,
            SimdOp::MaskNot
                | SimdOp::MaskAnd
                | SimdOp::MaskOr
                | SimdOp::MaskAny
                | SimdOp::MaskAll
                | SimdOp::MaskCount
        ) {
            if n == 0 {
                return Ok(false);
            }
            if !self.mask_vectors(op, args, d)? {
                self.mask_words(op, n, args, d)?;
            }
            return Ok(true);
        }
        let lt = clif(self.scalar(t)?);
        self.simd_vector(op, vector::SimdOf { t, lt, n }, args, d, range)
    }

    /// Local `i`'s vector variables stored as the `Simd` (or `Mask`) they are at `at`.
    pub(super) fn vecs_to(&mut self, i: usize, at: ir::Value) {
        let Loc::Vecs { vars, mask, .. } = &self.locs[i] else {
            unreachable!("a local in vector variables")
        };
        let (vars, mask) = (vars.clone(), *mask);
        for (j, v) in vars.into_iter().enumerate() {
            let x = self.b.use_var(v);
            if mask {
                let per = self.type_of(x).lane_count();
                self.store_mask(x, at, (j.fit::<u32>() * per).fit::<i32>());
                continue;
            }
            let flags = ir::MemFlagsData::new().with_notrap();
            self.b.ins().store(flags, x, at, (j * 16).fit::<i32>());
        }
    }

    /// Local `i`'s vector variables loaded from the `Simd` (or `Mask`) at `src`.
    pub(super) fn vecs_from(&mut self, i: usize, src: ir::Value) {
        let Loc::Vecs { vars, mask, .. } = &self.locs[i] else {
            unreachable!("a local in vector variables")
        };
        let (vars, mask) = (vars.clone(), *mask);
        for (j, v) in vars.into_iter().enumerate() {
            let cur = self.b.use_var(v);
            let t = self.b.func.dfg.value_type(cur);
            if mask {
                let x = self.vector_mask(t, src, (j.fit::<u32>() * t.lane_count()).fit::<i32>());
                self.b.def_var(v, x);
                continue;
            }
            let x = self.b.ins().load(
                t,
                ir::MemFlagsData::new().with_notrap(),
                src,
                (j * 16).fit::<i32>(),
            );
            self.b.def_var(v, x);
        }
    }
}
