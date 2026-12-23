//! Handing an `Rc`'s bias to the task it is moved to (`rc.task.2`): a task runs it on what it
//! is moved, which no other task can hold or borrow: a value it receives, its captures as it
//! starts, and the result of a task it joins. What it runs is `moddil-mir`'s to say
//! (`Mono::rebias`): the prelude's `__rc_claim` on an `Rc`, and for a type that can own one the
//! type's rebias glue, a body compiled like any other, which finds the `Rc`s in the value's
//! parts and stops at each.

use cranelift_codegen::ir;
use cranelift_module::FuncId;
use moddil_mir::Rebias;
use moddil_sema::Ty;

use super::Lower;
use super::call::Run;
use crate::backend::Target;
use crate::lower::Compiler;

impl<M: Target> Compiler<'_, M> {
    /// The rebias glue of `ty`, whose values can own an `Rc`, `fn(*mut T) -> i8`: declared (and
    /// queued to be compiled) the first time it is needed. `None` for a type that owns none, or
    /// is an `Rc`.
    pub(in crate::lower) fn rebias_glue(&mut self, ty: &Ty) -> Result<Option<FuncId>, String> {
        match self.mono.rebias(ty) {
            Some(Rebias::Glue(code)) => self.glue_fn(&code).map(Some),
            _ => Ok(None),
        }
    }
}

impl<M: Target> Lower<'_, '_, '_, M> {
    /// Hands the running task the bias of each `Rc` the value of type `ty` at `addr` owns
    /// (`rc.task.2`): nothing, for a type that cannot own one.
    pub(super) fn rebias(&mut self, addr: ir::Value, ty: &Ty) -> Result<(), String> {
        let span = self.span;
        match self.c.mono.rebias(ty) {
            None => Ok(()),
            Some(Rebias::Claim(claim)) => {
                let (id, params, ret) = self.c.declare(&claim)?;
                let vals = self.pass_value(super::Val::Scalar(addr), &params[0])?;
                self.emit_call(Run::Direct(id, ret), vals, None, span)
            }
            Some(Rebias::Glue(code)) => {
                let f = self.c.glue_fn(&code)?;
                self.emit_call(Run::Direct(f, Ty::Unit), vec![addr], None, span)
            }
        }
    }
}
