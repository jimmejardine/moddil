//! The machine's side of tasks (`task.scope.1`): the prelude's scopes, tasks and channels, run
//! by the [`Scheduler`](crate::sched::Scheduler); suspending and resuming tasks; and unwinding
//! one that is cancelled or traps in an isolated scope (`task.cancel.1`, `task.isolate.1`).

use moddil_cast::{Fit, Low};
use moddil_mir::{
    GpuOp, Handle, Helper, Intrinsic, Place, RuntimeOp, SelectArm, SelectOp, TaskOp, TrapClass,
};
use moddil_sema::{FileId, Item, LangType, Ty};
use moddil_syntax::TextRange;

use super::Machine;
use crate::calls::tuple;
use crate::sched::{Failure, Op, Outcome, Wait};
use crate::stack::{DropCall, Frame, Ret, Static};
use crate::value::{Pointer, Value};
use crate::{Stop, Trap};

/// The operation a suspended task is in, which it tries again when it resumes.
pub(super) enum Pending {
    Join(usize),
    /// `yield_now`, once the task has yielded.
    Yielded,
    /// A scope's end.
    Scope(usize),
    /// A `send` of a value of the type, on a channel.
    Send(usize, Value, Ty),
    /// A rendezvous `send`, waiting for the `n`th value to be received.
    Taken(usize, u64),
    /// A `select` whose arm `index` sent on a rendezvous channel, waiting for the `n`th value to
    /// be received (`task.select.1`).
    SelectTaken {
        c: usize,
        n: u64,
        op: Box<ArmOp>,
        index: usize,
    },
    Recv(usize),
    Stop,
    /// A `select`: its arms' operations.
    Select(Vec<ArmOp>),
    /// `__park` on the word at `at` (its key) if it holds `expected`; once parked, until an
    /// `unpark` (`task.park.1`).
    Park {
        at: Value,
        key: u64,
        expected: i64,
        /// The task holding the cell, as the parking task read it (`task.park.2`).
        holder: i64,
        parked: bool,
    },
}

/// A `select` arm's operation (`task.select.1`): what it waits on, the value it sends, and
/// where its result, its error and whether it failed go.
#[derive(Clone)]
pub(super) struct ArmOp {
    op: Op,
    /// For a receive: only waits for the channel to be ready, and leaves the value in it
    /// (`task.select.5`).
    ready_only: bool,
    payload: Option<Pointer>,
    /// The type of the value it sends.
    sends: Option<Ty>,
    result: Pointer,
    error: Pointer,
    failed: Pointer,
}

/// The types of what a task may end with: what drops it, if nobody takes it.
struct EndsWith {
    value: Ty,
    error: Ty,
}

/// How an operation went: done, with a result or an error; waiting; or to be unwound.
enum Attempt {
    Done(Result<Value, Value>),
    Wait(Pending, Wait),
    Unwind,
    /// Unwinding to a function a task of a scope `escape`d to, the task not cancelled
    /// (`expr.escape.3`).
    Escaped,
}

