//! Calls: of a function of the program, lowered for its type arguments and its slice arguments'
//! capacities, or of what the GPU has itself (a slice's length, the tile's pixels, WGSL's
//! number functions).

use moddil_mir::CompileError;
use moddil_mir::{
    BufOp, Builtin, Call, CatchOp, CharOp, ConvertOp, FloatOp, Instance, Intrinsic, MathFn,
    Operand, Place, RuntimeOp, SliceOp, TileOp,
};
use moddil_sema::{Callee, Ty};
use naga::{
    BinaryOperator, Expression, Function, Handle, Literal, MathFunction, ScalarKind,
    Statement as S, UnaryOperator,
};

use super::FnLowering;
use super::convert::Converted;
use crate::types::SLICE_LEN;

impl FnLowering<'_, '_, '_> {
    /// Calls `callee` with `args`, its result into `dest`. Whether it failed, for a call that
    /// says so itself (a number's `to`): the others leave it where [`Self::failed_into`] reads
    /// it.
    pub(super) fn call(
        &mut self,
        callee: &Callee,
        args: &[Operand],
        dest: &Place,
    ) -> Result<Option<Handle<Expression>>, CompileError> {
        let what = self.l.mono.call(callee, &[]);
        let to = self.place_ty(dest);
        let written = dest;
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
                    // The character at a byte, if one starts there (`chars` reads by it).
                    Intrinsic::Str(moddil_mir::StrOp::CharAtByte) => {
                        let c = self.char_at(&vals)?;
                        self.store_option(dest, &to, c)?;
                        return Ok(None);
                    }
                    Intrinsic::Str(op) => self.text(op, args, &vals, &to)?,
                    // Where a `catch` arm begins and ends: it takes the errors suppressed with
                    // the one it catches (`err.suppressed.1`), and a kernel keeps none.
                    Intrinsic::Runtime(RuntimeOp::Catch(CatchOp::Begin | CatchOp::End)) => {
                        return Ok(None);
                    }
                    // What a float is, read from its bits: a GPU's compiler may take a
                    // comparison of a NaN for what it is of a number.
                    Intrinsic::Float(_, op @ (FloatOp::IsNan | FloatOp::IsFinite)) => {
                        let bits = self.w.bits_as(vals[0], ScalarKind::Uint);
                        let no_sign = self.w.lit(Literal::U32(0x7FFF_FFFF));
                        let size = self.w.bin(BinaryOperator::And, bits, no_sign);
                        let infinity = self.w.lit(Literal::U32(0x7F80_0000));
                        let how = match op {
                            FloatOp::IsNan => BinaryOperator::Greater,
                            _ => BinaryOperator::Less,
                        };
                        Some(self.w.bin(how, size, infinity))
                    }
                    Intrinsic::Float(_, FloatOp::ToBits) => {
                        Some(self.w.bits_as(vals[0], ScalarKind::Uint))
                    }
                    Intrinsic::Float(_, FloatOp::FromBits) => {
                        Some(self.w.bits_as(vals[0], ScalarKind::Float))
                    }
                    // The logarithm to base 2, which a GPU has, times that of 2 to base 10.
                    Intrinsic::Math(_, MathFn::Log10) => {
                        let log2 = self.w.emit(Expression::Math {
                            fun: MathFunction::Log2,
                            arg: vals[0],
                            arg1: None,
                            arg2: None,
                            arg3: None,
                        });
                        let of_two = self.w.lit(Literal::F32(std::f32::consts::LOG10_2));
                        Some(self.w.bin(BinaryOperator::Multiply, log2, of_two))
                    }
                    Intrinsic::Math(_, f) => math_function(f).map(|fun| {
                        self.w.emit(Expression::Math {
                            fun,
                            arg: vals[0],
                            arg1: vals.get(1).copied(),
                            arg2: vals.get(2).copied(),
                            arg3: None,
                        })
                    }),
                    // A conversion, as on the CPU (`num.convert.1`): `checked_to` gives an
                    // `Option` of the value.
                    Intrinsic::Convert(how) => {
                        let c = self.number_converted(how, args, &vals, targs)?;
                        if how == ConvertOp::CheckedTo {
                            self.store_option(dest, &to, c)?;
                            return Ok(None);
                        }
                        Some(c.value)
                    }
                    Intrinsic::Char(op @ (CharOp::Code | CharOp::FromCode | CharOp::LenUtf8)) => {
                        let c = self.char_converted(op, &vals)?;
                        if op == CharOp::FromCode {
                            self.store_option(dest, &to, c)?;
                            return Ok(None);
                        }
                        Some(c.value)
                    }
                    // A kernel makes no text, and has no memory of its own and no runtime.
                    Intrinsic::Slice(SliceOp::SplitAtMutUnchecked)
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
                    // A 16-bit float's, which a kernel has none of.
                    | Intrinsic::Float(_, FloatOp::Nearest)
                    | Intrinsic::DropHandle(_) => None,
                };
                let Some(v) = done else {
                    return Err(CompileError::unsupported(format!(
                        "the built-in function `{}` in a kernel",
                        which.name()
                    )));
                };
                Some(v)
            }
            Call::Direct(instance, does) => match does {
                Some(Builtin::Tile(TileOp::Set)) => {
                    let pixel = self.pixel_ty(&args[0])?;
                    self.set_pixel(&vals, &pixel)?;
                    return Ok(None);
                }
                Some(Builtin::Tile(TileOp::Each)) => {
                    self.each(&args[0], &args[1], &vals)?;
                    return Ok(None);
                }
                // A number's `to` fails where its `checked_to` gives `None`: with a
                // `RangeError`, which has no value to pass.
                Some(Builtin::NumberTo) => {
                    let how = ConvertOp::CheckedTo;
                    let c = self.number_converted(how, args, &vals, &instance.targs)?;
                    if let Some(p) = dest {
                        self.w.store(p, c.value);
                    }
                    return Ok(Some(match c.fits {
                        Some(fits) => self.w.emit(Expression::Unary {
                            op: UnaryOperator::LogicalNot,
                            expr: fits,
                        }),
                        None => self.w.lit(Literal::Bool(false)),
                    }));
                }
                // The module's own code, as any function's.
                Some(Builtin::Atomic(_) | Builtin::Kept) | None => {
                    self.call_instance(instance, args, vals)?
                }
            },
            // A closure, whatever value it is kept in: its type says which, so the call is of
            // its body, given what it captured (if anything) and its arguments' tuple.
            Call::Closure(moddil_mir::Code::Item(body)) => self.call_instance(body, args, vals)?,
            // A kernel calls no C, and a function without a body is not there to lower.
            Call::Foreign(f) | Call::Stub(f) => {
                let name = &self.l.items.fns[*f].name;
                return Err(CompileError::unsupported(format!(
                    "the built-in function `{name}` in a kernel"
                )));
            }
            // What is called is known only when the kernel runs: a GPU calls no function by a
            // value.
            Call::FnPtr(..) => {
                return Err(CompileError::unsupported(
                    "a call of a `fn` value in a kernel: which function it names is \
                            known only when the kernel runs",
                ));
            }
            // A method no impl of the type has, or one found by the value it is called on.
            Call::Dyn { .. }
            | Call::Closure(_)
            | Call::AnonMethod(_)
            | Call::ErrorSet(_)
            | Call::Borrowed(_)
            | Call::Copy
            | Call::Never
            | Call::Missing { .. } => {
                let self_ty = &callee.args()[0];
                return Err(CompileError::unsupported(format!(
                    "a trait call on `{self_ty}` in a kernel"
                )));
            }
        };
        if let (Some(p), Some(v)) = (dest, result) {
            self.w.store(p, v);
            self.written(written)?;
        }
        Ok(None)
    }

    /// Stores the `Option` (type `ty`) of what was converted, `c`, to `dest`: `Some` of its
    /// value, or `None` where the conversion has none.
    fn store_option(
        &mut self,
        dest: Option<Handle<Expression>>,
        ty: &Ty,
        c: Converted,
    ) -> Result<(), CompileError> {
        let Some(p) = dest else {
            return Ok(());
        };
        let member = (self.l.types.member(ty, Some(1), 0)?).ok_or("an `Option` of no value")?;
        let some = self.w.lit(Literal::I32(1));
        let tag = match c.fits {
            Some(fits) => {
                let none = self.w.lit(Literal::I32(0));
                self.w.emit(Expression::Select {
                    condition: fits,
                    accept: some,
                    reject: none,
                })
            }
            None => some,
        };
        let to = self.w.member(p, 0);
        self.w.store(to, tag);
        let to = self.w.member(p, member);
        self.w.store(to, c.value);
        Ok(())
    }

    /// Whether a call of `callee` can fail in a kernel: one of a function of the program, lowered
    /// from its body, whose `fail` is lowered with it ([`Self::fail`]), or a number's `to`,
    /// which fails where the type does not hold the value. What else the GPU has itself (the
    /// tile's `set`) fails nowhere there, so its error edge is not taken.
    pub(super) fn can_fail(&self, callee: &Callee) -> bool {
        match &*self.l.mono.call(callee, &[]) {
            Call::Direct(_, does) => matches!(
                does,
                None | Some(Builtin::Atomic(_) | Builtin::Kept | Builtin::NumberTo)
            ),
            Call::Closure(_) => true,
            _ => false,
        }
    }

    /// Calls `instance`, a function of the program with its type arguments, lowered for the
    /// capacities of the slices among `args` (their values `vals`): its value, if it gives one.
    fn call_instance(
        &mut self,
        instance: &Instance,
        args: &[Operand],
        vals: Vec<Handle<Expression>>,
    ) -> Result<Option<Handle<Expression>>, CompileError> {
        let arg_caps = self.arg_caps(args);
        let h = self.function(instance.item, &instance.targs, &arg_caps)?;
        let valued = self.l.module.functions[h].result.is_some();
        let result = self.call_function(h, vals, valued);
        self.take_outs(h, args)?;
        Ok(result)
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

/// WGSL's built-in for float function `f`, if it has one.
fn math_function(f: MathFn) -> Option<MathFunction> {
    Some(match f {
        MathFn::Sin => MathFunction::Sin,
        MathFn::Cos => MathFunction::Cos,
        MathFn::Tan => MathFunction::Tan,
        MathFn::Asin => MathFunction::Asin,
        MathFn::Acos => MathFunction::Acos,
        MathFn::Atan => MathFunction::Atan,
        MathFn::Atan2 => MathFunction::Atan2,
        MathFn::Sqrt => MathFunction::Sqrt,
        MathFn::Powf => MathFunction::Pow,
        MathFn::Ln => MathFunction::Log,
        MathFn::Log2 => MathFunction::Log2,
        MathFn::Exp => MathFunction::Exp,
        MathFn::Abs => MathFunction::Abs,
        MathFn::Floor => MathFunction::Floor,
        MathFn::Trunc => MathFunction::Trunc,
        MathFn::Ceil => MathFunction::Ceil,
        MathFn::Max => MathFunction::Max,
        MathFn::Min => MathFunction::Min,
        MathFn::Log10 => return None,
    })
}
