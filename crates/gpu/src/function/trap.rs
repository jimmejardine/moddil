//! Traps (`gpu.trap.1`): a check that fails writes its site to its tile's trap word
//! (`gpu.trap.2`), and the instance stops, each function returning to its caller, which returns
//! in turn. The host reads the words back and traps there, on the CPU, naming the tile.

use moddil_cast::Fit;
use moddil_mir::CompileError;
use moddil_mir::{Operand, Place, TrapClass};
use moddil_sema::Ty;
use moddil_syntax::TextRange;
use naga::{AtomicFunction, Expression, Handle, Literal, Statement as S, Type, UnaryOperator};

use super::FnLowering;
use crate::structure::Exit;
use crate::types::ERROR_TYPE;

impl FnLowering<'_, '_, '_> {
    /// A check: if `cond` is not `expected`, a trap of kind `class` at `range`.
    pub(super) fn assert(
        &mut self,
        cond: &Operand,
        expected: bool,
        class: TrapClass,
        range: TextRange,
    ) -> Result<(), CompileError> {
        let c = self.operand(cond)?.ok_or("a condition")?;
        let fails = if expected {
            self.w.emit(Expression::Unary {
                op: UnaryOperator::LogicalNot,
                expr: c,
            })
        } else {
            c
        };
        self.when(fails, |f| {
            f.trap_here(class, range, None);
            f.return_value();
        });
        Ok(())
    }

    /// A block that ends in a trap of kind `class`, for the reason it is written with, if it is
    /// with one, where the statement being lowered is.
    pub(super) fn abort(&mut self, class: TrapClass, reason: Option<String>) -> Exit {
        let range = self.l.at.map_or_else(TextRange::default, |(_, r)| r);
        self.trap_here(class, range, reason);
        Exit::Abort(self.var_value(0))
    }

    /// A trap of kind `class` at `range`, or, in tracked code and for a broken `requires`,
    /// where the function was called from: its site in the tile's trap word (the greatest, if
    /// several of the tile's threads trap), and this instance has trapped.
    pub(super) fn trap_here(&mut self, class: TrapClass, range: TextRange, reason: Option<String>) {
        let g = self.l.bindings;
        let site = self.l.sites.len().fit::<u32>();
        let from = match class {
            TrapClass::Precondition => self.caller,
            _ => self.tracked,
        };
        let (src, range) = from.unwrap_or((self.body.src, range));
        self.sited |= from.is_some();
        self.l.sites.push((class, src, range, reason));
        let base = self.w.global(g.trap);
        let tile = self.w.global_value(g.tile);
        let word = self.w.emit(Expression::Access { base, index: tile });
        let value = self.w.lit(Literal::U32(site + 1));
        self.w.push(S::Atomic {
            pointer: word,
            fun: AtomicFunction::Max,
            value,
            result: None,
        });
        let trapped = self.w.global(g.trapped);
        let yes = self.w.lit(Literal::Bool(true));
        self.w.store(trapped, yes);
    }

    /// A block that ends in `fail(error)` (`err.fail.1`): the error is left where the caller
    /// reads it, and the function returns, having failed.
    pub(super) fn fail(&mut self, error: &Operand) -> Result<Exit, CompileError> {
        let ty = self.l.types.plain(&self.operand_ty(error));
        let value = self.operand(error)?;
        // Which type the error is of, for a caller that catches several: an error set says,
        // and has a value of each of its types.
        let which = match (&ty, value) {
            (Ty::Errors(members), Some(set)) => {
                for (k, m) in members.iter().enumerate() {
                    if let Some(index) = self.l.types.error_member(&ty, k)? {
                        let value = self.w.member(set, index);
                        self.pass_error(m, value)?;
                    }
                }
                Some(self.w.member(set, ERROR_TYPE))
            }
            (_, value) => {
                if let Some(value) = value {
                    self.pass_error(&ty, value)?;
                }
                Some(self.w.lit(Literal::U32(self.l.types.error_id(&ty))))
            }
        };
        if let Some(which) = which {
            let g = self.l.error_type();
            let to = self.w.global(g);
            self.w.store(to, which);
        }
        let g = self.l.failed();
        let failed = self.w.global(g);
        let yes = self.w.lit(Literal::Bool(true));
        self.w.store(failed, yes);
        Ok(Exit::Abort(self.var_value(0)))
    }

    /// Leaves `value`, an error of type `ty`, where a caller reads one of its type.
    fn pass_error(&mut self, ty: &Ty, value: Handle<Expression>) -> Result<(), CompileError> {
        let ty = self.error_ty(ty)?;
        let g = self.l.error(ty);
        let to = self.w.global(g);
        self.w.store(to, value);
        Ok(())
    }

    /// After a call that can fail: whether it did. If so its error is in `error`, the place the
    /// call's error edge reads it from, and no function has failed any more. A place for an
    /// error of several types is given which it is, and what was left of each.
    pub(super) fn failed_into(
        &mut self,
        error: &Place,
    ) -> Result<Handle<Expression>, CompileError> {
        let g = self.l.failed();
        let failed = self.w.global_value(g);
        let to = self.place(error)?;
        let outer = self.w.take();
        let flag = self.w.global(g);
        let no = self.w.lit(Literal::Bool(false));
        self.w.store(flag, no);
        if let Some((to, ty)) = to {
            let value = match self.l.types.plain(&ty) {
                Ty::Errors(members) => {
                    let set = (self.l.types.ty(&ty)?).ok_or("an error set with no value")?;
                    let which = self.l.error_type();
                    let mut parts = vec![self.w.global_value(which)];
                    for m in members.iter() {
                        if self.l.types.ty(m)?.is_some() {
                            let from = self.error_ty(m)?;
                            let g = self.l.error(from);
                            parts.push(self.w.global_value(g));
                        }
                    }
                    self.w.emit(Expression::Compose {
                        ty: set,
                        components: parts,
                    })
                }
                _ => {
                    let from = self.error_ty(&ty)?;
                    let g = self.l.error(from);
                    self.w.global_value(g)
                }
            };
            self.w.store(to, value);
        }
        let then = self.w.resume(outer);
        self.w.when(failed, then);
        Ok(failed)
    }

    /// The type of the variable an error of type `ty` is passed in. A slice is of what its
    /// function was given, which the variable, the same for every function, cannot say.
    fn error_ty(&mut self, ty: &Ty) -> Result<Handle<Type>, CompileError> {
        if self.l.types.slice_elem(ty).is_some() {
            return Err(CompileError::unsupported(format!(
                "a failure with a `{ty}` in a kernel"
            )));
        }
        (self.l.types.ty(ty)?).ok_or_else(|| CompileError::unsupported("an error with no value"))
    }

    /// After a call: this function stops too if the callee trapped.
    pub(super) fn after_call(&mut self) {
        let trapped = self.w.global_value(self.l.bindings.trapped);
        self.when(trapped, Self::return_value);
    }
}
