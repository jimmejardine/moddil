//! The methods of `Buf<T>` (`collections.buf.1`).

use moddil_mir::TrapClass;

use super::{Natives, pointer};
use crate::stack::Stack;
use crate::value::{Cap, Value};

impl Natives<'_> {
    pub(super) fn buf(
        &self,
        name: &str,
        args: &[Value],
        stack: &mut Stack<'_>,
    ) -> Result<Value, TrapClass> {
        let load = |stack: &Stack<'_>, v: &Value| match stack.load(&pointer(v)) {
            Value::Buf(cap, xs) => (cap, xs),
            other => unreachable!("a `Buf`: {other:?}"),
        };
        Ok(match name {
            "with_capacity" => Value::Buf(
                Cap::new(usize::try_from(args[0].as_int()).unwrap_or(0)),
                Vec::new(),
            ),
            "from_array" => match args[0].clone() {
                Value::Array(xs) => Value::Buf(Cap::new(xs.len()), xs),
                other => unreachable!("an array: {other:?}"),
            },
            // The buffer, given up, holds its array's elements (`repeat_array`).
            "into_array" => match args[0].clone() {
                Value::Buf(_, xs) => Value::Array(xs),
                other => unreachable!("a `Buf`: {other:?}"),
            },
            // Read in place: copying the buffer out would make each `push` cost its length.
            "len" | "capacity" => {
                let p = pointer(&args[0]);
                let (n, cap) = match stack.at_ref(&p) {
                    Some(Value::Buf(cap, xs)) => (xs.len(), cap.n),
                    _ => {
                        let (cap, xs) = load(stack, &args[0]);
                        (xs.len(), cap.n)
                    }
                };
                Value::Int(if name == "len" { n } else { cap } as i64)
            }
            "as_slice" => Value::Ref(pointer(&args[0]), false),
            "as_mut_slice" => Value::Ref(pointer(&args[0]), true),
            _ => {
                // Changed in place where the buffer lives on the stack or the heap; copied out
                // and back where it is in C's memory.
                let p = pointer(&args[0]);
                if let Some(Value::Buf(cap, xs)) = stack.at_mut(&p) {
                    return self.change(name, args, cap, xs);
                }
                let (mut cap, mut xs) = load(stack, &args[0]);
                let out = self.change(name, args, &mut cap, &mut xs)?;
                stack.store(&p, Value::Buf(cap, xs));
                out
            }
        })
    }

    /// Buffer operation `name` on `cap` and `xs`, with the call's `args`.
    fn change(
        &self,
        name: &str,
        args: &[Value],
        cap: &mut Cap,
        xs: &mut Vec<Value>,
    ) -> Result<Value, TrapClass> {
        let at = |i: &Value, len: usize| usize::try_from(i.as_int()).ok().filter(|&i| i < len);
        Ok(match name {
            "set_capacity" => {
                cap.n = usize::try_from(args[1].as_int()).unwrap_or(0).max(xs.len());
                Value::Unit
            }
            "push" | "insert" if xs.len() >= cap.n => {
                return Err(TrapClass::CapacityExceeded);
            }
            "push" => {
                xs.push(args[1].clone());
                Value::Unit
            }
            "pop" => self.option(xs.pop()),
            "insert" => {
                let i = at(&args[1], xs.len() + 1).ok_or(TrapClass::IndexOutOfBounds)?;
                xs.insert(i, args[2].clone());
                Value::Unit
            }
            "remove" => {
                let i = at(&args[1], xs.len()).ok_or(TrapClass::IndexOutOfBounds)?;
                xs.remove(i)
            }
            "swap" => {
                let i = at(&args[1], xs.len()).ok_or(TrapClass::IndexOutOfBounds)?;
                let j = at(&args[2], xs.len()).ok_or(TrapClass::IndexOutOfBounds)?;
                xs.swap(i, j);
                Value::Unit
            }
            other => unreachable!("no built-in `{other}` for `Buf`"),
        })
    }
}
