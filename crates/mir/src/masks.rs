//! How wide a `Mask` local's lanes are (`simd.mask.1`). A `Mask<N>` says how many lanes it has
//! and not how wide: it is as wide as the `Simd`s it is compared from or blends. A back end
//! that keeps a mask in a vector register asks, and one that keeps it as bytes need not.

use std::collections::HashMap;

use moddil_layout::{Scalar, scalar_of};
use moddil_sema::{Callee, LangType, Ty};

use crate::instance::{FnKind, Mono};
use crate::intrinsic::{Intrinsic, SimdOp};
use crate::{Body, Operand, Rvalue, Statement, Terminator};

impl Mono<'_> {
    /// The `Mask` locals of `body` whose lanes have one width, with that width in bits, on a
    /// target whose pointers are `word`s: those a comparison of `Simd`s writes whole, those a
    /// `blend` reads, and those copied from or combined with them (`!`, `and`, `or`), where
    /// all of it agrees. A mask written from `Simd`s of two widths, or from none, is not
    /// among them; a float's lanes are as wide as an integer's of its size.
    pub fn mask_lanes(&self, body: &Body, word: Scalar) -> HashMap<usize, u32> {
        let items = self.items();
        let mask = items.lang(LangType::Mask);
        let is_mask = |i: usize| matches!(&body.locals[i].ty, Ty::Adt(a, ..) if mask == Some(*a));
        let mut width: HashMap<usize, Option<u32>> = HashMap::new();
        let see = |width: &mut HashMap<usize, Option<u32>>, local: usize, lane: Option<u32>| {
            let w = width.entry(local).or_insert(lane);
            if *w != lane {
                *w = None;
            }
        };
        // The masks a copy, or a `Mask`'s `!`, `and` or `or`, makes and reads: of one width.
        let mut joined: Vec<Vec<usize>> = Vec::new();
        for bb in &body.blocks {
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
                callee: Callee::Fn { func, args: targs },
                args,
                dest,
                ..
            } = &bb.terminator
            else {
                continue;
            };
            let FnKind::Intrinsic(Intrinsic::Simd(op)) = self.kind(*func) else {
                continue;
            };
            // The lanes of the `Simd` it works on: `bool` for a `Mask`'s own.
            let of = targs
                .iter()
                .find(|t| !matches!(t, Ty::Len(_)))
                .cloned()
                .unwrap_or(Ty::Bool);
            let lane = scalar_of(&of, word).ok().flatten().map(Scalar::bits);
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
                    if of == Ty::Bool && dest.projection.is_empty() =>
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
                let known: Vec<Option<u32>> =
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
        width
            .into_iter()
            .filter(|(i, _)| is_mask(*i))
            .filter_map(|(i, bits)| Some((i, bits?)))
            .collect()
    }
}
