//! Calls: of a function of the program, lowered for its type arguments and its slice arguments'
//! capacities, or of what the GPU has itself (a slice's length, the tile's pixels, WGSL's
//! number functions).

use moddil_mir::{Builtin, ConvertOp, FloatOp, Intrinsic, Operand, Place, SliceOp, TileOp};
use moddil_sema::{Callee, Item, Ty};
use naga::{Expression, Function, Handle, MathFunction, Statement as S};

use super::FnLowering;
use crate::types::SLICE_LEN;

impl FnLowering<'_, '_, '_> {
    /// Calls `callee` with `args`, its result into `dest`.
    pub(super) fn call(
        &mut self,
        callee: &Callee,
        args: &[Operand],
        dest: &Place,
    ) -> Result<(), String> {
        let (f, targs) = self.callee(callee)?;
        let items = self.l.items;
        let dest = self.place(dest)?.map(|(p, _)| p);
        let mut vals = Vec::new();
        for a in args {
            if let Some(v) = self.operand(a)? {
                vals.push(v);
            }
        }
        let result = if let Some(which) = moddil_mir::intrinsic(items, f) {
            // What the GPU has itself of the prelude's built-in functions.
            let done = match which {
                Intrinsic::Slice(SliceOp::Len) => {
                    let n = self.w.member(*vals.first().ok_or("a slice")?, SLICE_LEN);
                    Some(self.wide_of_i32(n)?)
                }
                Intrinsic::Float(_, op) => math_function(op).map(|fun| {
                    self.w.emit(Expression::Math {
                        fun,
                        arg: vals[0],
                        arg1: vals.get(1).copied(),
                        arg2: vals.get(2).copied(),
                        arg3: None,
                    })
                }),
                Intrinsic::Convert(ConvertOp::Truncate | ConvertOp::Wrap | ConvertOp::Saturate) => {
                    Some(self.number_to(args, &vals, &targs)?)
                }
                // A kernel has no `Option`, no text, no memory of its own and no runtime.
                Intrinsic::Convert(ConvertOp::CheckedTo)
                | Intrinsic::Slice(SliceOp::SplitAtMutUnchecked)
                | Intrinsic::Runtime(_)
                | Intrinsic::Ffi(_)
                | Intrinsic::Ptr(_)
                | Intrinsic::Mem(_)
                | Intrinsic::Buf(_)
                | Intrinsic::Str(_)
                | Intrinsic::Char(_)
                | Intrinsic::Int(_)
                | Intrinsic::Text(..)
                | Intrinsic::Packed(_)
                | Intrinsic::Simd(_)
                | Intrinsic::Log(_)
                | Intrinsic::DropHandle(_) => None,
            };
            let Some(v) = done else {
                return Err(format!(
                    "the built-in function `{}` in a kernel",
                    which.name()
                ));
            };
            Some(v)
        } else {
            match moddil_mir::builtin(items, f) {
                Some(Builtin::Tile(TileOp::Set)) => {
                    let pixel = self.pixel_ty(&args[0])?;
                    return self.set_pixel(&vals, &pixel);
                }
                Some(Builtin::Tile(TileOp::Each)) => {
                    return self.each(&args[0], &args[1], &vals);
                }
                Some(Builtin::NumberTo) => Some(self.number_to(args, &vals, &targs)?),
                // The module's own code, as any function's.
                Some(Builtin::Atomic(_)) | None => {
                    let sig = &items.fns[f as usize];
                    if !sig.has_body {
                        return Err(format!("the built-in function `{}` in a kernel", sig.name));
                    }
                    self.call_instance(f, &targs, args, vals)?
                }
            }
        };
        if let (Some(p), Some(v)) = (dest, result) {
            self.w.store(p, v);
        }
        Ok(())
    }

    /// The function a call of `callee` runs, with its type arguments.
    fn callee(&self, callee: &Callee) -> Result<(u32, Vec<Ty>), String> {
        let targs: Vec<Ty> = callee.args().iter().map(|t| self.concrete(t)).collect();
        match callee {
            Callee::Fn { func, .. } => Ok((*func, targs)),
            Callee::Trait { func, .. } => {
                let self_ty = &targs[0];
                self.l
                    .items
                    .impl_call(*func, self_ty, &targs)
                    .ok_or_else(|| format!("a trait call on `{self_ty}` in a kernel"))
            }
        }
    }

    /// The number `args[0]` (its value `vals[0]`) converted to the call's last type argument.
    fn number_to(
        &mut self,
        args: &[Operand],
        vals: &[Handle<Expression>],
        targs: &[Ty],
    ) -> Result<Handle<Expression>, String> {
        let to = targs.last().ok_or("a conversion's type")?;
        let from = self.operand_ty(&args[0]);
        self.convert(vals[0], &from, to)
    }

    /// Calls function `f` of the program, with type arguments `targs`, lowered for the
    /// capacities of the slices among `args` (their values `vals`): its value, if it gives one.
    fn call_instance(
        &mut self,
        f: u32,
        targs: &[Ty],
        args: &[Operand],
        vals: Vec<Handle<Expression>>,
    ) -> Result<Option<Handle<Expression>>, String> {
        let arg_caps: Vec<Option<u32>> = args
            .iter()
            .map(|a| match a {
                Operand::Copy(p) | Operand::Move(p)
                    if self.l.types.slice_elem(&self.operand_ty(a)).is_some() =>
                {
                    self.cap_of(p)
                }
                _ => None,
            })
            .collect();
        let h = self.l.function(Item::Fn(f), targs, &arg_caps)?;
        let valued = self.l.module.functions[h].result.is_some();
        Ok(self.call_function(h, vals, valued))
    }

    /// Calls `function` with `arguments`: its value, if it gives one (`valued`). This function
    /// stops too if the callee trapped.
    fn call_function(
        &mut self,
        function: Handle<Function>,
        arguments: Vec<Handle<Expression>>,
        valued: bool,
    ) -> Option<Handle<Expression>> {
        let result = valued.then(|| self.w.add(Expression::CallResult(function)));
        self.w.push(S::Call {
            function,
            arguments,
            result,
        });
        self.after_call();
        result
    }

    /// As [`Self::call_function`], of a function that gives a value.
    pub(super) fn call_value(
        &mut self,
        function: Handle<Function>,
        arguments: Vec<Handle<Expression>>,
    ) -> Handle<Expression> {
        self.call_function(function, arguments, true)
            .expect("a result")
    }
}

