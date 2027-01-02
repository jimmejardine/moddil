//! The C side of `ffi`: C's types and signatures, calls of C functions and of C function
//! pointers, and the C-ABI wrappers C calls a Moddil function through (a callback, an
//! `#[export]`).
//!
//! LLVM passes scalars as the platform's C does; a struct by value it does not, so each
//! crosses as `moddil-layout`'s `c_abi` says: its parts in registers, a pointer to a copy,
//! or a copy on the stack (`byval`), and a result through a hidden pointer (`sret`).

use moddil_cast::{Fit, Low};
use moddil_layout::c_abi::{self, CLayout, Part};
use moddil_layout::{Pass, Scalar, Shape};
use moddil_lower::{Emit, Ir, Operands, PlaceRef, Places, Threads, Val, signed};
use moddil_mir::CompileError;
use moddil_mir::{Does, FnKind, OnTrap, Operand, Shim};
use moddil_rt::RtFn;
use moddil_sema::{FnId, Ty};

use super::body::Lower;
use super::{Compiler, Func, scalar_type};
use crate::ffi::{Type, Value};

/// A type as C takes or gives it (`ffi.types.1`, `ffi.types.2`).
#[derive(Clone)]
enum C {
    /// `void`: a `()` result.
    Void,
    /// A number or a pointer.
    Scalar(Scalar),
    /// A `#[repr(C)]` struct, by value.
    Struct(CLayout),
}

/// A C function's type: LLVM's, and what a declaration or a call of it says of its
/// parameters.
#[derive(Clone)]
pub(super) struct CSig {
    ty: Type,
    /// The first parameter is where the result is written: bytes of this type.
    sret: Option<Type>,
    /// The parameters (counted from 1) that are copies on the stack: their types, and how
    /// each is aligned.
    byval: Vec<(u32, Type, u32)>,
    params: Vec<C>,
    ret: C,
}

