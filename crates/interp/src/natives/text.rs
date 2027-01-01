//! The built-in methods of the text types (`char`, `str`, `String`), and what `Display`
//! writes for a number, a `bool` or a `char`.

use moddil_cast::{Fit, Low};
use moddil_mir::{CharOp, StrOp, TextOp};
use moddil_sema::Num;

use super::Natives;
use crate::stack::Stack;
use crate::value::Value;

/// An argument as a value: a borrow is read, a `&str` is its text.
fn arg(args: &[Value], stack: &Stack<'_>, i: usize) -> Value {
    stack.deref(&args[i])
}

fn text(args: &[Value], stack: &Stack<'_>, i: usize) -> String {
    match arg(args, stack, i) {
        Value::Str(s) => s.to_string(),
        other => unreachable!("text: {other:?}"),
    }
}

fn ch(args: &[Value], stack: &Stack<'_>, i: usize) -> char {
    match arg(args, stack, i) {
        Value::Char(c) => c,
        other => unreachable!("a `char`: {other:?}"),
    }
}

fn str_of(s: String) -> Value {
    Value::Str(s.into())
}

impl Natives<'_> {
    /// The text of a number, a `bool` or a `char`.
    pub(super) fn display(&self, op: TextOp, args: &[Value], stack: &mut Stack<'_>) -> Value {
        let arg = |stack: &Stack<'_>, i: usize| arg(args, stack, i);
        match op {
            // What `Display` writes (`text.display.1`).
            TextOp::Text => str_of(match arg(stack, 0) {
                Value::Int(v) => v.to_string(),
                Value::Num(n, bits) => crate::num::text(n, bits),
                Value::Bool(v) => v.to_string(),
                Value::Char(c) => c.to_string(),
                other => unreachable!("`Display` of {other:?}"),
            }),
            TextOp::Quoted => str_of(format!("{:?}", ch(args, stack, 0))),
            // A float with fixed digits (`expr.fmt.spec.3`).
            TextOp::Fixed => match arg(stack, 0) {
                Value::Num(n, bits) => {
                    let digits = usize::try_from(arg(stack, 1).as_int()).unwrap_or(0);
                    str_of(moddil_mir::fixed_text(n, bits, digits))
                }
                other => unreachable!("a float: {other:?}"),
            },
            // A float in exponent form (`expr.fmt.spec.5`).
            TextOp::Exp => match arg(stack, 0) {
                Value::Num(n, bits) => {
                    let upper = matches!(arg(stack, 2), Value::Bool(true));
                    str_of(moddil_mir::exp_text(n, bits, arg(stack, 1).as_int(), upper))
                }
                other => unreachable!("a float: {other:?}"),
            },
        }
    }

    /// A built-in of `char`.
    pub(super) fn char(&self, op: CharOp, args: &[Value], stack: &mut Stack<'_>) -> Value {
        let ch = |stack: &Stack<'_>, i: usize| ch(args, stack, i);
        match op {
            CharOp::Code => Value::Int(i64::from(u32::from(ch(stack, 0)))),
            CharOp::FromCode => {
                let c = u32::try_from(arg(args, stack, 0).as_int())
                    .ok()
                    .and_then(char::from_u32);
                self.option(c.map(Value::Char))
            }
            CharOp::IsAlphabetic => Value::Bool(ch(stack, 0).is_alphabetic()),
            CharOp::IsNumeric => Value::Bool(ch(stack, 0).is_numeric()),
            CharOp::IsWhitespace => Value::Bool(ch(stack, 0).is_whitespace()),
            CharOp::IsUppercase => Value::Bool(ch(stack, 0).is_uppercase()),
            CharOp::IsLowercase => Value::Bool(ch(stack, 0).is_lowercase()),
            CharOp::LenUtf8 => Value::Int(ch(stack, 0).len_utf8().fit::<i64>()),
        }
    }

    /// A built-in of `str`, but `byte_at` and `bytes_between`, which can trap.
    pub(super) fn str(&self, op: StrOp, args: &[Value], stack: &mut Stack<'_>) -> Value {
        let arg = |stack: &Stack<'_>, i: usize| arg(args, stack, i);
        let text = |stack: &Stack<'_>, i: usize| text(args, stack, i);
        match op {
            StrOp::ByteAt | StrOp::BytesBetween => unreachable!("`str::{}`", op.name()),
            StrOp::Len => Value::Int(text(stack, 0).len().fit::<i64>()),
            StrOp::QuotedText => str_of(format!("{:?}", text(stack, 0))),
            // The bits of the float a decimal number is nearest to (`text.fromstr.1`).
            StrOp::FloatBits => {
                let n = match arg(stack, 1) {
                    Value::Bool(true) => Num::F32,
                    _ => Num::F64,
                };
                Value::Num(Num::U64, moddil_mir::float_bits(n, &text(stack, 0)))
            }
            // The bits of the 16-bit float a decimal number is nearest to (`text.fromstr.1`).
            StrOp::HalfBits => {
                let n = match arg(stack, 1) {
                    Value::Bool(true) => Num::Bf16,
                    _ => Num::F16,
                };
                Value::Num(Num::U16, moddil_mir::float_bits(n, &text(stack, 0)))
            }
            StrOp::CharAtByte => {
                let at = arg(stack, 1).as_int();
                let s = text(stack, 0);
                let c = usize::try_from(at)
                    .ok()
                    .and_then(|at| s.get(at..))
                    .and_then(|rest| rest.chars().next());
                self.option(c.map(Value::Char))
            }
            // Its bytes (`text.bytes.1`): a copy on the heap, borrowed, as text holds none.
            StrOp::AsBytes => {
                let bytes = text(stack, 0)
                    .as_bytes()
                    .iter()
                    .map(|b| Value::Num(Num::U8, u128::from(*b)))
                    .collect();
                match stack.alloc(Value::Array(bytes), None) {
                    Value::Ref(p, _) => Value::Ref(p, false),
                    other => unreachable!("a heap pointer: {other:?}"),
                }
            }
            // The first `len` bytes of a byte slice, which are UTF-8, as text.
            StrOp::View => {
                let bytes = match arg(stack, 0) {
                    Value::Array(xs) | Value::Buf(_, xs) => xs,
                    other => unreachable!("bytes: {other:?}"),
                };
                let len = usize::try_from(arg(stack, 1).as_int()).unwrap_or(0);
                let bytes: Vec<u8> = bytes
                    .iter()
                    .take(len)
                    .map(|b| match b {
                        Value::Num(_, b) => (*b).low::<u8>(),
                        other => unreachable!("a byte: {other:?}"),
                    })
                    .collect();
                let text = String::from_utf8(bytes).expect("a `String` holds UTF-8");
                // The same bytes give the same text while they hold it (`text.pos.1`).
                match &args[0] {
                    Value::Ref(at, _) => Value::Str(stack.texts.view(at.clone(), text)),
                    _ => str_of(text),
                }
            }
            // Whether two texts are the same text, not only the same characters (`text.pos.1`).
            StrOp::SameText => match (arg(stack, 0), arg(stack, 1)) {
                (Value::Str(a), Value::Str(b)) => Value::Bool(crate::texts::same(&a, &b)),
                other => unreachable!("texts: {other:?}"),
            },
            StrOp::Trim => str_of(text(stack, 0).trim().to_string()),
            StrOp::UpperText => str_of(text(stack, 0).to_uppercase()),
            StrOp::LowerText => str_of(text(stack, 0).to_lowercase()),
            StrOp::Eq => Value::Bool(text(stack, 0) == text(stack, 1)),
            StrOp::Cmp => self.ordering(text(stack, 0).cmp(&text(stack, 1))),
        }
    }
}
