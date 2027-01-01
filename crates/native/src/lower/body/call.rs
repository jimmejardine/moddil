//! Calls: a `Call` terminator by what it calls (a function, a trait's or a `dyn`'s method, a
//! closure, a built-in), how arguments are passed, the call itself with its frame count and
//! error edge, and calls of the runtime's and the prelude's functions.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{self, InstBuilder, types};
use cranelift_module::FuncId;
use moddil_mir::{Builtin, Call, Helper, Operand, Place, TrapClass};
use moddil_sema::{Callee, Ty};
use moddil_syntax::TextRange;
use std::rc::Rc;

use super::{Lower, PlaceRef, Val};
use crate::backend::Target;
use crate::lower::abi::{Pass, store_pass};
use crate::lower::clif;
use crate::lower::unwind::{self, try_call};
use crate::lower::{ERROR_VALUE, Site, Threads};
use moddil_layout::{Layout, Shape, vtable, wide};

/// What a call runs: a function, or one through a pointer (a vtable's), with its parameters
/// and whether it returns a status ([`Compiler::slot_fails`]; a function's own says); and its
/// result type.
pub(super) enum Run {
    Direct(FuncId, Ty),
    Indirect(ir::Value, Vec<Ty>, Ty, bool),
}

/// How a resolved call was lowered.
enum Resolved {
    /// Inline: its result is written.
    Done,
    /// Inline, and it never returns.
    Dead,
    /// A call still to make: what runs, its arguments' values, and a `Box<dyn FnOnce…>`'s
    /// memory (its address and vtable) to free once it has returned.
    Run(Run, Vec<ir::Value>, Option<(ir::Value, ir::Value)>),
}