impl Compiler<'_> {
    /// How the target's C passes structs.
    #[allow(clippy::unused_self)]
    fn c_target(&self) -> Result<c_abi::Convention, CompileError> {
        if cfg!(all(target_arch = "x86_64", windows)) {
            Ok(c_abi::Convention::Win64)
        } else if cfg!(target_arch = "x86_64") {
            Ok(c_abi::Convention::SysV)
        } else if cfg!(target_arch = "aarch64") {
            Ok(c_abi::Convention::AArch64)
        } else {
            Err(CompileError::unsupported("C code on this machine"))
        }
    }

    /// `ty` as C takes or gives it.
    fn c_type(&mut self, ty: &Ty) -> Result<C, CompileError> {
        // A refined value crosses as its base's.
        let ty = &self.items.plain(ty);
        if matches!(ty, Ty::Adt(..)) {
            let l = self.layouts.of(ty)?;
            let flat = CLayout::flatten(l.size, l.align, ty, |t| {
                Ok(match &self.layouts.of(t)?.shape {
                    Shape::Fields(fs) => Part::Fields(fs.clone()),
                    Shape::Scalar(c) => Part::Scalar(*c),
                    _ => {
                        return Err(format!("a `{ty}` in a struct given to C by value"));
                    }
                })
            })?;
            return Ok(C::Struct(flat));
        }
        Ok(match moddil_layout::scalar_of(ty, self.layouts.word())? {
            None => C::Void,
            Some(s) => C::Scalar(s),
        })
    }

    /// The LLVM type scalar `s` crosses to C as: an 8- or 16-bit integer widened to 32 bits,
    /// as C's callers pass them.
    fn c_scalar(&self, s: Scalar) -> Type {
        match s {
            Scalar::I8 | Scalar::I16 => self.ir.i32,
            s => scalar_type(&self.ir, s),
        }
    }

    /// The C signature of a function taking `params` and giving `ret`, and more arguments
    /// after them if `variadic`.
    fn c_sig(&mut self, params: &[Ty], ret: &Ty, variadic: bool) -> Result<CSig, CompileError> {
        let on = self.c_target()?;
        let cparams = (params.iter())
            .map(|p| self.c_type(p))
            .collect::<Result<Vec<_>, _>>()?;
        let cret = self.c_type(ret)?;
        let ir = &self.ir;
        let mut tys = Vec::new();
        let (mut sret, mut byval) = (None, Vec::new());
        let result = match &cret {
            C::Void => ir.void,
            C::Scalar(s) => self.c_scalar(*s),
            C::Struct(l) => match c_abi::ret(on, l) {
                c_abi::Ret::Indirect => {
                    sret = Some(ir.bytes(u64::from(l.size)));
                    tys.push(ir.ptr);
                    ir.void
                }
                c_abi::Ret::Parts(parts) => {
                    let ts: Vec<Type> = parts.iter().map(|(_, t)| scalar_type(ir, *t)).collect();
                    match ts.len() {
                        1 => ts[0],
                        _ => ir.tuple(&ts),
                    }
                }
            },
        };
        for p in &cparams {
            match p {
                C::Void => {
                    return Err(CompileError::unsupported(
                        "a C function's parameter of type `()`",
                    ));
                }
                C::Scalar(s) => tys.push(self.c_scalar(*s)),
                C::Struct(l) => match c_abi::arg(on, l) {
                    c_abi::Arg::Parts(parts) => {
                        tys.extend(parts.iter().map(|(_, t)| scalar_type(ir, *t)));
                    }
                    c_abi::Arg::Pointer => tys.push(ir.ptr),
                    c_abi::Arg::Stack => {
                        tys.push(ir.ptr);
                        byval.push((
                            tys.len().fit::<u32>(),
                            ir.bytes(u64::from(l.padded())),
                            l.align.max(8),
                        ));
                    }
                },
            }
        }
        let ty = if variadic {
            ir.variadic(result, &tys)
        } else {
            ir.fn_type(result, &tys)
        };
        Ok(CSig {
            ty,
            sret,
            byval,
            params: cparams,
            ret: cret,
        })
    }

    /// Says of function `f`, or of the call `f` if `call`, what `sig` says of its
    /// parameters.
    fn c_attributes(&self, f: Value, sig: &CSig, call: bool) {
        let ir = &self.ir;
        let mut all = Vec::new();
        if let Some(t) = sig.sret {
            all.push((1, ir.type_attribute("sret", t)));
        }
        for (at, t, align) in &sig.byval {
            all.push((*at, ir.type_attribute("byval", *t)));
            all.push((*at, ir.attribute("align", u64::from(*align))));
        }
        for (at, a) in all {
            if call {
                ir.attribute_call(f, at, a);
            } else {
                ir.attribute_fn(f, at, a);
            }
        }
    }

    /// C function `f` (`ffi.extern.1`), declared by its symbol with the platform's C
    /// signature the first time it is named.
    fn foreign_fn(&mut self, f: FnId) -> Result<(Value, CSig), CompileError> {
        if let Some(known) = self.foreigns.get(&f) {
            return Ok(known.clone());
        }
        let sig = &self.items.fns[f];
        let (name, variadic, params, ret) = (
            sig.name.clone(),
            sig.is_variadic(),
            sig.params.iter().map(|p| p.ty.clone()).collect::<Vec<_>>(),
            sig.ret.clone(),
        );
        let cs = self.c_sig(&params, &ret, variadic)?;
        let v = self.ir.function(&name, cs.ty);
        self.c_attributes(v, &cs, false);
        self.foreigns.insert(f, (v, cs.clone()));
        Ok((v, cs))
    }

    /// The address a function pointer to function `f` holds (`type.fnptr.1`): the C
    /// function itself, or a Moddil function's C-ABI wrapper, made the first time it is
    /// named.
    pub(crate) fn fn_pointer(&mut self, f: FnId) -> Result<Value, CompileError> {
        if self.mono.kind(f) == FnKind::Foreign {
            return Ok(self.foreign_fn(f)?.0);
        }
        if let Some(&made) = self.callbacks.get(&f) {
            return Ok(made);
        }
        // One for the whole program, as C may compare what it is given: in a part of the
        // program's code, the wrapper is of the part that has the function.
        let code = self.mono.from_c(f);
        let target = self.declare_body(&code)?;
        let theirs = (self.part.as_ref()).is_some_and(|part| {
            part.names
                .index_of(&code)
                .is_some_and(|i| part.units[i] != part.me)
        });
        let made = if theirs {
            let cs = self.c_sig(&target.params, &target.ret, false)?;
            let name = Shim::Callback(f).symbol(self.items, self.declared.names());
            let made = self.ir.function(&name, cs.ty);
            self.ir.set_hidden(made);
            self.c_attributes(made, &cs, false);
            made
        } else {
            self.c_wrapper(&target, &Shim::Callback(f))?
        };
        self.callbacks.insert(f, made);
        Ok(made)
    }

    /// What Moddil passes for a value passed as `pass`, of type `ty`, read from `slot`.
    fn load_pass(&self, pass: &Pass, ty: &Ty, slot: Value, vals: &mut Vec<Value>) {
        let ir = &self.ir;
        match pass {
            Pass::Nothing => {}
            Pass::Scalar(s) => vals.push(ir.load(self.scalar(ty, *s), slot, 1)),
            Pass::Words(ts) => {
                let mut off = 0;
                for t in ts {
                    vals.push(ir.load(scalar_type(ir, *t), ir.offset(slot, off), 1));
                    off += u64::from(t.bytes());
                }
            }
            Pass::Indirect => vals.push(slot),
        }
    }

    /// The C-ABI function `shim`, which calls Moddil function `target`: C's types (8- and
    /// 16-bit integers as 32; structs as `c_abi` says) in the platform's C convention. It
    /// starts the runtime, calls `target`, and if that traps, does as the shim says
    /// ([`moddil_mir::Mono::shim`]).
    fn c_wrapper(&mut self, target: &Func, shim: &Shim) -> Result<Value, CompileError> {
        let Does::Wrap(_, on_trap) = self.mono.shim(shim) else {
            return Err(CompileError::unsupported(
                "a shim that is no wrapper of C's",
            ));
        };
        let on = self.c_target()?;
        let cs = self.c_sig(&target.params, &target.ret, false)?;
        let name = shim.symbol(self.items, self.declared.names());
        let back = self.ir.current();
        let f = self.c_fn(&name, cs.ty, shim.exported());
        self.c_attributes(f, &cs, false);
        let mut passes = Vec::new();
        for p in &target.params {
            passes.push(self.pass(p)?);
        }
        let ret_pass = self.pass(&target.ret)?;
        let entry = self.ir.block(f);
        self.ir.at(entry);
        let room = |me: &Self, bytes: u32| me.ir.slot(entry, u64::from(bytes), 16);
        let mut next = 0;
        let mut arg = |me: &Self| {
            next += 1;
            me.ir.param(f, next - 1)
        };
        // A struct result given through a hidden pointer: the first parameter.
        let sret = cs.sret.map(|_| arg(self));
        self.register_frames();
        let (begin, begin_ty) = self.rt_fn(RtFn::ExportBegin);
        self.ir.call(begin_ty, begin, &[]);
        let mut vals = Vec::new();
        for ((p, cp), pass) in target.params.iter().zip(&cs.params).zip(&passes) {
            let ir = &self.ir;
            match cp {
                C::Void => {}
                // The struct, assembled in a slot of its own, then passed as Moddil passes
                // it.
                C::Struct(l) => {
                    let slot = room(self, l.padded() + 8);
                    match c_abi::arg(on, l) {
                        c_abi::Arg::Parts(parts) => {
                            for (off, _) in parts {
                                ir.store(arg(self), ir.offset(slot, u64::from(off)), 1);
                            }
                        }
                        c_abi::Arg::Pointer | c_abi::Arg::Stack => {
                            ir.memcpy(slot, arg(self), ir.i64(i64::from(l.size)));
                        }
                    }
                    self.load_pass(pass, p, slot, &mut vals);
                }
                C::Scalar(s) => {
                    let a = arg(self);
                    let want = self.scalar(p, *s);
                    vals.push(if want == ir.ptr {
                        ir.inttoptr(a, want)
                    } else if want == ir.type_of(a) {
                        a
                    } else {
                        ir.trunc(a, want)
                    });
                }
            }
        }
        // Where Moddil gives its result, and room for an error, which C is not given.
        let out = match &cs.ret {
            C::Struct(l) => room(self, l.padded() + 8),
            _ => room(self, 16),
        };
        let err = if target.status {
            room(self, 64)
        } else {
            self.ir.null()
        };
        let entered = self.enter();
        let status = self.caught(f, &entered, target, vals, out, err)?;
        self.leave(&entered);
        let ir = &self.ir;
        let (ok, bad) = (ir.block(f), ir.block(f));
        ir.cond_br(ir.icmp(crate::ffi::int::NE, status, ir.i8(0)), bad, ok);
        ir.at(bad);
        let trapped = match on_trap {
            OnTrap::End => RtFn::CallbackTrapped,
            _ => RtFn::ExportTrapped,
        };
        let (trapped, trapped_ty) = self.rt_fn(trapped);
        let ir = &self.ir;
        match on_trap {
            // `#[export(status)]` (`ffi.export.2`): the caller is told, with 2.
            OnTrap::Status => ir.ret(Some(ir.i32(2))),
            // A function pointer's call has nothing to give (`type.fnptr.1`).
            OnTrap::End => {
                ir.call(trapped_ty, trapped, &[]);
                let (trap, trap_ty) = self.llvm_fn("llvm.trap", &[]);
                self.ir.call(trap_ty, trap, &[]);
                self.ir.unreachable();
            }
            // An export gives its result type's zero, or `on_trap` (`ffi.export.3`), and
            // `moddil_trapped()` says it trapped.
            OnTrap::Give(v) => {
                ir.call(trapped_ty, trapped, &[]);
                match &cs.ret {
                    C::Void => ir.ret(None),
                    C::Struct(l) => match (c_abi::ret(on, l), sret) {
                        (c_abi::Ret::Indirect, Some(at)) => {
                            ir.memset(at, ir.i8(0), ir.i64(i64::from(l.size)));
                            ir.ret(None);
                        }
                        (c_abi::Ret::Parts(parts), _) => {
                            let ts: Vec<Type> =
                                parts.iter().map(|(_, t)| scalar_type(ir, *t)).collect();
                            ir.ret(Some(match ts.len() {
                                1 => ir.zero(ts[0]),
                                _ => ir.zero(ir.tuple(&ts)),
                            }));
                        }
                        _ => return Err(CompileError::internal("the hidden result pointer")),
                    },
                    C::Scalar(s) => {
                        let t = self.c_scalar(*s);
                        ir.ret(Some(match v {
                            // In the result's bits: a `u64` past `i64::MAX` too.
                            Some(v) if !ir.is_float(t) => ir.const_int(t, v.low::<u64>()),
                            _ => ir.zero(t),
                        }));
                    }
                }
            }
        }
        let ir = &self.ir;
        ir.at(ok);
        match &cs.ret {
            C::Void => ir.ret(None),
            C::Struct(l) => match (c_abi::ret(on, l), sret) {
                (c_abi::Ret::Indirect, Some(at)) => {
                    ir.memcpy(at, out, ir.i64(i64::from(l.size)));
                    ir.ret(None);
                }
                (c_abi::Ret::Parts(parts), _) => {
                    let vs: Vec<Value> = (parts.iter())
                        .map(|(off, t)| {
                            ir.load(scalar_type(ir, *t), ir.offset(out, u64::from(*off)), 1)
                        })
                        .collect();
                    ir.ret(Some(match vs.len() {
                        1 => vs[0],
                        _ => {
                            let ts: Vec<Type> = vs.iter().map(|v| ir.type_of(*v)).collect();
                            let mut agg = ir.undef(ir.tuple(&ts));
                            for (k, v) in vs.into_iter().enumerate() {
                                agg = ir.insert(agg, v, k.fit::<u32>());
                            }
                            agg
                        }
                    }));
                }
                _ => return Err(CompileError::internal("the hidden result pointer")),
            },
            C::Scalar(s) => {
                let _ = ret_pass;
                let v = ir.load(self.scalar(&target.ret, *s), out, 1);
                let t = self.c_scalar(*s);
                ir.ret(Some(if ir.type_of(v) == ir.ptr {
                    ir.ptrtoint(v, t)
                } else if ir.type_of(v) == t {
                    v
                } else {
                    ir.resize(v, t, signed(&self.items.plain(&target.ret)))
                }));
            }
        }
        self.ir.at(back);
        Ok(f)
    }
}

