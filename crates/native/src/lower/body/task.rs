//! Tasks, scopes, channels and `select`: the scheduler's operations, through the runtime.

use moddil_sema::Lang;
use std::sync::Arc;

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{self, InstBuilder, types};
use moddil_mir::{
    AggregateKind, AllocOp, CatchOp, Handle, Operand, Place, RuntimeOp, SelectArm, SelectOp,
    TaskOp, TrapClass,
};
use moddil_rt::{NO_TASK, RtFn};
use moddil_sema::Ty;
use moddil_syntax::TextRange;

use super::call::Run;
use super::{Lower, PlaceRef, Val};
use crate::backend::Target;
use crate::lower::{ERROR_VALUE, Site};
use moddil_layout::{Layout, Scalar, Shape, wide};

/// The error a task operation's failure is, written into the buffer before its error edge
/// takes it: the runtime's own (already there), `Closed`, or (if the flag holds) `Trapped`.
#[derive(Clone, Copy)]
enum Before {
    Nothing,
    Closed,
    Trapped(ir::Value),
}

impl<M: Target> Lower<'_, '_, '_, M> {
    // ----- tasks -----------------------------------------------------------------------------

    /// The site a suspending operation deadlocks at, and whether its code is tracked.
    fn task_site(&mut self, range: TextRange) -> (ir::Value, ir::Value) {
        let range = self.in_call.unwrap_or(range);
        let site = self.site(Site::Trap(TrapClass::Deadlock, self.file, range));
        let tracked = self.b.ins().iconst(types::I8, i64::from(self.tracked));
        (site, tracked)
    }

    /// The handle's number at a borrow of a scope, task, sender or receiver (of type `ty`),
    /// through any borrows of it.
    fn handle_id(&mut self, v: Val, ty: &Ty) -> Result<ir::Value, String> {
        let flags = ir::MemFlagsData::trusted();
        let (mut p, mut t) = match (v, ty) {
            (Val::Scalar(p), Ty::Ref(_, inner)) => (p, (**inner).clone()),
            (Val::Mem(a), _) => return Ok(self.b.ins().load(types::I64, flags, a, 0)),
            _ => return Err(format!("a handle of type `{ty}`")),
        };
        while let Ty::Ref(_, inner) = t {
            p = self.load_word(p, 0);
            t = (*inner).clone();
        }
        Ok(self.b.ins().load(types::I64, flags, p, 0))
    }

    /// A buffer for the error of a call with an error edge (`catch`), or null.
    fn error_buffer(
        &mut self,
        catch: &Option<(Place, moddil_mir::BlockId)>,
    ) -> Result<ir::Value, String> {
        Ok(match catch {
            Some((p, _)) => {
                let ty = self.place(p)?.ty;
                let size = self.error_room(&ty)?;
                let l = Layout {
                    size,
                    align: 8,
                    shape: Shape::Wide,
                    niche: None,
                };
                self.slot(&l)
            }
            None => {
                let ptr = self.ptr();
                self.b.ins().iconst(ptr, 0)
            }
        })
    }

    /// Goes on after a task operation's `status`: 0 returned; 2 failed, its error in `buf` (or
    /// to be written first, by `before`), to the error edge; 3 unwinds; anything else traps.
    fn task_status(
        &mut self,
        status: ir::Value,
        catch: &Option<(Place, moddil_mir::BlockId)>,
        buf: ir::Value,
        before: Before,
    ) -> Result<(), String> {
        let ok = self.b.create_block();
        let not = self.b.create_block();
        self.b.ins().brif(status, not, &[], ok, &[]);
        self.b.switch_to_block(not);
        if let Some((p, edge)) = catch {
            let failed = self.b.create_block();
            let other = self.b.create_block();
            let is = self.b.ins().icmp_imm_s(IntCC::Equal, status, 2);
            self.b.ins().brif(is, failed, &[], other, &[]);
            self.b.switch_to_block(failed);
            match before {
                Before::Nothing => {}
                Before::Closed => self.write_closed(buf)?,
                Before::Trapped(built) => {
                    let yes = self.b.create_block();
                    let done = self.b.create_block();
                    self.b.ins().brif(built, yes, &[], done, &[]);
                    self.b.switch_to_block(yes);
                    self.write_trapped(buf)?;
                    self.b.ins().jump(done, &[]);
                    self.b.switch_to_block(done);
                }
            }
            self.read_error(buf, p)?;
            let e = self.block(edge.index())?;
            self.b.ins().jump(e, &[]);
            self.b.switch_to_block(other);
        }
        self.not_returned(status)?;
        self.b.switch_to_block(ok);
        Ok(())
    }

    /// A task's description for the runtime ([`moddil_rt::TaskSpec`]), in a slot: closure `f`
    /// (of type `ty`), its captures copied to memory the task owns, with argument `arg`.
    fn task_spec(&mut self, f: &Operand, arg: ir::Value) -> Result<ir::Value, String> {
        let ty = self.operand_ty(f)?;
        let Ty::Closure(c) = &ty else {
            return Err(format!("a task of type `{ty}`"));
        };
        let c = c.clone();
        let tramp = self.c.task_tramp(&c)?;
        let (_, _, ret) = self.c.declare_closure(&c)?;
        let l = self.layout(&ty)?;
        let flags = ir::MemFlagsData::trusted();
        let size = self.b.ins().iconst(types::I64, i64::from(l.size));
        let align = self.b.ins().iconst(types::I64, i64::from(l.align.max(1)));
        let captures = self
            .rt_call(RtFn::Alloc, &[size, align])
            .expect("an address");
        if let Val::Mem(a) = self.operand(f)? {
            self.copy(captures, a, l.size);
        }
        let out = self.layout(&ret)?.size;
        let err = if c.fails == Ty::Never {
            0
        } else {
            let fails = self.c.mono.concrete(&c.fails, &[]);
            self.error_room(&fails)?
        };
        let ptr = self.ptr();
        let code = {
            let fref = self.c.module.declare_func_in_func(tramp, self.b.func);
            self.b.ins().func_addr(ptr, fref)
        };
        let drop = if self.needs_drop(&ret) {
            let d = self.c.c_drop(&ret)?;
            let fref = self.c.module.declare_func_in_func(d, self.b.func);
            self.b.ins().func_addr(ptr, fref)
        } else {
            self.b.ins().iconst(ptr, 0)
        };
        // What drops its error, if it is suppressed (`err.suppressed.1`): tagged, as an error
        // set is, whatever its type.
        let fails = match self.c.mono.concrete(&c.fails, &[]) {
            t @ Ty::Errors(_) => t,
            t => Ty::Errors(Arc::from([t])),
        };
        let err_drop = if c.fails != Ty::Never && self.needs_drop(&fails) {
            let d = self.c.c_drop(&fails)?;
            let fref = self.c.module.declare_func_in_func(d, self.b.func);
            self.b.ins().func_addr(ptr, fref)
        } else {
            self.b.ins().iconst(ptr, 0)
        };
        // Its error set's members' `Error` vtables, for a suppressed error of it.
        let err_vtables = if c.fails == Ty::Never {
            self.b.ins().iconst(ptr, 0)
        } else {
            let t = self.c.error_vtables(&fails)?;
            let gv = self.c.module.declare_data_in_func(t, self.b.func);
            self.b.ins().symbol_value(ptr, gv)
        };
        // `moddil_rt::TaskSpec`: the code and the captures, words; the size, alignment, argument
        // and room for the result and the error, 64 bits each; the drop glues, a word each.
        let w = self.wb();
        let spec = self.slot(&Layout {
            size: 80,
            align: 8,
            shape: Shape::Wide,
            niche: None,
        });
        let out = self.b.ins().iconst(types::I64, i64::from(out));
        let err = self.b.ins().iconst(types::I64, i64::from(err));
        let arg = match self.b.func.dfg.value_type(arg) {
            types::I64 => arg,
            _ => self.b.ins().uextend(types::I64, arg),
        };
        let words = (2 * w).next_multiple_of(8);
        let mut at = vec![0, w];
        at.extend((0..6).map(|k| words + 8 * k));
        at.push(words + 40 + w);
        at.push(words + 40 + 2 * w);
        for (v, at) in [
            code,
            captures,
            size,
            align,
            arg,
            out,
            err,
            drop,
            err_drop,
            err_vtables,
        ]
        .into_iter()
        .zip(at)
        {
            self.b.ins().store(flags, v, spec, at as i32);
        }
        Ok(spec)
    }

    /// Writes the prelude's `Closed`, tagged, at `buf`.
    fn write_closed(&mut self, buf: ir::Value) -> Result<(), String> {
        let closed = self.c.prelude_ty(Lang::Closed)?;
        self.write_error(buf, Val::Unit, &closed)
    }

    /// Writes, tagged at `buf`, the prelude's `Trapped` for the trap an isolated scope failed
    /// with: its class and where it was, as `file:line:column`.
    fn write_trapped(&mut self, buf: ir::Value) -> Result<(), String> {
        let trapped = self.c.prelude_ty(Lang::Trapped)?;
        let l = self.layout(&trapped)?;
        let Shape::Fields(fs) = &l.shape else {
            return Err("the prelude's `Trapped`".to_string());
        };
        let fs = fs.clone();
        let items = self.c.items;
        let from_str = (moddil_mir::Helper::StringFromStr.func(items))
            .ok_or("the prelude's `String::from_str`")?;
        let (id, params, ret) = self.c.declare_fn(from_str, &[])?;
        let tag = self
            .b
            .ins()
            .iconst(types::I64, i64::from(trapped.adt().unwrap_or(0)));
        let flags = ir::MemFlagsData::trusted();
        self.b.ins().store(flags, tag, buf, 0);
        for (which, (off, ty)) in fs.iter().enumerate() {
            let len = self.slot(&Layout {
                size: 8,
                align: 8,
                shape: Shape::Scalar(Scalar::I64),
                niche: None,
            });
            let which = self.b.ins().iconst(types::I32, which as i64);
            let p = self
                .rt_call(RtFn::Trapped, &[which, len])
                .expect("an address");
            let n = self.b.ins().load(types::I64, flags, len, 0);
            let w = self.wide(p, n);
            let at = self.offset(buf, ERROR_VALUE + off);
            let dest = PlaceRef::at(at, ty.clone());
            let vals = self.pass_value(Val::Mem(w), &params[0])?;
            let span = self.span;
            self.emit_call(Run::Direct(id, ret.clone()), vals, Some(&dest), span)?;
        }
        Ok(())
    }

    /// A destructor the scheduler runs: of a `Task` (given up without a `join`), a `Sender` or
    /// a `Receiver`, at `addr`, whose type has the arguments `targs`.
    pub(super) fn native_drop(
        &mut self,
        handle: Handle,
        addr: ir::Value,
        targs: &[Ty],
    ) -> Result<(), String> {
        let id = self
            .b
            .ins()
            .load(types::I64, ir::MemFlagsData::trusted(), addr, 0);
        match handle {
            Handle::Task => {
                let st = self.rt_call(RtFn::Detach, &[id]).expect("a status");
                self.passed_on(st)?;
            }
            Handle::Sender => {
                self.rt_call(RtFn::DropSender, &[id]);
            }
            // What the channel holds is dropped (`task.channel.2`).
            Handle::Receiver => {
                let t = targs
                    .first()
                    .cloned()
                    .ok_or("a receiver without its type")?;
                let d = self.drop_fn(&t)?;
                let st = self
                    .rt_call(RtFn::DropReceiver, &[id, d])
                    .expect("a status");
                self.passed_on(st)?;
            }
        }
        Ok(())
    }

    /// The runtime's operation `op`, its result written to `d`.
    pub(super) fn runtime_op(
        &mut self,
        op: RuntimeOp,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef,
        range: TextRange,
        catch: &Option<(Place, moddil_mir::BlockId)>,
    ) -> Result<(), String> {
        match op {
            RuntimeOp::Os(op) => self.os(op, args, d),
            RuntimeOp::Gpu(op) => self.gpu(op, targs, args, d),
            RuntimeOp::Alloc(op) => self.alloc_op(op, args, d),
            RuntimeOp::Catch(op) => self.catch_op(op, args, d),
            RuntimeOp::Task(op) => self.task(op, targs, args, d, range, catch),
        }
    }

    /// The two words of the `&dyn Alloc` or `&dyn Logger` that `o` is, as numbers: its data
    /// and its vtable.
    fn dyn_words(&mut self, o: &Operand) -> Result<[ir::Value; 2], String> {
        let Val::Mem(w) = self.operand(o)? else {
            return Err("an allocator not as a `&dyn Alloc`".to_string());
        };
        let data = self.load_word(w, 0);
        let vt = self.load_word(w, self.wide_at(wide::META));
        Ok([self.int_of(data), self.int_of(vt)])
    }

    /// The operation `op` on the allocators (`alloc.with.1`) and loggers (`obs.log.2`) in
    /// scope, on the ranges allocators own (`alloc.claim.1`), or on memory, its result written
    /// to `d`.
    fn alloc_op(&mut self, op: AllocOp, args: &[Operand], d: &PlaceRef) -> Result<(), String> {
        match op {
            AllocOp::Push | AllocOp::LoggerPush | AllocOp::TracerPush | AllocOp::MeterPush => {
                let f = match op {
                    AllocOp::Push => RtFn::AllocPush,
                    AllocOp::LoggerPush => RtFn::LoggerPush,
                    AllocOp::TracerPush => RtFn::TracerPush,
                    _ => RtFn::MeterPush,
                };
                let [data, vt] = self.dyn_words(&args[0])?;
                self.rt_call(f, &[data, vt]);
            }
            AllocOp::PushNone => {
                let zero = self.b.ins().iconst(types::I64, 0);
                self.rt_call(RtFn::AllocPush, &[zero, zero]);
            }
            AllocOp::Pop => {
                self.rt_call(RtFn::AllocPop, &[]);
            }
            AllocOp::LoggerPop => {
                self.rt_call(RtFn::LoggerPop, &[]);
            }
            AllocOp::TracerPop => {
                self.rt_call(RtFn::TracerPop, &[]);
            }
            AllocOp::MeterPop => {
                self.rt_call(RtFn::MeterPop, &[]);
            }
            // The trace the task is in (`obs.trace.1`).
            AllocOp::TraceSet => {
                let high = self.value(&args[0])?;
                let low = self.value(&args[1])?;
                self.rt_call(RtFn::TraceSet, &[high, low]);
            }
            AllocOp::TracePart => {
                let which = self.value(&args[0])?;
                let v = self.rt_call(RtFn::TracePart, &[which]).expect("a half");
                self.write(d, Val::Scalar(v))?;
            }
            AllocOp::TraceFresh => {
                let v = self.rt_call(RtFn::TraceFresh, &[]).expect("a half");
                self.write(d, Val::Scalar(v))?;
            }
            // The spans the task is in (`obs.span.1`).
            AllocOp::SpanPush => {
                let Val::Mem(w) = self.operand(&args[0])? else {
                    return Err("a span's name not as a `&str`".to_string());
                };
                let p = self.load_word(w, 0);
                let n = self.load_len(w, self.wide_at(wide::META));
                let id = self.rt_call(RtFn::SpanPush, &[p, n]).expect("its number");
                self.write(d, Val::Scalar(id))?;
            }
            AllocOp::SpanPop => {
                self.rt_call(RtFn::SpanPop, &[]);
            }
            AllocOp::SpanTop => {
                let id = self.rt_call(RtFn::SpanTop, &[]).expect("a span's number");
                self.write(d, Val::Scalar(id))?;
            }
            AllocOp::Top | AllocOp::LoggerTop | AllocOp::TracerTop | AllocOp::MeterTop => {
                let f = match op {
                    AllocOp::Top => RtFn::AllocTop,
                    AllocOp::LoggerTop => RtFn::LoggerTop,
                    AllocOp::TracerTop => RtFn::TracerTop,
                    _ => RtFn::MeterTop,
                };
                let a = self.addr_of(d)?;
                self.rt_call(f, &[a]);
            }
            AllocOp::RangeAdd => {
                let p = self.range_start(&args[0])?;
                let len = self.value(&args[1])?;
                let [data, vt] = self.dyn_words(&args[2])?;
                self.rt_call(RtFn::RangeAdd, &[p, len, data, vt]);
            }
            AllocOp::RangeRemove => {
                let p = self.range_start(&args[0])?;
                self.rt_call(RtFn::RangeRemove, &[p]);
            }
            AllocOp::RangeOwner => {
                let p = self.range_start(&args[0])?;
                let a = self.addr_of(d)?;
                self.rt_call(RtFn::RangeOwner, &[p, a]);
            }
            AllocOp::RangeOwn => {
                let p = self.range_start(&args[0])?;
                let [data, vt] = self.dyn_words(&args[1])?;
                self.rt_call(RtFn::RangeOwn, &[p, data, vt]);
            }
            AllocOp::RawAlloc => {
                let size = self.value(&args[0])?;
                let align = self.value(&args[1])?;
                let p = self
                    .rt_call(RtFn::Alloc, &[size, align])
                    .expect("an address");
                return self.write(d, Val::Scalar(p));
            }
            AllocOp::RawTryAlloc => {
                let size = self.value(&args[0])?;
                let align = self.value(&args[1])?;
                let p = self
                    .rt_call(RtFn::TryAlloc, &[size, align])
                    .expect("an address");
                return self.write(d, Val::Scalar(p));
            }
            AllocOp::RawFree => {
                let p = self.value(&args[0])?;
                let size = self.value(&args[1])?;
                let align = self.value(&args[2])?;
                self.rt_call(RtFn::Free, &[p, size, align]);
            }
            AllocOp::RawMove => {
                let dst = self.value(&args[0])?;
                let src = self.value(&args[1])?;
                let n = self.value(&args[2])?;
                self.rt_call(RtFn::Memmove, &[dst, src, n]);
            }
        }
        Ok(())
    }

    /// The address a range of an allocator's starts at, `o`, as a number.
    fn range_start(&mut self, o: &Operand) -> Result<ir::Value, String> {
        let p = self.value(o)?;
        Ok(self.int_of(p))
    }

    /// A `catch` arm's operation `op` (`err.suppressed.1`), its result written to `d`.
    fn catch_op(&mut self, op: CatchOp, args: &[Operand], d: &PlaceRef) -> Result<(), String> {
        match op {
            CatchOp::Begin => {
                self.rt_call(RtFn::CatchBegin, &[]);
                Ok(())
            }
            CatchOp::End => {
                self.rt_call(RtFn::CatchEnd, &[]);
                Ok(())
            }
            CatchOp::SuppressedCount | CatchOp::NoteCount => {
                let f = match op {
                    CatchOp::SuppressedCount => RtFn::SuppressedCount,
                    _ => RtFn::NoteCount,
                };
                let of = self.value(&args[0])?;
                let n = self.rt_call(f, &[of]).expect("a count");
                self.write(d, Val::Scalar(n))
            }
            CatchOp::SuppressedAt | CatchOp::NoteAt => {
                let f = match op {
                    CatchOp::SuppressedAt => RtFn::SuppressedAt,
                    _ => RtFn::NoteAt,
                };
                let i = self.value(&args[0])?;
                let a = self.addr_of(d)?;
                self.rt_call(f, &[i, a]);
                Ok(())
            }
        }
    }

    /// The scheduler's operation `op` (`task.scope.1`), its result written to `d`.
    fn task(
        &mut self,
        op: TaskOp,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef,
        range: TextRange,
        catch: &Option<(Place, moddil_mir::BlockId)>,
    ) -> Result<(), String> {
        let flags = ir::MemFlagsData::trusted();
        let ptr = self.ptr();
        match op {
            TaskOp::InstallRuntime => {
                let seed = self.value(&args[0])?;
                let workers = self.value(&args[1])?;
                self.rt_call(RtFn::InstallRuntime, &[seed, workers]);
                Ok(())
            }
            TaskOp::Parallel => {
                let p = self.rt_call(RtFn::Parallel, &[]).expect("whether");
                self.write(d, Val::Scalar(p))
            }
            TaskOp::HashSeed => {
                let s = self.rt_call(RtFn::HashSeed, &[]).expect("a seed");
                self.write(d, Val::Scalar(s))
            }
            TaskOp::TestSetting => {
                let i = self.value(&args[0])?;
                let n = (self.rt_call(RtFn::TestSetting, &[i])).expect("a number");
                self.write(d, Val::Scalar(n))
            }
            TaskOp::TaskId => {
                let t = match self.c.rt.running() {
                    // The word, unless it holds no task's number (under the parallel runtime,
                    // whose tasks run at once): then the call, which gives the thread's.
                    Some(data) => {
                        let gv = self.c.module.declare_data_in_func(data, self.b.func);
                        let at = self.b.ins().symbol_value(ptr, gv);
                        let word = self.b.ins().atomic_load(types::I64, flags, at);
                        let call = self.b.create_block();
                        let done = self.b.create_block();
                        self.b.append_block_param(done, types::I64);
                        let none = self.b.ins().icmp_imm_s(IntCC::Equal, word, NO_TASK);
                        self.b.ins().brif(none, call, &[], done, &[word.into()]);
                        self.b.switch_to_block(call);
                        self.b.seal_block(call);
                        let t = self.rt_call(RtFn::TaskId, &[]).expect("a task's number");
                        self.b.ins().jump(done, &[t.into()]);
                        self.b.switch_to_block(done);
                        self.b.seal_block(done);
                        self.b.block_params(done)[0]
                    }
                    None => self.rt_call(RtFn::TaskId, &[]).expect("a task's number"),
                };
                self.write(d, Val::Scalar(t))
            }
            // A value dropped in another task (`__drop_in`): passed to the runtime as a send's is.
            TaskOp::DropIn => {
                let owner = self.value(&args[0])?;
                let t = targs.first().cloned().ok_or("a value without its type")?;
                let l = self.layout(&t)?;
                let v = self.operand(&args[1])?;
                let tmp = self.slot(&l);
                let at = PlaceRef::at(tmp, t.clone());
                self.write(&at, v)?;
                let n = self.b.ins().iconst(types::I64, i64::from(l.size));
                let drop = self.drop_fn(&t)?;
                let st = self
                    .rt_call(RtFn::DropIn, &[owner, tmp, n, drop])
                    .expect("a status");
                self.passed_on(st)
            }
            TaskOp::ExecutorOfTask => {
                let e = self
                    .rt_call(RtFn::ExecutorOfTask, &[])
                    .expect("an executor");
                self.write(d, Val::Scalar(e))
            }
            TaskOp::ExecutorWorkers => {
                let e = self.value(&args[0])?;
                let n = self.rt_call(RtFn::ExecutorWorkers, &[e]).expect("a count");
                self.write(d, Val::Scalar(n))
            }
            TaskOp::ExecutorNew => {
                let vals = args
                    .iter()
                    .map(|a| self.value(a))
                    .collect::<Result<Vec<_>, _>>()?;
                let e = self.rt_call(RtFn::ExecutorNew, &vals).expect("an executor");
                self.write(d, Val::Scalar(e))
            }
            TaskOp::ScopeOpen => {
                let isolated = self.value(&args[0])?;
                let on = self.value(&args[1])?;
                let s = self
                    .rt_call(RtFn::ScopeOpen, &[isolated, on])
                    .expect("a scope");
                self.write(d, Val::Scalar(s))
            }
            TaskOp::ScopeRun => {
                let sty = self.operand_ty(&args[0])?;
                let scope = self.operand(&args[0])?;
                let Val::Scalar(sp) = scope else {
                    return Err("a scope not by borrow".to_string());
                };
                let id = self.handle_id(scope, &sty)?;
                let spec = self.task_spec(&args[1], sp)?;
                let out = self.result_room(d)?;
                let buf = self.error_buffer(catch)?;
                let (site, tracked) = self.task_site(range);
                let st = self
                    .rt_call(RtFn::ScopeRun, &[id, spec, out, buf, site, tracked])
                    .expect("a status");
                // 4: an isolated scope that trapped fails with `Trapped`.
                let trapped = self.b.create_block();
                let other = self.b.create_block();
                let is = self.b.ins().icmp_imm_s(IntCC::Equal, st, 4);
                self.b.ins().brif(is, trapped, &[], other, &[]);
                self.b.switch_to_block(trapped);
                let two = self.b.ins().iconst(types::I8, 2);
                let join = self.b.create_block();
                self.b.append_block_param(join, types::I8);
                self.b.ins().jump(join, &[ir::BlockArg::Value(two)]);
                self.b.switch_to_block(other);
                self.b.ins().jump(join, &[ir::BlockArg::Value(st)]);
                self.b.switch_to_block(join);
                let st2 = self.b.block_params(join)[0];
                // Whether the error is to be built (it was a trap).
                let built = self.b.ins().icmp_imm_s(IntCC::Equal, st, 4);
                self.task_status(st2, catch, buf, Before::Trapped(built))?;
                // A result moved from another task takes its `Rc`s' bias (`rc.task.2`).
                self.rebias(out, &d.ty)?;
                self.result_into(d, out)
            }
            TaskOp::Spawn => {
                let sty = self.operand_ty(&args[0])?;
                let scope = self.operand(&args[0])?;
                let id = self.handle_id(scope, &sty)?;
                let zero = self.b.ins().iconst(types::I64, 0);
                let spec = self.task_spec(&args[1], zero)?;
                // The executor's number, its one field.
                let on = match self.operand(&args[2])? {
                    Val::Scalar(v) => v,
                    Val::Mem(a) => self.b.ins().load(types::I64, flags, a, 0),
                    _ => return Err("an executor not as a number".to_string()),
                };
                let t = self.rt_call(RtFn::Spawn, &[id, spec, on]).expect("a task");
                let a = self.addr_of(d)?;
                self.b.ins().store(flags, t, a, 0);
                Ok(())
            }
            TaskOp::Stop => {
                let sty = self.operand_ty(&args[0])?;
                let scope = self.operand(&args[0])?;
                let id = self.handle_id(scope, &sty)?;
                self.rt_call(RtFn::Stop, &[id]);
                Ok(())
            }
            TaskOp::Join => {
                let tty = self.operand_ty(&args[0])?;
                let task = self.operand(&args[0])?;
                let id = self.handle_id(task, &tty)?;
                let out = self.result_room(d)?;
                let buf = self.error_buffer(catch)?;
                let (site, tracked) = self.task_site(range);
                let st = self
                    .rt_call(RtFn::Join, &[id, out, buf, site, tracked])
                    .expect("a status");
                self.task_status(st, catch, buf, Before::Nothing)?;
                self.rebias(out, &d.ty)?;
                self.result_into(d, out)
            }
            TaskOp::YieldNow | TaskOp::StopRequested => {
                let f = match op {
                    TaskOp::YieldNow => RtFn::YieldNow,
                    _ => RtFn::StopRequested,
                };
                let (site, tracked) = self.task_site(range);
                let st = self.rt_call(f, &[site, tracked]).expect("a status");
                let null = self.b.ins().iconst(ptr, 0);
                self.task_status(st, catch, null, Before::Nothing)
            }
            // A sync cell's wait (`task.park.1`).
            TaskOp::Park => {
                let p = self.value(&args[0])?;
                let expected = self.value(&args[1])?;
                let holder = self.value(&args[2])?;
                let (site, tracked) = self.task_site(range);
                let st = self
                    .rt_call(RtFn::Park, &[p, expected, holder, site, tracked])
                    .expect("a status");
                let null = self.b.ins().iconst(ptr, 0);
                self.task_status(st, catch, null, Before::Nothing)
            }
            TaskOp::Unpark => {
                let p = self.value(&args[0])?;
                let n = self.value(&args[1])?;
                let woken = self.rt_call(RtFn::Unpark, &[p, n]).expect("a count");
                self.write(d, Val::Scalar(woken))
            }
            // A channel's end the running task was moved (`task.sched.1`).
            TaskOp::Held => {
                let c = self.value(&args[0])?;
                let sends = self.value(&args[1])?;
                let lent = self.value(&args[2])?;
                self.rt_call(RtFn::ChanHeld, &[c, sends, lent]);
                Ok(())
            }
            TaskOp::Elapsed => {
                let now = self.rt_call(RtFn::Elapsed, &[]).expect("a time");
                self.write(d, Val::Scalar(now))
            }
            // A timer's channel (`task.timer.1`): its id is the `Receiver`'s.
            TaskOp::Timer => {
                let n = self.value(&args[0])?;
                let c = self.rt_call(RtFn::Timer, &[n]).expect("a channel");
                let a = self.addr_of(d)?;
                self.b.ins().store(flags, c, a, 0);
                Ok(())
            }
            TaskOp::Channel => {
                let n = self.value(&args[0])?;
                let zero = self.b.ins().iconst(types::I64, 0);
                let ok = self.b.ins().icmp(IntCC::SignedGreaterThanOrEqual, n, zero);
                self.check(ok, TrapClass::CapacityExceeded, range)?;
                let c = self.rt_call(RtFn::Channel, &[n]).expect("a channel");
                let a = self.addr_of(d)?;
                let l = self.layout(&d.ty)?;
                if let Shape::Fields(fs) = &l.shape {
                    for (off, _) in fs.clone() {
                        self.b.ins().store(flags, c, a, off as i32);
                    }
                }
                Ok(())
            }
            TaskOp::Clone => {
                let sty = self.operand_ty(&args[0])?;
                let sender = self.operand(&args[0])?;
                let id = self.handle_id(sender, &sty)?;
                self.rt_call(RtFn::CloneSender, &[id]);
                let a = self.addr_of(d)?;
                self.b.ins().store(flags, id, a, 0);
                Ok(())
            }
            TaskOp::Send => {
                let sty = self.operand_ty(&args[0])?;
                let sender = self.operand(&args[0])?;
                let id = self.handle_id(sender, &sty)?;
                let t = targs.first().cloned().ok_or("a sender without its type")?;
                let l = self.layout(&t)?;
                let v = self.operand(&args[1])?;
                let tmp = self.slot(&l);
                let at = PlaceRef::at(tmp, t.clone());
                self.write(&at, v)?;
                let n = self.b.ins().iconst(types::I64, i64::from(l.size));
                let drop = self.drop_fn(&t)?;
                let buf = self.error_buffer(catch)?;
                let (site, tracked) = self.task_site(range);
                let st = self
                    .rt_call(RtFn::Send, &[id, tmp, n, drop, site, tracked])
                    .expect("a status");
                self.task_status(st, catch, buf, Before::Closed)
            }
            TaskOp::Recv => {
                let rty = self.operand_ty(&args[0])?;
                let receiver = self.operand(&args[0])?;
                let id = self.handle_id(receiver, &rty)?;
                let (site, tracked) = self.task_site(range);
                self.receive(d, |lw, out| {
                    lw.rt_call(RtFn::Recv, &[id, out, site, tracked])
                        .expect("a status")
                })
            }
        }
    }

    /// Memory for a result of `d`'s type: `d`'s own, or a slot to copy from after.
    fn result_room(&mut self, d: &PlaceRef) -> Result<ir::Value, String> {
        if let Some(a) = d.addr {
            return Ok(a);
        }
        let l = self.layout(&d.ty)?;
        Ok(self.slot(&l))
    }

    /// The result at `out` into `d`, if `d` is not in memory there already.
    fn result_into(&mut self, d: &PlaceRef, out: ir::Value) -> Result<(), String> {
        if d.addr == Some(out) {
            return Ok(());
        }
        let v = self.take_at(out, &d.ty)?;
        self.write(d, v)
    }

    /// An `Option<T>` into `d` from a receive: `get` writes a value at its argument and gives
    /// 0 (`Some`), 5 (`None`), 3 (unwind) or 1 (a trap).
    fn receive(
        &mut self,
        d: &PlaceRef,
        get: impl FnOnce(&mut Self, ir::Value) -> ir::Value,
    ) -> Result<(), String> {
        let l = self.layout(&d.ty)?;
        let Shape::Enum { tag, variants } = &l.shape else {
            return Err(format!("a receive into a `{}`", d.ty));
        };
        let (tag, payload, ty) = (tag.clone(), variants[1][0].0, variants[1][0].1.clone());
        let a = self.addr_of(d)?;
        let out = self.offset(a, payload);
        let st = get(self, out);
        let some = self.b.create_block();
        let not = self.b.create_block();
        let none = self.b.create_block();
        let other = self.b.create_block();
        let join = self.b.create_block();
        self.b.ins().brif(st, not, &[], some, &[]);
        self.b.switch_to_block(some);
        self.set_variant(a, &tag, 1);
        // A value received from another task takes its `Rc`s' bias (`rc.task.2`).
        self.rebias(out, &ty)?;
        self.b.ins().jump(join, &[]);
        self.b.switch_to_block(not);
        let is = self.b.ins().icmp_imm_s(IntCC::Equal, st, 5);
        self.b.ins().brif(is, none, &[], other, &[]);
        self.b.switch_to_block(none);
        self.set_variant(a, &tag, 0);
        self.b.ins().jump(join, &[]);
        self.b.switch_to_block(other);
        self.not_returned(st)?;
        self.b.switch_to_block(join);
        Ok(())
    }

    /// A `select` terminator (`task.select.1`): waits until an arm's operation is ready, does
    /// it (its result, or its error and that it failed, into the arm's places), and gives the
    /// arm's index to `d`.
    pub(super) fn select(
        &mut self,
        list: &[SelectArm],
        d: &PlaceRef,
        range: TextRange,
    ) -> Result<(), String> {
        let flags = ir::MemFlagsData::trusted();
        // An arm on a `#[selectable]` function waits for the runtimes (`task.select.3`).
        if list.iter().any(|a| a.op == SelectOp::Stub) {
            self.trap(TrapClass::Unimplemented, range)?;
            // What follows is never reached.
            let dead = self.b.create_block();
            self.b.switch_to_block(dead);
            return Ok(());
        }
        let n = list.len() as u32;
        let ops = self.slot(&Layout {
            size: 16 * n.max(1),
            align: 8,
            shape: Shape::Wide,
            niche: None,
        });
        let mut ids = Vec::new();
        for (k, a) in list.iter().enumerate() {
            // A wait for a receiver to be ready (`task.select.5`) is a receive's, to the
            // runtime.
            let kind = self.b.ins().iconst(types::I64, a.op.code());
            let id = if a.op == SelectOp::Stop {
                self.b.ins().iconst(types::I64, 0)
            } else {
                let ty = self.operand_ty(&a.handle)?;
                let v = self.operand(&a.handle)?;
                self.handle_id(v, &ty)?
            };
            self.b.ins().store(flags, kind, ops, 16 * k as i32);
            self.b.ins().store(flags, id, ops, 16 * k as i32 + 8);
            ids.push(id);
        }
        let count = self.b.ins().iconst(types::I64, i64::from(n));
        let (site, tracked) = self.task_site(range);
        let chosen = self
            .rt_call(RtFn::Select, &[count, ops, site, tracked])
            .expect("an index");
        // -1: a trap; -3: unwind.
        let ok = self.b.create_block();
        let bad = self.b.create_block();
        let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, chosen, 0);
        self.b.ins().brif(neg, bad, &[], ok, &[]);
        self.b.switch_to_block(bad);
        let st = self.b.ins().ineg(chosen);
        let st = self.b.ins().ireduce(types::I8, st);
        self.not_returned(st)?;
        self.b.switch_to_block(ok);
        let join = self.b.create_block();
        for (k, a) in list.iter().enumerate() {
            let yes = self.b.create_block();
            let no = self.b.create_block();
            let is = self.b.ins().icmp_imm_s(IntCC::Equal, chosen, k as i64);
            self.b.ins().brif(is, yes, &[], no, &[]);
            self.b.switch_to_block(yes);
            let result = self.place(&a.result)?;
            let id = ids[k];
            let fail = |lw: &mut Self, buf: ir::Value, error: &Place, failed: &Place| {
                lw.read_error(buf, error)?;
                let t = lw.b.ins().iconst(types::I8, 1);
                let f = lw.place(failed)?;
                lw.write(&f, Val::Scalar(t))
            };
            match a.op {
                SelectOp::Recv => {
                    self.receive(&result, |lw, out| {
                        lw.rt_call(RtFn::RecvNow, &[id, out]).expect("a status")
                    })?;
                }
                SelectOp::Send => {
                    // The value, held as `Some`, is sent, or dropped: either way it is gone,
                    // and its place is left `None`.
                    let p = a.send.clone().ok_or("a send arm's value")?;
                    let held = self.place(&p)?;
                    let pr = self.place(&p.downcast(1).field(0))?;
                    let l = self.layout(&pr.ty)?;
                    let at = self.addr_or_dangling(&pr)?;
                    let size = self.b.ins().iconst(types::I64, i64::from(l.size));
                    let drop = self.drop_fn(&pr.ty)?;
                    let (site, tracked) = self.task_site(range);
                    let st = self
                        .rt_call(RtFn::SendNow, &[id, at, size, drop, site, tracked])
                        .expect("a status");
                    let option = self.c.items.lang(Lang::Option).ok_or("no `Option`")?;
                    let none = AggregateKind::Adt {
                        adt: option,
                        variant: 0,
                        path: self.c.items.adts[option as usize].path(0),
                    };
                    self.aggregate(&held, &none, &[])?;
                    // 2: closed; 1 or 3: a trap, or unwinding, while it waited for its
                    // rendezvous.
                    let closed = self.b.create_block();
                    let sent = self.b.create_block();
                    let not = self.b.create_block();
                    let other = self.b.create_block();
                    self.b.ins().brif(st, not, &[], sent, &[]);
                    self.b.switch_to_block(not);
                    let is = self.b.ins().icmp_imm_s(IntCC::Equal, st, 2);
                    self.b.ins().brif(is, closed, &[], other, &[]);
                    self.b.switch_to_block(other);
                    self.not_returned(st)?;
                    self.b.switch_to_block(closed);
                    let er = self.place(&a.error)?;
                    let room = self.error_room(&er.ty)?;
                    let buf = self.slot(&Layout {
                        size: room,
                        align: 8,
                        shape: Shape::Wide,
                        niche: None,
                    });
                    self.write_closed(buf)?;
                    fail(self, buf, &a.error, &a.failed)?;
                    self.b.ins().jump(sent, &[]);
                    self.b.switch_to_block(sent);
                }
                SelectOp::Join => {
                    let out = self.result_room(&result)?;
                    let er = self.place(&a.error)?;
                    let room = self.error_room(&er.ty)?;
                    let buf = self.slot(&Layout {
                        size: room,
                        align: 8,
                        shape: Shape::Wide,
                        niche: None,
                    });
                    let st = self
                        .rt_call(RtFn::JoinNow, &[id, out, buf])
                        .expect("a status");
                    let done = self.b.create_block();
                    let not = self.b.create_block();
                    let failed = self.b.create_block();
                    let other = self.b.create_block();
                    self.b.ins().brif(st, not, &[], done, &[]);
                    self.b.switch_to_block(not);
                    let is = self.b.ins().icmp_imm_s(IntCC::Equal, st, 2);
                    self.b.ins().brif(is, failed, &[], other, &[]);
                    self.b.switch_to_block(failed);
                    fail(self, buf, &a.error, &a.failed)?;
                    let after = self.b.create_block();
                    self.b.ins().jump(after, &[]);
                    self.b.switch_to_block(other);
                    self.not_returned(st)?;
                    self.b.switch_to_block(done);
                    self.rebias(out, &result.ty)?;
                    self.result_into(&result, out)?;
                    self.b.ins().jump(after, &[]);
                    self.b.switch_to_block(after);
                }
                // Ready, or asked to stop: nothing is written.
                SelectOp::Ready | SelectOp::Stop | SelectOp::Stub => {}
            }
            self.b.ins().jump(join, &[]);
            self.b.switch_to_block(no);
        }
        self.b.ins().jump(join, &[]);
        self.b.switch_to_block(join);
        self.write(d, Val::Scalar(chosen))
    }
}
