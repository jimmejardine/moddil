//! The `core` mod's raw pointer functions (`core.ptr.2`), and those of its `ffi` module that
//! read C's memory (`ffi.core.2`), as the MIR interpreter runs them.
//!
//! A pointer is a Moddil place ([`Value::Ref`]), a handle back to one, or C's address
//! ([`Value::Foreign`]). A borrow of C's memory (`slice`, `slice_mut`) is a place there, read
//! and written where it is; C's text is a copy, and so is what the addresses `ptr_of` and
//! `text_ptr` give of Moddil's values hold, kept for the run, which C reads.

#![allow(unsafe_code)]

use moddil_cast::{Fit, Low};
use moddil_mir::{FfiOp, PtrOp, TrapClass};
use moddil_sema::{LangType, Num, Ty};

use super::{Natives, pointer};
use crate::cmem::size_align;
use crate::stack::Stack;
use crate::value::Value;

impl Natives<'_> {
    /// The bytes from one value of type `t` to the next, in C's memory.
    fn stride(&self, t: &Ty) -> Result<u64, TrapClass> {
        size_align(self.items, t)
            .map(|(s, a)| (s.div_ceil(a) * a) as u64)
            .map_err(|_| TrapClass::Unimplemented)
    }

    /// Runs `core::ptr`'s function `op`, but `drop_in_place`, which the machine runs.
    pub(super) fn ptr(
        &self,
        op: PtrOp,
        args: &[Value],
        type_args: &[Ty],
        stack: &mut Stack<'_>,
    ) -> Result<Value, TrapClass> {
        let elem = || type_args.first().cloned().unwrap_or(Ty::Unit);
        let stride = |t: &Ty| self.stride(t);
        match op {
            PtrOp::DropInPlace => unreachable!("the machine runs `drop_in_place`"),
            // The same pointer, to change through (`core.ptr.1`).
            PtrOp::CastMut => Ok(match &args[0] {
                Value::Ref(p, _) => Value::Ref(p.clone(), true),
                other => unreachable!("a pointer: {other:?}"),
            }),
            // The value moved out, the place left empty (`core.ptr.1`).
            PtrOp::Read => {
                let p = pointer(&args[0]);
                let v = stack.load(&p);
                stack.store(&p, Value::Empty);
                Ok(v)
            }
            // The value moved in, what the place held not dropped (`core.ptr.1`).
            PtrOp::Write => {
                stack.store(&pointer(&args[0]), args[1].clone());
                Ok(Value::Unit)
            }
            PtrOp::Null | PtrOp::NullMut => Ok(Value::Foreign(0)),
            PtrOp::IsNull => Ok(Value::Bool(matches!(args[0], Value::Foreign(0)))),
            PtrOp::AddrEq => Ok(Value::Bool(match (&args[0], &args[1]) {
                (Value::Ref(a, _), Value::Ref(b, _)) => a == b,
                (a, b) => a == b,
            })),
            PtrOp::Cast | PtrOp::CastMutTo => Ok(args[0].clone()),
            PtrOp::Add | PtrOp::AddMut => {
                let n = args[1].as_int();
                match &args[0] {
                    Value::Foreign(a) => stride(&elem())
                        .map(|s| Value::Foreign(a.wrapping_add(n.cast_unsigned().wrapping_mul(s)))),
                    // Along C's memory, from the place there (`ffi.native.2`).
                    Value::Ref(p, _) if p.frame == crate::cmem::CMEM => {
                        let (a, _) = stack.cmem().at(p);
                        stride(&elem()).map(|s| {
                            Value::Foreign(a.wrapping_add(n.cast_unsigned().wrapping_mul(s)))
                        })
                    }
                    // Along the array the place is in.
                    Value::Ref(p, m) => match p.path.split_last() {
                        Some((&last, rest)) => {
                            let at = i64::from(last) + n;
                            let mut q = p.clone();
                            q.path = rest.into();
                            q.path.push(at.low::<u32>());
                            if at < 0 {
                                Err(TrapClass::IndexOutOfBounds)
                            } else {
                                Ok(Value::Ref(q, *m))
                            }
                        }
                        None if n == 0 => Ok(args[0].clone()),
                        None => Err(TrapClass::IndexOutOfBounds),
                    },
                    _ => Err(TrapClass::Unimplemented),
                }
            }
        }
    }

    /// Runs `core::ffi`'s function `op`.
    pub(super) fn ffi(
        &self,
        op: FfiOp,
        args: &[Value],
        type_args: &[Ty],
        stack: &mut Stack<'_>,
    ) -> Result<Value, TrapClass> {
        let elem = || type_args.first().cloned().unwrap_or(Ty::Unit);
        let stride = |t: &Ty| self.stride(t);
        match op {
            // A box's value, kept on the heap behind a raw pointer, and taken back
            // (`ffi.core.1`).
            FfiOp::IntoRaw => Ok(match &args[0] {
                Value::Adt { adt, fields, .. } if *adt == self.prelude_adt(LangType::Box) => {
                    match &fields[..] {
                        [Value::Buf(cap, xs)] if xs.len() == 1 => {
                            stack.alloc_from(xs[0].clone(), cap.owner.clone(), cap.home.take())
                        }
                        other => unreachable!("a box's buffer: {other:?}"),
                    }
                }
                other => unreachable!("a box: {other:?}"),
            }),
            FfiOp::FromRaw => {
                let (v, owner, home) = stack.free(&pointer(&args[0]));
                let mut cap = crate::value::Cap {
                    owner,
                    ..crate::value::Cap::new(1)
                };
                // Bytes C was given a pointer to stay the box's value's.
                if let Some(home) = home {
                    cap.home = crate::value::Home::new(home.boxed(cap.clone()));
                }
                Ok(Value::Adt {
                    adt: self.prelude_adt(LangType::Box),
                    variant: 0,
                    fields: vec![Value::Buf(cap, vec![v])],
                })
            }
            // Its memory freed, the value there dropped or moved out already: the machine
            // gives an installed allocator's back to it.
            FfiOp::FreeRaw => {
                stack.free(&pointer(&args[0]));
                Ok(Value::Unit)
            }
            FfiOp::CLen => match &args[0] {
                // SAFETY: as the function's caller promises, a NUL-terminated string.
                Value::Foreign(a) => Ok(Value::Int(
                    (unsafe { strlen(*a as *const u8) }).fit::<i64>(),
                )),
                Value::Ref(p, _) => {
                    // A Moddil array of bytes, from the place on.
                    let (start, parent) = match p.path.split_last() {
                        Some((&last, rest)) => {
                            let mut q = p.clone();
                            q.path = rest.into();
                            (last as usize, q)
                        }
                        None => (0, p.clone()),
                    };
                    match stack.load(&parent) {
                        Value::Array(xs) | Value::Buf(_, xs) => Ok(Value::Int(
                            xs.iter()
                                .skip(start)
                                .take_while(|x| !matches!(x, Value::Num(_, 0)))
                                .count()
                                .fit::<i64>(),
                        )),
                        _ => Err(TrapClass::Unimplemented),
                    }
                }
                _ => Err(TrapClass::Unimplemented),
            },
            FfiOp::Slice | FfiOp::SliceMut | FfiOp::Text => {
                let n = args[1].as_int();
                let t = if op == FfiOp::Text {
                    Ty::Num(Num::U8)
                } else {
                    elem()
                };
                match &args[0] {
                    // C's own values, read and written where they are (`ffi.native.2`).
                    Value::Foreign(a) if op != FfiOp::Text => {
                        let whole = Ty::array(t, Ty::Len(n.max(0)));
                        let place = stack.cmem().place(*a, whole);
                        Ok(Value::Ref(place, op == FfiOp::SliceMut))
                    }
                    // A copy of C's bytes, as text.
                    Value::Foreign(a) => {
                        let s = stride(&t)?;
                        let mut xs = Vec::with_capacity(n.max(0).fit::<usize>());
                        for k in 0..n.max(0).cast_unsigned() {
                            // SAFETY: as the function's caller promises, `n` values at `a`.
                            match unsafe { stack.cmem().load(self.items, a + k * s, &t) } {
                                Ok(v) => xs.push(v),
                                Err(_) => return Err(TrapClass::Unimplemented),
                            }
                        }
                        if op == FfiOp::Text {
                            let bytes: Vec<u8> = xs
                                .iter()
                                .map(|v| match v {
                                    Value::Num(_, b) => (*b).low::<u8>(),
                                    _ => 0,
                                })
                                .collect();
                            match String::from_utf8(bytes) {
                                Ok(s) => Ok(Value::Str(s.as_str().into())),
                                Err(_) => Err(TrapClass::Unimplemented),
                            }
                        } else {
                            match stack.alloc(Value::Array(xs), None) {
                                Value::Ref(p, _) => Ok(Value::Ref(p, false)),
                                other => unreachable!("a heap pointer: {other:?}"),
                            }
                        }
                    }
                    // Part of a Moddil array.
                    Value::Ref(p, _) if op != FfiOp::Text => match p.path.split_last() {
                        Some((&last, rest)) => {
                            let mut q = p.clone();
                            q.path = rest.into();
                            q.span = Some((last, u32::try_from(n.max(0)).unwrap_or(u32::MAX)));
                            Ok(Value::Ref(q, op == FfiOp::SliceMut))
                        }
                        None => Err(TrapClass::Unimplemented),
                    },
                    _ => Err(TrapClass::Unimplemented),
                }
            }
            // A slice of C's memory is where it is (`ffi.native.2`).
            FfiOp::PtrOf if matches!(&args[0], Value::Ref(p, _) if p.frame == crate::cmem::CMEM) => {
                let Value::Ref(p, _) = &args[0] else {
                    unreachable!("matched above")
                };
                Ok(Value::Foreign(stack.cmem().at(p).0))
            }
            FfiOp::PtrOf | FfiOp::TextPtr => {
                // An array's or a `Buf`'s values are kept as their bytes from now on
                // (`ffi.native.1`).
                if op == FfiOp::PtrOf
                    && let Value::Ref(p, _) = &args[0]
                    && let Some(addr) = stack.pin_slice(p, &elem())
                {
                    return Ok(Value::Foreign(addr));
                }
                // Otherwise a copy in C's memory, kept for the run, which C reads.
                let (t, values) = match stack.deref(&args[0]) {
                    Value::Str(s) => (
                        Ty::Num(Num::U8),
                        s.as_bytes()
                            .iter()
                            .map(|b| Value::Num(Num::U8, u128::from(*b)))
                            .collect::<Vec<_>>(),
                    ),
                    Value::Array(xs) | Value::Buf(_, xs) => (elem(), xs),
                    _ => return Err(TrapClass::Unimplemented),
                };
                let s = stride(&t)?.fit::<usize>();
                let mut bytes = vec![0u8; (s * values.len()).max(8)];
                for (k, v) in values.iter().enumerate() {
                    if stack
                        .cmem()
                        .write(self.items, &mut bytes, k * s, &t, v)
                        .is_err()
                    {
                        return Err(TrapClass::Unimplemented);
                    }
                }
                Ok(Value::Foreign(stack.cmem().keep(&bytes)))
            }
        }
    }
}

/// The bytes before the NUL at `p`.
///
/// # Safety
///
/// `p` is a NUL-terminated string.
unsafe fn strlen(p: *const u8) -> usize {
    let mut n = 0;
    // SAFETY: as the caller promises, every byte up to the NUL is there.
    while unsafe { *p.add(n) } != 0 {
        n += 1;
    }
    n
}
