//! Calls: a `Call` terminator by what it calls (a function, a trait's or a `dyn`'s method, a
//! closure, a built-in), how arguments are passed, the call itself with its frame count and
//! error edge, and calls of the prelude's functions.

use std::rc::Rc;

use moddil_layout::{ERROR_VALUE, Pass, Shape, vtable, wide};
use moddil_mir::{BlockId, Builtin, Call, Helper, Operand, Place, TrapClass};
use moddil_native::Threads;
use moddil_sema::{Callee, Ty};
use moddil_syntax::TextRange;

use super::body::{Lower, PlaceRef, Val};
use super::{Func, scalar_type};
use crate::ffi::{self, Block, Value};

/// What a call runs: a function, or one through a pointer (a vtable's), with its parameters,
/// its result's type and whether it returns a status.
pub(super) enum Run {
    Direct(Func),
    Indirect(Value, Vec<Ty>, Ty, bool),
}

/// How a resolved call was lowered.
enum Resolved {
    /// Inline: its result is written.
    Done,
    /// Inline, and it never returns.
    Dead,
    /// A call still to make: what runs, its arguments' values, and a `Box<dyn FnOnce…>`'s
    /// memory (its address and vtable) to free once it has returned.
    Run(Run, Vec<Value>, Option<(Value, Value)>),
}

impl Lower<'_, '_> {
    /// The arguments' values, as a function with these parameter types takes them.
    fn arguments(&mut self, args: &[Operand], params: &[Ty]) -> Result<Vec<Value>, String> {
        let mut vals = Vec::new();
        for (a, pty) in args.iter().zip(params) {
            let from = self.operand_ty(a)?;
            let v = self.operand(a)?;
            let v = self.fit(v, &from, pty);
            vals.extend(self.pass_value(v, pty)?);
        }
        Ok(vals)
    }

    /// The values that pass `v` as a parameter of type `pty`.
    pub(super) fn pass_value(&mut self, v: Val, pty: &Ty) -> Result<Vec<Value>, String> {
        let mut vals = Vec::new();
        match (self.c.pass(pty)?, v) {
            (Pass::Nothing, _) => {}
            (Pass::Scalar(s), Val::Scalar(x)) => {
                vals.push(self.as_type(x, self.c.scalar(pty, s)));
            }
            (Pass::Words(ts), Val::Mem(addr)) => {
                let mut at = 0;
                for t in ts {
                    let ir = &self.c.ir;
                    vals.push(ir.load(scalar_type(ir, t), ir.offset(addr, at), 1));
                    at += u64::from(t.bytes());
                }
            }
            (Pass::Indirect, Val::Mem(addr)) => {
                // The callee's own copy.
                let l = self.layout(pty)?;
                let copy = self.slot(&l);
                self.copy(copy, addr, l.size);
                vals.push(copy);
            }
            _ => return Err(format!("an argument of an unexpected kind, a `{pty}`")),
        }
        Ok(vals)
    }

    /// A `Call` terminator: what the callee is, resolved for this instance
    /// ([`moddil_mir::Mono::call`]), run with `args`, its result into `dest`, then on to
    /// `target`.
    pub(super) fn call(
        &mut self,
        callee: &Callee,
        args: &[Operand],
        dest: &Place,
        target: BlockId,
        catch: Option<(Place, BlockId)>,
        range: TextRange,
    ) -> Result<(), String> {
        let what = self.c.mono.call(callee, &[]);
        let d = self.place(dest)?;
        // A number's `to` between integer types: the value, where the type holds it, with
        // no call; the prelude's function, which fails, only where it does not.
        let join = match &*what {
            Call::Direct(_, Some(Builtin::NumberTo)) => self.number_to(args, &d)?,
            _ => None,
        };
        match self.resolved(&what, args, &d, range, &catch)? {
            Resolved::Done => {}
            // What follows a call that never returns is never reached.
            Resolved::Dead => return Ok(()),
            Resolved::Run(run, vals, free_after) => {
                self.emit_call_catching(run, vals, Some(&d), range, catch)?;
                // After the call, memory to free: a `Box<dyn FnOnce…>` given up.
                if let Some((p, vt)) = free_after {
                    self.free_dyn(p, vt, None)?;
                }
            }
        }
        if let Some(join) = join {
            self.c.ir.br(join);
            self.c.ir.at(join);
        }
        let b = self.block(target.index())?;
        self.c.ir.br(b);
        Ok(())
    }