impl Lower<'_, '_> {
    /// A call of C function `f` (`ffi.extern.1`) with `args`, its result into `d`. A
    /// `#[blocking]` one's is between the runtime's `CallBegin` and `CallEnd` in a build for
    /// many threads, where the parallel runtime may run it (`ffi.blocking.1`).
    pub(super) fn call_c(
        &mut self,
        f: FnId,
        args: &[Operand],
        d: &PlaceRef<Self>,
    ) -> Result<(), CompileError> {
        let (callee, cs) = self.c.foreign_fn(f)?;
        let sig = &self.c.items.fns[f];
        let blocking = sig.is_blocking() && self.c.threads == Threads::Many;
        let (params, ret): (Vec<Ty>, Ty) = (
            (sig.params.iter().map(|p| self.c.items.plain(&p.ty))).collect(),
            self.c.items.plain(&sig.ret),
        );
        // The arguments after a variadic function's parameters (`ffi.variadic.1`), of the
        // types they have.
        let mut given = Vec::new();
        for (k, a) in args.iter().enumerate() {
            let ty = match params.get(k) {
                Some(t) => t.clone(),
                None => self.number_ty(a)?,
            };
            let v = self.operand(a)?;
            given.push((ty, v));
        }
        if blocking {
            let status = self.rt_call(RtFn::CallBegin, &[]).expect("a status");
            self.passed_on(status);
        }
        let call = self.c_call(callee, &cs, given)?;
        if blocking {
            let status = self.rt_call(RtFn::CallEnd, &[]).expect("a status");
            self.passed_on(status);
        }
        self.c_result(call, &ret, &cs, d)
    }

