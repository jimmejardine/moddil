//! What the runtime does for compiled code: tasks, scopes, channels and `select`, the
//! allocators and observers in scope, a `catch` arm's errors, the OS, the log, atomics, and
//! the values computed when compiling.

use std::sync::Arc;

use moddil_interp::FrozenRef;
use moddil_layout::{ERROR_VALUE, Shape, wide};
use moddil_mir::{
    AggregateKind, AllocOp, AtomicOp, CatchOp, GpuOp, Handle, Helper, LogOp, Operand, OsOp, Place,
    Rebias, RuntimeOp, SelectArm, SelectOp, Site, TaskOp, TrapClass,
};
use moddil_native::Threads;
use moddil_rt::{NO_TASK, RtData, RtFn};
use moddil_sema::{Item, Lang, Src, Ty};
use moddil_syntax::TextRange;

use super::Compiler;
use super::body::{Lower, PlaceRef, Val};
use super::call::Run;
use super::intrinsic::unsupported;
use crate::ffi::{self, Value};

/// Where a call's error goes, and the block that takes it.
type Catch = Option<(Place, moddil_mir::BlockId)>;

/// The error a task operation's failure is, written into the buffer before its error edge
/// takes it: the runtime's own (already there), `Closed`, or (if the flag, an `i1`, holds)
/// `Trapped`.
#[derive(Clone, Copy)]
enum Before {
    Nothing,
    Closed,
    Trapped(Value),
}

/// An argument of one of the runtime's OS functions.
#[derive(Clone, Copy)]
enum Arg {
    /// The value of the call's argument.
    V(usize),
    /// The same, or 0 if the call has none there.
    Or0(usize),
    /// The address and the length of the text or bytes the call's argument is.
    T(usize),
    /// A number.
    N(i64),
    /// No address.
    Null,
}

impl Compiler<'_> {
    /// `item`'s value for the instance of type arguments `targs` (named `name` in errors),
    /// of type `ty`, evaluated when compiling and written as data: its address.
    fn freeze(&mut self, item: Item, name: &str, targs: &[Ty], ty: &Ty) -> Result<Value, String> {
        let value =
            match moddil_interp::frozen_instance(self.db, self.program, item, targs.to_vec()) {
                Ok(Ok(v)) => v,
                Ok(Err(what)) => return Err(format!("`{name}` holds {what}")),
                Err(_) => return Err(format!("evaluating `{name}` when compiling fails")),
            };
        let data = value.data(&mut self.layouts, ty)?;
        // Each declared before any is filled, as they point to each other. Writable where
        // an `Rc` in it counts its owners.
        let made: Vec<Value> = (data.iter())
            .map(|d| (self.ir).declare_global(self.datum_type(d), d.align(), d.is_writable()))
            .collect();
        for (datum, &g) in data.into_iter().zip(&made) {
            let datum = datum.map(|of| match of {
                FrozenRef::Datum(i) => Ok(made[i]),
                FrozenRef::Text(s) => Ok(self.text_data(&s)),
                FrozenRef::Fn(f) => self.fn_pointer(f),
            })?;
            self.ir.set_initializer(g, self.datum(&datum));
        }
        Ok(made[0])
    }

    /// The data holding const item `f`'s value, of type `ty`, frozen when compiling; `None`
    /// if it is not frozen (a generic const whose value static data cannot hold), and the
    /// error if its value is not one static data can hold.
    fn frozen_static(&mut self, f: u32, targs: &[Ty], ty: &Ty) -> Result<Option<Value>, String> {
        let key = (Item::Fn(f), targs.to_vec());
        if let Some(d) = self.frozen.get(&key) {
            return Ok(Some(*d));
        }
        let name = self.items.fns[f as usize].name.clone();
        let made = if targs.is_empty() {
            if !self.items.is_frozen_const(f) {
                return Ok(None);
            }
            self.freeze(Item::Fn(f), &name, &[], ty)?
        } else {
            // A generic or trait's const, for this instance (`comptime.static.1`): one
            // whose value static data cannot hold is computed when it is first used.
            match self.freeze(Item::Fn(f), &name, targs, ty) {
                Ok(made) => made,
                Err(_) => return Ok(None),
            }
        };
        self.frozen.insert(key, made);
        Ok(Some(made))
    }

    /// The data holding the value of the `const { }` block whose item is `item`, of type
    /// `ty`, computed when compiling for the instance of type arguments `targs`
    /// (`comptime.block.2`).
    pub(super) fn frozen_block(
        &mut self,
        item: Item,
        targs: &[Ty],
        ty: &Ty,
    ) -> Result<Value, String> {
        let key = (item, targs.to_vec());
        if let Some(d) = self.frozen.get(&key) {
            return Ok(*d);
        }
        let made = self.freeze(item, "a `const { }` block", targs, ty)?;
        self.frozen.insert(key, made);
        Ok(made)
    }
}

impl Lower<'_, '_> {
    /// The address of `const` item `f`'s value for `targs`, if compiling computes it
    /// (`comptime.static.1`).
    pub(super) fn frozen_ref(&mut self, f: u32, targs: &[Ty]) -> Result<Option<Value>, String> {
        let ret = self.c.items.fns[f as usize].ret.clone();
        let ty = self.c.mono.concrete(&ret, targs);
        self.c.frozen_static(f, targs, &ty)
    }

    /// The `core` mod's `atomic` module's `load`, `store`, `swap` or `cas` (`op`), as one
    /// atomic instruction (`core.atomic.1`), into `d`: whether it is one, for a value of a
    /// number type (not a float), `bool`, `char` or a pointer. Each is sequentially
    /// consistent, as strong as any ordering asks. Other calls run the module's code.
    pub(super) fn atomic(
        &mut self,
        op: AtomicOp,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef,
    ) -> Result<bool, String> {
        let Some(Ok(t)) = targs.first().map(|t| self.scalar_ty(t)) else {
            return Ok(false);
        };
        let ir = &self.c.ir;
        if ir.is_float(t) || (t != ir.ptr && ir.width(t) > 64) {
            return Ok(false);
        }
        // An atomic is as aligned as it is wide.
        let align = if t == ir.ptr { 8 } else { ir.width(t) / 8 };
        let p = self.value(&args[0])?;
        let p = self.as_ptr(p);
        let v = match op {
            AtomicOp::Load => {
                let v = self.c.ir.load(t, p, align);
                self.c.ir.atomic(v);
                v
            }
            AtomicOp::Store => {
                let v = self.value(&args[1])?;
                let ir = &self.c.ir;
                let s = ir.store(self.as_type(v, t), p, align);
                ir.atomic(s);
                return Ok(true);
            }
            AtomicOp::Swap => {
                let v = self.value(&args[1])?;
                self.c.ir.atomic_rmw(ffi::rmw::XCHG, p, self.as_type(v, t))
            }
            AtomicOp::Cas => {
                let current = self.value(&args[1])?;
                let new = self.value(&args[2])?;
                let ir = &self.c.ir;
                let both = ir.cmpxchg(p, self.as_type(current, t), self.as_type(new, t));
                ir.extract(both, 0)
            }
        };
        self.write(d, Val::Scalar(v))?;
        Ok(true)
    }

