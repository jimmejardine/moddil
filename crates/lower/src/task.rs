//! Tasks, scopes, channels and `select`: the scheduler's operations, through the runtime.

use moddil_cast::Fit;
use moddil_mir::CompileError;
use std::sync::Arc;

use moddil_layout::{ERROR_VALUE, Scalar, Shape};
use moddil_mir::{
    AggregateKind, BlockId, Handle, Helper, Instance, Operand, Place, SelectArm, SelectOp, Site,
    TaskOp, TrapClass,
};
use moddil_rt::{NO_TASK, RtFn};
use moddil_sema::{LangType, Ty};
use moddil_syntax::TextRange;

use crate::{
    Assigns, Calls, Cmp, Drops, Emit, Errors, Home, Hosted, Ir, Operands, PlaceRef, Places, Run,
    Val,
};

/// Where a call's error goes, and the block that takes it.
pub type Catch = Option<(Place, BlockId)>;

/// The error a task operation's failure is, written into the buffer before its error edge takes
/// it: the runtime's own (already there), `Closed`, or (if it was a trap) `Trapped`.
enum Before<I: Ir> {
    Nothing,
    Closed,
    Trapped(I::Cond),
}

/// Ends the block after `status` of a task operation: where it goes on for a status 0, and for
/// a status 2, failed. Anything else is passed on ([`Emit::not_returned`]).
fn done_or_failed<'a, 'db: 'a, E: Emit<'a, 'db>>(lw: &mut E, status: E::V) -> (E::Block, E::Block) {
    let (done, not) = (lw.new_block(), lw.new_block());
    let (failed, other) = (lw.new_block(), lw.new_block());
    let zero = lw.cmp_int(Cmp::Eq, status, 0);
    lw.branch(zero, done, not);
    lw.begin(not);
    let two = lw.cmp_int(Cmp::Eq, status, 2);
    lw.branch(two, failed, other);
    lw.begin(other);
    lw.not_returned(status);
    (done, failed)
}

/// Goes on after a task operation's `status`: 0 returned; 2 failed, its error in `buf` (or to
/// be written first, by `before`), to the error edge; 3 unwinds; anything else traps.
fn task_status<'a, 'db: 'a, E: Emit<'a, 'db>>(
    lw: &mut E,
    status: E::V,
    catch: &Catch,
    buf: E::V,
    before: &Before<E>,
) -> Result<(), CompileError> {
    let Some((p, edge)) = catch else {
        lw.passed_on(status);
        return Ok(());
    };
    let (ok, failed) = done_or_failed(lw, status);
    lw.begin(failed);
    match before {
        Before::Nothing => {}
        Before::Closed => lw.write_closed(buf)?,
        Before::Trapped(built) => {
            let (yes, done) = (lw.new_block(), lw.new_block());
            lw.branch(*built, yes, done);
            lw.begin(yes);
            lw.write_trapped(buf)?;
            lw.jump(done);
            lw.begin(done);
        }
    }
    lw.read_error(buf, p)?;
    let e = lw.block(*edge)?;
    lw.jump(e);
    lw.begin(ok);
    Ok(())
}

