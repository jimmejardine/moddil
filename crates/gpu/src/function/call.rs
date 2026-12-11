//! Calls: of a function of the program, lowered for its type arguments and its slice arguments'
//! capacities, or of what the GPU has itself (a slice's length, the tile's pixels, WGSL's
//! number functions).

use moddil_mir::{Operand, Place};
use moddil_sema::{Callee, Container, FnSig, Item, Ty};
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
        let sig = &self.l.items.fns[f as usize];
        let name = sig.name.as_str();
        let dest = self.place(dest)?.map(|(p, _)| p);
        let mut vals = Vec::new();
        for a in args {
            if let Some(v) = self.operand(a)? {
                vals.push(v);
            }
        }
        let result = match (self.owner(sig), name) {
            ("slice", "len") => {
                let n = self.w.member(*vals.first().ok_or("a slice")?, SLICE_LEN);
                Some(self.wide_of_i32(n)?)
            }
            ("Tile", "set") => {
                let pixel = self.pixel_ty(&args[0])?;
                return self.set_pixel(&vals, &pixel);
            }
            ("Tile", "each") => return self.each(&args[0], &args[1], &vals),
            ("number", _) if sig.intrinsic || name == "to" => {
                self.number_fn(name, args, &vals, &targs)?
            }
            _ => None,
        };
        let result = match result {
            Some(v) => Some(v),
            None if sig.intrinsic || !sig.has_body => {
                return Err(format!("the built-in function `{name}` in a kernel"));
            }
            None => self.call_instance(f, &targs, args, vals)?,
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

    /// What the function with signature `sig` is a method of: the tile, a struct by its name,
    /// a number, a slice, or nothing.
    fn owner(&self, sig: &FnSig) -> &str {
        let items = self.l.items;
        match sig.container {
            Container::Impl(k) => match &items.impls[k as usize].self_ty {
                t if self.l.types.is_tile(t) => "Tile",
                Ty::Adt(a, ..) => items.adts[*a as usize].name.as_str(),
                Ty::Num(_) | Ty::Int => "number",
                Ty::Slice(_) => "slice",
                _ => "",
            },
            _ => "",
        }
    }

    /// The number function `name` of `args` (their values `vals`), if WGSL has it: one of its
    /// built-ins, or a conversion to the call's last type argument.
    fn number_fn(
        &mut self,
        name: &str,
        args: &[Operand],
        vals: &[Handle<Expression>],
        targs: &[Ty],
    ) -> Result<Option<Handle<Expression>>, String> {
        if let Some(fun) = math_function(name) {
            return Ok(Some(self.w.emit(Expression::Math {
                fun,
                arg: vals[0],
                arg1: vals.get(1).copied(),
                arg2: vals.get(2).copied(),
                arg3: None,
            })));
        }
        if matches!(name, "to" | "truncate" | "wrap" | "saturate") {
            let to = targs.last().ok_or("a conversion's type")?;
            let from = self.operand_ty(&args[0]);
            return Ok(Some(self.convert(vals[0], &from, to)?));
        }
        Ok(None)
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

/// WGSL's built-in for the number function `name`.
fn math_function(name: &str) -> Option<MathFunction> {
    Some(match name {
        "sin" => MathFunction::Sin,
        "cos" => MathFunction::Cos,
        "tan" => MathFunction::Tan,
        "asin" => MathFunction::Asin,
        "acos" => MathFunction::Acos,
        "atan" => MathFunction::Atan,
        "atan2" => MathFunction::Atan2,
        "sqrt" => MathFunction::Sqrt,
        "powf" | "pow" => MathFunction::Pow,
        "ln" => MathFunction::Log,
        "log2" => MathFunction::Log2,
        "exp" => MathFunction::Exp,
        "abs" => MathFunction::Abs,
        "floor" => MathFunction::Floor,
        "ceil" => MathFunction::Ceil,
        "max" => MathFunction::Max,
        "min" => MathFunction::Min,
        "clamp" => MathFunction::Clamp,
        _ => return None,
    })
}