    /// The ambient log (`obs.log.1`): the message's text to standard error, then the
    /// message dropped.
    pub(super) fn log(
        &mut self,
        op: LogOp,
        args: &[Operand],
        range: TextRange,
    ) -> Result<Val, String> {
        let name = op.level();
        let msg_ty = self.operand_ty(&args[1])?;
        let Val::Mem(msg) = self.operand(&args[1])? else {
            return unsupported(name);
        };
        let as_str =
            (Helper::StringAsStr.func(self.c.items)).ok_or("the prelude's `String::as_str`")?;
        let f = self.c.declare_fn(as_str, &[])?;
        let l = self.layout(&f.ret)?;
        let w = self.slot(&l);
        let at = PlaceRef::at(w, f.ret.clone());
        let vals = self.pass_value(Val::Scalar(msg), &f.params[0])?;
        self.emit_call(Run::Direct(f), vals, Some(&at), range)?;
        let p = self.load_word(w, 0);
        let n = self.load_len(w, 8 * wide::META);
        let level = (moddil_rt::host::LEVELS.iter())
            .position(|l| *l == name)
            .unwrap_or(0);
        let level = self.c.ir.i32(level as u32);
        self.rt_call(RtFn::Log, &[level, p, n]);
        self.drop_value(msg, &msg_ty)?;
        Ok(Val::Unit)
    }

    // ----- tasks -----------------------------------------------------------------------------

    /// The site a suspending operation deadlocks at, and whether its code is tracked.
    fn task_site(&mut self, range: TextRange) -> (Value, Value) {
        let range = self.in_call.unwrap_or(range);
        let site = self
            .c
            .site(Site::Trap(TrapClass::Deadlock, self.file, range));
        (self.c.ir.i32(site), self.c.ir.i8(u8::from(self.tracked)))
    }

    /// The handle's number at a borrow of a scope, task, sender or receiver (of type `ty`),
    /// through any borrows of it.
    fn handle_id(&mut self, v: Val, ty: &Ty) -> Result<Value, String> {
        let (mut p, mut t) = match (v, ty) {
            (Val::Scalar(p), Ty::Ref(_, inner)) => (self.as_ptr(p), (**inner).clone()),
            (Val::Mem(a), _) => return Ok(self.load_len(a, 0)),
            _ => return Err(format!("a handle of type `{ty}`")),
        };
        while let Ty::Ref(_, inner) = t {
            p = self.load_word(p, 0);
            t = (*inner).clone();
        }
        Ok(self.load_len(p, 0))
    }

    /// A buffer for the error of a call with an error edge (`catch`), or null.
    fn error_buffer(&mut self, catch: &Catch) -> Result<Value, String> {
        Ok(match catch {
            Some((p, _)) => {
                let ty = self.place(p)?.ty;
                let size = self.error_room(&ty)?;
                self.scratch(size)
            }
            None => self.c.ir.null(),
        })
    }

    /// Goes on after a task operation's `status`: 0 returned; 2 failed, its error in `buf`
    /// (or to be written first, by `before`), to the error edge; 3 unwinds; anything else
    /// traps.
    fn task_status(
        &mut self,
        status: Value,
        catch: &Catch,
        buf: Value,
        before: Before,
    ) -> Result<(), String> {
        let (ok, not) = (self.new_block(), self.new_block());
        let ir = &self.c.ir;
        ir.cond_br(ir.icmp(ffi::int::EQ, status, ir.i8(0)), ok, not);
        ir.at(not);
        if let Some((p, edge)) = catch {
            let (failed, other) = (ir.block(self.f), ir.block(self.f));
            ir.cond_br(ir.icmp(ffi::int::EQ, status, ir.i8(2)), failed, other);
            ir.at(failed);
            match before {
                Before::Nothing => {}
                Before::Closed => self.write_closed(buf)?,
                Before::Trapped(built) => {
                    let (yes, done) = (self.new_block(), self.new_block());
                    self.c.ir.cond_br(built, yes, done);
                    self.c.ir.at(yes);
                    self.write_trapped(buf)?;
                    self.c.ir.br(done);
                    self.c.ir.at(done);
                }
            }
            self.read_error(buf, p)?;
            let e = self.block(edge.index())?;
            self.c.ir.br(e);
            self.c.ir.at(other);
        }
        self.not_returned(status);
        self.c.ir.at(ok);
        Ok(())
    }

    /// A task's description for the runtime ([`moddil_rt::TaskSpec`]), in a slot: closure
    /// `f`, its captures copied to memory the task owns, with argument `arg`.
    fn task_spec(&mut self, f: &Operand, arg: Value) -> Result<Value, String> {
        let ty = self.operand_ty(f)?;
        let Ty::Closure(c) = &ty else {
            return Err(format!("a task of type `{ty}`"));
        };
        let c = c.clone();
        let code = self.c.task_tramp(&c)?;
        let ret = self.c.declare_closure(&c)?.ret;
        let l = self.layout(&ty)?;
        let size = self.c.ir.i64(i64::from(l.size));
        let align = self.c.ir.i64(i64::from(l.align.max(1)));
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
        let drop = self.drop_fn(&ret)?;
        // What drops its error, if it is suppressed (`err.suppressed.1`): tagged, as an
        // error set is, whatever its type.
        let fails = match self.c.mono.concrete(&c.fails, &[]) {
            t @ Ty::Errors(_) => t,
            t => Ty::Errors(Arc::from([t])),
        };
        let (err_drop, err_vtables) = if c.fails == Ty::Never {
            (self.c.ir.null(), self.c.ir.null())
        } else {
            // Its error set's members' `Error` vtables, for a suppressed error of it.
            (self.drop_fn(&fails)?, self.c.error_vtables(&fails)?)
        };
        // `moddil_rt::TaskSpec`: the code and the captures, words; the size, alignment,
        // argument and room for the result and the error, 64 bits each; the drop glues and
        // the vtables, a word each.
        let spec = self.scratch(80);
        let ir = &self.c.ir;
        let arg = if ir.type_of(arg) == ir.ptr {
            ir.ptrtoint(arg, ir.i64)
        } else {
            ir.resize(arg, ir.i64, false)
        };
        let words = [
            code,
            captures,
            size,
            align,
            arg,
            ir.i64(i64::from(out)),
            ir.i64(i64::from(err)),
            drop,
            err_drop,
            err_vtables,
        ];
        for (k, v) in words.into_iter().enumerate() {
            ir.store(v, ir.offset(spec, 8 * k as u64), 8);
        }
        Ok(spec)
    }

