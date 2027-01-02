//! Calls: a `Call` terminator by what it calls (a function, a trait's or a `dyn`'s method, a
//! closure, a built-in), how arguments are passed, the call itself with its error edge, and
//! calls of the prelude's functions.

use moddil_cast::Fit;
use moddil_mir::CompileError;
use std::rc::Rc;

use moddil_layout::{ERROR_VALUE, Pass, Scalar, Shape, error_id, vtable, wide};
use moddil_mir::{BlockId, Builtin, Call, ConvertOp, Helper, Operand, Place, TrapClass};
use moddil_rt::unwind::ABORT;
use moddil_sema::{Callee, FnId, Ty};
use moddil_syntax::TextRange;

use crate::{
    Builtins, Cmp, Drops, Emit, Errors, Ir, Numbers, Operands, PlaceRef, Places, Run, Threads, Val,
};

/// How a resolved call was lowered.
pub enum Resolved<I: Ir> {
    /// Inline: its result is written.
    Done,
    /// Inline, and it never returns.
    Dead,
    /// A call still to make: what runs, its arguments' values, and a `Box<dyn FnOnce…>`'s
    /// memory (its address and vtable) to free once it has returned.
    Run(Run<I>, Vec<I::V>, Option<(I::V, I::V)>),
}

/// Making calls.
pub trait Calls<'a, 'db: 'a>: Emit<'a, 'db> {
    /// The arguments' values, as a function with these parameter types takes them.
    fn arguments(&mut self, args: &[Operand], params: &[Ty]) -> Result<Vec<Self::V>, CompileError> {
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
    fn pass_value(&mut self, v: Val<Self>, pty: &Ty) -> Result<Vec<Self::V>, CompileError> {
        Ok(match (self.pass(pty)?, v) {
            (Pass::Nothing, _) => Vec::new(),
            (Pass::Scalar(s), Val::Scalar(x)) => vec![self.as_scalar(x, pty, s)],
            (Pass::Words(ts), Val::Mem(addr)) => self.load_words(&ts, addr),
            (Pass::Indirect, Val::Mem(addr)) => {
                // The callee's own copy.
                let l = self.layout(pty)?;
                let copy = self.slot(&l);
                self.copy(copy, addr, l.size);
                vec![copy]
            }
            _ => {
                return Err(CompileError::unsupported(format!(
                    "an argument of an unexpected kind, a `{pty}`"
                )));
            }
        })
    }

    /// The words `ts`, one after the other at `at`.
    fn load_words(&mut self, ts: &[Scalar], at: Self::V) -> Vec<Self::V> {
        let mut off = 0;
        ts.iter()
            .map(|t| {
                let v = self.load(*t, at, off);
                off += t.bytes();
                v
            })
            .collect()
    }

    /// A `Call` terminator: what the callee is, resolved for this instance
    /// ([`moddil_mir::Mono::call`]), run with `args`, its result into `dest`, then on to
    /// `target`.
    fn call(
        &mut self,
        callee: &Callee,
        args: &[Operand],
        dest: &Place,
        target: BlockId,
        catch: Option<(Place, BlockId)>,
        range: TextRange,
    ) -> Result<(), CompileError> {
        let what = self.mono().call(callee, &[]);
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
            self.jump(join);
            self.begin(join);
        }
        self.written(dest);
        let b = self.block(target)?;
        self.jump(b);
        Ok(())
    }

    /// The fast path of a number's `to` (`num.convert.1`) into `d`, for integer types: the
    /// value written and a jump to the block given, where the type converted to holds it;
    /// what follows is built where it does not. `None`, and nothing built, for other types.
    fn number_to(
        &mut self,
        args: &[Operand],
        d: &PlaceRef<Self>,
    ) -> Result<Option<Self::Block>, CompileError> {
        let from = self.operand_ty(&args[0])?;
        let from = self.items().plain(&from);
        let integer = |t: &Ty| match t {
            Ty::Int => true,
            Ty::Num(n) => !n.is_float(),
            _ => false,
        };
        if !integer(&from) || !integer(&d.ty) {
            return Ok(None);
        }
        let x = self.value(&args[0])?;
        let (fits, v) = self.convert_int(ConvertOp::CheckedTo, x, &from, &d.ty)?;
        let (fast, slow, join) = (self.new_block(), self.new_block(), self.new_block());
        self.cold(slow);
        self.branch(fits, fast, slow);
        self.begin(fast);
        self.write(d, Val::Scalar(v))?;
        self.jump(join);
        self.begin(slow);
        Ok(Some(join))
    }

    /// Call `what` of `args` into `d`: done inline, or the function to call with its
    /// arguments' values.
    fn resolved(
        &mut self,
        what: &Call,
        args: &[Operand],
        d: &PlaceRef<Self>,
        range: TextRange,
        catch: &Option<(Place, BlockId)>,
    ) -> Result<Resolved<Self>, CompileError> {
        Ok(match what {
            Call::Foreign(f) => {
                self.foreign(*f, args, d)?;
                Resolved::Done
            }
            // A stub mod's function without a body (`mod.stub.1`).
            Call::Stub(_) => {
                self.trap(TrapClass::Unimplemented, range);
                Resolved::Dead
            }
            Call::Intrinsic(which, targs) => {
                self.intrinsic(*which, targs, args, d, range, catch)?;
                Resolved::Done
            }
            Call::Direct(instance, does) => {
                // An atomic, as one instruction where code runs on several threads. (`Tile`'s
                // and a number's `to` are a kernel's to do.)
                if let Some(Builtin::Atomic(op)) = does
                    && self.threads() == Threads::Many
                    && self.atomic(*op, &instance.targs, args, d)?
                {
                    return Ok(Resolved::Done);
                }
                let f = self.declare(instance)?;
                let vals = self.arguments(args, Self::params(&f))?;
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
                self.dyn_call(k, *closure, *method, args, d)?
            }
            // A closure called: its body, with its captures (by pointer) and its arguments.
            Call::Closure(code) => {
                let f = self.declare_body(code)?;
                let captures = match self.operand(&args[0])? {
                    // Through a borrow (`call`, `call_mut`): the closure itself.
                    Val::Scalar(p) => self.as_ptr(p),
                    // By value (`call_once`): its own copy, which it gives up.
                    Val::Mem(a) => {
                        let l = self.layout(&Self::params(&f)[0])?;
                        let copy = self.slot(&l);
                        self.copy(copy, a, l.size);
                        copy
                    }
                    Val::Unit => self.dangling(8),
                };
                let mut vals = vec![captures];
                vals.extend(self.arguments(&args[1..], &Self::params(&f)[1..])?);
                Resolved::Run(Run::Direct(f), vals, None)
            }
            // An anonymous impl's method is a closure whose captures are the impl's value, its
            // arguments but `self` a tuple (`expr.anon-impl.2`).
            Call::AnonMethod(instance) => {
                let captures = match self.operand(&args[0])? {
                    Val::Scalar(p) => self.as_ptr(p),
                    Val::Mem(p) => p,
                    Val::Unit => self.dangling(8),
                };
                let f = self.declare(instance)?;
                let ty = &Self::params(&f)[1];
                let tuple = self.tuple_of(&args[1..], ty)?;
                let mut vals = vec![captures];
                vals.extend(self.pass_value(tuple, ty)?);
                Resolved::Run(Run::Direct(f), vals, None)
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
                        let f = self.declare(instance)?;
                        let vals = self.arguments(&args, Self::params(&f))?;
                        Resolved::Run(Run::Direct(f), vals, None)
                    }
                    _ => {
                        return Err(CompileError::unsupported(
                            "a comparison of what a borrow points to",
                        ));
                    }
                }
            }
            // The built-in `Clone` of a borrow or tuple: a copy.
            Call::Copy => {
                let Val::Scalar(p) = self.operand(&args[0])? else {
                    return Err(CompileError::internal("`clone` of a value without bytes"));
                };
                let from = PlaceRef::at(self.as_ptr(p), d.ty.clone());
                let v = self.read(&from)?;
                self.write(d, v)?;
                Resolved::Done
            }
            // No control comes here.
            Call::Never => Resolved::Done,
            Call::Missing { method, ty } => return Err(self.missing(*method, ty)),
        })
    }

    /// The error of a call of `method` for `ty`, which no impl has it for.
    fn missing(&self, method: FnId, ty: &Ty) -> CompileError {
        let name = &self.items().fns[method].name;
        CompileError::internal(format!("no impl has `{name}` for `{ty}`"))
    }

    /// A call of `method`, the vtable's method `slot`, on the `dyn` value `args[0]` borrows or
    /// boxes: a closure's trait's if `closure`.
    fn dyn_call(
        &mut self,
        slot: usize,
        closure: bool,
        method: FnId,
        args: &[Operand],
        d: &PlaceRef<Self>,
    ) -> Result<Resolved<Self>, CompileError> {
        let self_ty = self.operand_ty(&args[0])?;
        let Val::Mem(w) = self.operand(&args[0])? else {
            return Err(CompileError::unsupported(
                "a `dyn` call without a `dyn` borrow",
            ));
        };
        let wb = self.wb();
        let (thin, vt, free_after) = if matches!(self_ty, Ty::Adt(..)) {
            // A `Box<dyn FnOnce…>`, given up: the value its `Buf` holds, and its memory freed
            // after.
            let p = self.load_word(w, 0);
            let vt = self.load_word(w, 3 * wb);
            (p, vt, Some((p, vt)))
        } else {
            let thin = self.load_word(w, wb * wide::DATA);
            (thin, self.load_word(w, wb * wide::META), None)
        };
        let fp = self.load_word(vt, wb * vtable::method(slot).fit::<u32>());
        // A closure's body takes its needs in its arguments' tuple, so a call through a
        // `dyn Fn…` gives it the tuple, not the needs the trait's method is given after it
        // (`expr.closure.stored.1`).
        let rest = if closure {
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
        let fails = self.mono().slot_fails(method);
        let run = Run::Indirect(fp, params, d.ty.clone(), fails);
        Ok(Resolved::Run(run, vals, free_after))
    }

    /// Calls `run` with `vals`, which cannot fail, counting the frame, unwinding from it as a
    /// trap or unwinding says; its result goes to `dest` (or nowhere). The code goes on after a
    /// call that returned.
    fn emit_call(
        &mut self,
        run: Run<Self>,
        vals: Vec<Self::V>,
        dest: Option<&PlaceRef<Self>>,
        range: TextRange,
    ) -> Result<(), CompileError> {
        self.emit_call_catching(run, vals, dest, range, None)
    }

    /// As [`Calls::emit_call`], for a call whose error (if `catch` says where) goes to an error
    /// place and on to a block.
    fn emit_call_catching(
        &mut self,
        run: Run<Self>,
        mut vals: Vec<Self::V>,
        dest: Option<&PlaceRef<Self>>,
        range: TextRange,
        catch: Option<(Place, BlockId)>,
    ) -> Result<(), CompileError> {
        let (ret, fails) = match &run {
            Run::Direct(f) => (Self::result(f).clone(), self.fails(f)),
            Run::Indirect(_, _, r, fails) => (r.clone(), *fails),
        };
        let pass = self.pass(&ret)?;
        if pass == Pass::Indirect {
            vals.push(match dest {
                Some(d) => self.addr_of(d)?,
                None => {
                    let l = self.layout(&ret)?;
                    self.slot(&l)
                }
            });
        }
        // Where its error goes: a buffer with room for any it can fail with, or nowhere. (An
        // edge of a function that cannot fail is never taken.)
        let catch = match catch.filter(|_| fails) {
            Some((p, edge)) => {
                let ty = self.place(&p)?.ty;
                let room = self.error_room(&ty)?;
                Some((self.scratch(room), p, edge))
            }
            None => None,
        };
        if fails {
            vals.push(match &catch {
                Some((buf, ..)) => *buf,
                None => self.null(),
            });
        }
        let given = self.call_counted(run, vals, range)?;
        if let (Some((buf, p, edge)), Some(status)) = (catch, given.status) {
            // Status 2: the error, into its place, then the error edge.
            let (ok, failed) = (self.new_block(), self.new_block());
            let zero = self.cmp_int(Cmp::Eq, status, 0);
            self.branch(zero, ok, failed);
            self.begin(failed);
            self.read_error(buf, &p)?;
            let e = self.block(edge)?;
            self.jump(e);
            self.begin(ok);
        }
        let Some(d) = dest else {
            return Ok(());
        };
        match pass {
            Pass::Scalar(_) => self.write(d, Val::Scalar(given.parts[0]))?,
            Pass::Words(ts) => {
                let a = self.addr_of(d)?;
                let mut off = 0;
                for (t, v) in ts.iter().zip(given.parts) {
                    self.store(v, a, off);
                    off += t.bytes();
                }
            }
            Pass::Nothing | Pass::Indirect => {}
        }
        Ok(())
    }

    /// The arguments `args` as a tuple of type `ty`, in a new slot.
    fn tuple_of(&mut self, args: &[Operand], ty: &Ty) -> Result<Val<Self>, CompileError> {
        let l = self.layout(ty)?;
        if l.size == 0 {
            for a in args {
                self.operand(a)?;
            }
            return Ok(Val::Unit);
        }
        let Shape::Fields(fs) = &l.shape else {
            return Err(CompileError::unsupported(format!("arguments as a `{ty}`")));
        };
        let slot = self.slot(&l);
        for ((off, t), a) in fs.iter().zip(args) {
            let v = self.operand(a)?;
            let at = self.offset(slot, *off);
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
        d: &PlaceRef<Self>,
        range: TextRange,
        catch: &Option<(Place, BlockId)>,
    ) -> Result<(), CompileError> {
        let recv_ty = self.operand_ty(&args[0])?;
        let base = match self.operand(&args[0])? {
            Val::Scalar(p) => self.as_ptr(p),
            Val::Mem(p) => p,
            Val::Unit => return Err(CompileError::internal("an error without bytes")),
        };
        let id = self.load(Scalar::I64, base, 0);
        let payload = self.offset(base, ERROR_VALUE);
        let join = self.new_block();
        for (m, what) in members {
            let instance = match &**what {
                Call::Direct(instance, _) => instance,
                Call::Missing { method, ty } => return Err(self.missing(*method, ty)),
                Call::Intrinsic(which, _) => {
                    return Err(CompileError::unsupported(format!(
                        "the built-in function `{}`",
                        which.name()
                    )));
                }
                _ => {
                    return Err(CompileError::unsupported(format!(
                        "a method of the error `{m}` that is not a function's"
                    )));
                }
            };
            let (yes, no) = (self.new_block(), self.new_block());
            let is = self.cmp_int(Cmp::Eq, id, i64::from(error_id(self.items(), m)));
            self.branch(is, yes, no);
            self.begin(yes);
            let f = self.declare(instance)?;
            let me = if matches!(recv_ty, Ty::Ref(..)) {
                Val::Scalar(payload)
            } else {
                self.read(&PlaceRef::at(payload, m.clone()))?
            };
            let params = Self::params(&f);
            let mut vals = self.pass_value(me, &params[0])?;
            vals.extend(self.arguments(&args[1..], &params[1..])?);
            // The member it gives back (`clone`) is one of the set.
            let ret = Self::result(&f).clone();
            if matches!(d.ty, Ty::Errors(_)) && ret != d.ty {
                let l = self.layout(&ret)?;
                let given = PlaceRef::at(self.slot(&l), ret.clone());
                self.emit_call_catching(Run::Direct(f), vals, Some(&given), range, catch.clone())?;
                let v = self.read(&given)?;
                self.convert_error(v, &ret, d)?;
            } else {
                self.emit_call_catching(Run::Direct(f), vals, Some(d), range, catch.clone())?;
            }
            self.jump(join);
            self.begin(no);
        }
        // Its id names one of its members.
        self.raise(ABORT);
        self.begin(join);
        Ok(())
    }

    /// Calls the prelude's function `helper` with scalar arguments `args`: its scalar result,
    /// if it has one.
    fn prelude_call(
        &mut self,
        helper: Helper,
        args: &[Self::V],
    ) -> Result<Option<Self::V>, CompileError> {
        let f = helper.func(self.items()).ok_or_else(|| {
            CompileError::unsupported(format!("the prelude's `{}`", helper.name()))
        })?;
        let f = self.declare_fn(f, &[])?;
        let mut vals = Vec::new();
        for (a, p) in args.iter().zip(Self::params(&f)) {
            vals.extend(self.pass_value(Val::Scalar(*a), p)?);
        }
        let ret = Self::result(&f).clone();
        if ret == Ty::Unit {
            self.emit_call(Run::Direct(f), vals, None, TextRange::default())?;
            return Ok(None);
        }
        let l = self.layout(&ret)?;
        let at = PlaceRef::at(self.slot(&l), ret);
        self.emit_call(Run::Direct(f), vals, Some(&at), TextRange::default())?;
        match self.read(&at)? {
            Val::Scalar(v) => Ok(Some(v)),
            _ => Err(CompileError::unsupported(format!(
                "the result of the prelude's `{}`, not a scalar",
                helper.name()
            ))),
        }
    }
}

impl<'a, 'db: 'a, E: Emit<'a, 'db>> Calls<'a, 'db> for E {}
