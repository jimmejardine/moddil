//! Text in a kernel (`gpu.text.1`): a `&str` is its bytes, memory a kernel reads as it reads a
//! `Vec<u8>`'s, the parameters' (a buffer of the host's) or a literal's (constants of the
//! kernel's WGSL). A kernel only reads it: its length, its bytes, whether two are equal and
//! which comes first, and parts of it, each checked as on the CPU. Comparing and the check of
//! a part are `core::gpu`'s functions for them, ordinary Moddil, as an `int`'s operations are.

use moddil_mir::CompileError;
use moddil_mir::{BinOp, Operand, StrOp, TrapClass};
use moddil_sema::{Def, Item, Num, Ty};
use moddil_syntax::TextRange;
use naga::{BinaryOperator, Expression, Handle, Literal, ScalarKind, Statement as S};

use super::convert::Converted;
use super::{Cap, FnLowering};
use crate::types::{SLICE_DATA, SLICE_LEN, SLICE_START};

impl FnLowering<'_, '_, '_> {
    /// The built-in function `op` of text, called with `args` (their values `vals`), giving a
    /// value of type `to`: its value, or `None` for one a kernel does not have.
    pub(super) fn text(
        &mut self,
        op: StrOp,
        args: &[Operand],
        vals: &[Handle<Expression>],
        to: &Ty,
    ) -> Result<Option<Handle<Expression>>, CompileError> {
        let arg = |k: usize| vals.get(k).copied().ok_or("text");
        Ok(Some(match op {
            StrOp::Len => {
                let n = self.w.member(arg(0)?, SLICE_LEN);
                self.wide_of_i32(n)?
            }
            // Its bytes are what it is.
            StrOp::AsBytes => arg(0)?,
            // Bytes as text: of memory, as text is.
            StrOp::View => {
                if self.arg_caps(args).first() != Some(&Some(Cap::Memory)) {
                    return Err(CompileError::unsupported(
                        "text made of an array's bytes, in a kernel",
                    ));
                }
                let (bytes, len) = (arg(0)?, self.w.wide_i32(arg(1)?));
                self.part(bytes, None, len)
            }
            StrOp::ByteAt => {
                let (text, i) = (arg(0)?, arg(1)?);
                let n = self.w.member(text, SLICE_LEN);
                let n = self.w.bits_as(n, ScalarKind::Uint);
                let (lo, hi) = (self.w.member(i, 0), self.w.member(i, 1));
                let zero = self.w.lit(Literal::U32(0));
                let small = self.w.bin(BinaryOperator::Equal, hi, zero);
                let below = self.w.bin(BinaryOperator::Less, lo, n);
                let ok = self.w.bin(BinaryOperator::LogicalAnd, small, below);
                self.check(ok, TrapClass::IndexOutOfBounds);
                let buffer = self.w.member(text, SLICE_DATA);
                let start = self.w.member(text, SLICE_START);
                let index = self.w.bits_as(lo, ScalarKind::Sint);
                let at = self.w.bin(BinaryOperator::Add, start, index);
                let function = self.l.memory_reader(&Ty::Num(Num::U8))?;
                let read = self.w.add(Expression::CallResult(function));
                self.w.push(S::Call {
                    function,
                    arguments: vec![buffer, at],
                    result: Some(read),
                });
                read
            }
            // A part of it: in range, in order and on character boundaries, or a trap.
            StrOp::BytesBetween => {
                let (text, a, b) = (arg(0)?, arg(1)?, arg(2)?);
                let caps = [Some(Cap::Memory), None, None];
                let ok = self.call_text("text_between", vec![text, a, b], &caps)?;
                self.check(ok, TrapClass::IndexOutOfBounds);
                let (a, b) = (self.w.wide_i32(a), self.w.wide_i32(b));
                let len = self.w.bin(BinaryOperator::Subtract, b, a);
                self.part(text, Some(a), len)
            }
            // The same text, not only the same characters: the same bytes of the same memory.
            StrOp::SameText => {
                let (a, b) = (arg(0)?, arg(1)?);
                let mut same = None;
                for member in [SLICE_DATA, SLICE_START, SLICE_LEN] {
                    let (x, y) = (self.w.member(a, member), self.w.member(b, member));
                    let eq = self.w.bin(BinaryOperator::Equal, x, y);
                    same = Some(match same {
                        Some(so_far) => self.w.bin(BinaryOperator::LogicalAnd, so_far, eq),
                        None => eq,
                    });
                }
                same.expect("three members")
            }
            StrOp::Eq | StrOp::Cmp => {
                let caps = [Some(Cap::Memory), Some(Cap::Memory)];
                let c = self.call_text("text_cmp", vec![arg(0)?, arg(1)?], &caps)?;
                if op == StrOp::Eq {
                    let zero = self.w.lit(Literal::I32(0));
                    self.w.bin(BinaryOperator::Equal, c, zero)
                } else {
                    // `Ordering`'s variants are `Less`, `Equal` and `Greater`, in order.
                    let ty = (self.l.types.ty(to)?).ok_or("an `Ordering` with no value")?;
                    let one = self.w.lit(Literal::I32(1));
                    let tag = self.w.bin(BinaryOperator::Add, c, one);
                    self.w.emit(Expression::Compose {
                        ty,
                        components: vec![tag],
                    })
                }
            }
            // A character at a byte is `char_at`'s; the rest make text, or need Unicode's
            // tables.
            StrOp::CharAtByte
            | StrOp::FloatBits
            | StrOp::HalfBits
            | StrOp::LowerText
            | StrOp::QuotedText
            | StrOp::Trim
            | StrOp::UpperText => return Ok(None),
        }))
    }

    /// The character that starts at byte `vals[1]` of text `vals[0]`: whether one does, and
    /// it (`core::gpu::text_char`, ordinary Moddil).
    pub(super) fn char_at(
        &mut self,
        vals: &[Handle<Expression>],
    ) -> Result<Converted, CompileError> {
        let (Some(text), Some(at)) = (vals.first(), vals.get(1)) else {
            return Err(CompileError::unsupported("text and a byte"));
        };
        let caps = [Some(Cap::Memory), None];
        let value = self.call_text("text_char", vec![*text, *at], &caps)?;
        let none = self.w.lit(Literal::U32(u32::MAX));
        let fits = self.w.bin(BinaryOperator::NotEqual, value, none);
        Ok(Converted {
            fits: Some(fits),
            value,
        })
    }

    /// `a op b` on text: `==` and the comparisons, by how the two compare.
    pub(super) fn text_binary(
        &mut self,
        op: BinOp,
        a: Handle<Expression>,
        b: Handle<Expression>,
    ) -> Result<Handle<Expression>, CompileError> {
        let op = match op {
            BinOp::Eq => BinaryOperator::Equal,
            BinOp::Ne => BinaryOperator::NotEqual,
            BinOp::Lt => BinaryOperator::Less,
            BinOp::Le => BinaryOperator::LessEqual,
            BinOp::Gt => BinaryOperator::Greater,
            BinOp::Ge => BinaryOperator::GreaterEqual,
            other => {
                return Err(CompileError::unsupported(format!(
                    "`{other:?}` on text in a kernel"
                )));
            }
        };
        let caps = [Some(Cap::Memory), Some(Cap::Memory)];
        let c = self.call_text("text_cmp", vec![a, b], &caps)?;
        let zero = self.w.lit(Literal::I32(0));
        Ok(self.w.bin(op, c, zero))
    }

    /// The part of the memory `of` that starts `from` elements into it (at its start, if
    /// `None`) and is `len` long.
    fn part(
        &mut self,
        of: Handle<Expression>,
        from: Option<Handle<Expression>>,
        len: Handle<Expression>,
    ) -> Handle<Expression> {
        let buffer = self.w.member(of, SLICE_DATA);
        let start = self.w.member(of, SLICE_START);
        let start = match from {
            Some(from) => self.w.bin(BinaryOperator::Add, start, from),
            None => start,
        };
        let ty = self.l.types.memory();
        self.w.emit(Expression::Compose {
            ty,
            components: vec![buffer, start, len],
        })
    }

    /// A check a built-in function makes: unless `ok`, a trap of kind `class` where the call
    /// is.
    fn check(&mut self, ok: Handle<Expression>, class: TrapClass) {
        let range = self.l.at.map_or_else(TextRange::default, |(_, r)| r);
        let fails = self.w.emit(Expression::Unary {
            op: naga::UnaryOperator::LogicalNot,
            expr: ok,
        });
        self.when(fails, |f| {
            f.trap_here(class, range, None);
            f.return_value();
        });
    }

    /// A call of `core::gpu`'s `name` with `args`, slices of `caps`: an operation on text.
    fn call_text(
        &mut self,
        name: &str,
        args: Vec<Handle<Expression>>,
        caps: &[Option<Cap>],
    ) -> Result<Handle<Expression>, CompileError> {
        let Some(Def::Fn(id)) = self.l.items.core_item("gpu", name) else {
            return Err(CompileError::unsupported(format!(
                "`core::gpu::{name}`, for text in a kernel"
            )));
        };
        let h = self.function(Item::Fn(id), &[], caps)?;
        Ok(self.call_value(h, args))
    }
}