    /// Writes the prelude's `Closed`, tagged, at `buf`.
    fn write_closed(&mut self, buf: Value) -> Result<(), String> {
        let closed = self.c.prelude_ty(Lang::Closed)?;
        self.write_error(buf, Val::Unit, &closed)
    }

    /// Writes, tagged at `buf`, the prelude's `Trapped` for the trap an isolated scope
    /// failed with: its class and where it was, as `file:line:column`.
    fn write_trapped(&mut self, buf: Value) -> Result<(), String> {
        let trapped = self.c.prelude_ty(Lang::Trapped)?;
        let l = self.layout(&trapped)?;
        let Shape::Fields(fs) = &l.shape else {
            return Err("the prelude's `Trapped`".to_string());
        };
        let fs = fs.clone();
        let from_str =
            (Helper::StringFromStr.func(self.c.items)).ok_or("the prelude's `String::from_str`")?;
        let f = self.c.declare_fn(from_str, &[])?;
        let tag = self.c.ir.i64(i64::from(trapped.adt().unwrap_or(0)));
        self.c.ir.store(tag, buf, 1);
        for (which, (off, ty)) in fs.iter().enumerate() {
            let len = self.scratch(8);
            let which = self.c.ir.i32(which as u32);
            let p = self
                .rt_call(RtFn::Trapped, &[which, len])
                .expect("an address");
            let n = self.load_len(len, 0);
            let w = self.wide(p, n);
            let at = self.c.ir.offset(buf, u64::from(ERROR_VALUE + off));
            let dest = PlaceRef::at(at, ty.clone());
            let vals = self.pass_value(Val::Mem(w), &f.params[0])?;
            let span = self.span;
            self.emit_call(Run::Direct(f.clone()), vals, Some(&dest), span)?;
        }
        Ok(())
    }

