//! Statements and terminators.

use moddil_mir::CompileError;
use std::sync::Arc;

use moddil_layout::{Pass, Scalar};
use moddil_mir::{BlockId, Local, Place, Rvalue, Site, Statement, Terminator};
use moddil_rt::RtFn;
use moddil_rt::unwind::{ABORT, UNWIND};
use moddil_sema::Ty;
use moddil_syntax::TextRange;

use crate::{Assigns, Calls, Cmp, Drops, Emit, Errors, Operands, Places, Tasks, Val};

/// Lowering a block's statements and its terminator.
pub trait Steps<'a, 'db: 'a>: Emit<'a, 'db> {
    /// Lowers a statement.
    fn statement(&mut self, s: &Statement) -> Result<(), CompileError> {
        match s {
            Statement::Assign(place, r) => self.assign(place, r)?,
            Statement::Suppressed(e) => {
                // A copy of the error, tagged, in memory the runtime keeps, with what drops it
                // and its members' `Error` vtables (`err.suppressed.1`).
                let ty = self.operand_ty(e)?;
                let set = match &ty {
                    t @ Ty::Errors(_) => t.clone(),
                    t => Ty::Errors(Arc::from([t.clone()])),
                };
                let v = self.operand(e)?;
                let room = self.error_room(&set)?;
                let size = self.int(i64::from(room));
                let align = self.int(16);
                let data = self.rt_call(RtFn::Alloc, &[size, align]);
                let data = data.expect("an address");
                self.write_error(data, v, &ty)?;
                let glue = self.drop_fn(&set)?;
                let table = self.error_vtables(&set)?;
                self.rt_call(RtFn::Suppressed, &[data, size, align, glue, table]);
            }
            Statement::Trace { step, range, note } => {
                let file = self.cx().file;
                let site = self.site(Site::Trace(file, *range, None));
                let start = self.byte(step.code());
                // The note's text, a `&str`: its address and length (none: null).
                let (np, nn) = match note {
                    Some(n) => self.text(n)?,
                    None => (self.null(), self.int(0)),
                };
                self.rt_call(RtFn::Trace, &[site, start, np, nn]);
            }
            Statement::Assert {
                cond,
                expected,
                trap,
                range,
                parts,
            } => {
                let c = self.value(cond)?;
                let c = self.truth(c);
                let (ok, fail) = (self.new_block(), self.new_block());
                if *expected {
                    self.branch(c, ok, fail);
                } else {
                    self.branch(c, fail, ok);
                }
                self.begin(fail);
                // Each part of the condition, with its value if it was evaluated, for the
                // report.
                let of = self.reported_in(self.cx().file, *range);
                for (k, p) in parts.iter().enumerate() {
                    let Val::Scalar(evaluated) = self.read_local(p.evaluated)? else {
                        continue;
                    };
                    let (yes, no, next) = (self.new_block(), self.new_block(), self.new_block());
                    let evaluated = self.truth(evaluated);
                    self.branch(evaluated, yes, no);
                    self.begin(yes);
                    // Its own local, or where it lives if it was borrowed there.
                    let r = self.place(&p.value)?;
                    let v = self.read(&r)?;
                    let addr = self.spilled(v, &r.ty)?;
                    self.observed(Site::Part(of, p.range, Some(r.ty), k == 0), addr);
                    self.jump(next);
                    self.begin(no);
                    let null = self.null();
                    self.observed(Site::Part(of, p.range, None, k == 0), null);
                    self.jump(next);
                    self.begin(next);
                }
                self.trap(*trap, *range);
                self.begin(ok);
            }
            // (A mark is taken out of a body before it is lowered, or is an `Assert` there:
            // `moddil_mir`, marks. It runs nothing.)
            Statement::Assume { .. }
            | Statement::Read(_)
            | Statement::StorageDead(_)
            | Statement::AllocTaint { .. }
            | Statement::Destructure(_) => {}
            Statement::Observe { range, value } => {
                let ty = self.operand_ty(value)?;
                let v = self.operand(value)?;
                let addr = self.spilled(v, &ty)?;
                let file = self.cx().file;
                self.observed(Site::Observe(file, *range, ty), addr);
            }
        }
        Ok(())
    }

    /// Hands the value at `addr` to the run's observer, for `site`.
    fn observed(&mut self, site: Site, addr: Self::V) {
        let site = self.site(site);
        self.rt_call(RtFn::Observe, &[site, addr]);
    }

    /// Before a jump to one of `targets`: if one is a loop's back-edge (a block at or before
    /// this one), a look at the limit word, calling the runtime to give way when it is 0, so
    /// that a loop does not keep a turn past its slice (`runtime.md`: a long CPU loop never
    /// yields). (A call of a Moddil function is one too, by the comparison that counts it:
    /// [`Emit::limit`].)
    fn safe_point(&mut self, targets: &[BlockId]) {
        // No edge from the blocks of a call put in place is a loop's, wherever they are in
        // the body: its callee has no loop, and a loop of the body's that goes through the
        // call goes through where it is counted, which is a safe point.
        let cx = self.cx();
        if cx.in_call.is_some() || targets.iter().all(|t| t.index() > cx.point.0) {
            return;
        }
        let Some(at) = self.limit() else {
            return;
        };
        let limit = self.load(Scalar::I32, at, 0);
        let (slow, on) = (self.new_block(), self.new_block());
        self.cold(slow);
        let zero = self.cmp_int(Cmp::Eq, limit, 0);
        self.branch(zero, slow, on);
        self.begin(slow);
        self.rt_call(RtFn::SafePoint, &[]);
        self.jump(on);
        self.begin(on);
    }

    /// Lowers a block's terminator, which is at `span`.
    fn terminator(&mut self, t: &Terminator, span: TextRange) -> Result<(), CompileError> {
        self.cx_mut().span = span;
        match t {
            Terminator::Goto(b) => {
                self.safe_point(&[*b]);
                let b = self.block(*b)?;
                self.jump(b);
            }
            Terminator::SwitchBool { cond, then, else_ } => {
                self.safe_point(&[*then, *else_]);
                let c = self.value(cond)?;
                let c = self.truth(c);
                let (y, n) = (self.block(*then)?, self.block(*else_)?);
                self.branch(c, y, n);
            }
            Terminator::Return => self.ret()?,
            Terminator::Trap(class, reason) => {
                let file = self.cx().file;
                self.trap_in(*class, file, span, Some(reason.clone()));
            }
            // Where a correct program never is: the run ends, which runs no cleanup, so it is
            // not unwinding as a caller's landing pad sees it.
            Terminator::Unreachable => self.raise_on(ABORT),
            Terminator::Drop {
                place,
                target,
                glue_only,
            } => {
                if *glue_only {
                    // An instance's body has none: its fields' drops stand for it.
                    return Err(CompileError::unsupported(
                        "a drop of a value's fields alone",
                    ));
                }
                self.drop_place(place)?;
                let b = self.block(*target)?;
                self.jump(b);
            }
            Terminator::Call {
                callee,
                args,
                dest,
                target,
                on_error,
                range,
                ..
            } => {
                // Where the call is, as every runner reports a trap in what it calls
                // (`BasicBlock::call_site`): the compiler's own calls are where their code is.
                let site = if *range == TextRange::default() {
                    span
                } else {
                    *range
                };
                self.call(callee, args, dest, *target, on_error.clone(), site)?;
            }
            Terminator::Select {
                arms,
                chosen,
                target,
                range,
            } => {
                let d = self.place(chosen)?;
                self.select(arms, &d, *range)?;
                self.written(chosen);
                let b = self.block(*target)?;
                self.jump(b);
            }
            Terminator::Fail(e) => {
                // The error, tagged, where the caller said; the site; the failed status.
                let ty = self.operand_ty(e)?;
                if ty == Ty::Never {
                    // No value has this type, so nothing gets here: the error of a `select`
                    // arm's `t.join()?` in an instance whose task cannot fail.
                    self.raise(ABORT);
                } else {
                    let v = self.operand(e)?;
                    let to = self.error_out().ok_or("an error with nowhere to go")?;
                    self.write_error(to, v, &ty)?;
                    let file = self.cx().file;
                    let site = self.site(Site::Fail(file, span));
                    self.rt_call(RtFn::FailAt, &[site]);
                    self.return_failed()?;
                }
            }
            // Cleanup code's end, which only unwinding reaches: it goes on in the caller.
            Terminator::Resume => self.raise_on(UNWIND),
            // `escape v` (`expr.escape.1`): the value into the function's slot, then this frame
            // unwinds, as cancelling does; the function's last cleanup finds it there.
            Terminator::Escape { slot, value } => {
                // Under the escape lock, written only if still `None`: of a scope's tasks, the
                // first to `escape` wins (`expr.escape.3`).
                self.rt_call(RtFn::EscapeLock, &[]);
                let target = self.place(slot)?;
                let d = self.discriminant(&target)?;
                let none = self.cmp_int(Cmp::Eq, d, 0);
                let (write, after) = (self.new_block(), self.new_block());
                self.branch(none, write, after);
                self.begin(write);
                self.assign(slot, &Rvalue::Use(value.clone()))?;
                self.jump(after);
                self.begin(after);
                self.rt_call(RtFn::EscapeUnlock, &[]);
                self.unwind();
            }
        }
        Ok(())
    }

    /// Returns the function's result.
    fn ret(&mut self) -> Result<(), CompileError> {
        let r = self.place(&Place::local(Local::RETURN))?;
        let parts = match self.pass(&r.ty)? {
            Pass::Scalar(_) => match self.read(&r)? {
                Val::Scalar(v) => vec![v],
                _ => return Err(CompileError::internal("a result without a value")),
            },
            Pass::Words(ts) => {
                let a = self.addr_of(&r)?;
                self.load_words(&ts, a)
            }
            // A result returned through a pointer is already where the caller wants it.
            Pass::Nothing | Pass::Indirect => Vec::new(),
        };
        let status = self.cx().status.then_some(0);
        self.give(status, &parts);
        Ok(())
    }

    /// Returns status 2, failed, with a zero result (the caller does not read it).
    fn return_failed(&mut self) -> Result<(), CompileError> {
        let ty = self.cx().body.locals[0].ty.clone();
        let parts = match self.pass(&ty)? {
            Pass::Scalar(s) => {
                let zero = self.bits(s, 0);
                vec![self.as_scalar(zero, &ty, s)]
            }
            Pass::Words(ts) => ts.into_iter().map(|t| self.bits(t, 0)).collect(),
            Pass::Nothing | Pass::Indirect => Vec::new(),
        };
        self.give(Some(2), &parts);
        Ok(())
    }
}

impl<'a, 'db: 'a, E: Emit<'a, 'db>> Steps<'a, 'db> for E {}