    /// The fast path of a number's `to` (`num.convert.1`) into `d`, for integer types: the
    /// value written and a jump to the block given, where the type converted to holds it;
    /// what follows is built where it does not. `None`, and nothing built, for other types.
    fn number_to(&mut self, args: &[Operand], d: &PlaceRef) -> Result<Option<Block>, String> {
        let from = self.operand_ty(&args[0])?;
        let integer = |t: &Ty| match t {
            Ty::Int => true,
            Ty::Num(n) => !n.is_float(),
            _ => false,
        };
        if !integer(&from) || !integer(&d.ty) {
            return Ok(None);
        }
        let x = self.value(&args[0])?;
        let (fits, v) = self.convert_int(moddil_mir::ConvertOp::CheckedTo, x, &from, &d.ty)?;
        let (fast, slow, join) = (self.new_block(), self.new_block(), self.new_block());
        self.c.ir.cond_br(fits, fast, slow);
        self.c.ir.at(fast);
        self.write(d, Val::Scalar(v))?;
        self.c.ir.br(join);
        self.c.ir.at(slow);
        Ok(Some(join))
    }

    /// Call `what` of `args` into `d`: done inline, or the function to call with its
    /// arguments' values.
    fn resolved(
        &mut self,
        what: &Call,
        args: &[Operand],
        d: &PlaceRef,
        range: TextRange,
        catch: &Option<(Place, BlockId)>,
    ) -> Result<Resolved, String> {
        Ok(match what {
            Call::Foreign(f) => {
                self.foreign(*f, args, d)?;
                Resolved::Done
            }
            // A stub mod's function without a body (`mod.stub.1`).
            Call::Stub(_) => {
                self.trap(TrapClass::Unimplemented, range)?;
                let dead = self.new_block();
                self.c.ir.at(dead);
                self.c.ir.unreachable();
                Resolved::Dead
            }
            Call::Intrinsic(which, targs) => {
                self.intrinsic(*which, targs, args, d, range, catch)?;
                Resolved::Done
            }
            Call::Direct(instance, does) => {
                // An atomic, as one instruction where code runs on several threads.
                if let Some(Builtin::Atomic(op)) = does
                    && self.c.threads == Threads::Many
                    && self.atomic(*op, &instance.targs, args, d)?
                {
                    return Ok(Resolved::Done);
                }
                let f = self.c.declare(instance)?;
                let vals = self.arguments(args, &f.params)?;
                Resolved::Run(Run::Direct(f), vals, None)
            }
            Call::FnPtr(params, ret) => {
                self.fn_ptr_call(params, ret, args, d)?;
                Resolved::Done
            }
            Call::Dyn {
                slot,
                closure,
                method,
                ..
            } => {
                let k = slot.ok_or("a method missing from its vtable")?;
                let self_ty = self.operand_ty(&args[0])?;
                let Val::Mem(w) = self.operand(&args[0])? else {
                    return Err("a `dyn` call without a `dyn` borrow".to_string());
                };
                let mut free_after = None;
                let (thin, vt) = if matches!(self_ty, Ty::Adt(..)) {
                    // A `Box<dyn FnOnce…>`, given up: the value its `Buf` holds, and its
                    // memory freed after.
                    let p = self.load_word(w, 0);
                    let vt = self.load_word(w, 24);
                    free_after = Some((p, vt));
                    (p, vt)
                } else {
                    let thin = self.load_word(w, 8 * wide::DATA);
                    (thin, self.load_word(w, 8 * wide::META))
                };
                let fp = self.load_word(vt, self.vtable_at(vtable::method(k)));
                // A closure's body takes its needs in its arguments' tuple, so a call
                // through a `dyn Fn…` gives it the tuple, not the needs the trait's method
                // is given after it (`expr.closure.stored.1`).
                let rest = if *closure {
                    &args[1..args.len().min(2)]
                } else {
                    &args[1..]
                };
                let mut params = vec![Ty::reference(false, Ty::Unit)];
                for a in rest {
                    params.push(self.operand_ty(a)?);
                }
                let mut vals = vec![thin];
                vals.extend(self.arguments(rest, &params[1..])?);
                let fails = self.c.mono.slot_fails(*method);
                Resolved::Run(
                    Run::Indirect(fp, params, d.ty.clone(), fails),
                    vals,
                    free_after,
                )
            }
            // A closure called: its body, with its captures (by pointer) and its arguments.
            Call::Closure(instance) => {
                let f = self.c.declare(instance)?;
                let captures = match self.operand(&args[0])? {
                    // Through a borrow (`call`, `call_mut`): the closure itself.
                    Val::Scalar(p) => self.as_ptr(p),
                    // By value (`call_once`): its own copy, which it gives up.
                    Val::Mem(a) => {
                        let l = self.layout(&f.params[0])?;
                        let copy = self.slot(&l);
                        self.copy(copy, a, l.size);
                        copy
                    }
                    Val::Unit => self.dangling(8),
                };
                let mut vals = vec![captures];
                vals.extend(self.arguments(&args[1..], &f.params[1..])?);
                Resolved::Run(Run::Direct(f), vals, None)
            }
            // An anonymous impl's method is a closure whose captures are the impl's value,
            // its arguments but `self` a tuple (`expr.anon-impl.2`).
            Call::AnonMethod(instance) => {
                let captures = match self.operand(&args[0])? {
                    Val::Scalar(p) => self.as_ptr(p),
                    Val::Mem(p) => p,
                    Val::Unit => self.dangling(8),
                };
                let f = self.c.declare(instance)?;
                let tuple = self.tuple_of(&args[1..], &f.params[1])?;
                let mut vals = vec![captures];
                vals.extend(self.pass_value(tuple, &f.params[1])?);
                Resolved::Run(Run::Direct(f), vals, None)
            }
            // A method called on an error is the one of the error's own type: each
            // member's, by its id (`expr.closure.fails.2`).
            Call::ErrorSet(members) => {
                self.error_set_call(members, args, d, range, catch)?;
                Resolved::Done
            }
            // A borrow compares as what it points to (`trait.borrow.eq.1`): the method of
            // the type it borrows, each argument (a borrow of a borrow) read once: a `&T`.
            Call::Borrowed(inner) => {
                let args: Vec<Operand> = args
                    .iter()
                    .map(|a| match a {
                        Operand::Copy(p) | Operand::Move(p) => Operand::Copy(p.clone().deref()),
                        c => c.clone(),
                    })
                    .collect();
                match &**inner {
                    Call::Intrinsic(which, targs) => {
                        self.intrinsic(*which, targs, &args, d, range, catch)?;
                        Resolved::Done
                    }
                    Call::Direct(instance, _) => {
                        let f = self.c.declare(instance)?;
                        let vals = self.arguments(&args, &f.params)?;
                        Resolved::Run(Run::Direct(f), vals, None)
                    }
                    _ => return Err("a comparison of what a borrow points to".to_string()),
                }
            }
            // The built-in `Clone` of a borrow or tuple: a copy.
            Call::Copy { .. } => {
                let Val::Scalar(p) = self.operand(&args[0])? else {
                    return Err("`clone` of a value without bytes".to_string());
                };
                let from = PlaceRef::at(self.as_ptr(p), d.ty.clone());
                let v = self.read(&from)?;
                self.write(d, v)?;
                Resolved::Done
            }
        })
    }