    /// A destructor the scheduler runs: of a `Task` (given up without a `join`), a `Sender`
    /// or a `Receiver`, at `addr`, whose type has the arguments `targs`.
    pub(super) fn native_drop(
        &mut self,
        handle: Handle,
        addr: Value,
        targs: &[Ty],
    ) -> Result<(), String> {
        let id = self.load_len(addr, 0);
        match handle {
            Handle::Task => {
                let st = self.rt_call(RtFn::Detach, &[id]).expect("a status");
                self.passed_on(st);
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
                self.passed_on(st);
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
        catch: &Catch,
    ) -> Result<(), String> {
        match op {
            RuntimeOp::Os(op) => self.os(op, args, d),
            RuntimeOp::Gpu(op) => self.gpu(op, targs, args, d),
            RuntimeOp::Alloc(op) => self.alloc_op(op, args, d),
            RuntimeOp::Catch(op) => self.catch_op(op, args, d),
            RuntimeOp::Task(op) => self.task(op, targs, args, d, range, catch),
        }
    }

    /// The two words of the `&dyn Alloc` or `&dyn Logger` that `o` is: its data and its
    /// vtable.
    fn dyn_words(&mut self, o: &Operand) -> Result<[Value; 2], String> {
        let Val::Mem(w) = self.operand(o)? else {
            return Err("an allocator not as a `&dyn Alloc`".to_string());
        };
        Ok([self.load_word(w, 0), self.load_word(w, 8 * wide::META)])
    }

    /// The operation `op` on the allocators (`alloc.with.1`) and loggers (`obs.log.2`) in
    /// scope, on the ranges allocators own (`alloc.claim.1`), or on memory, its result
    /// written to `d`.
    fn alloc_op(&mut self, op: AllocOp, args: &[Operand], d: &PlaceRef) -> Result<(), String> {
        // The runtime's function, given the call's arguments as they are, its result (if
        // it gives one) the call's.
        let plain = |me: &mut Self, f: RtFn| -> Result<(), String> {
            let vals = (args.iter())
                .map(|a| me.value(a))
                .collect::<Result<Vec<_>, _>>()?;
            match me.rt_call(f, &vals) {
                Some(v) => me.write(d, Val::Scalar(v)),
                None => Ok(()),
            }
        };
        match op {
            AllocOp::Push | AllocOp::LoggerPush | AllocOp::TracerPush | AllocOp::MeterPush => {
                let f = match op {
                    AllocOp::Push => RtFn::AllocPush,
                    AllocOp::LoggerPush => RtFn::LoggerPush,
                    AllocOp::TracerPush => RtFn::TracerPush,
                    _ => RtFn::MeterPush,
                };
                let words = self.dyn_words(&args[0])?;
                self.rt_call(f, &words);
            }
            AllocOp::PushNone => {
                let zero = self.c.ir.i64(0);
                self.rt_call(RtFn::AllocPush, &[zero, zero]);
            }
            AllocOp::Pop => return plain(self, RtFn::AllocPop),
            AllocOp::LoggerPop => return plain(self, RtFn::LoggerPop),
            AllocOp::TracerPop => return plain(self, RtFn::TracerPop),
            AllocOp::MeterPop => return plain(self, RtFn::MeterPop),
            // The trace the task is in (`obs.trace.1`).
            AllocOp::TraceSet => return plain(self, RtFn::TraceSet),
            AllocOp::TracePart => return plain(self, RtFn::TracePart),
            AllocOp::TraceFresh => return plain(self, RtFn::TraceFresh),
            // The spans the task is in (`obs.span.1`).
            AllocOp::SpanPush => {
                let (p, n) = self.text(&args[0])?;
                let id = self.rt_call(RtFn::SpanPush, &[p, n]).expect("its number");
                self.write(d, Val::Scalar(id))?;
            }
            AllocOp::SpanPop => return plain(self, RtFn::SpanPop),
            AllocOp::SpanTop => return plain(self, RtFn::SpanTop),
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
                let p = self.value(&args[0])?;
                let len = self.value(&args[1])?;
                let [data, vt] = self.dyn_words(&args[2])?;
                self.rt_call(RtFn::RangeAdd, &[p, len, data, vt]);
            }
            AllocOp::RangeRemove => return plain(self, RtFn::RangeRemove),
            AllocOp::RangeOwner => {
                let p = self.value(&args[0])?;
                let a = self.addr_of(d)?;
                self.rt_call(RtFn::RangeOwner, &[p, a]);
            }
            AllocOp::RangeOwn => {
                let p = self.value(&args[0])?;
                let [data, vt] = self.dyn_words(&args[1])?;
                self.rt_call(RtFn::RangeOwn, &[p, data, vt]);
            }
            AllocOp::RawAlloc => return plain(self, RtFn::Alloc),
            AllocOp::RawTryAlloc => return plain(self, RtFn::TryAlloc),
            AllocOp::RawFree => return plain(self, RtFn::Free),
            AllocOp::RawMove => return plain(self, RtFn::Memmove),
        }
        Ok(())
    }

    /// A `catch` arm's operation `op` (`err.suppressed.1`), its result written to `d`.
    fn catch_op(&mut self, op: CatchOp, args: &[Operand], d: &PlaceRef) -> Result<(), String> {
        match op {
            CatchOp::Begin => {
                self.rt_call(RtFn::CatchBegin, &[]);
            }
            CatchOp::End => {
                self.rt_call(RtFn::CatchEnd, &[]);
            }
            CatchOp::SuppressedCount | CatchOp::NoteCount => {
                let f = match op {
                    CatchOp::SuppressedCount => RtFn::SuppressedCount,
                    _ => RtFn::NoteCount,
                };
                let of = self.value(&args[0])?;
                let n = self.rt_call(f, &[of]).expect("a count");
                self.write(d, Val::Scalar(n))?;
            }
            CatchOp::SuppressedAt | CatchOp::NoteAt => {
                let f = match op {
                    CatchOp::SuppressedAt => RtFn::SuppressedAt,
                    _ => RtFn::NoteAt,
                };
                let i = self.value(&args[0])?;
                let a = self.addr_of(d)?;
                self.rt_call(f, &[i, a]);
            }
        }
        Ok(())
    }

    /// Runs on the value of type `ty` at `addr`, which another task gave the running one,
    /// what takes its `Rc`s' bias (`rc.task.2`).
    fn rebias(&mut self, addr: Value, ty: &Ty) -> Result<(), String> {
        match self.c.mono.rebias(ty) {
            Some(Rebias::Dyn) => Err("a `dyn` value moved to a task by itself".to_string()),
            how => self.moved(addr, how),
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
        catch: &Catch,
    ) -> Result<(), String> {
        // The runtime's function, given the call's arguments as they are, its result the
        // call's.
        let plain = |me: &mut Self, f: RtFn| -> Result<(), String> {
            let vals = (args.iter())
                .map(|a| me.value(a))
                .collect::<Result<Vec<_>, _>>()?;
            match me.rt_call(f, &vals) {
                Some(v) => me.write(d, Val::Scalar(v)),
                None => Ok(()),
            }
        };
        match op {
            TaskOp::InstallRuntime => plain(self, RtFn::InstallRuntime),
            TaskOp::Parallel => plain(self, RtFn::Parallel),
            TaskOp::HashSeed => plain(self, RtFn::HashSeed),
            TaskOp::ExecutorOfTask => plain(self, RtFn::ExecutorOfTask),
            TaskOp::ExecutorWorkers => plain(self, RtFn::ExecutorWorkers),
            TaskOp::ExecutorNew => plain(self, RtFn::ExecutorNew),
            TaskOp::ScopeOpen => plain(self, RtFn::ScopeOpen),
            TaskOp::Unpark => plain(self, RtFn::Unpark),
            // A channel's end the running task was moved (`task.sched.1`).
            TaskOp::Held => plain(self, RtFn::ChanHeld),
            TaskOp::Elapsed => plain(self, RtFn::Elapsed),
            TaskOp::TaskId => {
                let t = if self.c.threads == Threads::Many {
                    // The word, unless it holds no task's number (under the parallel
                    // runtime, whose tasks run at once): then the call, which gives the
                    // thread's.
                    let at = self.c.rt_word(RtData::Task);
                    let (call, done) = (self.new_block(), self.new_block());
                    let ir = &self.c.ir;
                    let word = ir.load(ir.i64, at, 8);
                    ir.atomic(word);
                    let from = ir.current();
                    let none = ir.icmp(ffi::int::EQ, word, ir.i64(NO_TASK));
                    ir.cond_br(none, call, done);
                    ir.at(call);
                    let t = self.rt_call(RtFn::TaskId, &[]).expect("a task's number");
                    let ir = &self.c.ir;
                    ir.br(done);
                    ir.at(done);
                    ir.phi(ir.i64, &[(word, from), (t, call)])
                } else {
                    self.rt_call(RtFn::TaskId, &[]).expect("a task's number")
                };
                self.write(d, Val::Scalar(t))
            }
            // A value dropped in another task (`__drop_in`): passed to the runtime as a
            // send's is.
            TaskOp::DropIn => {
                let owner = self.value(&args[0])?;
                let t = targs.first().cloned().ok_or("a value without its type")?;
                let l = self.layout(&t)?;
                let v = self.operand(&args[1])?;
                let tmp = self.slot(&l);
                self.write(&PlaceRef::at(tmp, t.clone()), v)?;
                let n = self.c.ir.i64(i64::from(l.size));
                let drop = self.drop_fn(&t)?;
                let st = self
                    .rt_call(RtFn::DropIn, &[owner, tmp, n, drop])
                    .expect("a status");
                self.passed_on(st);
                Ok(())
            }
            TaskOp::ScopeRun => {
                let sty = self.operand_ty(&args[0])?;
                let scope = self.operand(&args[0])?;
                let Val::Scalar(sp) = scope else {
                    return Err("a scope not by borrow".to_string());
                };
                let id = self.handle_id(scope, &sty)?;
                let spec = self.task_spec(&args[1], sp)?;
                let out = self.addr_of(d)?;
                let buf = self.error_buffer(catch)?;
                let (site, tracked) = self.task_site(range);
                let st = self
                    .rt_call(RtFn::ScopeRun, &[id, spec, out, buf, site, tracked])
                    .expect("a status");
                // 4: an isolated scope that trapped fails with `Trapped`, which is built.
                let ir = &self.c.ir;
                let built = ir.icmp(ffi::int::EQ, st, ir.i8(4));
                let st = ir.select(built, ir.i8(2), st);
                self.task_status(st, catch, buf, Before::Trapped(built))?;
                // A result moved from another task takes its `Rc`s' bias (`rc.task.2`).
                self.rebias(out, &d.ty)
            }
            TaskOp::Spawn => {
                let sty = self.operand_ty(&args[0])?;
                let scope = self.operand(&args[0])?;
                let id = self.handle_id(scope, &sty)?;
                let zero = self.c.ir.i64(0);
                let spec = self.task_spec(&args[1], zero)?;
                // The executor's number, its one field.
                let on = match self.operand(&args[2])? {
                    Val::Scalar(v) => v,
                    Val::Mem(a) => self.load_len(a, 0),
                    Val::Unit => return Err("an executor not as a number".to_string()),
                };
                let t = self.rt_call(RtFn::Spawn, &[id, spec, on]).expect("a task");
                let a = self.addr_of(d)?;
                self.c.ir.store(t, a, 1);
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
                let out = self.addr_of(d)?;
                let buf = self.error_buffer(catch)?;
                let (site, tracked) = self.task_site(range);
                let st = self
                    .rt_call(RtFn::Join, &[id, out, buf, site, tracked])
                    .expect("a status");
                self.task_status(st, catch, buf, Before::Nothing)?;
                self.rebias(out, &d.ty)
            }
            TaskOp::YieldNow | TaskOp::StopRequested => {
                let f = match op {
                    TaskOp::YieldNow => RtFn::YieldNow,
                    _ => RtFn::StopRequested,
                };
                let (site, tracked) = self.task_site(range);
                let st = self.rt_call(f, &[site, tracked]).expect("a status");
                let null = self.c.ir.null();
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
                let null = self.c.ir.null();
                self.task_status(st, catch, null, Before::Nothing)
            }
            // A timer's channel (`task.timer.1`): its id is the `Receiver`'s.
            TaskOp::Timer => {
                let n = self.value(&args[0])?;
                let c = self.rt_call(RtFn::Timer, &[n]).expect("a channel");
                let a = self.addr_of(d)?;
                self.c.ir.store(c, a, 1);
                Ok(())
            }
            TaskOp::Channel => {
                let n = self.value(&args[0])?;
                let ok = self.c.ir.icmp(ffi::int::SGE, n, self.c.ir.i64(0));
                self.check(ok, TrapClass::CapacityExceeded, range)?;
                let c = self.rt_call(RtFn::Channel, &[n]).expect("a channel");
                let a = self.addr_of(d)?;
                let l = self.layout(&d.ty)?;
                if let Shape::Fields(fs) = &l.shape {
                    for (off, _) in fs {
                        self.c.ir.store(c, self.c.ir.offset(a, u64::from(*off)), 1);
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
                self.c.ir.store(id, a, 1);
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
                self.write(&PlaceRef::at(tmp, t.clone()), v)?;
                let n = self.c.ir.i64(i64::from(l.size));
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

    /// An `Option<T>` into `d` from a receive: `get` writes a value at its argument and
    /// gives 0 (`Some`), 5 (`None`), 3 (unwind) or 1 (a trap).
    fn receive(
        &mut self,
        d: &PlaceRef,
        get: impl FnOnce(&mut Self, Value) -> Value,
    ) -> Result<(), String> {
        let l = self.layout(&d.ty)?;
        let Shape::Enum { tag, variants } = &l.shape else {
            return Err(format!("a receive into a `{}`", d.ty));
        };
        let (tag, payload, ty) = (tag.clone(), variants[1][0].0, variants[1][0].1.clone());
        let a = self.addr_of(d)?;
        let out = self.c.ir.offset(a, u64::from(payload));
        let st = get(self, out);
        let (some, not, none) = (self.new_block(), self.new_block(), self.new_block());
        let (other, join) = (self.new_block(), self.new_block());
        let ir = &self.c.ir;
        ir.cond_br(ir.icmp(ffi::int::EQ, st, ir.i8(0)), some, not);
        ir.at(some);
        self.set_variant(a, &tag, 1);
        // A value received from another task takes its `Rc`s' bias (`rc.task.2`).
        self.rebias(out, &ty)?;
        let ir = &self.c.ir;
        ir.br(join);
        ir.at(not);
        ir.cond_br(ir.icmp(ffi::int::EQ, st, ir.i8(5)), none, other);
        ir.at(none);
        self.set_variant(a, &tag, 0);
        self.c.ir.br(join);
        self.c.ir.at(other);
        self.not_returned(st);
        self.c.ir.at(join);
        Ok(())
    }

    /// Goes on after `status` of one of `select`'s operations if it is 0; if it is 2, at
    /// `failed`; and passes on anything else.
    fn arm_status(&mut self, status: Value) -> (ffi::Block, ffi::Block) {
        let (done, not, failed, other) = (
            self.new_block(),
            self.new_block(),
            self.new_block(),
            self.new_block(),
        );
        let ir = &self.c.ir;
        ir.cond_br(ir.icmp(ffi::int::EQ, status, ir.i8(0)), done, not);
        ir.at(not);
        ir.cond_br(ir.icmp(ffi::int::EQ, status, ir.i8(2)), failed, other);
        ir.at(other);
        self.not_returned(status);
        (done, failed)
    }

    /// A `select` terminator (`task.select.1`): waits until an arm's operation is ready,
    /// does it (its result, or its error and that it failed, into the arm's places), and
    /// gives the arm's index to `d`.
    pub(super) fn select(
        &mut self,
        list: &[SelectArm],
        d: &PlaceRef,
        range: TextRange,
    ) -> Result<(), String> {
        // An arm on a `#[selectable]` function waits for the runtimes (`task.select.3`).
        if list.iter().any(|a| a.op == SelectOp::Stub) {
            self.trap(TrapClass::Unimplemented, range)?;
            // What follows is never reached.
            let dead = self.new_block();
            self.c.ir.at(dead);
            return Ok(());
        }
        let n = list.len() as u32;
        let ops = self.scratch(16 * n.max(1));
        let mut ids = Vec::new();
        for (k, a) in list.iter().enumerate() {
            // A wait for a receiver to be ready (`task.select.5`) is a receive's, to the
            // runtime.
            let id = if a.op == SelectOp::Stop {
                self.c.ir.i64(0)
            } else {
                let ty = self.operand_ty(&a.handle)?;
                let v = self.operand(&a.handle)?;
                self.handle_id(v, &ty)?
            };
            let ir = &self.c.ir;
            ir.store(ir.i64(a.op.code()), ir.offset(ops, 16 * k as u64), 8);
            ir.store(id, ir.offset(ops, 16 * k as u64 + 8), 8);
            ids.push(id);
        }
        let count = self.c.ir.i64(i64::from(n));
        let (site, tracked) = self.task_site(range);
        let chosen = self
            .rt_call(RtFn::Select, &[count, ops, site, tracked])
            .expect("an index");
        // -1: a trap; -3: unwind.
        let (ok, bad) = (self.new_block(), self.new_block());
        let ir = &self.c.ir;
        let zero = ir.zero(ir.type_of(chosen));
        ir.cond_br(ir.icmp(ffi::int::SLT, chosen, zero), bad, ok);
        ir.at(bad);
        let st = ir.resize(ir.neg(chosen), ir.i8, false);
        self.not_returned(st);
        self.c.ir.at(ok);
        let join = self.new_block();
        for (k, a) in list.iter().enumerate() {
            let (yes, no) = (self.new_block(), self.new_block());
            let ir = &self.c.ir;
            let is = ir.icmp(
                ffi::int::EQ,
                chosen,
                ir.const_int(ir.type_of(chosen), k as u64),
            );
            ir.cond_br(is, yes, no);
            ir.at(yes);
            let result = self.place(&a.result)?;
            let id = ids[k];
            let fail = |lw: &mut Self, buf: Value| -> Result<(), String> {
                lw.read_error(buf, &a.error)?;
                let f = lw.place(&a.failed)?;
                let t = lw.c.ir.i8(1);
                lw.write(&f, Val::Scalar(t))
            };
            let error_room = |lw: &mut Self| -> Result<Value, String> {
                let er = lw.place(&a.error)?;
                let room = lw.error_room(&er.ty)?;
                Ok(lw.scratch(room))
            };
            match a.op {
                SelectOp::Recv => {
                    self.receive(&result, |lw, out| {
                        lw.rt_call(RtFn::RecvNow, &[id, out]).expect("a status")
                    })?;
                }
                SelectOp::Send => {
                    // The value, held as `Some`, is sent, or dropped: either way it is
                    // gone, and its place is left `None`.
                    let p = a.send.clone().ok_or("a send arm's value")?;
                    let held = self.place(&p)?;
                    let pr = self.place(&p.downcast(1).field(0))?;
                    let l = self.layout(&pr.ty)?;
                    let size = self.c.ir.i64(i64::from(l.size));
                    let drop = self.drop_fn(&pr.ty)?;
                    let (site, tracked) = self.task_site(range);
                    let st = self
                        .rt_call(RtFn::SendNow, &[id, pr.addr, size, drop, site, tracked])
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
                    let (sent, closed) = self.arm_status(st);
                    self.c.ir.at(closed);
                    let buf = error_room(self)?;
                    self.write_closed(buf)?;
                    fail(self, buf)?;
                    self.c.ir.br(sent);
                    self.c.ir.at(sent);
                }
                SelectOp::Join => {
                    let out = self.addr_of(&result)?;
                    let buf = error_room(self)?;
                    let st = self
                        .rt_call(RtFn::JoinNow, &[id, out, buf])
                        .expect("a status");
                    let (done, failed) = self.arm_status(st);
                    let after = self.new_block();
                    self.c.ir.at(failed);
                    fail(self, buf)?;
                    self.c.ir.br(after);
                    self.c.ir.at(done);
                    self.rebias(out, &result.ty)?;
                    self.c.ir.br(after);
                    self.c.ir.at(after);
                }
                // Ready, or asked to stop: nothing is written.
                SelectOp::Ready | SelectOp::Stop | SelectOp::Stub => {}
            }
            self.c.ir.br(join);
            self.c.ir.at(no);
        }
        self.c.ir.br(join);
        self.c.ir.at(join);
        let chosen = self.c.ir.resize(chosen, self.c.ir.i64, true);
        self.write(d, Val::Scalar(chosen))
    }

    // ----- the GPU ---------------------------------------------------------------------------

    /// Text `text` kept with the program's, as a `&str`.
    fn kept_text(&mut self, text: &str) -> Value {
        let p = self.c.text_data(text);
        let n = self.c.ir.i64(text.len() as i64);
        self.wide(p, n)
    }

    /// A call of the `core` mod's `gpu` module, `op`, into `d` (`gpu.1`): a kernel's WGSL
    /// (made here, kept as text), a value's bytes and its memory, and the runtime's
    /// dispatch and frame.
    fn gpu(
        &mut self,
        op: GpuOp,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef,
    ) -> Result<(), String> {
        let (db, program) = (self.c.db, self.c.program);
        // The runtime's function, given the call's arguments (a text as its address and
        // length), its result the call's.
        let plain = |me: &mut Self, f: RtFn, texts: &[usize]| -> Result<(), String> {
            let mut vals = Vec::new();
            for (k, a) in args.iter().enumerate() {
                if texts.contains(&k) {
                    let (p, n) = me.text(a)?;
                    vals.extend([p, n]);
                } else {
                    vals.push(me.value(a)?);
                }
            }
            match me.rt_call(f, &vals) {
                Some(v) => me.write(d, Val::Scalar(v)),
                None => Ok(()),
            }
        };
        match op {
            GpuOp::Source => {
                let k = moddil_gpu::kernel_of(db, program, &targs[0])
                    .ok_or("`gpu::source` of other than a `#[kernel]` named as a value")?;
                let text = moddil_gpu::wgsl(db, program, k, &mut self.c.layouts)?;
                let w = self.kept_text(&text);
                self.write(d, Val::Mem(w))
            }
            GpuOp::Bytes => {
                let size = self.layout(&targs[0])?.size;
                let p = self.value(&args[0])?;
                let n = self.c.ir.i64(i64::from(size));
                let w = self.wide(p, n);
                self.write(d, Val::Mem(w))
            }
            GpuOp::Memories => {
                let n = moddil_gpu::memory_slots(db, program, &targs[0], &mut self.c.layouts)?;
                let n = self.c.ir.i64(n.len() as i64);
                self.write(d, Val::Scalar(n))
            }
            // The `k`th memory of the value: where its slot says, as long as it says. An
            // empty slice, at the value itself, for a `k` that is none.
            GpuOp::Memory => {
                let slots = moddil_gpu::memory_slots(db, program, &targs[0], &mut self.c.layouts)?;
                let v = self.value(&args[0])?;
                let v = self.as_ptr(v);
                let k = self.value(&args[1])?;
                let mut p = v;
                let mut n = self.c.ir.i64(0);
                for (i, slot) in slots.iter().enumerate() {
                    let address = self.load_word(v, slot.address as u32);
                    let length = self.load_len(v, slot.length as u32);
                    let ir = &self.c.ir;
                    let is = ir.icmp(ffi::int::EQ, k, ir.const_int(ir.type_of(k), i as u64));
                    let bytes = ir.mul(length, ir.i64(i64::from(slot.stride)));
                    p = ir.select(is, address, p);
                    n = ir.select(is, bytes, n);
                }
                let w = self.wide(p, n);
                self.write(d, Val::Mem(w))
            }
            // A byte for each of the value's: 1 for one a kernel reads. Kept with the
            // texts, which it is (of the characters 0 and 1), so one serves every call.
            GpuOp::Crossing => {
                let size = u64::from(self.layout(&targs[0])?.size);
                let read =
                    moddil_gpu::bytes_read(db, program, &targs[0], &mut self.c.layouts, size, 8);
                let text: String = read.iter().map(|r| char::from(u8::from(*r))).collect();
                let w = self.kept_text(&text);
                self.write(d, Val::Mem(w))
            }
            GpuOp::Start => plain(self, RtFn::GpuStart, &[0, 1, 2]),
            // The channel the scheduler brings the launch's completion on: its id is the
            // `Receiver`'s, as for a channel the OS feeds.
            GpuOp::Completion => {
                let launch = self.value(&args[0])?;
                let kind = self.c.ir.i64(4);
                let c = self
                    .rt_call(RtFn::OsChannel, &[kind, launch])
                    .expect("a channel");
                let a = self.addr_of(d)?;
                self.c.ir.store(c, a, 1);
                Ok(())
            }
            GpuOp::Collect => plain(self, RtFn::GpuCollect, &[1]),
            GpuOp::Release => plain(self, RtFn::GpuRelease, &[]),
            GpuOp::TrapTile => plain(self, RtFn::GpuTrapTile, &[]),
            GpuOp::Instance => plain(self, RtFn::GpuInstance, &[]),
            GpuOp::InstanceEnd => plain(self, RtFn::GpuInstanceEnd, &[]),
            // A kernel's trap, reported by the GPU as its site (`gpu.trap.1`): trapped
            // here, at the check's own source, in the instance for the tile it names
            // (`gpu.trap.2`).
            GpuOp::Trap => {
                let x = self.value(&args[2])?;
                let y = self.value(&args[3])?;
                self.rt_call(RtFn::GpuInstance, &[x, y]);
                let k = moddil_gpu::kernel_of(db, program, &targs[0])
                    .ok_or("`gpu::trap` of other than a `#[kernel]` named as a value")?;
                let (_, sites) = moddil_gpu::wgsl_sites(db, program, k, &mut self.c.layouts)?;
                let site = self.value(&args[1])?;
                let here = (self.file, self.span);
                for (i, (class, src, range)) in sites.iter().enumerate() {
                    let (hit, next) = (self.new_block(), self.new_block());
                    let ir = &self.c.ir;
                    let is = ir.icmp(ffi::int::EQ, site, ir.const_int(ir.type_of(site), i as u64));
                    ir.cond_br(is, hit, next);
                    ir.at(hit);
                    let (file, range) = match src {
                        Src::File(f) => (*f, *range),
                        _ => here,
                    };
                    self.trap_there(*class, file, range)?;
                    self.c.ir.at(next);
                }
                self.trap(TrapClass::Unreachable, here.1)?;
                // It does not return: what follows the call is never reached.
                let after = self.new_block();
                self.c.ir.at(after);
                Ok(())
            }
            GpuOp::Show => plain(self, RtFn::GpuShow, &[0]),
            GpuOp::Frame => {
                let (p, _) = self.text(&args[0])?;
                self.rt_call(RtFn::GpuFrame, &[p]);
                Ok(())
            }
        }
    }

    // ----- the OS ----------------------------------------------------------------------------

    /// A call of the `core` mod's `os` module, `op`, into `d` (`os.1`): the runtime's
    /// function for it, with each `&str` and `&[u8]` as its address and length.
    fn os(&mut self, op: OsOp, args: &[Operand], d: &PlaceRef) -> Result<(), String> {
        use Arg::{N, Null, Or0, T, V};
        let what = N(file_what(op));
        // What the runtime's function is given, and whether what it gives is the call's
        // result (a channel the OS feeds is its `Receiver`'s id instead).
        let (given, result): (&[Arg], bool) = match op {
            OsOp::ArgCount
            | OsOp::Random
            | OsOp::WallClock
            | OsOp::TaskTreeLen
            | OsOp::TermOpen
            | OsOp::StdinOpen
            | OsOp::TermSize => (&[], true),
            OsOp::FlushStdout => (&[], false),
            OsOp::ArgLen | OsOp::Listen | OsOp::FileClose | OsOp::Unsent | OsOp::TermRaw => {
                (&[V(0)], true)
            }
            OsOp::ArgCopy => (&[V(0), T(1)], false),
            OsOp::EnvLen => (&[T(0)], true),
            OsOp::EnvCopy => (&[T(0), T(1)], false),
            OsOp::WriteStderr | OsOp::WriteStdout | OsOp::TaskTreeCopy => (&[T(0)], false),
            OsOp::Connect => (&[T(0), V(1)], true),
            OsOp::Fetch => (&[T(0), T(1), T(2), T(3)], true),
            OsOp::Take | OsOp::TakeLine | OsOp::Send | OsOp::FileRead | OsOp::FileWrite => {
                (&[V(0), T(1)], true)
            }
            OsOp::WebCrypto => (&[V(0), T(1), T(2), T(3), T(4)], true),
            OsOp::Close => (&[V(0)], false),
            // The file system (`os.file.1`): what the runtime's function shared by several
            // is asked first.
            OsOp::FileOpen => (&[V(0), T(1), V(2)], true),
            OsOp::FileSeek => (&[what, V(0), V(1), V(2)], true),
            OsOp::FileSync | OsOp::FileSyncData => (&[what, V(0), N(0), N(0)], true),
            OsOp::FileReadAt | OsOp::FileWriteAt => (&[what, V(0), V(1), T(2)], true),
            OsOp::FileStatOpen => (&[what, V(0), N(0), T(1)], true),
            OsOp::FileSetTimes | OsOp::FileSetReadOnly | OsOp::FileSetMode => {
                (&[what, V(0), T(1), V(2), Or0(3)], true)
            }
            OsOp::FileSetTimesOpen | OsOp::FileSetReadOnlyOpen | OsOp::FileSetModeOpen => {
                (&[what, V(0), Null, N(0), V(1), Or0(2)], true)
            }
            OsOp::FileSize | OsOp::FileRemove | OsOp::DirCreate | OsOp::FileRoot => {
                (&[what, V(0), T(1)], true)
            }
            OsOp::FileRename
            | OsOp::DirList
            | OsOp::FileStat
            | OsOp::LinkStat
            | OsOp::Symlink
            | OsOp::ReadLink
            | OsOp::HardLink => (&[what, V(0), T(1), T(2)], true),
            OsOp::Incoming => (&[N(0), V(0)], false),
            OsOp::Arrivals => (&[N(1), V(0)], false),
            OsOp::Room => (&[N(3), V(0)], false),
            OsOp::Signals => (&[N(2), N(0)], false),
        };
        let mut vals = Vec::new();
        for a in given.iter().copied() {
            match a {
                V(k) => vals.push(self.value(&args[k])?),
                Or0(k) => vals.push(match args.get(k) {
                    Some(a) => self.value(a)?,
                    None => self.c.ir.i64(0),
                }),
                T(k) => {
                    let (p, n) = self.text(&args[k])?;
                    vals.extend([p, n]);
                }
                N(n) => vals.push(self.c.ir.i64(n)),
                Null => vals.push(self.c.ir.null()),
            }
        }
        let r = self.rt_call(os_fn(op), &vals);
        match (r, result) {
            (Some(r), true) => self.write(d, Val::Scalar(r)),
            // A channel the OS feeds: its id is the `Receiver`'s.
            (Some(c), false)
                if matches!(
                    op,
                    OsOp::Incoming | OsOp::Arrivals | OsOp::Room | OsOp::Signals
                ) =>
            {
                let a = self.addr_of(d)?;
                self.c.ir.store(c, a, 1);
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

/// The runtime's function for `op`: its own, or one it shares (a channel the OS feeds, what
/// is asked of a path).
fn os_fn(op: OsOp) -> RtFn {
    match op {
        OsOp::ArgCount => RtFn::OsArgCount,
        OsOp::ArgLen => RtFn::OsArgLen,
        OsOp::ArgCopy => RtFn::OsArgCopy,
        OsOp::EnvLen => RtFn::OsEnvLen,
        OsOp::EnvCopy => RtFn::OsEnvCopy,
        OsOp::WriteStderr => RtFn::OsWriteStderr,
        OsOp::WriteStdout => RtFn::OsWriteStdout,
        OsOp::FlushStdout => RtFn::OsFlushStdout,
        OsOp::StdinOpen => RtFn::OsStdinOpen,
        OsOp::TaskTreeLen => RtFn::OsTaskTreeLen,
        OsOp::TaskTreeCopy => RtFn::OsTaskTreeCopy,
        OsOp::Random => RtFn::OsRandom,
        OsOp::WallClock => RtFn::OsWallClock,
        OsOp::Listen => RtFn::OsListen,
        OsOp::TermOpen => RtFn::OsTermOpen,
        OsOp::TermSize => RtFn::OsTermSize,
        OsOp::TermRaw => RtFn::OsTermRaw,
        OsOp::Connect => RtFn::OsConnect,
        OsOp::Fetch => RtFn::OsFetch,
        OsOp::Incoming | OsOp::Arrivals | OsOp::Signals | OsOp::Room => RtFn::OsChannel,
        OsOp::Take => RtFn::OsTake,
        OsOp::TakeLine => RtFn::OsTakeLine,
        OsOp::Unsent => RtFn::OsUnsent,
        OsOp::Send => RtFn::OsSend,
        OsOp::WebCrypto => RtFn::OsWebCrypto,
        OsOp::Close => RtFn::OsClose,
        OsOp::FileOpen => RtFn::OsFileOpen,
        OsOp::FileRead => RtFn::OsFileRead,
        OsOp::FileWrite => RtFn::OsFileWrite,
        OsOp::FileClose => RtFn::OsFileClose,
        OsOp::FileSeek | OsOp::FileSync | OsOp::FileSyncData => RtFn::OsFileCtl,
        OsOp::FileReadAt | OsOp::FileWriteAt | OsOp::FileStatOpen => RtFn::OsFileAt,
        OsOp::FileSetTimes
        | OsOp::FileSetReadOnly
        | OsOp::FileSetMode
        | OsOp::FileSetTimesOpen
        | OsOp::FileSetReadOnlyOpen
        | OsOp::FileSetModeOpen => RtFn::OsFileSet,
        OsOp::FileSize | OsOp::FileRemove | OsOp::DirCreate | OsOp::FileRoot => RtFn::OsFilePath,
        OsOp::FileRename
        | OsOp::DirList
        | OsOp::FileStat
        | OsOp::LinkStat
        | OsOp::Symlink
        | OsOp::ReadLink
        | OsOp::HardLink => RtFn::OsFilePaths,
    }
}

/// What the runtime's function shared by several file operations is asked: as
/// `moddil-rt`'s `os_file_ctl`, `os_file_at`, `os_file_path` and `os_file_paths` number
/// them.
fn file_what(op: OsOp) -> i64 {
    match op {
        OsOp::FileSync
        | OsOp::FileRemove
        | OsOp::FileWriteAt
        | OsOp::DirList
        | OsOp::FileSetReadOnly => 1,
        OsOp::FileSyncData
        | OsOp::DirCreate
        | OsOp::FileStat
        | OsOp::FileStatOpen
        | OsOp::FileSetMode => 2,
        OsOp::FileRoot | OsOp::LinkStat | OsOp::FileSetTimesOpen => 3,
        OsOp::Symlink | OsOp::FileSetReadOnlyOpen => 4,
        OsOp::ReadLink | OsOp::FileSetModeOpen => 5,
        OsOp::HardLink => 6,
        _ => 0,
    }
}
