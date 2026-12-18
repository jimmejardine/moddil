//! Calls: a `Call` terminator by what it calls (a function, a trait's or a `dyn`'s method, a
//! closure, a built-in), how arguments are passed, the call itself with its frame count and
//! error edge, and calls of the runtime's and the prelude's functions.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{self, InstBuilder, types};
use cranelift_module::FuncId;
use moddil_mir::{Operand, Place, TrapClass};
use moddil_rt::RtFn;
use moddil_sema::Lang;
use moddil_sema::{Callee, Ty};
use moddil_syntax::TextRange;

use super::{Lower, PlaceRef, Val};
use crate::backend::Target;
use crate::layout::{Layout, Shape};
use crate::lower::abi::{Pass, store_pass};
use crate::lower::unwind::{self, try_call};
use crate::lower::{ERROR_VALUE, Site, Threads, VTABLE_HEADER};

/// What a call runs: a function, or one through a pointer (a vtable's), with its parameters;
/// and its result type.
pub(super) enum Run {
    Direct(FuncId, Ty),
    Indirect(ir::Value, Vec<Ty>, Ty),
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
                    vals.push(self.b.ins().load(t, flags, addr, at));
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

    pub(super) fn call(
        &mut self,
        callee: &Callee,
        args: &[Operand],
        dest: &Place,
        target: moddil_mir::BlockId,
        catch: Option<(Place, moddil_mir::BlockId)>,
        range: TextRange,
    ) -> Result<(), String> {
        let cargs: Vec<Ty> = callee
            .args()
            .iter()
            .map(|t| self.c.concrete(t, self.targs))
            .collect();
        let d = self.place(dest)?;
        // After the call, memory to free: a `Box<dyn FnOnce…>` given up.
        let mut free_after = None;
        let (run, vals) = match callee {
            Callee::Fn { func, .. } => {
                // A C function (`ffi.extern.1`): a direct call in the platform's C convention.
                if self.c.items.fns[*func as usize].foreign {
                    self.foreign(*func, args, &d)?;
                    self.set_init(dest);
                    let b = self.block(target.index())?;
                    self.b.ins().jump(b, &[]);
                    return Ok(());
                }
                // A stub mod's function without a body (`mod.stub.1`).
                let sig = &self.c.items.fns[*func as usize];
                if !sig.intrinsic && !sig.has_body {
                    self.trap(TrapClass::Unimplemented, range)?;
                    let dead = self.b.create_block();
                    self.b.switch_to_block(dead);
                    return Ok(());
                }
                if self.c.threads == Threads::Many && self.atomic(*func, &cargs, args, &d)? {
                    self.set_init(dest);
                    let b = self.block(target.index())?;
                    self.b.ins().jump(b, &[]);
                    return Ok(());
                }
                if self.c.items.fns[*func as usize].intrinsic {
                    self.intrinsic(*func, &cargs, args, &d, range, &catch)?;
                    self.set_init(dest);
                    let b = self.block(target.index())?;
                    self.b.ins().jump(b, &[]);
                    return Ok(());
                }
                let (id, params, ret) = self.c.declare_fn(*func, &cargs)?;
                let vals = self.arguments(args, &params)?;
                (Run::Direct(id, ret), vals)
            }
            Callee::Trait { func, .. } => match &cargs[0] {
                // A C function pointer (`type.fnptr.1`): an indirect call in the platform's C
                // convention, of the value with the arguments' tuple.
                Ty::FnPtr(ps, r) => {
                    let (ps, r) = (ps.to_vec(), (**r).clone());
                    self.fn_ptr_call(&ps, &r, args, &d)?;
                    self.set_init(dest);
                    let b = self.block(target.index())?;
                    self.b.ins().jump(b, &[]);
                    return Ok(());
                }
                Ty::Dyn(tr, _) => {
                    let methods = self.c.dyn_methods(&cargs[0], tr);
                    let k = methods
                        .iter()
                        .position(|(m, _)| m == func)
                        .ok_or("a method missing from its vtable")?;
                    let self_ty = self.operand_ty(&args[0])?;
                    let Val::Mem(w) = self.operand(&args[0])? else {
                        return Err("a `dyn` call without a `dyn` borrow".to_string());
                    };
                    let wb = self.wb();
                    let (thin, vt) = if matches!(self_ty, Ty::Adt(..)) {
                        // A `Box<dyn FnOnce…>`, given up: the value its `Buf` holds, and its
                        // memory freed after.
                        let p = self.load_word(w, 0);
                        let vt = self.load_word(w, 3 * wb);
                        free_after = Some((p, vt));
                        (p, vt)
                    } else {
                        let thin = self.load_word(w, 0);
                        (thin, self.load_word(w, wb))
                    };
                    let fp = self.load_word(vt, wb * (VTABLE_HEADER + k) as u32);
                    // A closure's body takes its needs in its arguments' tuple, so a call
                    // through a `dyn Fn…` gives it the tuple, not the needs the trait's method
                    // is given after it (`expr.closure.stored.1`).
                    let closure = [Lang::Fn, Lang::FnMut, Lang::FnOnce]
                        .iter()
                        .any(|&n| self.c.items.lang(n) == Some(tr.trait_));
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
                    (Run::Indirect(fp, params, d.ty.clone()), vals)
                }
                // A closure called: its body, with its captures (by pointer) and its arguments.
                // (Another trait's method of it, `Clone::clone`, is the built-in one below.)
                Ty::Closure(c)
                    if [Lang::Fn, Lang::FnMut, Lang::FnOnce].iter().any(|&n| {
                        self.c.items.lang(n).is_some()
                            && self.c.items.trait_of(*func) == self.c.items.lang(n)
                    }) =>
                {
                    let (id, params, ret) = self.c.declare_closure(c)?;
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
                    (Run::Direct(id, ret), vals)
                }
                // An anonymous impl's method is a closure whose captures are the impl's value,
                // its arguments but `self` a tuple (`expr.anon-impl.2`). One it leaves out is
                // the trait's default, for the impl's type.
                Ty::Anon(a) => {
                    let a = a.clone();
                    match a.methods.iter().position(|(m, _)| m == func) {
                        Some(k) => {
                            let Ty::Closure(c) = a.methods[k].1.clone() else {
                                return Err("an anonymous impl's method".to_string());
                            };
                            // Its captures are the impl's value (`expr.anon-impl.2`).
                            let captures = match self.operand(&args[0])? {
                                Val::Scalar(p) | Val::Mem(p) => p,
                                Val::Unit => {
                                    let ptr = self.ptr();
                                    self.b.ins().iconst(ptr, 8)
                                }
                            };
                            let (id, params, ret) = self.c.declare_closure(&c)?;
                            let tuple = self.tuple_of(&args[1..], &params[1])?;
                            let mut vals = vec![captures];
                            vals.extend(self.pass_value(tuple, &params[1])?);
                            (Run::Direct(id, ret), vals)
                        }
                        None => {
                            let (id, params, ret) = self.c.declare_fn(*func, &cargs)?;
                            let vals = self.arguments(args, &params)?;
                            (Run::Direct(id, ret), vals)
                        }
                    }
                }
                // A method called on an error is the one of the error's own type: each member's,
                // by its id (`expr.closure.fails.2`).
                Ty::Errors(ms) => {
                    let ms = ms.clone();
                    self.error_set_call(*func, &cargs, &ms, args, &d, range, &catch)?;
                    self.set_init(dest);
                    let b = self.block(target.index())?;
                    self.b.ins().jump(b, &[]);
                    return Ok(());
                }
                // A borrow compares as what it points to (`trait.borrow.eq.1`): the method of the
                // type it borrows, each argument (a borrow of a borrow) read once.
                Ty::Ref(_, inner)
                    if [Lang::PartialEq, Lang::Eq, Lang::PartialOrd, Lang::Ord]
                        .iter()
                        .any(|&n| {
                            let items = self.c.items;
                            items.lang(n).is_some() && items.lang(n) == items.trait_of(*func)
                        }) =>
                {
                    let (f, parent) = self
                        .c
                        .items
                        .impl_call(*func, inner, &cargs)
                        .ok_or("a comparison of what a borrow points to")?;
                    // Each argument, `&&T`, read once: a `&T`.
                    let args: Vec<Operand> = args
                        .iter()
                        .map(|a| match a {
                            Operand::Copy(p) | Operand::Move(p) => Operand::Copy(p.clone().deref()),
                            c => c.clone(),
                        })
                        .collect();
                    if self.c.items.fns[f as usize].intrinsic {
                        self.intrinsic(f, &parent, &args, &d, range, &catch)?;
                        self.set_init(dest);
                        let b = self.block(target.index())?;
                        self.b.ins().jump(b, &[]);
                        return Ok(());
                    }
                    let (id, params, ret) = self.c.declare_fn(f, &parent)?;
                    let vals = self.arguments(&args, &params)?;
                    (Run::Direct(id, ret), vals)
                }
                self_ty => {
                    let found = self.c.items.impl_call(*func, self_ty, &cargs);
                    let Some((f, parent)) = found else {
                        // The built-in `Clone` of a borrow or tuple: a copy.
                        let Val::Scalar(p) = self.operand(&args[0])? else {
                            return Err("`clone` of a value without bytes".to_string());
                        };
                        let from = PlaceRef::at(p, d.ty.clone());
                        let v = self.read(&from)?;
                        self.write(&d, v)?;
                        self.set_init(dest);
                        let b = self.block(target.index())?;
                        self.b.ins().jump(b, &[]);
                        return Ok(());
                    };
                    if self.c.items.fns[f as usize].intrinsic {
                        self.intrinsic(f, &parent, args, &d, range, &catch)?;
                        self.set_init(dest);
                        let b = self.block(target.index())?;
                        self.b.ins().jump(b, &[]);
                        return Ok(());
                    }
                    let (id, params, ret) = self.c.declare_fn(f, &parent)?;
                    let vals = self.arguments(args, &params)?;
                    (Run::Direct(id, ret), vals)
                }
            },
        };
        self.emit_call_catching(run, vals, Some(&d), range, catch)?;
        if let Some((p, vt)) = free_after {
            self.free_dyn(p, vt, None)?;
        }
        self.set_init(dest);
        let b = self.block(target.index())?;
        self.b.ins().jump(b, &[]);
        Ok(())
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
        let ret = match &run {
            Run::Direct(_, r) | Run::Indirect(_, _, r) => r.clone(),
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
        let err = match buffer {
            Some(b) => b,
            None => {
                let ptr = self.ptr();
                self.b.ins().iconst(ptr, 0)
            }
        };
        vals.push(err);
        // Count the frame, so that recursion without end traps; where code unwinds by
        // exceptions, with this frame's pointer, by which unwinding knows the call is over.
        let site = self.site(Site::Call(self.file, range, self.tracked));
        let tracked = self.b.ins().iconst(types::I8, i64::from(self.tracked));
        let ptr = self.ptr();
        let frame = if M::UNWINDS {
            self.b.ins().get_frame_pointer(ptr)
        } else {
            self.b.ins().iconst(ptr, 0)
        };
        let deep = self
            .rt_call(RtFn::Enter, &[site, tracked, frame])
            .expect("a status");
        let call_block = self.b.create_block();
        let too_deep = self.b.create_block();
        self.b.ins().brif(deep, too_deep, &[], call_block, &[]);
        self.b.switch_to_block(too_deep);
        self.not_returned(deep)?;
        self.b.switch_to_block(call_block);
        let callee = match run {
            Run::Direct(id, _) => {
                unwind::Callee::Direct(self.c.module.declare_func_in_func(id, self.b.func))
            }
            Run::Indirect(fp, params, ret) => {
                let sig = self.c.signature(&params, &ret, false)?;
                unwind::Callee::Indirect(self.b.import_signature(sig), fp)
            }
        };
        // Where code unwinds by exceptions, one from the call runs this point's cleanup, if it
        // has any, or passes through; the status says only whether it failed.
        let cleanup = if M::UNWINDS { self.cleanup() } else { None };
        let results = try_call(&mut self.b, callee, &vals, cleanup);
        self.rt_call(RtFn::Leave, &[]);
        let ok = self.b.create_block();
        if M::UNWINDS {
            match (catch, buffer) {
                (Some((p, edge)), Some(buf)) => {
                    // Status 2: the error, into its place, then the error edge.
                    let failed = self.b.create_block();
                    self.b.ins().brif(results[0], failed, &[], ok, &[]);
                    self.b.switch_to_block(failed);
                    self.read_error(buf, &p)?;
                    self.set_init(&p);
                    let e = self.block(edge.index())?;
                    self.b.ins().jump(e, &[]);
                }
                _ => {
                    self.b.ins().jump(ok, &[]);
                }
            }
        } else {
            let trapped = self.b.create_block();
            self.b.ins().brif(results[0], trapped, &[], ok, &[]);
            self.b.switch_to_block(trapped);
            if let (Some((p, edge)), Some(buf)) = (catch, buffer) {
                // Status 2: the error, into its place, then the error edge; else a trap.
                let failed = self.b.create_block();
                let trap = self.b.create_block();
                let is = self.b.ins().icmp_imm_s(IntCC::Equal, results[0], 2);
                self.b.ins().brif(is, failed, &[], trap, &[]);
                self.b.switch_to_block(failed);
                self.read_error(buf, &p)?;
                self.set_init(&p);
                let e = self.block(edge.index())?;
                self.b.ins().jump(e, &[]);
                self.b.switch_to_block(trap);
            }
            self.not_returned(results[0])?;
        }
        self.b.switch_to_block(ok);
        let Some(d) = dest else {
            return Ok(());
        };
        match pass {
            Pass::Scalar(_) => self.write(d, Val::Scalar(results[1]))?,
            Pass::Words(_) => {
                let a = self.addr_of(d)?;
                store_pass(&mut self.b, &pass, &results[1..], a);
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

    /// A call of trait method `func` on an error of set `ms`: the method of the member its id
    /// names, given the member (or a borrow of it).
    #[allow(clippy::too_many_arguments)]
    fn error_set_call(
        &mut self,
        func: u32,
        cargs: &[Ty],
        ms: &[Ty],
        args: &[Operand],
        d: &PlaceRef,
        range: TextRange,
        catch: &Option<(Place, moddil_mir::BlockId)>,
    ) -> Result<(), String> {
        let items = self.c.items;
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
        for m in ms {
            let Some(adt) = m.adt() else { continue };
            let Some((f, parent)) = items.impl_call(func, m, cargs) else {
                continue;
            };
            let yes = self.b.create_block();
            let no = self.b.create_block();
            let is = self.b.ins().icmp_imm_s(IntCC::Equal, id, i64::from(adt));
            self.b.ins().brif(is, yes, &[], no, &[]);
            self.b.switch_to_block(yes);
            let (fid, params, ret) = self.c.declare_fn(f, &parent)?;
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

    /// Calls the prelude's function `name` with scalar arguments `args`: its scalar result, if
    /// it has one.
    pub(super) fn prelude_call(
        &mut self,
        name: &str,
        args: &[ir::Value],
    ) -> Result<Option<ir::Value>, String> {
        let f = self
            .c
            .items
            .prelude_fn(name)
            .ok_or_else(|| format!("the prelude's `{name}`"))?;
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
            Shape::Scalar(t) => t,
            _ => types::I64,
        };
        Ok(Some(self.b.ins().load(t, flags, w, 0)))
    }
}