impl<M: Target> Lower<'_, '_, '_, M> {
    /// The arguments' values, as a function with these parameter types takes them.
    fn arguments(&mut self, args: &[Operand], params: &[Ty]) -> Result<Vec<ir::Value>, String> {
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
    pub(super) fn pass_value(&mut self, v: Val, pty: &Ty) -> Result<Vec<ir::Value>, String> {
        let flags = ir::MemFlagsData::trusted();
        let mut vals = Vec::new();
        match (self.c.pass(pty)?, v) {
            (Pass::Nothing, _) => {}
            (Pass::Scalar(_), Val::Scalar(x)) => vals.push(x),
            (Pass::Words(ts), Val::Mem(addr)) => {
                let mut at = 0;
                for t in ts {
                    vals.push(self.b.ins().load(clif(t), flags, addr, at));
                    at += t.bytes() as i32;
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
        target: moddil_mir::BlockId,
        catch: Option<(Place, moddil_mir::BlockId)>,
        range: TextRange,
    ) -> Result<(), String> {
        let what = self.c.mono.call(callee, &[]);
        let d = self.place(dest)?;
        // A number's `to` between integer types: the value, where the type holds it, with no
        // call; the prelude's function, which fails, only where it does not.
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
            self.b.ins().jump(join, &[]);
            self.b.switch_to_block(join);
        }
        self.written(dest);
        let b = self.block(target.index())?;
        self.b.ins().jump(b, &[]);
        Ok(())
    }

    /// The fast path of a number's `to` (`num.convert.1`) into `d`, for integer types: the
    /// value written and a jump to the block given, where the type converted to holds it;
    /// what follows is built where it does not. `None`, and nothing built, for other types.
    fn number_to(&mut self, args: &[Operand], d: &PlaceRef) -> Result<Option<ir::Block>, String> {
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
        let (fast, slow, join) = (
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
        );
        self.b.set_cold_block(slow);
        self.b.ins().brif(fits, fast, &[], slow, &[]);
        self.b.switch_to_block(fast);
        self.write(d, Val::Scalar(v))?;
        self.b.ins().jump(join, &[]);
        self.b.switch_to_block(slow);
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
        catch: &Option<(Place, moddil_mir::BlockId)>,
    ) -> Result<Resolved, String> {
        Ok(match what {
            // A C function (`ffi.extern.1`): a direct call in the platform's C convention.
            Call::Foreign(f) => {
                self.foreign(*f, args, d)?;
                Resolved::Done
            }
            // A stub mod's function without a body (`mod.stub.1`).
            Call::Stub(_) => {
                self.trap(TrapClass::Unimplemented, range)?;
                let dead = self.b.create_block();
                self.b.switch_to_block(dead);
                Resolved::Dead
            }
            Call::Intrinsic(which, targs) => {
                self.intrinsic(*which, targs, args, d, range, catch)?;
                Resolved::Done
            }
            Call::Direct(instance, does) => {
                // An atomic, as one instruction where code runs on several threads; `Tile`'s
                // and a number's `to` are a kernel's to do.
                match does {
                    Some(Builtin::Atomic(op))
                        if self.c.threads == Threads::Many
                            && self.atomic(*op, &instance.targs, args, d)? =>
                    {
                        return Ok(Resolved::Done);
                    }
                    Some(
                        Builtin::Atomic(_) | Builtin::Tile(_) | Builtin::NumberTo | Builtin::Kept,
                    )
                    | None => {}
                }
                let (id, params, ret) = self.c.declare(instance)?;
                let vals = self.arguments(args, &params)?;
                Resolved::Run(Run::Direct(id, ret), vals, None)
            }
            // A C function pointer (`type.fnptr.1`): an indirect call in the platform's C
            // convention, of the value with the arguments' tuple.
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
                let wb = self.wb();
                let mut free_after = None;
                let (thin, vt) = if matches!(self_ty, Ty::Adt(..)) {
                    // A `Box<dyn FnOnce…>`, given up: the value its `Buf` holds, and its
                    // memory freed after.
                    let p = self.load_word(w, 0);
                    let vt = self.load_word(w, 3 * wb);
                    free_after = Some((p, vt));
                    (p, vt)
                } else {
                    let thin = self.load_word(w, self.wide_at(wide::DATA));
                    (thin, self.load_word(w, self.wide_at(wide::META)))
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
                let fails = self.c.slot_fails(*method);
                Resolved::Run(
                    Run::Indirect(fp, params, d.ty.clone(), fails),
                    vals,
                    free_after,
                )
            }
            // A closure called: its body, with its captures (by pointer) and its arguments.
            Call::Closure(code) => {
                let (id, params, ret) = self.c.declare_body(code)?;
                let captures = match self.operand(&args[0])? {
                    // Through a borrow (`call`, `call_mut`): the closure itself.
                    Val::Scalar(p) => p,
                    // By value (`call_once`): its own copy, which it gives up.
                    Val::Mem(a) => {
                        let l = self.layout(&params[0])?;
                        let copy = self.slot(&l);
                        self.copy(copy, a, l.size);
                        copy
                    }
                    Val::Unit => {
                        let ptr = self.ptr();
                        self.b.ins().iconst(ptr, 8)
                    }
                };
                let mut vals = vec![captures];
                vals.extend(self.arguments(&args[1..], &params[1..])?);
                Resolved::Run(Run::Direct(id, ret), vals, None)
            }
            // An anonymous impl's method is a closure whose captures are the impl's value, its
            // arguments but `self` a tuple (`expr.anon-impl.2`).
            Call::AnonMethod(instance) => {
                let captures = match self.operand(&args[0])? {
                    Val::Scalar(p) | Val::Mem(p) => p,
                    Val::Unit => {
                        let ptr = self.ptr();
                        self.b.ins().iconst(ptr, 8)
                    }
                };
                let (id, params, ret) = self.c.declare(instance)?;
                let tuple = self.tuple_of(&args[1..], &params[1])?;
                let mut vals = vec![captures];
                vals.extend(self.pass_value(tuple, &params[1])?);
                Resolved::Run(Run::Direct(id, ret), vals, None)
            }
            // A method called on an error is the one of the error's own type: each member's,
            // by its id (`expr.closure.fails.2`).
            Call::ErrorSet(members) => {
                self.error_set_call(members, args, d, range, catch)?;
                Resolved::Done
            }
            // A borrow compares as what it points to (`trait.borrow.eq.1`): the method of the
            // type it borrows, each argument (a borrow of a borrow) read once: a `&T`.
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
                        let (id, params, ret) = self.c.declare(instance)?;
                        let vals = self.arguments(&args, &params)?;
                        Resolved::Run(Run::Direct(id, ret), vals, None)
                    }
                    Call::Foreign(_)
                    | Call::Stub(_)
                    | Call::FnPtr(..)
                    | Call::Dyn { .. }
                    | Call::Closure(_)
                    | Call::AnonMethod(_)
                    | Call::ErrorSet(_)
                    | Call::Borrowed(_)
                    | Call::Copy { .. } => {
                        return Err("a comparison of what a borrow points to".to_string());
                    }
                }
            }
            // The built-in `Clone` of a borrow or tuple: a copy.
            Call::Copy { .. } => {
                let Val::Scalar(p) = self.operand(&args[0])? else {
                    return Err("`clone` of a value without bytes".to_string());
                };
                let from = PlaceRef::at(p, d.ty.clone());
                let v = self.read(&from)?;
                self.write(d, v)?;
                Resolved::Done
            }
        })
    }

    /// Calls `run` with `vals`, which cannot fail, counting the frame, unwinding from it as a
    /// trap or unwinding says; its result goes to `dest` (or nowhere). The code goes on after a
    /// call that returned.
    pub(super) fn emit_call(
        &mut self,
        run: Run,
        vals: Vec<ir::Value>,
        dest: Option<&PlaceRef>,
        range: TextRange,
    ) -> Result<(), String> {
        self.emit_call_catching(run, vals, dest, range, None)
    }

    /// Counts a call of a Moddil function at `range`, so that recursion without end traps:
    /// inline, in a word of the task's, the runtime called only for the call too deep. Gives
    /// the call's site and the count to take it off, where the call is made.
    pub(super) fn count_call(
        &mut self,
        range: TextRange,
    ) -> Result<(u32, crate::lower::frames::Count), String> {
        let range = self.in_call.unwrap_or(range);
        self.c
            .sites
            .push(Site::Call(self.file, range, self.tracked));
        let site = (self.c.sites.len() - 1) as u32;
        let frames = self.c.frames;
        let tracked = self.tracked;
        // A call is a safe point too: where the body has them, its depth is compared with
        // the limit word, which is 0 when the task is to give way, and the runtime says which.
        let limit = match self.limit() {
            Some(at) => Some((at, self.import(self.c.rt.func(moddil_rt::RtFn::AtLimit)))),
            None => None,
        };
        let base = self
            .c
            .part
            .as_ref()
            .map(crate::lower::units::Part::site_base);
        let (counting, refused) = frames.call(
            &mut self.c.module,
            &mut self.b,
            &|module, b| crate::lower::units::site_value(module, b, base, site),
            tracked,
            limit,
        );
        match refused {
            // The runtime was called for it already (by the module's function that counts,
            // or at the limit word), and recorded a trap.
            Some(status) => self.not_returned(status)?,
            None => self.too_deep(site),
        }
        Ok((site, counting.made(&mut self.c.module, &mut self.b)))
    }

    /// As [`Lower::emit_call`], for a call whose error (if `catch` says where) goes to an error
    /// place and on to a block.
    fn emit_call_catching(
        &mut self,
        run: Run,
        mut vals: Vec<ir::Value>,
        dest: Option<&PlaceRef>,
        range: TextRange,
        catch: Option<(Place, moddil_mir::BlockId)>,
    ) -> Result<(), String> {
        let (ret, fails) = match &run {
            Run::Direct(id, r) => (r.clone(), self.c.returns_status(*id)),
            Run::Indirect(_, _, r, fails) => (r.clone(), *fails),
        };
        let pass = self.c.pass(&ret)?;
        if pass == Pass::Indirect {
            let a = match dest {
                Some(d) => self.addr_of(d)?,
                None => {
                    let l = self.layout(&ret)?;
                    self.slot(&l)
                }
            };
            vals.push(a);
        }
        // Where its error goes: a buffer with room for any it can fail with, or nowhere.
        let buffer = match &catch {
            // An edge that is never taken: the function cannot fail.
            Some(_) if !fails => None,
            Some((p, _)) => {
                let ty = self.place(p)?.ty;
                let size = self.error_room(&ty)?;
                let l = Layout {
                    size,
                    align: 8,
                    shape: Shape::Wide,
                    niche: None,
                };
                Some(self.slot(&l))
            }
            None => None,
        };
        if fails {
            vals.push(match buffer {
                Some(b) => b,
                None => {
                    let ptr = self.ptr();
                    self.b.ins().iconst(ptr, 0)
                }
            });
        }
        let (site, count) = self.count_call(range)?;
        let quiet = matches!(&run, Run::Direct(id, _) if self.c.quiet.contains(id));
        let callee = match run {
            Run::Direct(id, _) => unwind::Callee::Direct(self.import(id)),
            Run::Indirect(fp, params, ret, fails) => {
                let sig = self.c.signature(&params, &ret, false, fails)?;
                unwind::Callee::Indirect(self.b.import_signature(sig), fp)
            }
        };
        // An exception from the call runs this point's cleanup, if it has any, or passes
        // through; the status says only whether it failed.
        // (Nothing unwinds out of a function that cannot: `moddil_mir::Mono::effects`.)
        let landing = match callee {
            unwind::Callee::Direct(_) if quiet => None,
            _ => self.landing(),
        };
        // The call's instruction has a source location of its own, by which its return
        // address is known for this site's.
        let here = self.c.call_srcloc(self.file, range.start, site);
        self.b.set_srcloc(here);
        let results = try_call(&mut self.b, callee, &vals, landing);
        self.b.set_srcloc(self.loc);
        count.leave(&mut self.c.module, &mut self.b);
        // The status first, of a function that returns one: 0, or 2.
        let (status, results) = match fails {
            true => (Some(results[0]), &results[1..]),
            false => (None, &results[..]),
        };
        let ok = self.b.create_block();
        match (catch, buffer, status) {
            (Some((p, edge)), Some(buf), Some(status)) => {
                // Status 2: the error, into its place, then the error edge.
                let failed = self.b.create_block();
                self.b.ins().brif(status, failed, &[], ok, &[]);
                self.b.switch_to_block(failed);
                self.read_error(buf, &p)?;
                let e = self.block(edge.index())?;
                self.b.ins().jump(e, &[]);
            }
            _ => {
                self.b.ins().jump(ok, &[]);
            }
        }
        self.b.switch_to_block(ok);
        let Some(d) = dest else {
            return Ok(());
        };
        match pass {
            Pass::Scalar(_) => self.write(d, Val::Scalar(results[0]))?,
            Pass::Words(_) => {
                let a = self.addr_of(d)?;
                store_pass(&mut self.b, &pass, results, a);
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
            let at = self.offset(slot, *off);
            let place = PlaceRef::at(at, t.clone());
            self.write(&place, v)?;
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
        catch: &Option<(Place, moddil_mir::BlockId)>,
    ) -> Result<(), String> {
        let recv_ty = self.operand_ty(&args[0])?;
        let base = match self.operand(&args[0])? {
            Val::Scalar(p) | Val::Mem(p) => p,
            Val::Unit => return Err("an error without bytes".to_string()),
        };
        let id = self
            .b
            .ins()
            .load(types::I64, ir::MemFlagsData::trusted(), base, 0);
        let payload = self.offset(base, ERROR_VALUE);
        let join = self.b.create_block();
        for (m, what) in members {
            let Some(adt) = m.adt() else { continue };
            let instance = match &**what {
                Call::Direct(instance, _) => instance,
                // No impl of the member's has it.
                Call::Copy { .. } => continue,
                Call::Intrinsic(which, _) => {
                    return Err(format!("the built-in function `{}`", which.name()));
                }
                Call::Foreign(_)
                | Call::Stub(_)
                | Call::FnPtr(..)
                | Call::Dyn { .. }
                | Call::Closure(_)
                | Call::AnonMethod(_)
                | Call::ErrorSet(_)
                | Call::Borrowed(_) => {
                    return Err(format!(
                        "a method of the error `{m}` that is not a function's"
                    ));
                }
            };
            let yes = self.b.create_block();
            let no = self.b.create_block();
            let is = self.b.ins().icmp_imm_s(IntCC::Equal, id, i64::from(adt));
            self.b.ins().brif(is, yes, &[], no, &[]);
            self.b.switch_to_block(yes);
            let (fid, params, ret) = self.c.declare(instance)?;
            let me = if matches!(recv_ty, Ty::Ref(..)) {
                Val::Scalar(payload)
            } else {
                let at = PlaceRef::at(payload, m.clone());
                self.read(&at)?
            };
            let mut vals = self.pass_value(me, &params[0])?;
            vals.extend(self.arguments(&args[1..], &params[1..])?);
            self.emit_call_catching(Run::Direct(fid, ret), vals, Some(d), range, catch.clone())?;
            self.b.ins().jump(join, &[]);
            self.b.switch_to_block(no);
        }
        // Its id names one of its members.
        self.give_up(moddil_rt::unwind::ABORT)?;
        self.b.switch_to_block(join);
        Ok(())
    }

    /// Calls the prelude's function `helper` with scalar arguments `args`: its scalar result,
    /// if it has one.
    pub(super) fn prelude_call(
        &mut self,
        helper: Helper,
        args: &[ir::Value],
    ) -> Result<Option<ir::Value>, String> {
        let f = helper
            .func(self.c.items)
            .ok_or_else(|| format!("the prelude's `{}`", helper.name()))?;
        let (id, params, ret) = self.c.declare_fn(f, &[])?;
        let mut vals = Vec::new();
        for (a, p) in args.iter().zip(&params) {
            vals.extend(self.pass_value(Val::Scalar(*a), p)?);
        }
        if ret == Ty::Unit {
            self.emit_call(Run::Direct(id, ret), vals, None, TextRange::default())?;
            return Ok(None);
        }
        let l = self.layout(&ret)?;
        let w = self.slot(&l);
        let at = PlaceRef::at(w, ret.clone());
        self.emit_call(Run::Direct(id, ret), vals, Some(&at), TextRange::default())?;
        let flags = ir::MemFlagsData::trusted();
        // A pointer is a word; anything else, an `int`.
        let t = match l.shape {
            Shape::Scalar(t) => clif(t),
            _ => types::I64,
        };
        Ok(Some(self.b.ins().load(t, flags, w, 0)))
    }
}