/// WGSL's built-in for float function `op`, if it has one.
fn math_function(op: FloatOp) -> Option<MathFunction> {
    Some(match op {
        FloatOp::Sin => MathFunction::Sin,
        FloatOp::Cos => MathFunction::Cos,
        FloatOp::Tan => MathFunction::Tan,
        FloatOp::Asin => MathFunction::Asin,
        FloatOp::Acos => MathFunction::Acos,
        FloatOp::Atan => MathFunction::Atan,
        FloatOp::Atan2 => MathFunction::Atan2,
        FloatOp::Sqrt => MathFunction::Sqrt,
        FloatOp::Powf => MathFunction::Pow,
        FloatOp::Ln => MathFunction::Log,
        FloatOp::Log2 => MathFunction::Log2,
        FloatOp::Exp => MathFunction::Exp,
        FloatOp::Abs => MathFunction::Abs,
        FloatOp::Floor => MathFunction::Floor,
        FloatOp::Ceil => MathFunction::Ceil,
        FloatOp::Max => MathFunction::Max,
        FloatOp::Min => MathFunction::Min,
        FloatOp::ToBits
        | FloatOp::FromBits
        | FloatOp::Nearest
        | FloatOp::IsFinite
        | FloatOp::IsNan
        | FloatOp::Log10
        | FloatOp::Trunc => return None,
    })
}