impl Machine<'_> {
    /// A destructor the scheduler runs: of a `Task` (given up without a `join`), a `Sender` or
    /// a `Receiver`.
    pub(super) fn native_drop(&mut self, which: Intrinsic, type_args: &[Ty], v: &Value) {
        let Intrinsic::DropHandle(handle) = which else {
            return;
        };
        let id = id_of(v);
        match handle {
            Handle::Task => {
                if let Some((t, v)) = self.sched.detach(id) {
                    let calls = self.dispatch.drop_glue(v, &t, true);
                    self.drops_first(calls);
                }
            }
            Handle::Sender => {
                let me = self.stack.current();
                self.sched.lets_go(id, me);
                self.sched.drop_sender(id);
            }
            // What the channel holds is dropped, its destructors first (`task.channel.2`).
            Handle::Receiver => {
                let left = self.sched.drop_receiver(id);
                if let Some(t) = type_args.first() {
                    let t = self.concrete(t);
                    let calls: Vec<_> = left
                        .into_iter()
                        .flat_map(|x| self.dispatch.drop_glue(x, &t, true))
                        .collect();
                    self.drops_first(calls);
                }
            }
        }
    }

    /// Runs `calls` before the destructors left to run where the running one is.
    fn drops_first(&mut self, calls: Vec<DropCall>) {
        if self.stack.depth() == 0 {
            let me = self.stack.current();
            self.ending.entry(me).or_default().splice(0..0, calls);
        } else {
            self.stack.drops_first(calls);
        }
    }

    /// A call of `op`, with type arguments `args`, on `values`; its result goes where `ret`
    /// says, now or once the task resumes.
    pub(super) fn task_call(
        &mut self,
        op: RuntimeOp,
        args: &[Ty],
        values: &[Value],
        ret: Ret,
        range: TextRange,
    ) -> Option<Stop> {
        let me = self.stack.current();
        let op = match op {
            RuntimeOp::Gpu(op) => {
                let v = self.gpu_call(op, values);
                return self.deliver(ret, Ok(v));
            }
            RuntimeOp::Os(op) => {
                let v = self.os_call(op, values);
                return self.deliver(ret, Ok(v));
            }
            RuntimeOp::Alloc(op) => {
                let v = self.alloc_op(op, values);
                return self.deliver(ret, Ok(v));
            }
            RuntimeOp::Catch(op) => {
                let v = self.catch_op(op, values);
                return self.deliver(ret, Ok(v));
            }
            RuntimeOp::Task(op) => op,
        };
        let pending = match op {
            TaskOp::TaskId => return self.deliver(ret, Ok(Value::Int(me.fit::<i64>()))),
            // The interpreter runs one task at a time: a value to drop in another is dropped
            // now, as it would be there.
            TaskOp::DropIn => {
                let t = args.first().map_or(Ty::Unit, |t| self.concrete(t));
                let calls = self.dispatch.drop_glue(values[1].clone(), &t, true);
                let Ret::To(dest, target, _) = ret else {
                    unreachable!("a call of `__drop_in` returns to its caller")
                };
                self.stack.store(&dest, Value::Unit);
                self.stack.start_drops(calls, target);
                return None;
            }
            // The interpreter runs one task at a time: a parallel runtime's tasks run in one of
            // the orders they may (`task.runtime.1`).
            TaskOp::Parallel => return self.deliver(ret, Ok(Value::Bool(false))),
            TaskOp::HashSeed => {
                let s = self.run_hash_seed();
                return self.deliver(ret, Ok(Value::Int(s.cast_signed())));
            }
            TaskOp::TestSetting => {
                let at = usize::try_from(values[0].as_int()).ok();
                let n = at.and_then(|i| self.settings.get(i).copied()).unwrap_or(0);
                return self.deliver(ret, Ok(Value::Int(n)));
            }
            TaskOp::InstallRuntime => {
                self.sched.set_seed(values[0].as_int().cast_unsigned());
                // The deterministic runtime's seed is its hash seed too (`coll.hash.2`).
                if values[1].as_int() == 0 {
                    self.hash_seed = Some(values[0].as_int().cast_unsigned());
                }
                return self.deliver(ret, Ok(Value::Unit));
            }
            TaskOp::ExecutorOfTask => {
                let e = self.sched.executor(me);
                return self.deliver(ret, Ok(Value::Int(e)));
            }
            // One task at a time, on any executor.
            TaskOp::ExecutorWorkers => return self.deliver(ret, Ok(Value::Int(1))),
            TaskOp::ExecutorNew => {
                let w = |i: usize| values[i].as_int();
                let e = self.sched.new_executor(crate::sched::Executor {
                    kind: w(0),
                    cores: (w(1), w(2)),
                    node: w(3),
                    priority: w(4),
                    busy_poll: values[5] == Value::Bool(true),
                    threads: w(6),
                });
                return self.deliver(ret, Ok(Value::Int(e)));
            }
            TaskOp::ScopeOpen => {
                let on = values[1].as_int();
                let s = self
                    .sched
                    .open_scope(me, values[0] == Value::Bool(true), on);
                return self.deliver(ret, Ok(Value::Int(s.fit::<i64>())));
            }
            // The body runs at once, as the scope's first task (`task.scope.1`).
            TaskOp::ScopeRun => {
                let s = id_of(&self.stack.deref(&values[0]));
                let (t, types) = self.start_task(&args[0], &values[1], vec![values[0].clone()]);
                let n = self.sched.spawn(s, true, Some(types.value));
                self.sched.set_error_drop(n, Some(types.error));
                debug_assert_eq!(n, t, "tasks are numbered as they start");
                self.sched.place(t, -1, me);
                self.captured(&values[1], t, me);
                self.sched.block(me, Wait::Scope(s));
                self.pending.insert(me, (Pending::Scope(s), ret));
                self.stack.switch(t);
                return None;
            }
            TaskOp::Spawn => {
                let s = id_of(&self.stack.deref(&values[0]));
                let (t, types) = self.start_task(&args[0], &values[1], Vec::new());
                let n = self.sched.spawn(s, false, Some(types.value));
                self.sched.set_error_drop(n, Some(types.error));
                debug_assert_eq!(n, t, "tasks are numbered as they start");
                let on = match &values[2] {
                    Value::Adt { fields, .. } => fields[0].as_int(),
                    other => unreachable!("an executor: {other:?}"),
                };
                self.sched.place(t, on, me);
                self.captured(&values[1], t, me);
                let task = self.natives.handle(LangType::Task, t);
                return self.deliver(ret, Ok(task));
            }
            TaskOp::Stop => {
                self.sched.stop(id_of(&self.stack.deref(&values[0])));
                return self.deliver(ret, Ok(Value::Unit));
            }
            TaskOp::Channel => {
                let n = values[0].as_int();
                if n < 0 {
                    let t = self.trap(TrapClass::CapacityExceeded, Some(range), Vec::new());
                    return Some(Stop::Trap(t));
                }
                let c = self.sched.channel(n.low::<usize>());
                // Both ends are their maker's, until it moves them.
                self.sched.holds(c, me, true, None);
                self.sched.holds(c, me, false, None);
                let pair = Value::Tuple(vec![
                    self.natives.handle(LangType::Sender, c),
                    self.natives.handle(LangType::Receiver, c),
                ]);
                return self.deliver(ret, Ok(pair));
            }
            TaskOp::Elapsed => {
                let now = self.sched.clock();
                return self.deliver(ret, Ok(Value::Int(now)));
            }
            TaskOp::Timer => {
                let c = self.sched.timer(values[0].as_int());
                let rx = self.natives.handle(LangType::Receiver, c);
                return self.deliver(ret, Ok(rx));
            }
            TaskOp::Clone => {
                let c = id_of(&self.stack.deref(&values[0]));
                self.sched.clone_sender(c);
                self.sched.holds(c, me, true, None);
                let sender = self.natives.handle(LangType::Sender, c);
                return self.deliver(ret, Ok(sender));
            }
            // Rebias glue's, which only compiled code runs: the interpreter finds the ends in
            // a value a task is moved itself ([`Machine::moved`]).
            TaskOp::Held => {
                let sends = values[1] == Value::Bool(true);
                self.sched
                    .holds(values[0].as_int().low::<usize>(), me, sends, None);

                return self.deliver(ret, Ok(Value::Unit));
            }
            TaskOp::Join => Pending::Join(id_of(&values[0])),
            TaskOp::YieldNow => {
                if self.sched.cancelled(me) {
                    return self.unwind_here();
                }
                self.sched.requeue(me);
                self.pending.insert(me, (Pending::Yielded, ret));
                return self.switch_next();
            }
            TaskOp::Send => {
                let t = args.first().map_or(Ty::Unit, |t| self.concrete(t));
                Pending::Send(id_of(&self.stack.deref(&values[0])), values[1].clone(), t)
            }
            TaskOp::Recv => Pending::Recv(id_of(&self.stack.deref(&values[0]))),
            TaskOp::StopRequested => Pending::Stop,
            TaskOp::Park => Pending::Park {
                at: values[0].clone(),
                key: park_key(&values[0]),
                expected: values[1].as_int(),
                holder: values[2].as_int(),
                parked: false,
            },
            TaskOp::Unpark => {
                let n = usize::try_from(values[1].as_int()).unwrap_or(0);
                let woken = self.sched.unpark(park_key(&values[0]), n);
                return self.deliver(ret, Ok(Value::Int(woken.fit::<i64>())));
            }
        };
        self.attempt(pending, ret)
    }

    /// A `select` terminator (`task.select.1`): waits until one of `arms`' operations is
    /// ready, does it, and goes on at `target` with the arm's index in `chosen`.
    pub(super) fn select(
        &mut self,
        arms: &[SelectArm],
        chosen: &Place,
        target: usize,
        range: TextRange,
    ) -> Option<Stop> {
        // An arm on a `#[selectable]` function waits for the runtimes (`task.select.3`).
        if arms.iter().any(|a| a.op == SelectOp::Stub) {
            let t = self.trap(TrapClass::Unimplemented, Some(range), Vec::new());
            return Some(Stop::Trap(t));
        }
        let ops = arms
            .iter()
            .map(|arm| {
                let handle = self.stack.take(&arm.handle);
                let op = match arm.op {
                    SelectOp::Recv | SelectOp::Ready => Op::Recv(id_of(&self.through(&handle))),
                    SelectOp::Send => Op::Send(id_of(&self.through(&handle))),
                    SelectOp::Join => Op::Join(id_of(&self.through(&handle))),
                    SelectOp::Stop | SelectOp::Stub => Op::Stop,
                };
                ArmOp {
                    op,
                    ready_only: arm.op == SelectOp::Ready,
                    payload: arm.send.as_ref().map(|p| self.stack.resolve(p)),
                    sends: arm.send.as_ref().map(|p| {
                        let items = self.dispatch.items();
                        let held = p.clone().downcast(1).field(0);
                        self.concrete(&self.stack.body().place_ty(items, &held))
                    }),
                    result: self.stack.resolve(&arm.result),
                    error: self.stack.resolve(&arm.error),
                    failed: self.stack.resolve(&arm.failed),
                }
            })
            .collect();
        let ret = Ret::To(self.stack.resolve(chosen), target, None);
        self.attempt(Pending::Select(ops), ret)
    }

    /// A call of the `core` mod's `gpu` module, `op` (`gpu.1`): the interpreter has no GPU, so
    /// a kernel has no WGSL, values no bytes, nothing is dispatched, and a frame asks to stop.
    fn gpu_call(&mut self, op: GpuOp, values: &[Value]) -> Value {
        match op {
            GpuOp::Source => Value::Str("".into()),
            GpuOp::Bytes | GpuOp::Memory | GpuOp::Crossing => {
                if self.stack.static_ref(Static::EMPTY).is_none() {
                    self.stack
                        .set_static(Static::EMPTY, Value::Array(Vec::new()));
                }
                self.stack.static_ref(Static::EMPTY).expect("just set")
            }
            // A value has no memory to give beside it. No launch starts, so none completes, is
            // collected or is given up; the channel of one that did not start has no sender.
            GpuOp::Memories | GpuOp::Start | GpuOp::Collect => Value::Int(0),
            GpuOp::TrapTile => Value::Int(-1),
            GpuOp::Instance => {
                self.kernel_instance = Some((values[0].as_int(), values[1].as_int()));
                Value::Unit
            }
            GpuOp::InstanceEnd => {
                self.kernel_instance = None;
                Value::Unit
            }
            GpuOp::Completion => {
                let c = self.sched.os_channel(crate::sched::OsSource::Launch, 0);
                self.natives.handle(LangType::Receiver, c)
            }
            GpuOp::Trap => unreachable!("no kernel ran, so none trapped"),
            GpuOp::Release | GpuOp::Show => Value::Unit,
            GpuOp::Frame => {
                if let Value::Ref(p, _) = &values[0] {
                    let words = (0..8).map(|i| Value::Int(i64::from(i == 7))).collect();
                    self.stack.store(p, Value::Array(words));
                }
                Value::Unit
            }
        }
    }

    /// Task `t` was moved `v`: the ends of channels it owns are `t`'s from now on, and task
    /// `from`'s no more (`task.sched.1`).
    fn moved(&mut self, v: &Value, t: usize, from: Option<usize>) {
        let (mut ends, mut shared) = (Vec::new(), Vec::new());
        let stack = &self.stack;
        self.natives
            .ends(v, &|p| stack.deref(p), &mut ends, &mut shared);
        for (c, sends) in ends {
            self.sched.holds(c, t, sends, from);
        }
        // One in the value of an `Rc` it was moved, it may use, as the others that share it.
        let mut ends = Vec::new();
        for v in &shared {
            self.natives.shared_ends(v, &mut ends);
        }
        for (c, sends) in ends {
            self.sched.holds(c, t, sends, None);
        }
    }

    /// Task `t`, spawned by task `by`, starts with the closure `f`: the ends its captures own
    /// are moved to it, and one a capture borrows is lent to it.
    fn captured(&mut self, f: &Value, t: usize, by: usize) {
        self.moved(f, t, Some(by));
        let Value::Closure(captures) = f else {
            return;
        };
        for capture in captures {
            if matches!(capture, Value::Ref(..)) {
                let lent = self.stack.deref(capture);
                if matches!(lent, Value::Adt { .. }) {
                    let mut ends = Vec::new();
                    self.natives.end(&lent, &mut ends);
                    for (c, sends) in ends {
                        self.sched.holds(c, t, sends, None);
                    }
                }
            }
        }
    }

    /// A task running closure `f` (of type `ty`) with `args`, in a stack of its own, and the types
    /// of what it may end with.
    fn start_task(&mut self, ty: &Ty, f: &Value, args: Vec<Value>) -> (usize, EndsWith) {
        let Ty::Closure(c) = self.concrete(ty) else {
            unreachable!("a task's closure")
        };
        let Value::Closure(captures) = f.clone() else {
            unreachable!("a closure value")
        };
        let args_none = c.params.is_empty();
        // Run by value: its body, or what drops its captures after it, given the closure.
        let frame = match self.dispatch.mono().once(&c) {
            moddil_mir::Code::Item(_) => Frame::new(
                self.body(Item::closure(c.owner, c.expr)),
                vec![tuple(captures), tuple(args)],
                c.args.to_vec(),
                Ret::Task,
            ),
            once => Frame::new(
                self.vtable_body(once),
                vec![Value::Closure(captures), tuple(args)],
                Vec::new(),
                Ret::Task,
            ),
        };
        let spawned = args_none;
        let (ret, targs) = frame.result_ty();
        let types = EndsWith {
            value: self.dispatch.mono().concrete(ret, targs),
            error: self.dispatch.mono().concrete(&c.fails, &[]),
        };
        let t = self.stack.add_task(frame);
        self.inherit_alloc(t);
        // A spawned task is a span its tracer is told of (`obs.span.5`): the prelude's
        // `__task_begin` runs before its closure, and `__task_end` once that has ended.
        if spawned
            && self.tracers.contains_key(&t)
            && let Some(begin) = Helper::TaskBegin.func(self.dispatch.items())
        {
            let code = self.body(Item::Fn(begin));
            self.stack
                .push_on(t, Frame::new(code, Vec::new(), Vec::new(), Ret::Drop));
            self.told.insert(t);
        }
        (t, types)
    }

    /// The running task's closure has ended with `outcome`, and so has the task, unless a tracer
    /// was told of its beginning (`obs.span.5`): the prelude's `__task_end` runs first, and the
    /// task ends when that returns.
    pub(super) fn task_ends(&mut self, outcome: Outcome) -> Option<Stop> {
        let me = self.stack.current();
        let end = Helper::TaskEnd.func(self.dispatch.items());
        if let (true, Some(end)) = (self.told.remove(&me), end) {
            let code = self.body(Item::Fn(end));
            let ret = Ret::Ended(Box::new(outcome));
            self.stack
                .push(Frame::new(code, Vec::new(), Vec::new(), ret));
            return None;
        }
        self.task_ended(outcome)
    }

    /// The running task has ended with `outcome`: another runs, once what nobody will take of it
    /// is dropped.
    pub(super) fn task_ended(&mut self, outcome: Outcome) -> Option<Stop> {
        let me = self.stack.current();
        let calls: Vec<_> = (self.sched.end(me, outcome).into_iter())
            .flat_map(|(t, v)| self.dispatch.drop_glue(v, &t, true))
            .collect();
        if calls.is_empty() {
            return self.switch_next();
        }
        self.ending.insert(me, calls);
        None
    }

    /// The running task has ended, and runs its next destructor ([`Machine::task_ended`]), or
    /// another task runs.
    pub(super) fn ending(&mut self) -> Option<Result<Value, Stop>> {
        let me = self.stack.current();
        match self.ending.get_mut(&me) {
            Some(calls) if !calls.is_empty() => {
                let call = calls.remove(0);
                self.destroy(call)
            }
            _ => {
                self.ending.remove(&me);
                self.switch_next().map(Err)
            }
        }
    }

    /// Tries operation `p` for the running task: it is done, the task waits, or (cancelled) it
    /// unwinds.
    fn attempt(&mut self, p: Pending, ret: Ret) -> Option<Stop> {
        match self.try_op(p) {
            Attempt::Done(outcome) => self.deliver(ret, outcome),
            Attempt::Wait(p, w) => {
                let me = self.stack.current();
                match (&p, &w) {
                    (Pending::Park { holder, .. }, Wait::Park(cell)) => {
                        self.sched.park_held(me, *cell, *holder);
                    }
                    _ => self.sched.block(me, w),
                }
                self.pending.insert(me, (p, ret));
                self.switch_next()
            }
            Attempt::Unwind => self.unwind_here(),
            Attempt::Escaped => {
                self.unwind_top();
                None
            }
        }
    }

    fn try_op(&mut self, p: Pending) -> Attempt {
        let me = self.stack.current();
        // A scope's end waits for its tasks however it is cancelled. A value a cancelled
        // `send` was to send is dropped (`task.cancel.1`).
        if self.sched.cancelled(me) && !matches!(p, Pending::Scope(_)) {
            if let Pending::Send(_, v, t) = p {
                self.leave(v, &t);
            }
            return Attempt::Unwind;
        }
        match p {
            Pending::Join(t) => match self.sched.take(t) {
                // The joined task's error goes on with its trace (`err.trace.1`).
                Some(Outcome::Error(e)) => {
                    self.adopt_trace(t);
                    Attempt::Done(Err(e))
                }
                Some(Outcome::Value(v)) => {
                    self.moved(&v, me, Some(t));
                    Attempt::Done(Ok(v))
                }
                // A cancelled task's scope is cancelled, and so is the task joining it.
                Some(Outcome::Cancelled) => Attempt::Unwind,
                None => Attempt::Wait(Pending::Join(t), Wait::Join(t)),
            },
            Pending::Yielded => Attempt::Done(Ok(Value::Unit)),
            Pending::Park {
                at,
                key,
                expected,
                holder,
                parked,
            } => {
                if parked || self.stack.deref(&at).as_int() != expected {
                    return Attempt::Done(Ok(Value::Unit));
                }
                let p = Pending::Park {
                    at,
                    key,
                    expected,
                    holder,
                    parked: true,
                };
                Attempt::Wait(p, Wait::Park(key))
            }
            Pending::Scope(s) => {
                if !self.sched.scope_done(s) {
                    return Attempt::Wait(Pending::Scope(s), Wait::Scope(s));
                }
                let winner = self.sched.failure_task(s);
                let tasks = self.sched.scope_tasks(s).to_vec();
                // A cancelled task takes nothing of it.
                let cancelled = self.sched.cancelled(me);
                let (result, dropped) = if cancelled {
                    (Ok(None), self.sched.scope_abandoned(s))
                } else {
                    self.sched.scope_result(s)
                };
                // The failures after the first, suppressed with the scope's error.
                let mut kept = Vec::new();
                for (f, t, _) in self.sched.take_suppressed(s) {
                    if let Failure::Error(e) = f {
                        kept.push(self.keep_suppressed(e, t.unwrap_or(Ty::Unit)));
                    }
                }
                if !matches!(result, Err(Failure::Error(_))) {
                    let gone = kept.drain(..).map(|(_, s)| s).collect();
                    self.drop_suppressed(gone);
                    for &t in &tasks {
                        self.forget_trace(t);
                    }
                }
                for (t, v) in dropped {
                    self.leave(v, &t);
                }
                if cancelled {
                    return Attempt::Unwind;
                }
                match result {
                    Ok(v) => Attempt::Done(Ok(v.unwrap_or(Value::Unit))),
                    Err(Failure::Error(e)) => {
                        // Its task's trace, if a task's error it is; then its later failures.
                        let winner = winner.or(self.sched.failure_task(s));
                        match winner {
                            Some(w) => {
                                self.adopt_trace(w);
                                self.suppress_here(kept);
                            }
                            None => self.scope_error(kept),
                        }
                        for t in tasks {
                            self.forget_trace(t);
                        }
                        Attempt::Done(Err(e))
                    }
                    Err(Failure::Trapped(t)) => Attempt::Done(Err(self.trapped(&t))),
                    Err(Failure::Escape) => Attempt::Escaped,
                }
            }
            Pending::Send(c, v, t) => {
                if !self.sched.receiver_alive(c) {
                    self.leave(v, &t);
                    return Attempt::Done(Err(self.natives.unit_struct(LangType::Closed)));
                }
                if !self.sched.can_send(c) {
                    return Attempt::Wait(Pending::Send(c, v, t), Wait::Send(c));
                }
                self.sched.used(c, me, true);
                match self.sched.push(c, v) {
                    (n, true) => Attempt::Wait(Pending::Taken(c, n), Wait::Taken(c, n)),
                    _ => Attempt::Done(Ok(Value::Unit)),
                }
            }
            Pending::Taken(c, n) => {
                if !self.sched.taken(c, n) {
                    return Attempt::Wait(Pending::Taken(c, n), Wait::Taken(c, n));
                }
                if self.sched.receiver_alive(c) {
                    Attempt::Done(Ok(Value::Unit))
                } else {
                    Attempt::Done(Err(self.natives.unit_struct(LangType::Closed)))
                }
            }
            Pending::Recv(c) => {
                if !self.sched.can_recv(c) {
                    return Attempt::Wait(Pending::Recv(c), Wait::Recv(c));
                }
                self.sched.used(c, me, false);
                let v = self.sched.pop(c);
                if let Some(v) = &v {
                    self.moved(v, me, self.sched.mover(me));
                }
                Attempt::Done(Ok(self.natives.option_of(v)))
            }
            Pending::Stop => {
                if self.sched.stop_reached(me) {
                    Attempt::Done(Ok(Value::Unit))
                } else {
                    Attempt::Wait(Pending::Stop, Wait::Stop)
                }
            }
            Pending::Select(ops) => self.try_select(ops),
            Pending::SelectTaken { c, n, op, index } => {
                if !self.sched.taken(c, n) {
                    let w = Wait::Taken(c, n);
                    return Attempt::Wait(Pending::SelectTaken { c, n, op, index }, w);
                }
                if !self.sched.receiver_alive(c) {
                    self.stack
                        .store(&op.error, self.natives.unit_struct(LangType::Closed));
                    self.stack.store(&op.failed, Value::Bool(true));
                }
                Attempt::Done(Ok(Value::Int(index.fit::<i64>())))
            }
        }
    }

    /// Gives the running task's top frame the result of the call it is at, once what the call left
    /// to nobody is dropped.
    pub(super) fn deliver(&mut self, ret: Ret, outcome: Result<Value, Value>) -> Option<Stop> {
        let target = match (ret, outcome) {
            (Ret::To(dest, target, _), Ok(v)) => {
                self.stack.store(&dest, v);
                target
            }
            (Ret::To(_, _, Some((err, target))), Err(e)) => {
                self.stack.store(&err, e);
                target
            }
            _ => unreachable!("a checked program handles every error"),
        };
        let left = std::mem::take(&mut self.left);
        if left.is_empty() {
            self.stack.goto(target);
        } else {
            self.stack.start_drops(left, target);
        }
        None
    }

    /// Runs the next ready task, trying again the operation it was suspended in. With none
    /// ready, the run is deadlocked: every task waits.
    fn switch_next(&mut self) -> Option<Stop> {
        let Some(t) = self.sched.next_ready() else {
            // Where the running task waits; one that has ended is nowhere, and the deadlock is
            // reported at the start of the first file, as native code reports it.
            let mut trap = if self.stack.depth() == 0 {
                Trap {
                    class: TrapClass::Deadlock,
                    file: FileId::new(0),
                    range: TextRange::default(),
                    parts: Vec::new(),
                    reason: None,
                    at: None,
                    waits: None,
                }
            } else {
                self.trap(TrapClass::Deadlock, None, Vec::new())
            };
            trap.waits = Some(self.sched.deadlock_report().into());
            return Some(Stop::Trap(trap));
        };
        self.stack.switch(t);
        match self.pending.remove(&t) {
            Some((p, ret)) => self.attempt(p, ret),
            None => None,
        }
    }

    /// Starts unwinding the running task from the call it is at.
    fn unwind_here(&mut self) -> Option<Stop> {
        let me = self.stack.current();
        self.sched.start_unwinding(me);
        self.unwind_top();
        None
    }

    /// The top frame unwinds from the call it is at, once what the call left to nobody is dropped.
    fn unwind_top(&mut self) {
        self.stack.unwind_top(true);
        let left = std::mem::take(&mut self.left);
        self.stack.drops_before_cleanup(left);
    }

    /// A trap: in an isolated scope (and not while unwinding), it fails the scope with
    /// `Trapped`, cancelling it, and the task unwinds from where it trapped (at its terminator,
    /// or at the statement it has just run), out of a destructor too; otherwise it ends the
    /// run.
    pub(super) fn isolate(&mut self, mut t: Trap, at_terminator: bool) -> Option<Stop> {
        // The kernel instance it is in, if it is in one (`gpu.trap.2`), as `moddil-rt` says it:
        // no longer, as the trap leaves it.
        let kernel = self.kernel_instance.take();
        if let Some((x, y)) = kernel {
            t.waits = Some(format!("in the kernel instance of the tile at ({x}, {y})").into());
        }
        let me = self.stack.current();
        // Or the spans it is in (`obs.span.4`).
        if t.waits.is_none()
            && let Some(note) = self.span_note(me)
        {
            t.waits = Some(note.into());
        }
        // Nor is a refinement or an invariant that does not hold taken: the value may live
        // outside the scope (`task.isolate.1`). A kernel's instance changes only its own
        // values and its tile, so its trap is taken whatever its class.
        if self.sched.unwinding(me) || (t.class.ends_the_program() && kernel.is_none()) {
            return Some(Stop::Trap(t));
        }
        let Some(s) = self.sched.isolating(me) else {
            return Some(Stop::Trap(t));
        };
        self.sched.fail(s, Failure::Trapped(t));
        self.sched.start_unwinding(me);
        self.stack.unwind_top(at_terminator);
        None
    }

    /// The end of a frame's cleanup: its caller goes on unwinding from the call, or from the
    /// drop whose destructor it was, once what that drop had left to run has run
    /// (`drop.trap.1`); a task's closure has unwound, and the task ends, cancelled.
    pub(super) fn resume(&mut self) -> Option<Stop> {
        match self.stack.pop() {
            Ret::To(..) | Ret::Buf(..) | Ret::TryBuf(..) => {
                self.stack.unwind_top(true);
                None
            }
            // A task that has ended goes on with what it has left to drop.
            Ret::Drop if self.stack.depth() == 0 => None,
            Ret::Drop => {
                let left = self.stack.take_drops();
                self.stack.unwind_top(true);
                self.stack.drops_before_cleanup(left);
                None
            }
            Ret::Task => self.task_ends(Outcome::Cancelled),
            Ret::Ended(_) => self.task_ended(Outcome::Cancelled),
            Ret::Top | Ret::Callback => unreachable!("only a task unwinds"),
        }
    }

    /// The prelude's `Trapped` for trap `t`: its kind, where it is as `file:line:column`, and
    /// what was noted of it when it happened.
    fn trapped(&self, t: &Trap) -> Value {
        let files = self.program.files(self.db);
        let at = files.get(t.file.index()).map_or_else(String::new, |f| {
            let (line, col) = moddil_syntax::line_col(f.source.text(self.db), t.range.start);
            format!("{}:{line}:{col}", f.source.path(self.db))
        });
        self.natives
            .trapped(&t.class.to_string(), &at, t.waits.as_deref().unwrap_or(""))
    }

    /// What `v` is once every borrow is followed.
    fn through(&self, v: &Value) -> Value {
        let mut v = v.clone();
        while let Value::Ref(p, _) = &v {
            v = self.stack.load(p);
        }
        v
    }

    /// A `select`: the first arm, in order, whose operation is ready does it, and its index is
    /// the result; with none ready, the task waits for any to be.
    fn try_select(&mut self, ops: Vec<ArmOp>) -> Attempt {
        let me = self.stack.current();
        let Some(i) = ops.iter().position(|o| self.sched.op_ready(me, &o.op)) else {
            let waits = ops.iter().map(|o| o.op.clone()).collect();
            return Attempt::Wait(Pending::Select(ops), Wait::Select(waits));
        };
        let o = &ops[i];
        let outcome = match o.op {
            Op::Recv(_) if o.ready_only => Ok(Value::Unit),
            Op::Recv(c) => {
                self.sched.used(c, me, false);
                let v = self.sched.pop(c);
                if let Some(v) = &v {
                    self.moved(v, me, self.sched.mover(me));
                }
                Ok(self.natives.option_of(v))
            }
            Op::Send(c) => {
                // The value, held as `Some`, is sent or dropped: its place is left `None`.
                let p = o.payload.clone().expect("a value to send");
                let v = match self.stack.load(&p) {
                    Value::Adt { mut fields, .. } => fields.pop().expect("a value to send"),
                    other => unreachable!("an `Option` to send from: {other:?}"),
                };
                self.stack.store(&p, self.natives.option_of(None));
                if self.sched.receiver_alive(c) {
                    self.stack.store(&o.result, Value::Unit);
                    // On a rendezvous channel the arm is done once the value is received.
                    self.sched.used(c, me, true);
                    if let (n, true) = self.sched.push(c, v) {
                        let (op, index) = (o.clone(), i);
                        let w = Wait::Taken(c, n);
                        return Attempt::Wait(
                            Pending::SelectTaken {
                                c,
                                n,
                                op: Box::new(op),
                                index,
                            },
                            w,
                        );
                    }
                    Ok(Value::Unit)
                } else {
                    if let Some(t) = o.sends.clone() {
                        self.leave(v, &t);
                    }
                    Err(self.natives.unit_struct(LangType::Closed))
                }
            }
            Op::Join(t) => match self.sched.take(t) {
                Some(Outcome::Value(v)) => {
                    self.moved(&v, me, Some(t));
                    Ok(v)
                }
                Some(Outcome::Error(e)) => Err(e),
                _ => return Attempt::Unwind,
            },
            Op::Stop => Ok(Value::Unit),
        };
        match outcome {
            Ok(v) => self.stack.store(&o.result, v),
            Err(e) => {
                self.stack.store(&o.error, e);
                self.stack.store(&o.failed, Value::Bool(true));
            }
        }
        Attempt::Done(Ok(Value::Int(i.fit::<i64>())))
    }
}

/// The index a scope's, task's or channel's handle holds.
fn id_of(v: &Value) -> usize {
    match v {
        Value::Int(i) => (*i).low::<usize>(),
        Value::Adt { fields, .. } => fields[0].as_int().low::<usize>(),
        other => unreachable!("a handle: {other:?}"),
    }
}

/// The key a sync cell's word at `p` parks tasks under (`task.park.1`): its place's hash.
fn park_key(p: &Value) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    match p {
        Value::Ref(at, _) => at.hash(&mut h),
        Value::Foreign(a) => return *a,
        other => unreachable!("a pointer: {other:?}"),
    }
    h.finish()
}
