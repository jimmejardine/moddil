//! Tasks, scopes, channels and `select`: the scheduler's operations, through the runtime.

use std::sync::Arc;

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{self, InstBuilder, types};
use cranelift_module::Module;
use moddil_mir::{Const, Operand, Place, Rvalue, TrapClass};
use moddil_sema::{ItemTree, Ty};
use moddil_syntax::TextRange;

use super::call::Run;
use super::{Lower, PlaceRef, Val};
use crate::layout::{Layout, Shape};
use crate::lower::{ERROR_VALUE, Site};

/// The scheduler's operation that built-in function `f` of the prelude is, if it is one (as
/// the interpreter's `task_native`).
pub(super) fn task_op(items: &ItemTree, f: u32) -> Option<&'static str> {
    moddil_mir::runtime_op(items, f)
}

/// The error a task operation's failure is, written into the buffer before its error edge
/// takes it: the runtime's own (already there), `Closed`, or (if the flag holds) `Trapped`.
#[derive(Clone, Copy)]
enum Before {
    Nothing,
    Closed,
    Trapped(ir::Value),
}

impl<M: Module> Lower<'_, '_, '_, M> {
    // ----- tasks -----------------------------------------------------------------------------

    /// Calls the runtime's task function `name` with `args`: its result, if it has one.
    pub(super) fn task_call(&mut self, name: &str, args: &[ir::Value]) -> Option<ir::Value> {
        let f = self.c.rt.task[name];
        let f = self.c.module.declare_func_in_func(f, self.b.func);
        let call = self.b.ins().call(f, args);
        self.b.inst_results(call).first().copied()
    }

    /// The site a suspending operation deadlocks at, and whether its code is tracked.
    fn task_site(&mut self, range: TextRange) -> (ir::Value, ir::Value) {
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
            self.set_init(p);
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
        let captures = self.rt_call(self.c.rt.alloc, &[size, align]);
        if let Val::Mem(a) = self.operand(f)? {
            self.copy(captures, a, l.size);
        }
        let out = self.layout(&ret)?.size;
        let err = if c.fails == Ty::Never {
            0
        } else {
            let fails = self.c.concrete(&c.fails, &[]);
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
        let fails = match self.c.concrete(&c.fails, &[]) {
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
        let closed = self.c.prelude_ty("Closed")?;
        self.write_error(buf, Val::Unit, &closed)
    }

    /// Writes, tagged at `buf`, the prelude's `Trapped` for the trap an isolated scope failed
    /// with: its class and where it was, as `file:line:column`.
    fn write_trapped(&mut self, buf: ir::Value) -> Result<(), String> {
        let trapped = self.c.prelude_ty("Trapped")?;
        let l = self.layout(&trapped)?;
        let Shape::Fields(fs) = &l.shape else {
            return Err("the prelude's `Trapped`".to_string());
        };
        let fs = fs.clone();
        let items = self.c.items;
        let from_str = items
            .builtin_method(&items.string_ty(), "from_str")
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
                shape: Shape::Scalar(types::I64),
                niche: None,
            });
            let which = self.b.ins().iconst(types::I32, which as i64);
            let p = self.rt_call(self.c.rt.trapped, &[which, len]);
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
    /// a `Receiver`, at `addr`.
    pub(super) fn native_drop(&mut self, addr: ir::Value, ty: &Ty) -> Result<(), String> {
        let Ty::Adt(a, _, args) = ty else {
            return Err(format!("the built-in destructor of `{ty}`"));
        };
        let id = self
            .b
            .ins()
            .load(types::I64, ir::MemFlagsData::trusted(), addr, 0);
        match self.c.items.adts[*a as usize].name.as_str() {
            "Task" => {
                let st = self.task_call("detach", &[id]).expect("a status");
                self.passed_on(st)?;
            }
            "Sender" => {
                self.task_call("drop_sender", &[id]);
            }
            // What the channel holds is dropped (`task.channel.2`).
            "Receiver" => {
                let t = args.first().cloned().ok_or("a receiver without its type")?;
                let d = self.drop_fn(&t)?;
                let st = self.task_call("drop_receiver", &[id, d]).expect("a status");
                self.passed_on(st)?;
            }
            _ => return Err(format!("the built-in destructor of `{ty}`")),
        }
        Ok(())
    }

    /// The scheduler's operation `op` (`task.scope.1`), its result written to `d`.
    pub(super) fn task(
        &mut self,
        op: &str,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef,
        range: TextRange,
        catch: &Option<(Place, moddil_mir::BlockId)>,
    ) -> Result<(), String> {
        let flags = ir::MemFlagsData::trusted();
        let ptr = self.ptr();
        if op.starts_with("os_") {
            return self.os(op, args, d);
        }
        match op {
            "install_runtime" => {
                let seed = self.value(&args[0])?;
                let workers = self.value(&args[1])?;
                self.task_call("install_runtime", &[seed, workers]);
                Ok(())
            }
            "parallel" => {
                let p = self.task_call(op, &[]).expect("whether");
                self.write(d, Val::Scalar(p))
            }
            "hash_seed" => {
                let s = self.task_call(op, &[]).expect("a seed");
                self.write(d, Val::Scalar(s))
            }
            // The allocator in scope (`alloc.with.1`): a `&dyn Alloc` is two words.
            // The loggers in scope (`obs.log.2`) as the allocators: a `&dyn Logger` is two words.
            "alloc_push" | "logger_push" => {
                let Val::Mem(w) = self.operand(&args[0])? else {
                    return Err("an allocator not as a `&dyn Alloc`".to_string());
                };
                let wb = self.wb();
                let data = self.load_word(w, 0);
                let data = self.int_of(data);
                let vt = self.load_word(w, wb);
                let vt = self.int_of(vt);
                self.task_call(op, &[data, vt]);
                Ok(())
            }
            // The `catch` arms' suppressed errors (`err.suppressed.1`) too.
            "alloc_pop" | "logger_pop" | "catch_begin" | "catch_end" => {
                self.task_call(op, &[]);
                Ok(())
            }
            "alloc_push_none" => {
                let zero = self.b.ins().iconst(types::I64, 0);
                self.task_call("alloc_push", &[zero, zero]);
                Ok(())
            }
            "alloc_top" | "logger_top" => {
                let a = self.addr_of(d)?;
                self.task_call(op, &[a]);
                Ok(())
            }
            // The ranges allocators own (`alloc.claim.1`): an address, a length, and a
            // `&dyn Alloc`'s two words.
            "range_add" | "range_remove" | "range_owner" | "range_own" => {
                let p = self.value(&args[0])?;
                let p = self.int_of(p);
                let owner = |this: &mut Self, o: &Operand| -> Result<[ir::Value; 2], String> {
                    let Val::Mem(w) = this.operand(o)? else {
                        return Err("an allocator not as a `&dyn Alloc`".to_string());
                    };
                    let wb = this.wb();
                    let data = this.load_word(w, 0);
                    let vt = this.load_word(w, wb);
                    Ok([this.int_of(data), this.int_of(vt)])
                };
                match op {
                    "range_add" => {
                        let len = self.value(&args[1])?;
                        let [data, vt] = owner(self, &args[2])?;
                        self.task_call(op, &[p, len, data, vt]);
                    }
                    "range_remove" => {
                        self.task_call(op, &[p]);
                    }
                    "range_owner" => {
                        let a = self.addr_of(d)?;
                        self.task_call(op, &[p, a]);
                    }
                    _ => {
                        let [data, vt] = owner(self, &args[1])?;
                        self.task_call(op, &[p, data, vt]);
                    }
                }
                Ok(())
            }
            "suppressed_count" | "note_count" => {
                let of = self.value(&args[0])?;
                let n = self.task_call(op, &[of]).expect("a count");
                self.write(d, Val::Scalar(n))
            }
            "suppressed_at" | "note_at" => {
                let i = self.value(&args[0])?;
                let a = self.addr_of(d)?;
                self.task_call(op, &[i, a]);
                Ok(())
            }
            "raw_alloc" => {
                let size = self.value(&args[0])?;
                let align = self.value(&args[1])?;
                let p = self.rt_call(self.c.rt.alloc, &[size, align]);
                self.write(d, Val::Scalar(p))
            }
            "raw_free" => {
                let p = self.value(&args[0])?;
                let size = self.value(&args[1])?;
                let align = self.value(&args[2])?;
                let f = self
                    .c
                    .module
                    .declare_func_in_func(self.c.rt.free, self.b.func);
                self.b.ins().call(f, &[p, size, align]);
                Ok(())
            }
            "raw_move" => {
                let dst = self.value(&args[0])?;
                let src = self.value(&args[1])?;
                let n = self.value(&args[2])?;
                let f = self
                    .c
                    .module
                    .declare_func_in_func(self.c.rt.memmove, self.b.func);
                self.b.ins().call(f, &[dst, src, n]);
                Ok(())
            }
            "task_id" => {
                let t = match self.c.rt.running {
                    Some(data) => {
                        let gv = self.c.module.declare_data_in_func(data, self.b.func);
                        let at = self.b.ins().symbol_value(ptr, gv);
                        self.b.ins().atomic_load(types::I64, flags, at)
                    }
                    None => self.task_call("task_id", &[]).expect("a task's number"),
                };
                self.write(d, Val::Scalar(t))
            }
            "executor_of_task" => {
                let e = self.task_call(op, &[]).expect("an executor");
                self.write(d, Val::Scalar(e))
            }
            "executor_new" => {
                let vals = args
                    .iter()
                    .map(|a| self.value(a))
                    .collect::<Result<Vec<_>, _>>()?;
                let e = self.task_call(op, &vals).expect("an executor");
                self.write(d, Val::Scalar(e))
            }
            "__scope_open" => {
                let isolated = self.value(&args[0])?;
                let on = self.value(&args[1])?;
                let s = self
                    .task_call("scope_open", &[isolated, on])
                    .expect("a scope");
                self.write(d, Val::Scalar(s))
            }
            "__scope_run" => {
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
                    .task_call("scope_run", &[id, spec, out, buf, site, tracked])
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
                self.result_into(d, out)
            }
            "spawn" => {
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
                let t = self.task_call("spawn", &[id, spec, on]).expect("a task");
                let a = self.addr_of(d)?;
                self.b.ins().store(flags, t, a, 0);
                Ok(())
            }
            "stop" => {
                let sty = self.operand_ty(&args[0])?;
                let scope = self.operand(&args[0])?;
                let id = self.handle_id(scope, &sty)?;
                self.task_call("stop", &[id]);
                Ok(())
            }
            "join" => {
                let tty = self.operand_ty(&args[0])?;
                let task = self.operand(&args[0])?;
                let id = self.handle_id(task, &tty)?;
                let out = self.result_room(d)?;
                let buf = self.error_buffer(catch)?;
                let (site, tracked) = self.task_site(range);
                let st = self
                    .task_call("join", &[id, out, buf, site, tracked])
                    .expect("a status");
                self.task_status(st, catch, buf, Before::Nothing)?;
                self.result_into(d, out)
            }
            "yield_now" | "stop_requested" => {
                let (site, tracked) = self.task_site(range);
                let st = self.task_call(op, &[site, tracked]).expect("a status");
                let null = self.b.ins().iconst(ptr, 0);
                self.task_status(st, catch, null, Before::Nothing)
            }
            // A sync cell's wait (`task.park.1`).
            "park" => {
                let p = self.value(&args[0])?;
                let expected = self.value(&args[1])?;
                let (site, tracked) = self.task_site(range);
                let st = self
                    .task_call("park", &[p, expected, site, tracked])
                    .expect("a status");
                let null = self.b.ins().iconst(ptr, 0);
                self.task_status(st, catch, null, Before::Nothing)
            }
            "unpark" => {
                let p = self.value(&args[0])?;
                let n = self.value(&args[1])?;
                let woken = self.task_call("unpark", &[p, n]).expect("a count");
                self.write(d, Val::Scalar(woken))
            }
            // A timer's channel (`task.timer.1`): its id is the `Receiver`'s.
            "timer" => {
                let n = self.value(&args[0])?;
                let c = self.task_call("timer", &[n]).expect("a channel");
                let a = self.addr_of(d)?;
                self.b.ins().store(flags, c, a, 0);
                Ok(())
            }
            "channel" => {
                let n = self.value(&args[0])?;
                let zero = self.b.ins().iconst(types::I64, 0);
                let ok = self.b.ins().icmp(IntCC::SignedGreaterThanOrEqual, n, zero);
                self.check(ok, TrapClass::CapacityExceeded, range)?;
                let c = self.task_call("channel", &[n]).expect("a channel");
                let a = self.addr_of(d)?;
                let l = self.layout(&d.ty)?;
                if let Shape::Fields(fs) = &l.shape {
                    for (off, _) in fs.clone() {
                        self.b.ins().store(flags, c, a, off as i32);
                    }
                }
                Ok(())
            }
            "clone" => {
                let sty = self.operand_ty(&args[0])?;
                let sender = self.operand(&args[0])?;
                let id = self.handle_id(sender, &sty)?;
                self.task_call("clone_sender", &[id]);
                let a = self.addr_of(d)?;
                self.b.ins().store(flags, id, a, 0);
                Ok(())
            }
            "send" => {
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
                    .task_call("send", &[id, tmp, n, drop, site, tracked])
                    .expect("a status");
                self.task_status(st, catch, buf, Before::Closed)
            }
            "recv" => {
                let rty = self.operand_ty(&args[0])?;
                let receiver = self.operand(&args[0])?;
                let id = self.handle_id(receiver, &rty)?;
                let (site, tracked) = self.task_site(range);
                self.receive(d, |lw, out| {
                    lw.task_call("recv", &[id, out, site, tracked])
                        .expect("a status")
                })
            }
            _ => self.select(args, d, range),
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
        let (tag, payload) = (tag.clone(), variants[1][0].0);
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

    /// The local a temporary `l` borrows (`l = &x` or `&mut x`), if that is how it is defined.
    fn borrowed_local(&self, o: &Operand) -> Option<Place> {
        let (Operand::Move(p) | Operand::Copy(p)) = o else {
            return None;
        };
        match self.defs.get(&p.local.0) {
            Some(Rvalue::Ref(_, q)) => Some(q.clone()),
            _ => None,
        }
    }

    /// The operands an aggregate temporary is built from.
    fn parts_of(&self, o: &Operand) -> Option<Vec<Operand>> {
        let (Operand::Move(p) | Operand::Copy(p)) = o else {
            return None;
        };
        match self.defs.get(&p.local.0) {
            Some(Rvalue::Aggregate(_, ops)) => Some(ops.clone()),
            _ => None,
        }
    }

    /// `__select` (`task.select.1`): waits until an arm's operation is ready, does it (its
    /// result, or its error and that it failed, through the arm's borrows), and gives the
    /// arm's index.
    fn select(&mut self, args: &[Operand], d: &PlaceRef, range: TextRange) -> Result<(), String> {
        let flags = ir::MemFlagsData::trusted();
        let arms = self
            .parts_of(&args[0])
            .ok_or("a `select` whose arms are not known")?;
        struct Arm {
            kind: i64,
            handle: Operand,
            payload: Option<Place>,
            result: Place,
            error: Place,
            failed: Place,
        }
        let mut list = Vec::new();
        for a in &arms {
            let parts = self.parts_of(a).ok_or("a `select` arm that is not known")?;
            let Operand::Const(Const::Int(kind)) = parts[0] else {
                return Err("a `select` arm of an unknown kind".to_string());
            };
            let place = |lw: &Self, o: &Operand| {
                lw.borrowed_local(o)
                    .ok_or_else(|| "a `select` arm's place".to_string())
            };
            list.push(Arm {
                kind,
                handle: parts[1].clone(),
                payload: self.borrowed_local(&parts[2]),
                result: place(self, &parts[3])?,
                error: place(self, &parts[4])?,
                failed: place(self, &parts[5])?,
            });
        }
        // An arm on a `#[selectable]` function waits for the runtimes (`task.select.3`).
        if list.iter().any(|a| a.kind == 4) {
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
            let kind = self.b.ins().iconst(types::I64, a.kind);
            let id = if a.kind == 3 {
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
            .task_call("select", &[count, ops, site, tracked])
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
                lw.set_init(error);
                let t = lw.b.ins().iconst(types::I8, 1);
                let f = lw.place(failed)?;
                lw.write(&f, Val::Scalar(t))
            };
            match a.kind {
                0 => {
                    self.receive(&result, |lw, out| {
                        lw.task_call("recv_now", &[id, out]).expect("a status")
                    })?;
                    self.set_init(&a.result);
                }
                1 => {
                    // The value is sent, or dropped: either way it is gone from its place.
                    let p = a.payload.clone().ok_or("a send arm's value")?;
                    let pr = self.place(&p)?;
                    let l = self.layout(&pr.ty)?;
                    let at = self.addr_or_dangling(&pr)?;
                    let size = self.b.ins().iconst(types::I64, i64::from(l.size));
                    let drop = self.drop_fn(&pr.ty)?;
                    let (site, tracked) = self.task_site(range);
                    let st = self
                        .task_call("send_now", &[id, at, size, drop, site, tracked])
                        .expect("a status");
                    self.set_flag(&p, false);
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
                2 => {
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
                        .task_call("join_now", &[id, out, buf])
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
                    self.result_into(&result, out)?;
                    self.set_init(&a.result);
                    self.b.ins().jump(after, &[]);
                    self.b.switch_to_block(after);
                }
                _ => {}
            }
            self.b.ins().jump(join, &[]);
            self.b.switch_to_block(no);
        }
        self.b.ins().jump(join, &[]);
        self.b.switch_to_block(join);
        self.write(d, Val::Scalar(chosen))
    }
}