    /// Calls `callee`, a C function of signature `cs`, with the values `given`, of the
    /// types beside them: the call, and the room its struct result is in. A struct is a
    /// padded copy, which its parts are read from or C is given; an 8- or 16-bit integer is
    /// widened to 32 bits by its sign, as C's callers do; and an argument past the
    /// signature's (a variadic function's) is promoted as C's are: a `float` to a `double`.
    fn c_call(
        &mut self,
        callee: Value,
        cs: &CSig,
        given: Vec<(Ty, Val<Self>)>,
    ) -> Result<(Value, Option<Value>), CompileError> {
        let on = self.c.c_target()?;
        let mut vals = Vec::new();
        let rslot = match &cs.ret {
            C::Struct(l) => {
                let r = self.scratch(l.padded() + 8);
                if cs.sret.is_some() {
                    vals.push(r);
                }
                Some(r)
            }
            _ => None,
        };
        for (k, (ty, v)) in given.into_iter().enumerate() {
            let c = match cs.params.get(k) {
                Some(c) => c.clone(),
                None => self.c.c_type(&ty)?,
            };
            match c {
                C::Void => {
                    return Err(CompileError::unsupported(
                        "an argument of type `()` given to C",
                    ));
                }
                C::Struct(l) => {
                    let at = self.spilled(v, &ty)?;
                    let copy = self.scratch(l.padded() + 8);
                    self.copy(copy, at, l.size);
                    let ir = &self.c.ir;
                    match c_abi::arg(on, &l) {
                        c_abi::Arg::Parts(parts) => {
                            for (off, t) in parts {
                                let at = ir.offset(copy, u64::from(off));
                                vals.push(ir.load(scalar_type(ir, t), at, 1));
                            }
                        }
                        c_abi::Arg::Pointer | c_abi::Arg::Stack => vals.push(copy),
                    }
                }
                C::Scalar(s) => {
                    let v = match v {
                        Val::Scalar(v) => v,
                        Val::Mem(at) => {
                            let t = self.c.scalar(&ty, s);
                            self.c.ir.load(t, at, 1)
                        }
                        Val::Unit => {
                            return Err(CompileError::unsupported("a scalar argument given to C"));
                        }
                    };
                    let ir = &self.c.ir;
                    let want = self.c.c_scalar(s);
                    let have = ir.type_of(v);
                    let v = if have == ir.ptr {
                        ir.ptrtoint(v, want)
                    } else if have == want {
                        v
                    } else {
                        ir.resize(v, want, signed(&ty))
                    };
                    vals.push(if k >= cs.params.len() && s == Scalar::F32 {
                        ir.fpext(v, ir.f64)
                    } else {
                        v
                    });
                }
            }
        }
        // (C may call back into Moddil code: its wrapper keeps the block as it finds it.)
        let call = self.c.ir.call(cs.ty, callee, &vals);
        self.c.c_attributes(call, cs, true);
        Ok((call, rslot))
    }