    /// Calls `run` with `vals`, which cannot fail, counting the frame, unwinding from it as
    /// a trap or unwinding says; its result goes to `dest` (or nowhere). The code goes on
    /// after a call that returned.
    pub(super) fn emit_call(
        &mut self,
        run: Run,
        vals: Vec<Value>,
        dest: Option<&PlaceRef>,
        range: TextRange,
    ) -> Result<(), String> {
        self.emit_call_catching(run, vals, dest, range, None)
    }

    /// As [`Lower::emit_call`], for a call whose error (if `catch` says where) goes to an
    /// error place and on to a block.
    fn emit_call_catching(
        &mut self,
        run: Run,
        vals: Vec<Value>,
        dest: Option<&PlaceRef>,
        range: TextRange,
        catch: Option<(Place, BlockId)>,
    ) -> Result<(), String> {
        let (ret, fails) = match &run {
            Run::Direct(f) => (f.ret.clone(), f.status),
            Run::Indirect(_, _, r, fails) => (r.clone(), *fails),
        };
        let pass = self.c.pass(&ret)?;
        // Its task's block first.
        let mut all = vec![self.task];
        all.extend(vals);
        if pass == Pass::Indirect {
            all.push(match dest {
                Some(d) => self.addr_of(d)?,
                None => {
                    let l = self.layout(&ret)?;
                    self.slot(&l)
                }
            });
        }
        // Where its error goes: a buffer with room for any it can fail with, or nowhere.
        let buffer = match &catch {
            // An edge that is never taken: the function cannot fail.
            Some(_) if !fails => None,
            Some((p, _)) => {
                let ty = self.place(p)?.ty;
                let size = self.error_room(&ty)?;
                Some(self.scratch(size))
            }
            None => None,
        };
        if fails {
            all.push(buffer.unwrap_or(self.c.ir.null()));
        }
        self.count_call(range)?;
        let (f, ty, quiet) = match run {
            Run::Direct(f) => (f.f, f.ty, f.quiet),
            Run::Indirect(fp, params, ret, fails) => {
                (fp, self.c.signature(&params, &ret, false, fails)?, false)
            }
        };
        // An exception from the call runs this point's cleanup, if it has any, or passes
        // through; the status says only whether it failed.
        // (Nothing unwinds out of a function that cannot: `moddil_mir::Mono::effects`.)
        let landing = if quiet { None } else { self.landing() };
        let ir = &self.c.ir;
        let call = match landing {
            Some(pad) => {
                let then = ir.block(self.f);
                let call = ir.invoke(ty, f, &all, then, pad);
                ir.at(then);
                call
            }
            None => ir.call(ty, f, &all),
        };
        ir.attribute_call(call, 1, ir.attribute("swiftself", 0));
        self.uncount();
        // The status first, of a function that returns one: 0, or 2.
        let parts = usize::from(fails)
            + match &pass {
                Pass::Scalar(_) => 1,
                Pass::Words(ts) => ts.len(),
                Pass::Nothing | Pass::Indirect => 0,
            };
        let part = |me: &Self, k: usize| {
            if parts == 1 {
                call
            } else {
                me.c.ir.extract(call, k as u32)
            }
        };
        let first = usize::from(fails);
        if let (Some((p, edge)), Some(buf), true) = (catch, buffer, fails) {
            // Status 2: the error, into its place, then the error edge.
            let ir = &self.c.ir;
            let (ok, failed) = (ir.block(self.f), ir.block(self.f));
            let status = part(self, 0);
            let zero = ir.icmp(ffi::int::EQ, status, ir.i8(0));
            ir.cond_br(zero, ok, failed);
            ir.at(failed);
            self.read_error(buf, &p)?;
            let e = self.block(edge.index())?;
            self.c.ir.br(e);
            self.c.ir.at(ok);
        }
        let Some(d) = dest else {
            return Ok(());
        };
        match pass {
            Pass::Scalar(_) => {
                let v = part(self, first);
                self.write(d, Val::Scalar(v))?;
            }
            Pass::Words(ts) => {
                let a = self.addr_of(d)?;
                let ir = &self.c.ir;
                let mut off = 0;
                for (k, t) in ts.into_iter().enumerate() {
                    ir.store(part(self, first + k), ir.offset(a, off), 1);
                    off += u64::from(t.bytes());
                }
            }
            Pass::Nothing | Pass::Indirect => {}
        }
        Ok(())
    }