/// The scheduler's operations.
pub trait Tasks<'a, 'db: 'a>: Emit<'a, 'db> {
    /// The site a suspending operation deadlocks at, and whether its code is tracked.
    fn task_site(&mut self, range: TextRange) -> (Self::V, Self::V) {
        let cx = self.cx();
        let (range, file, tracked) = (cx.in_call.unwrap_or(range), cx.file, cx.tracked);
        let site = self.site(Site::Trap(TrapClass::Deadlock, file, range, None));
        (site, self.byte(u8::from(tracked)))
    }

    /// The handle's number at a borrow of a scope, task, sender or receiver `o`, through any
    /// borrows of it.
    fn handle_id(&mut self, o: &Operand) -> Result<Self::V, CompileError> {
        let ty = self.operand_ty(o)?;
        let (mut p, mut t) = match (self.operand(o)?, &ty) {
            (Val::Scalar(p), Ty::Ref(_, inner)) => (self.as_ptr(p), &**inner),
            (Val::Mem(a), _) => return Ok(self.load(Scalar::I64, a, 0)),
            _ => {
                return Err(CompileError::unsupported(format!(
                    "a handle of type `{ty}`"
                )));
            }
        };
        while let Ty::Ref(_, inner) = t {
            p = self.load_word(p, 0);
            t = &**inner;
        }
        Ok(self.load(Scalar::I64, p, 0))
    }

    /// A buffer for the error that goes to error place `p`.
    fn error_buffer(&mut self, p: &Place) -> Result<Self::V, CompileError> {
        let ty = self.place(p)?.ty;
        let size = self.error_room(&ty)?;
        Ok(self.scratch(size))
    }

    /// The same of a call with an error edge (`catch`), or null.
    fn caught_error(&mut self, catch: &Catch) -> Result<Self::V, CompileError> {
        match catch {
            Some((p, _)) => self.error_buffer(p),
            None => Ok(self.null()),
        }
    }

    /// Memory for a result of `d`'s type: `d`'s own, or a slot to copy from after.
    fn result_room(&mut self, d: &PlaceRef<Self>) -> Result<Self::V, CompileError> {
        if let Home::At(a) = d.home {
            return Ok(a);
        }
        let l = self.layout(&d.ty)?;
        Ok(self.slot(&l))
    }

    /// The result another task left at `out` into `d`, if `d` is not in memory there already.
    /// It takes its `Rc`s' bias (`rc.task.2`).
    fn result_into(&mut self, d: &PlaceRef<Self>, out: Self::V) -> Result<(), CompileError> {
        self.rebias(out, &d.ty)?;
        if matches!(d.home, Home::At(_)) {
            return Ok(());
        }
        let v = self.take_at(out, &d.ty)?;
        self.write(d, v)
    }

    /// A value of type `t` to hand to the runtime, `o`, in a slot of its own: its address, its
    /// size and what drops it.
    fn handed_over(&mut self, o: &Operand, t: &Ty) -> Result<[Self::V; 3], CompileError> {
        let l = self.layout(t)?;
        let v = self.operand(o)?;
        let tmp = self.slot(&l);
        self.write(&PlaceRef::at(tmp, t.clone()), v)?;
        let n = self.int(i64::from(l.size));
        Ok([tmp, n, self.drop_fn(t)?])
    }

    /// A task's description for the runtime ([`moddil_rt::TaskSpec`]), in a slot: closure `f`,
    /// its captures copied to memory the task owns, with argument `arg`.
    fn task_spec(&mut self, f: &Operand, arg: Self::V) -> Result<Self::V, CompileError> {
        let ty = self.operand_ty(f)?;
        let Ty::Closure(c) = &ty else {
            return Err(CompileError::unsupported(format!("a task of type `{ty}`")));
        };
        let code = self.task_code(c)?;
        let body = self.declare(&Instance::closure(c))?;
        let ret = Self::result(&body).clone();
        let l = self.layout(&ty)?;
        let size = self.int(i64::from(l.size));
        let align = self.int(i64::from(l.align.max(1)));
        let captures = self
            .rt_call(RtFn::Alloc, &[size, align])
            .expect("an address");
        if let Val::Mem(a) = self.operand(f)? {
            self.copy(captures, a, l.size);
        }
        let out = self.layout(&ret)?.size;
        let drop = self.drop_fn(&ret)?;
        // The room its error takes, what drops it if it is suppressed (`err.suppressed.1`:
        // tagged, as an error set is, whatever its type), and its error set's members' `Error`
        // vtables, for the same.
        let (err, err_drop, err_vtables) = if c.fails == Ty::Never {
            (0, self.null(), self.null())
        } else {
            let fails = self.mono().concrete(&c.fails, &[]);
            let room = self.error_room(&fails)?;
            let set = match fails {
                t @ Ty::Errors(_) => t,
                t => Ty::Errors(Arc::from([t])),
            };
            (room, self.drop_fn(&set)?, self.kept_errors(&set)?)
        };
        // `moddil_rt::TaskSpec`: the code and the captures, words; the size, alignment, argument
        // and room for the result and the error, 64 bits each; the drop glues and the vtables, a
        // word each.
        let w = self.wb();
        let spec = self.scratch(80);
        self.store(code, spec, 0);
        self.store(captures, spec, w);
        let wide = (2 * w).next_multiple_of(8);
        let arg = self.as_int(arg);
        let (out, err) = (self.int(i64::from(out)), self.int(i64::from(err)));
        for (k, v) in [size, align, arg, out, err].into_iter().enumerate() {
            self.store(v, spec, wide + 8 * k.fit::<u32>());
        }
        for (k, v) in [drop, err_drop, err_vtables].into_iter().enumerate() {
            self.store(v, spec, wide + 40 + w * k.fit::<u32>());
        }
        Ok(spec)
    }

    /// The prelude's struct or enum `key`, as a type without arguments.
    fn prelude_ty(&self, key: LangType) -> Result<Ty, CompileError> {
        let name = key.name();
        let a = (self.items().lang(key))
            .ok_or_else(|| CompileError::unsupported(format!("the prelude's `{name}`")))?;
        Ok(Ty::Adt(a, name.into(), Arc::from([])))
    }

    /// Writes the prelude's `Closed`, tagged, at `buf`.
    fn write_closed(&mut self, buf: Self::V) -> Result<(), CompileError> {
        let closed = self.prelude_ty(LangType::Closed)?;
        self.write_error(buf, Val::Unit, &closed)
    }

    /// Writes, tagged at `buf`, the prelude's `Trapped` for the trap an isolated scope failed
    /// with: its class and where it was, as `file:line:column`.
    fn write_trapped(&mut self, buf: Self::V) -> Result<(), CompileError> {
        let trapped = self.prelude_ty(LangType::Trapped)?;
        let l = self.layout(&trapped)?;
        let Shape::Fields(fs) = &l.shape else {
            return Err(CompileError::unsupported("the prelude's `Trapped`"));
        };
        let from_str =
            (Helper::StringFromStr.func(self.items())).ok_or("the prelude's `String::from_str`")?;
        let f = self.declare_fn(from_str, &[])?;
        let tag = self.int(i64::from(moddil_layout::error_id(self.items(), &trapped)));
        self.store(tag, buf, 0);
        let span = self.cx().span;
        for (which, (off, ty)) in fs.iter().enumerate() {
            let len = self.scratch(8);
            let which = self.int32(which.fit::<u32>());
            let p = self
                .rt_call(RtFn::Trapped, &[which, len])
                .expect("an address");
            let n = self.load(Scalar::I64, len, 0);
            let w = self.wide(p, n);
            let at = self.offset(buf, ERROR_VALUE + off);
            let dest = PlaceRef::at(at, ty.clone());
            let vals = self.pass_value(Val::Mem(w), &Self::params(&f)[0])?;
            self.emit_call(Run::Direct(f.clone()), vals, Some(&dest), span)?;
        }
        Ok(())
    }

    /// A destructor the scheduler runs: of a `Task` (given up without a `join`), a `Sender` or a
    /// `Receiver`, at `addr`, whose type has the arguments `targs`.
    fn native_drop(
        &mut self,
        handle: Handle,
        addr: Self::V,
        targs: &[Ty],
    ) -> Result<(), CompileError> {
        let id = self.load(Scalar::I64, addr, 0);
        let status = match handle {
            Handle::Task => self.rt_call(RtFn::Detach, &[id]),
            Handle::Sender => {
                self.rt_call(RtFn::DropSender, &[id]);
                return Ok(());
            }
            // What the channel holds is dropped (`task.channel.2`).
            Handle::Receiver => {
                let t = targs.first().ok_or("a receiver without its type")?;
                let d = self.drop_fn(t)?;
                self.rt_call(RtFn::DropReceiver, &[id, d])
            }
        };
        self.passed_on(status.expect("a status"));
        Ok(())
    }

    /// The scheduler's operation `op` (`task.scope.1`), its result written to `d`.
    fn task(
        &mut self,
        op: TaskOp,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef<Self>,
        range: TextRange,
        catch: &Catch,
    ) -> Result<(), CompileError> {
        // Those the runtime does as they are.
        let f = match op {
            TaskOp::InstallRuntime => RtFn::InstallRuntime,
            TaskOp::Parallel => RtFn::Parallel,
            TaskOp::HashSeed => RtFn::HashSeed,
            TaskOp::TestSetting => RtFn::TestSetting,
            TaskOp::ExecutorOfTask => RtFn::ExecutorOfTask,
            TaskOp::ExecutorWorkers => RtFn::ExecutorWorkers,
            TaskOp::ExecutorNew => RtFn::ExecutorNew,
            TaskOp::ScopeOpen => RtFn::ScopeOpen,
            TaskOp::Unpark => RtFn::Unpark,
            // A channel's end the running task was moved (`task.sched.1`).
            TaskOp::Held => RtFn::ChanHeld,
            TaskOp::Elapsed => RtFn::Elapsed,
            TaskOp::TaskId => {
                let asked = |lw: &mut Self| lw.rt_call(RtFn::TaskId, &[]).expect("a task's number");
                let t = match self.running_task() {
                    // The word, unless it holds no task's number (under the parallel runtime,
                    // whose tasks run at once): then the call, which gives the thread's.
                    Some(at) => {
                        let word = self.atomic_load(&Ty::Int, Scalar::I64, at);
                        let some = self.cmp_int(Cmp::Ne, word, NO_TASK);
                        self.otherwise(some, word, asked)
                    }
                    None => asked(self),
                };
                return self.write(d, Val::Scalar(t));
            }
            // A value dropped in another task (`__drop_in`): passed to the runtime as a send's
            // is.
            TaskOp::DropIn => {
                let owner = self.value(&args[0])?;
                let t = targs.first().ok_or("a value without its type")?;
                let [at, n, drop] = self.handed_over(&args[1], t)?;
                let st = self
                    .rt_call(RtFn::DropIn, &[owner, at, n, drop])
                    .expect("a status");
                self.passed_on(st);
                return Ok(());
            }
            TaskOp::ScopeRun => {
                let Val::Scalar(scope) = self.operand(&args[0])? else {
                    return Err(CompileError::unsupported("a scope not by borrow"));
                };
                let id = self.handle_id(&args[0])?;
                let spec = self.task_spec(&args[1], scope)?;
                let out = self.result_room(d)?;
                let buf = self.caught_error(catch)?;
                let (site, tracked) = self.task_site(range);
                let st = self
                    .rt_call(RtFn::ScopeRun, &[id, spec, out, buf, site, tracked])
                    .expect("a status");
                // 4: an isolated scope that trapped fails with `Trapped`, which is to be built.
                let built = self.cmp_int(Cmp::Eq, st, 4);
                let failed = self.byte(2);
                let st = self.pick(built, failed, st);
                task_status(self, st, catch, buf, &Before::Trapped(built))?;
                return self.result_into(d, out);
            }
            TaskOp::Spawn => {
                let id = self.handle_id(&args[0])?;
                let zero = self.int(0);
                let spec = self.task_spec(&args[1], zero)?;
                // The executor's number, its one field.
                let on = match self.operand(&args[2])? {
                    Val::Scalar(v) => v,
                    Val::Mem(a) => self.load(Scalar::I64, a, 0),
                    Val::Unit => {
                        return Err(CompileError::unsupported("an executor not as a number"));
                    }
                };
                let t = self.rt_call(RtFn::Spawn, &[id, spec, on]).expect("a task");
                return self.handle_into(t, d);
            }
            TaskOp::Stop => {
                let id = self.handle_id(&args[0])?;
                self.rt_call(RtFn::Stop, &[id]);
                return Ok(());
            }
            TaskOp::Join => {
                let id = self.handle_id(&args[0])?;
                let out = self.result_room(d)?;
                let buf = self.caught_error(catch)?;
                let (site, tracked) = self.task_site(range);
                let st = self
                    .rt_call(RtFn::Join, &[id, out, buf, site, tracked])
                    .expect("a status");
                task_status(self, st, catch, buf, &Before::Nothing)?;
                return self.result_into(d, out);
            }
            // A sync cell's wait is `Park` (`task.park.1`).
            TaskOp::YieldNow | TaskOp::StopRequested | TaskOp::Park => {
                let f = match op {
                    TaskOp::YieldNow => RtFn::YieldNow,
                    TaskOp::StopRequested => RtFn::StopRequested,
                    _ => RtFn::Park,
                };
                let mut vals = Vec::new();
                for a in args {
                    vals.push(self.value(a)?);
                }
                let (site, tracked) = self.task_site(range);
                vals.extend([site, tracked]);
                let st = self.rt_call(f, &vals).expect("a status");
                let null = self.null();
                return task_status(self, st, catch, null, &Before::Nothing);
            }
            // A timer's channel (`task.timer.1`): its id is the `Receiver`'s.
            TaskOp::Timer => {
                let n = self.value(&args[0])?;
                let c = self.rt_call(RtFn::Timer, &[n]).expect("a channel");
                return self.handle_into(c, d);
            }
            TaskOp::Channel => {
                let n = self.value(&args[0])?;
                let ok = self.cmp_int(Cmp::Sge, n, 0);
                self.check(ok, TrapClass::CapacityExceeded, range);
                let c = self.rt_call(RtFn::Channel, &[n]).expect("a channel");
                let a = self.addr_of(d)?;
                // Each of its two ends' number.
                if let Shape::Fields(fs) = &self.layout(&d.ty)?.shape {
                    for (off, _) in fs {
                        self.store(c, a, *off);
                    }
                }
                return Ok(());
            }
            TaskOp::Clone => {
                let id = self.handle_id(&args[0])?;
                self.rt_call(RtFn::CloneSender, &[id]);
                return self.handle_into(id, d);
            }
            TaskOp::Send => {
                let id = self.handle_id(&args[0])?;
                let t = targs.first().ok_or("a sender without its type")?;
                let [at, n, drop] = self.handed_over(&args[1], t)?;
                let buf = self.caught_error(catch)?;
                let (site, tracked) = self.task_site(range);
                let st = self
                    .rt_call(RtFn::Send, &[id, at, n, drop, site, tracked])
                    .expect("a status");
                return task_status(self, st, catch, buf, &Before::Closed);
            }
            TaskOp::Recv => {
                let id = self.handle_id(&args[0])?;
                let (site, tracked) = self.task_site(range);
                return self.receive(d, |lw, out| {
                    lw.rt_call(RtFn::Recv, &[id, out, site, tracked])
                        .expect("a status")
                });
            }
        };
        self.host_call(f, args, &[], d)
    }

    /// An `Option<T>` into `d` from a receive: `get` writes a value at its argument and gives 0
    /// (`Some`), 5 (`None`), 3 (unwind) or 1 (a trap).
    fn receive(
        &mut self,
        d: &PlaceRef<Self>,
        get: impl FnOnce(&mut Self, Self::V) -> Self::V,
    ) -> Result<(), CompileError> {
        let l = self.layout(&d.ty)?;
        let Shape::Enum { tag, variants } = &l.shape else {
            return Err(CompileError::unsupported(format!(
                "a receive into a `{}`",
                d.ty
            )));
        };
        let (payload, ty) = &variants[1][0];
        let a = self.addr_of(d)?;
        let out = self.offset(a, *payload);
        let st = get(self, out);
        let (some, not, none) = (self.new_block(), self.new_block(), self.new_block());
        let (other, join) = (self.new_block(), self.new_block());
        let zero = self.cmp_int(Cmp::Eq, st, 0);
        self.branch(zero, some, not);
        self.begin(some);
        self.set_variant(a, tag, 1);
        // A value received from another task takes its `Rc`s' bias (`rc.task.2`).
        self.rebias(out, ty)?;
        self.jump(join);
        self.begin(not);
        let closed = self.cmp_int(Cmp::Eq, st, 5);
        self.branch(closed, none, other);
        self.begin(none);
        self.set_variant(a, tag, 0);
        self.jump(join);
        self.begin(other);
        self.not_returned(st);
        self.begin(join);
        Ok(())
    }

    /// A `select` terminator (`task.select.1`): waits until an arm's operation is ready, does it
    /// (its result, or its error and that it failed, into the arm's places), and gives the
    /// arm's index to `d`.
    fn select(
        &mut self,
        arms: &[SelectArm],
        d: &PlaceRef<Self>,
        range: TextRange,
    ) -> Result<(), CompileError> {
        // An arm on a `#[selectable]` function waits for the runtimes (`task.select.3`).
        if arms.iter().any(|a| a.op == SelectOp::Stub) {
            self.trap(TrapClass::Unimplemented, range);
            // What follows is never reached.
            let dead = self.new_block();
            self.begin(dead);
            return Ok(());
        }
        let n = arms.len().fit::<u32>();
        let ops = self.scratch(16 * n.max(1));
        let mut ids = Vec::new();
        for (k, a) in (0..).zip(arms) {
            // A wait for a receiver to be ready (`task.select.5`) is a receive's, to the
            // runtime.
            let id = if a.op == SelectOp::Stop {
                self.int(0)
            } else {
                self.handle_id(&a.handle)?
            };
            let kind = self.int(a.op.code());
            self.store(kind, ops, 16 * k);
            self.store(id, ops, 16 * k + 8);
            ids.push(id);
        }
        let count = self.int(i64::from(n));
        let (site, tracked) = self.task_site(range);
        let chosen = self
            .rt_call(RtFn::Select, &[count, ops, site, tracked])
            .expect("an index");
        // -1: a trap; -3: unwind.
        let (ok, bad) = (self.new_block(), self.new_block());
        let neg = self.cmp_int(Cmp::Slt, chosen, 0);
        self.branch(neg, bad, ok);
        self.begin(bad);
        let st = self.neg(chosen);
        let st = self.resize(st, Scalar::I8, false);
        self.not_returned(st);
        self.begin(ok);
        let join = self.new_block();
        for (k, (a, id)) in arms.iter().zip(ids).enumerate() {
            let (yes, no) = (self.new_block(), self.new_block());
            let is = self.cmp_int(Cmp::Eq, chosen, k.fit::<i64>());
            self.branch(is, yes, no);
            self.begin(yes);
            self.select_arm(a, id, range)?;
            self.jump(join);
            self.begin(no);
        }
        self.jump(join);
        self.begin(join);
        let chosen = self.resize(chosen, Scalar::I64, true);
        self.write(d, Val::Scalar(chosen))
    }

    /// Does the operation of arm `a`, chosen, on the handle numbered `id`.
    fn select_arm(
        &mut self,
        a: &SelectArm,
        id: Self::V,
        range: TextRange,
    ) -> Result<(), CompileError> {
        // The error in `buf` into the arm's place, and that it failed.
        let fail = |lw: &mut Self, buf: Self::V| -> Result<(), CompileError> {
            lw.read_error(buf, &a.error)?;
            let f = lw.place(&a.failed)?;
            let t = lw.byte(1);
            lw.write(&f, Val::Scalar(t))
        };
        let result = self.place(&a.result)?;
        match a.op {
            SelectOp::Recv => self.receive(&result, |lw, out| {
                lw.rt_call(RtFn::RecvNow, &[id, out]).expect("a status")
            }),
            SelectOp::Send => {
                // The value, held as `Some`, is sent, or dropped: either way it is gone, and
                // its place is left `None`.
                let p = a.send.clone().ok_or("a send arm's value")?;
                let held = self.place(&p)?;
                let value = self.place(&p.downcast(1).field(0))?;
                let at = self.addr_of(&value)?;
                let size = self.layout(&value.ty)?.size;
                let size = self.int(i64::from(size));
                let drop = self.drop_fn(&value.ty)?;
                let (site, tracked) = self.task_site(range);
                let st = self
                    .rt_call(RtFn::SendNow, &[id, at, size, drop, site, tracked])
                    .expect("a status");
                let option = self.items().lang(LangType::Option).ok_or("no `Option`")?;
                let none = AggregateKind::Adt {
                    adt: option,
                    variant: 0,
                    path: self.items().adts[option].path(0),
                };
                self.aggregate(&held, &none, &[])?;
                // 2: closed; 1 or 3: a trap, or unwinding, while it waited for its rendezvous.
                let (sent, closed) = done_or_failed(self, st);
                self.begin(closed);
                let buf = self.error_buffer(&a.error)?;
                self.write_closed(buf)?;
                fail(self, buf)?;
                self.jump(sent);
                self.begin(sent);
                Ok(())
            }
            SelectOp::Join => {
                let out = self.result_room(&result)?;
                let buf = self.error_buffer(&a.error)?;
                let st = self
                    .rt_call(RtFn::JoinNow, &[id, out, buf])
                    .expect("a status");
                let (done, failed) = done_or_failed(self, st);
                let after = self.new_block();
                self.begin(failed);
                fail(self, buf)?;
                self.jump(after);
                self.begin(done);
                self.result_into(&result, out)?;
                self.jump(after);
                self.begin(after);
                Ok(())
            }
            // Ready, or asked to stop: nothing is written.
            SelectOp::Ready | SelectOp::Stop | SelectOp::Stub => Ok(()),
        }
    }
}

impl<'a, 'db: 'a, E: Emit<'a, 'db>> Tasks<'a, 'db> for E {}