    /// The result of the C call `call` giving a `ret`, into `d`: a struct from its parts or
    /// from the room C wrote it in, a small integer narrowed again.
    fn c_result(
        &mut self,
        (call, rslot): (Value, Option<Value>),
        ret: &Ty,
        cs: &CSig,
        d: &PlaceRef<Self>,
    ) -> Result<(), CompileError> {
        match (&cs.ret, rslot) {
            (C::Struct(l), Some(r)) => {
                let on = self.c.c_target()?;
                let ir = &self.c.ir;
                if let c_abi::Ret::Parts(parts) = c_abi::ret(on, l) {
                    for (k, (off, _)) in parts.iter().enumerate() {
                        let v = if parts.len() == 1 {
                            call
                        } else {
                            ir.extract(call, k.fit::<u32>())
                        };
                        ir.store(v, ir.offset(r, u64::from(*off)), 1);
                    }
                }
                let at = self.addr_of(d)?;
                self.copy(at, r, l.size);
                Ok(())
            }
            (C::Scalar(s), _) => {
                let ir = &self.c.ir;
                let want = self.c.scalar(ret, *s);
                let r = if want == ir.ptr {
                    ir.inttoptr(call, want)
                } else if want == ir.type_of(call) {
                    call
                } else {
                    ir.trunc(call, want)
                };
                self.write(d, Val::Scalar(r))
            }
            _ => Ok(()),
        }
    }

