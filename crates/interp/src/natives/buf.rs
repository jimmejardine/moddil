//! The methods of `Buf<T>` (`collections.buf.1`).

use moddil_cast::Fit;
use moddil_mir::{BufOp, TrapClass};

use super::{Natives, pointer};
use crate::stack::Stack;
use crate::value::{Cap, Value};

impl Natives<'_> {
    pub(super) fn buf(
        &self,
        op: BufOp,
        args: &[Value],
        stack: &mut Stack<'_>,
    ) -> Result<Value, TrapClass> {
        let load = |stack: &Stack<'_>, v: &Value| match stack.load(&pointer(v)) {
            Value::Buf(cap, xs) => (cap, xs),
            other => unreachable!("a `Buf`: {other:?}"),
        };
        Ok(match op {
            BufOp::WithCapacity => Value::Buf(
                Cap::new(usize::try_from(args[0].as_int()).unwrap_or(0)),
                Vec::new(),
            ),
            BufOp::FromArray => match args[0].clone() {
                Value::Array(xs) => Value::Buf(Cap::new(xs.len()), xs),
                other => unreachable!("an array: {other:?}"),
            },
            // The buffer, given up, holds its array's elements (`repeat_array`).
            BufOp::IntoArray => match args[0].clone() {
                Value::Buf(_, xs) => Value::Array(xs),
                other => unreachable!("a `Buf`: {other:?}"),
            },
            // Read in place: copying the buffer out would make each `push` cost its length.
            BufOp::Len | BufOp::Capacity => {
                let p = pointer(&args[0]);
                let (n, cap) = match stack.at_ref(&p) {
                    Some(Value::Buf(cap, xs)) => (xs.len(), cap.n),
                    _ if let Some(room) = stack.pinned_room(&p) => room,
                    _ => {
                        let (cap, xs) = load(stack, &args[0]);
                        (xs.len(), cap.n)
                    }
                };
                Value::Int((if op == BufOp::Len { n } else { cap }).fit::<i64>())
            }
            // Drop glue's, which gives a compiled `Buf`'s storage back: the interpreter walks
            // a value to drop it, and frees a `Buf`'s storage there. No mod names it
            // (`names.reserved.2`).
            BufOp::Free => unreachable!("`Buf::__free`, which only drop glue calls"),
            BufOp::AsSlice => Value::Ref(pointer(&args[0]), false),
            BufOp::AsMutSlice => Value::Ref(pointer(&args[0]), true),
            // Its room changes once its allocator is known to have it
            // (`Machine::buf_allocs`): `true` is what the default allocator's gives.
            BufOp::TrySetCapacity => Value::Bool(true),
            BufOp::Unmade => Value::Buf(
                Cap {
                    unmade: true,
                    ..Cap::new(0)
                },
                Vec::new(),
            ),
            BufOp::SetCapacity
            | BufOp::SetLen
            | BufOp::ExtendFromSlice
            | BufOp::ExtendRepeat
            | BufOp::Push
            | BufOp::Pop
            | BufOp::Insert
            | BufOp::Remove
            | BufOp::Swap => {
                // Changed in place where the buffer lives on the stack or the heap; copied out
                // and back where it is in C's memory.
                let p = pointer(&args[0]);
                // The slice's elements, read before the buffer is borrowed to change.
                let items = match op {
                    BufOp::ExtendFromSlice => match stack.deref(&args[1]) {
                        Value::Array(ys) | Value::Buf(_, ys) => ys,
                        other => unreachable!("a slice: {other:?}"),
                    },
                    _ => Vec::new(),
                };
                if let Some(Value::Buf(cap, xs)) = stack.at_mut(&p) {
                    return self.change(op, args, items, cap, xs);
                }
                // A `Buf` kept as its bytes (C was given a pointer into it) takes a push or a
                // pop there; the rest is read out and written back.
                let there = match op {
                    BufOp::Push => stack.pinned_change(&p, |b, cmem, items| {
                        b.push(cmem, items, &args[1]).then_some(Value::Unit)
                    }),
                    BufOp::Pop => stack
                        .pinned_change(&p, |b, cmem, items| b.pop(cmem, items))
                        .map(|v| self.option(v)),
                    _ => None,
                };
                if let Some(out) = there {
                    return Ok(out);
                }
                let (mut cap, mut xs) = load(stack, &args[0]);
                let out = self.change(op, args, items, &mut cap, &mut xs)?;
                stack.store(&p, Value::Buf(cap, xs));
                out
            }
        })
    }

    /// Buffer operation `op`, one that changes it, on `cap` and `xs`, with the call's `args`
    /// (and, for `extend_from_slice`, the slice's `items`).
    fn change(
        &self,
        op: BufOp,
        args: &[Value],
        items: Vec<Value>,
        cap: &mut Cap,
        xs: &mut Vec<Value>,
    ) -> Result<Value, TrapClass> {
        let at = |i: &Value, len: usize| usize::try_from(i.as_int()).ok().filter(|&i| i < len);
        Ok(match op {
            BufOp::SetCapacity => {
                cap.n = usize::try_from(args[1].as_int()).unwrap_or(0).max(xs.len());
                Value::Unit
            }
            // Places that hold nothing yet, or places given up.
            BufOp::SetLen => {
                let n = usize::try_from(args[1].as_int()).unwrap_or(0);
                debug_assert!(n <= cap.n, "a length the buffer has room for");
                xs.resize(n, Value::Empty);
                Value::Unit
            }
            BufOp::Push | BufOp::Insert if xs.len() >= cap.n => {
                return Err(TrapClass::CapacityExceeded);
            }
            BufOp::Push => {
                xs.push(args[1].clone());
                Value::Unit
            }
            BufOp::ExtendFromSlice => {
                if items.len() > cap.n - xs.len() {
                    return Err(TrapClass::CapacityExceeded);
                }
                xs.extend(items);
                Value::Unit
            }
            BufOp::ExtendRepeat => {
                let n = usize::try_from(args[2].as_int()).unwrap_or(0);
                // Here an element takes room whatever its type's size.
                if n > cap.n - xs.len() || xs.try_reserve(n).is_err() {
                    return Err(TrapClass::CapacityExceeded);
                }
                xs.resize(xs.len() + n, args[1].clone());
                Value::Unit
            }
            BufOp::Pop => self.option(xs.pop()),
            BufOp::Insert => {
                let i = at(&args[1], xs.len() + 1).ok_or(TrapClass::IndexOutOfBounds)?;
                xs.insert(i, args[2].clone());
                Value::Unit
            }
            BufOp::Remove => {
                let i = at(&args[1], xs.len()).ok_or(TrapClass::IndexOutOfBounds)?;
                xs.remove(i)
            }
            BufOp::Swap => {
                let i = at(&args[1], xs.len()).ok_or(TrapClass::IndexOutOfBounds)?;
                let j = at(&args[2], xs.len()).ok_or(TrapClass::IndexOutOfBounds)?;
                xs.swap(i, j);
                Value::Unit
            }
            BufOp::WithCapacity
            | BufOp::FromArray
            | BufOp::IntoArray
            | BufOp::Len
            | BufOp::Capacity
            | BufOp::Free
            | BufOp::AsSlice
            | BufOp::AsMutSlice
            | BufOp::TrySetCapacity
            | BufOp::Unmade => unreachable!("`Buf::{}` changes no buffer", op.name()),
        })
    }
}
