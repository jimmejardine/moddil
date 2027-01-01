//! The sized numbers: `i8` to `i32` are held in an `i32` and `u8` to `u32` in a `u32`, their
//! overflow checked as on the CPU (`num.ops.1`).

use moddil_cast::Low;
use moddil_mir::BinOp;
use moddil_sema::Num;
use naga::{BinaryOperator, Expression, Handle, Literal, ScalarKind};

use super::FnLowering;

impl FnLowering<'_, '_, '_> {
    /// Whether `a op b` overflows sized integer type `n` (held in 32 bits): the operation's
    /// 32-bit result checked against the type's range.
    pub(super) fn small_overflows(
        &mut self,
        op: BinOp,
        n: Num,
        a: Handle<Expression>,
        b: Handle<Expression>,
    ) -> Handle<Expression> {
        match op {
            BinOp::Add | BinOp::Sub | BinOp::Mul => self.arithmetic_overflows(op, n, a, b),
            BinOp::Div if n.is_signed() => {
                let (minus, least) = (self.small(n, -1), self.small(n, n.int_range().0));
                let al = self.w.bin(BinaryOperator::Equal, a, least);
                let bm = self.w.bin(BinaryOperator::Equal, b, minus);
                self.w.bin(BinaryOperator::LogicalAnd, al, bm)
            }
            BinOp::Shl | BinOp::Shr => self.shift_overflows(op, n, a, b),
            _ => self.w.lit(Literal::Bool(false)),
        }
    }

    /// `v` as a literal of sized integer type `n`.
    fn small(&mut self, n: Num, v: i128) -> Handle<Expression> {
        self.w.lit(if n.is_signed() {
            Literal::I32(v.low::<i32>())
        } else {
            Literal::U32(v.low::<u32>())
        })
    }

    /// Whether `r` is out of sized integer type `n`'s range (never, for 32 bits).
    fn out_of_range(&mut self, n: Num, r: Handle<Expression>) -> Handle<Expression> {
        if n.bits() >= 32 {
            return self.w.lit(Literal::Bool(false));
        }
        let (lo, hi) = n.int_range();
        let (min, max) = (self.small(n, lo), self.small(n, hi));
        let below = self.w.bin(BinaryOperator::Less, r, min);
        let above = self.w.bin(BinaryOperator::Greater, r, max);
        self.w.bin(BinaryOperator::LogicalOr, below, above)
    }

    /// Whether `a op b` (`+`, `-` or `*`) overflows `n`: a type narrower than 32 bits by its
    /// result's range, a 32-bit one by its operands and result.
    fn arithmetic_overflows(
        &mut self,
        op: BinOp,
        n: Num,
        a: Handle<Expression>,
        b: Handle<Expression>,
    ) -> Handle<Expression> {
        let signed = n.is_signed();
        let nop = match op {
            BinOp::Add => BinaryOperator::Add,
            BinOp::Sub => BinaryOperator::Subtract,
            _ => BinaryOperator::Multiply,
        };
        let r = self.w.bin(nop, a, b);
        if n.bits() < 32 {
            return self.out_of_range(n, r);
        }
        match (op, signed) {
            (BinOp::Add, true) => {
                let x = self.w.bin(BinaryOperator::ExclusiveOr, a, r);
                let y = self.w.bin(BinaryOperator::ExclusiveOr, b, r);
                let both = self.w.bin(BinaryOperator::And, x, y);
                let zero = self.small(n, 0);
                self.w.bin(BinaryOperator::Less, both, zero)
            }
            (BinOp::Sub, true) => {
                let x = self.w.bin(BinaryOperator::ExclusiveOr, a, b);
                let y = self.w.bin(BinaryOperator::ExclusiveOr, a, r);
                let both = self.w.bin(BinaryOperator::And, x, y);
                let zero = self.small(n, 0);
                self.w.bin(BinaryOperator::Less, both, zero)
            }
            (BinOp::Add, false) => self.w.bin(BinaryOperator::Less, r, a),
            (BinOp::Sub, false) => self.w.bin(BinaryOperator::Less, a, b),
            _ => {
                // `a * b` overflowed if dividing by `a` does not give `b` back (and
                // `-1 * MIN`).
                let zero = self.small(n, 0);
                let nonzero = self.w.bin(BinaryOperator::NotEqual, a, zero);
                let back = self.w.bin(BinaryOperator::Divide, r, a);
                let differs = self.w.bin(BinaryOperator::NotEqual, back, b);
                let wrong = if signed {
                    let minus = self.small(n, -1);
                    let least = self.small(n, n.int_range().0);
                    let am = self.w.bin(BinaryOperator::Equal, a, minus);
                    let bl = self.w.bin(BinaryOperator::Equal, b, least);
                    let edge = self.w.bin(BinaryOperator::LogicalAnd, am, bl);
                    self.w.bin(BinaryOperator::LogicalOr, differs, edge)
                } else {
                    differs
                };
                self.w.bin(BinaryOperator::LogicalAnd, nonzero, wrong)
            }
        }
    }

    /// Whether `a op b` (`<<` or `>>`) overflows `n`. The amount is the type's: negative or
    /// the width or more is out of range.
    fn shift_overflows(
        &mut self,
        op: BinOp,
        n: Num,
        a: Handle<Expression>,
        b: Handle<Expression>,
    ) -> Handle<Expression> {
        let amount = self.w.bits_as(b, ScalarKind::Uint);
        let width = self.w.lit(Literal::U32(n.bits()));
        let too_far = self.w.bin(BinaryOperator::GreaterEqual, amount, width);
        if op == BinOp::Shr {
            return too_far;
        }
        // `<<` also loses no bit: shifting back gives `a`, and the result is in range.
        let r = self.w.bin(BinaryOperator::ShiftLeft, a, amount);
        let back = self.w.bin(BinaryOperator::ShiftRight, r, amount);
        let lost = self.w.bin(BinaryOperator::NotEqual, back, a);
        let range = self.out_of_range(n, r);
        let bad = self.w.bin(BinaryOperator::LogicalOr, lost, range);
        self.w.bin(BinaryOperator::LogicalOr, too_far, bad)
    }
}
