//! Slices' capacities. Every array in a kernel is the kernel's own or part of its parameters,
//! so a slice is held with the array it is part of: the array's length, the slice's capacity,
//! is found from where the slice is made, and from the arguments a function is lowered for.

use moddil_mir::{Operand, Place, Projection, Rvalue, Statement};
use moddil_sema::Ty;

use super::FnLowering;

impl FnLowering<'_, '_, '_> {
    /// Each local's array capacity, from the arguments' (`arg_caps`, by argument) and from
    /// where each slice is made.
    pub(super) fn find_caps(&self, arg_caps: &[Option<u32>]) -> Vec<Option<u32>> {
        let n = self.body.locals.len();
        let mut caps = vec![None; n];
        for (k, c) in arg_caps.iter().enumerate() {
            if k + 1 < n {
                caps[k + 1] = *c;
            }
        }
        loop {
            let mut changed = false;
            for block in &self.body.blocks {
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
                            self.place_cap(p, &caps)
                        }
                        _ => None,
                    };
                    if from.is_some() {
                        caps[dest.local.index()] = from;
                        changed = true;
                    }
                }
            }
            if !changed {
                return caps;
            }
        }
    }

    /// The capacity of the array the place `p` is or is part of, if it is an array or slice.
    pub(super) fn cap_of(&self, p: &Place) -> Option<u32> {
        self.place_cap(p, &self.caps)
    }

    /// As [`Self::cap_of`], given the capacities `caps` of the locals found so far: the place's
    /// local's, or the length of the last array the place goes into, by a field or an index.
    fn place_cap(&self, p: &Place, caps: &[Option<u32>]) -> Option<u32> {
        let types = &self.l.types;
        let inner = p
            .projection
            .iter()
            .rposition(|proj| matches!(proj, Projection::Field(_) | Projection::Index(_)));
        match inner {
            Some(k) => array_len(&types.plain(&self.prefix_ty(p, k + 1))),
            None => {
                let i = p.local.index();
                caps[i].or_else(|| array_len(&types.plain(&self.local_ty(i))))
            }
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
