//! Calls: of a function of the program, lowered for its type arguments and its slice arguments'
//! capacities, or of what the GPU has itself (a slice's length, the tile's pixels, WGSL's
//! number functions).

use moddil_mir::{
    BufOp, Builtin, Call, CatchOp, ConvertOp, FloatOp, Instance, Intrinsic, Operand, Place,
    RuntimeOp, SliceOp, TileOp,
};
use moddil_sema::{Callee, Ty};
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
        let what = self.l.mono.call(callee, &[]);
        let to = self.place_ty(dest);
        let dest = self.place(dest)?.map(|(p, _)| p);
        let mut vals = Vec::new();
        for a in args {
            if let Some(v) = self.operand(a)? {
                vals.push(v);
            }
        }
        let result = match &*what {
            // What the GPU has itself of the prelude's built-in functions.
            Call::Intrinsic(which, targs) => {
                let done = match *which {
                    // A `Buf` is held as a slice of all its memory (`gpu.memory.1`).
                    Intrinsic::Slice(SliceOp::Len) | Intrinsic::Buf(BufOp::Len) => {
                        let n = self.w.member(*vals.first().ok_or("a slice")?, SLICE_LEN);
                        Some(self.wide_of_i32(n)?)
                    }
                    Intrinsic::Buf(BufOp::AsSlice) => Some(*vals.first().ok_or("a `Buf`")?),
                    Intrinsic::Str(op) => self.text(op, args, &vals, &to)?,
                    // Where a `catch` arm begins and ends: it takes the errors suppressed with
                    // the one it catches (`err.suppressed.1`), and a kernel keeps none.
                    Intrinsic::Runtime(RuntimeOp::Catch(CatchOp::Begin | CatchOp::End)) => {
                        return Ok(());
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
                    Intrinsic::Convert(
                        ConvertOp::Truncate | ConvertOp::Wrap | ConvertOp::Saturate,
                    ) => Some(self.number_to(args, &vals, targs)?),
                    // A kernel has no `Option`, makes no text, and has no memory of its own
                    // and no runtime.
                    Intrinsic::Convert(ConvertOp::CheckedTo)
                    | Intrinsic::Slice(SliceOp::SplitAtMutUnchecked)
                    | Intrinsic::Runtime(_)
                    | Intrinsic::Ffi(_)
                    | Intrinsic::Ptr(_)
                    | Intrinsic::Mem(_)
                    | Intrinsic::Buf(_)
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
            }
            Call::Direct(instance, does) => match does {
                Some(Builtin::Tile(TileOp::Set)) => {
                    let pixel = self.pixel_ty(&args[0])?;
                    return self.set_pixel(&vals, &pixel);
                }
                Some(Builtin::Tile(TileOp::Each)) => {
                    return self.each(&args[0], &args[1], &vals);
                }
                Some(Builtin::NumberTo) => Some(self.number_to(args, &vals, &instance.targs)?),
                // The module's own code, as any function's.
                Some(Builtin::Atomic(_) | Builtin::Kept) | None => {
                    self.call_instance(instance, args, vals)?
                }
            },
            // A closure, whatever value it is kept in: its type says which, so the call is of
            // its body, given what it captured (if anything) and its arguments' tuple.
            Call::Closure(body) => self.call_instance(body, args, vals)?,
            // A kernel calls no C, and a function without a body is not there to lower.
            Call::Foreign(f) | Call::Stub(f) => {
                let name = &self.l.items.fns[*f as usize].name;
                return Err(format!("the built-in function `{name}` in a kernel"));
            }
            // What is called is known only when the kernel runs: a GPU calls no function by a
            // value.
            Call::FnPtr(..) => {
                return Err(
                    "a call of a `fn` value in a kernel: which function it names is \
                            known only when the kernel runs"
                        .to_string(),
                );
            }
            // A method no impl of the type has, or one found by the value it is called on.
            Call::Dyn { .. }
            | Call::AnonMethod(_)
            | Call::ErrorSet(_)
            | Call::Borrowed(_)
            | Call::Copy { .. } => {
                let self_ty = &callee.args()[0];
                return Err(format!("a trait call on `{self_ty}` in a kernel"));
            }
        };
        if let (Some(p), Some(v)) = (dest, result) {
            self.w.store(p, v);
        }
        Ok(())
    }

    /// Whether a call of `callee` can fail in a kernel: one of a function of the program, lowered
    /// from its body, whose `fail` is lowered with it ([`Self::fail`]). What the GPU has itself
    /// (a conversion, the tile's `set`) fails nowhere there, so its error edge is not taken.
    pub(super) fn can_fail(&self, callee: &Callee) -> bool {
        match &*self.l.mono.call(callee, &[]) {
            Call::Direct(_, does) => {
                matches!(does, None | Some(Builtin::Atomic(_) | Builtin::Kept))
            }
            Call::Closure(_) => true,
            _ => false,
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

    /// Calls `instance`, a function of the program with its type arguments, lowered for the
    /// capacities of the slices among `args` (their values `vals`): its value, if it gives one.
    fn call_instance(
        &mut self,
        instance: &Instance,
        args: &[Operand],
        vals: Vec<Handle<Expression>>,
    ) -> Result<Option<Handle<Expression>>, String> {
        let arg_caps = self.arg_caps(args);
        let h = self.function(instance.item, &instance.targs, &arg_caps)?;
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