    /// A call of a C function pointer (`type.fnptr.1`), `args` its value and its
    /// arguments' tuple, into `d`: C's signature for `params` and `ret`.
    pub(super) fn call_c_pointer(
        &mut self,
        params: &[Ty],
        ret: &Ty,
        args: &[Operand],
        d: &PlaceRef<Self>,
    ) -> Result<(), CompileError> {
        let params: &[Ty] = &(params.iter().map(|p| self.c.items.plain(p))).collect::<Vec<_>>();
        let ret = &self.c.items.plain(ret);
        let f = self.value(&args[0])?;
        let f = self.as_ptr(f);
        // The arguments: the tuple's fields, or the one there is.
        let mut given: Vec<(Ty, Val<Self>)> = Vec::new();
        if let [only] = params {
            given.push((only.clone(), self.operand(&args[1])?));
        } else if !params.is_empty() {
            let tuple = Ty::tuple(params.to_vec());
            let l = self.layout(&tuple)?;
            let (Val::Mem(at), Shape::Fields(fs)) = (self.operand(&args[1])?, &l.shape) else {
                return Err(CompileError::unsupported("the arguments of a `fn` value"));
            };
            for (off, t) in fs.clone() {
                let at = self.c.ir.offset(at, u64::from(off));
                given.push((t, Val::Mem(at)));
            }
        }
        let cs = self.c.c_sig(params, ret, false)?;
        let call = self.c_call(f, &cs, given)?;
        self.c_result(call, ret, &cs, d)
    }
}