    /// The arguments `args` as a tuple of type `ty`, in a new slot.
    fn tuple_of(&mut self, args: &[Operand], ty: &Ty) -> Result<Val, String> {
        let l = self.layout(ty)?;
        if l.size == 0 {
            for a in args {
                self.operand(a)?;
            }
            return Ok(Val::Unit);
        }
        let Shape::Fields(fs) = l.shape.clone() else {
            return Err(format!("arguments as a `{ty}`"));
        };
        let slot = self.slot(&l);
        for ((off, t), a) in fs.iter().zip(args) {
            let v = self.operand(a)?;
            let at = self.c.ir.offset(slot, u64::from(*off));
            self.write(&PlaceRef::at(at, t.clone()), v)?;
        }
        Ok(Val::Mem(slot))
    }

    /// A call of a trait's method on an error of a set, `members` each member's: the method
    /// of the member its id names, given the member (or a borrow of it).
    fn error_set_call(
        &mut self,
        members: &[(Ty, Rc<Call>)],
        args: &[Operand],
        d: &PlaceRef,
        range: TextRange,
        catch: &Option<(Place, BlockId)>,
    ) -> Result<(), String> {
        let recv_ty = self.operand_ty(&args[0])?;
        let base = match self.operand(&args[0])? {
            Val::Scalar(p) => self.as_ptr(p),
            Val::Mem(p) => p,
            Val::Unit => return Err("an error without bytes".to_string()),
        };
        let id = self.c.ir.load(self.c.ir.i64, base, 1);
        let payload = self.c.ir.offset(base, u64::from(ERROR_VALUE));
        let join = self.new_block();
        for (m, what) in members {
            let Some(adt) = m.adt() else { continue };
            let instance = match &**what {
                Call::Direct(instance, _) => instance,
                // No impl of the member's has it.
                Call::Copy { .. } => continue,
                Call::Intrinsic(which, _) => {
                    return Err(format!("the built-in function `{}`", which.name()));
                }
                _ => {
                    return Err(format!(
                        "a method of the error `{m}` that is not a function's"
                    ));
                }
            };
            let (yes, no) = (self.new_block(), self.new_block());
            let ir = &self.c.ir;
            let is = ir.icmp(ffi::int::EQ, id, ir.i64(i64::from(adt)));
            ir.cond_br(is, yes, no);
            ir.at(yes);
            let f = self.c.declare(instance)?;
            let me = if matches!(recv_ty, Ty::Ref(..)) {
                Val::Scalar(payload)
            } else {
                self.read(&PlaceRef::at(payload, m.clone()))?
            };
            let mut vals = self.pass_value(me, &f.params[0])?;
            vals.extend(self.arguments(&args[1..], &f.params[1..])?);
            self.emit_call_catching(Run::Direct(f), vals, Some(d), range, catch.clone())?;
            self.c.ir.br(join);
            self.c.ir.at(no);
        }
        // Its id names one of its members.
        self.raise(moddil_rt::unwind::ABORT);
        self.c.ir.at(join);
        Ok(())
    }

