//! `int` in a kernel (`gpu.int.1`): 64 bits, as on the CPU. WGSL has no 64-bit integers, so it
//! is `core::gpu::WideInt`, its two words, and each operation on it a call of that module's
//! function for it.

use moddil_cast::Low;
use moddil_mir::BinOp;
use moddil_mir::CompileError;
use moddil_sema::{Def, Item};
use naga::{Expression, Handle, Literal, UnaryOperator};

use super::FnLowering;

impl FnLowering<'_, '_, '_> {
    /// The `int` `i`, as its two words.
    pub(super) fn const_wide(&mut self, i: i64) -> Result<Handle<Expression>, CompileError> {
        let ty = self.l.types.wide()?;
        let lo = self.w.lit(Literal::U32(i.low::<u32>()));
        let hi = self.w.lit(Literal::U32((i >> 32).low::<u32>()));
        Ok(self.w.wide(ty, lo, hi))
    }

    /// The `i32` `x` as an `int`.
    pub(super) fn wide_of_i32(
        &mut self,
        x: Handle<Expression>,
    ) -> Result<Handle<Expression>, CompileError> {
        let ty = self.l.types.wide()?;
        Ok(self.w.wide_of_i32(ty, x))
    }

    /// The `u32` `x` as an `int`.
    pub(super) fn wide_of_u32(
        &mut self,
        x: Handle<Expression>,
    ) -> Result<Handle<Expression>, CompileError> {
        let ty = self.l.types.wide()?;
        let hi = self.w.lit(Literal::U32(0));
        Ok(self.w.wide(ty, x, hi))
    }

    /// A call of `core::gpu`'s `name` with `args`: an operation on `int`s.
    pub(super) fn call_wide(
        &mut self,
        name: &str,
        args: Vec<Handle<Expression>>,
    ) -> Result<Handle<Expression>, CompileError> {
        let Some(Def::Fn(id)) = self.l.items.core_item("gpu", name) else {
            return Err(CompileError::unsupported(format!(
                "`core::gpu::{name}`, for `int` in a kernel"
            )));
        };
        let h = self.function(Item::Fn(id), &[], &[])?;
        Ok(self.call_value(h, args))
    }

    /// `a op b` on `int`s.
    pub(super) fn wide_binary(
        &mut self,
        op: BinOp,
        a: Handle<Expression>,
        b: Handle<Expression>,
    ) -> Result<Handle<Expression>, CompileError> {
        // The function, its arguments, and whether the result is its opposite.
        let (name, args, negated) = match op {
            BinOp::Add => ("wide_add", vec![a, b], false),
            BinOp::Sub => ("wide_sub", vec![a, b], false),
            BinOp::Mul => ("wide_mul", vec![a, b], false),
            BinOp::Div => ("wide_div", vec![a, b], false),
            BinOp::Rem => ("wide_rem", vec![a, b], false),
            BinOp::BitAnd => ("wide_and", vec![a, b], false),
            BinOp::BitOr => ("wide_or", vec![a, b], false),
            BinOp::BitXor => ("wide_xor", vec![a, b], false),
            // The amount is its low word.
            BinOp::Shl => ("wide_shl", vec![a, self.w.member(b, 0)], false),
            BinOp::Shr => ("wide_shr", vec![a, self.w.member(b, 0)], false),
            BinOp::Eq => ("wide_eq", vec![a, b], false),
            BinOp::Ne => ("wide_eq", vec![a, b], true),
            BinOp::Lt => ("wide_lt", vec![a, b], false),
            BinOp::Gt => ("wide_lt", vec![b, a], false),
            BinOp::Le => ("wide_lt", vec![b, a], true),
            BinOp::Ge => ("wide_lt", vec![a, b], true),
        };
        let r = self.call_wide(name, args)?;
        Ok(if negated {
            self.w.emit(Expression::Unary {
                op: UnaryOperator::LogicalNot,
                expr: r,
            })
        } else {
            r
        })
    }
}
