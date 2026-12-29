//! What each slice is a slice of. A kernel has two kinds of memory: its arrays, its own or part
//! of its parameters, and the CPU's memory its parameters' `Vec`s hold (`gpu.memory.1`). A slice
//! of an array is held with the array (the array's length is the slice's capacity); a slice of
//! the CPU's memory is which buffer it is in. Which a slice is, is found from where it is made:
//! borrowed from an array or another slice, given by a `Buf` or by a function, or read from a
//! value that keeps it, and from the arguments a function is lowered for.

use moddil_mir::{
    Body, BufOp, Call, Intrinsic, Operand, Place, Projection, Rvalue, Statement, StrOp, Terminator,
};
use moddil_sema::Ty;

use super::FnLowering;
use crate::Lowering;

/// What a slice is a slice of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Cap {
    /// An array the kernel has, of so many elements.
    Array(u32),
    /// The CPU's memory: a `Vec`'s, in a buffer of its own.
    Memory,
}

impl FnLowering<'_, '_, '_> {
    /// What each local that is (or borrows) an array or slice is a slice of, from the
    /// arguments' (`arg_caps`, by argument) and from where each slice is made.
    pub(super) fn find_caps(&mut self, arg_caps: &[Option<Cap>]) -> Vec<Option<Cap>> {
        find(self.l, self.body, arg_caps)
    }

    /// What the place `p` is a slice of, if it is an array or slice.
    pub(super) fn cap_of(&self, p: &Place) -> Option<Cap> {
        place_cap(self.l, self.body, p, &self.caps)
    }

    /// What each of `args` that is a slice is a slice of.
    pub(super) fn arg_caps(&self, args: &[Operand]) -> Vec<Option<Cap>> {
        arg_caps_of(self.l, self.body, args, &self.caps)
    }
}

/// As [`FnLowering::find_caps`], of `body`.
fn find(l: &mut Lowering<'_>, body: &Body, arg_caps: &[Option<Cap>]) -> Vec<Option<Cap>> {
    let n = body.locals.len();
    let mut caps = vec![None; n];
    for (k, c) in arg_caps.iter().enumerate() {
        if k + 1 < n {
            caps[k + 1] = *c;
        }
    }
    loop {
        let mut changed = false;
        for block in &body.blocks {
            for s in &block.statements {
                let Statement::Assign(dest, rv) = s else {
                    continue;
                };
                if !dest.projection.is_empty() || caps[dest.local.index()].is_some() {
                    continue;
                }
                let from = match rv {
                    Rvalue::Use(Operand::Copy(p) | Operand::Move(p))
                    | Rvalue::Ref(_, p)
                    | Rvalue::Unsize(Operand::Copy(p) | Operand::Move(p), _) => {
                        place_cap(l, body, p, &caps)
                    }
                    _ => None,
                };
                if from.is_some() {
                    caps[dest.local.index()] = from;
                    changed = true;
                }
            }
            // A slice a call gives.
            let Terminator::Call {
                callee, args, dest, ..
            } = &block.terminator
            else {
                continue;
            };
            let i = dest.local.index();
            let slice = l.types.slice_elem(&body.locals[i].ty).is_some();
            if !slice || !dest.projection.is_empty() || caps[i].is_some() {
                continue;
            }
            let from = match &*l.mono.call(callee, &[]) {
                // A `Vec`'s elements, and text's bytes, are memory of the CPU's.
                Call::Intrinsic(
                    Intrinsic::Buf(BufOp::AsSlice) | Intrinsic::Str(StrOp::AsBytes),
                    _,
                ) => Some(Cap::Memory),
                Call::Direct(instance, None) => {
                    let given = arg_caps_of(l, body, args, &caps);
                    result_cap(l, instance, &given)
                }
                _ => None,
            };
            if from.is_some() {
                caps[i] = from;
                changed = true;
            }
        }
        if !changed {
            return caps;
        }
    }
}

/// What the slice `instance` gives is a slice of, called with slices of `arg_caps`: its
/// result's, in its own body.
fn result_cap(
    l: &mut Lowering<'_>,
    instance: &moddil_mir::Instance,
    arg_caps: &[Option<Cap>],
) -> Option<Cap> {
    let key = (
        instance.item,
        instance.targs.clone(),
        arg_caps.to_vec(),
        None,
    );
    if let Some(known) = l.results.get(&key) {
        return *known;
    }
    // Until it is known: a function that calls itself learns nothing from that call.
    l.results.insert(key.clone(), None);
    let body = l.mono.code(&instance.clone().into())?;
    let cap = find(l, &body, arg_caps)[0];
    l.results.insert(key, cap);
    cap
}

/// As [`FnLowering::arg_caps`], given what the locals found so far are slices of.
fn arg_caps_of(
    l: &Lowering<'_>,
    body: &Body,
    args: &[Operand],
    caps: &[Option<Cap>],
) -> Vec<Option<Cap>> {
    args.iter()
        .map(|a| match a {
            Operand::Copy(p) | Operand::Move(p) => {
                let t = l.mono.concrete(&body.place_ty(l.items, p), &[]);
                l.types
                    .slice_elem(&t)
                    .and_then(|_| place_cap(l, body, p, caps))
            }
            Operand::Const(_) => None,
        })
        .collect()
}

/// As [`FnLowering::cap_of`], given what the locals found so far are slices of: the place's
/// local's, or, of a place that goes into a value by a field or an index, the length of the
/// array it is, and for a slice the CPU's memory (a slice kept in a value is of nothing else).
fn place_cap(l: &Lowering<'_>, body: &Body, p: &Place, caps: &[Option<Cap>]) -> Option<Cap> {
    let inner = p
        .projection
        .iter()
        .rposition(|proj| matches!(proj, Projection::Field(_) | Projection::Index(_)));
    match inner {
        Some(k) => {
            let t = l.mono.concrete(&body.prefix_ty(l.items, p, k + 1), &[]);
            match l.types.plain(&t) {
                Ty::Slice(_) => Some(Cap::Memory),
                t => array_len(&t).map(Cap::Array),
            }
        }
        None => {
            let i = p.local.index();
            caps[i].or_else(|| array_len(&l.types.plain(&body.locals[i].ty)).map(Cap::Array))
        }
    }
}

/// The length of array type `t`, if it is one of a known length.
pub(super) fn array_len(t: &Ty) -> Option<u32> {
    match t {
        Ty::Array(_, n) => match **n {
            Ty::Len(n) => u32::try_from(n).ok(),
            _ => None,
        },
        _ => None,
    }
}