    /// Calls the prelude's function `helper` with scalar arguments `args`: its scalar
    /// result, if it has one.
    pub(super) fn prelude_call(
        &mut self,
        helper: Helper,
        args: &[Value],
    ) -> Result<Option<Value>, String> {
        let f = helper
            .func(self.c.items)
            .ok_or_else(|| format!("the prelude's `{}`", helper.name()))?;
        let f = self.c.declare_fn(f, &[])?;
        let mut vals = Vec::new();
        for (a, p) in args.iter().zip(&f.params) {
            vals.extend(self.pass_value(Val::Scalar(*a), p)?);
        }
        let ret = f.ret.clone();
        if ret == Ty::Unit {
            self.emit_call(Run::Direct(f), vals, None, TextRange::default())?;
            return Ok(None);
        }
        let l = self.layout(&ret)?;
        let w = self.slot(&l);
        let at = PlaceRef::at(w, ret.clone());
        self.emit_call(Run::Direct(f), vals, Some(&at), TextRange::default())?;
        // A pointer is a word; anything else, an `int`.
        let t = match l.shape {
            Shape::Scalar(t) => self.c.scalar(&ret, t),
            _ => self.c.ir.i64,
        };
        Ok(Some(self.c.ir.load(t, w, 1)))
    }
}
