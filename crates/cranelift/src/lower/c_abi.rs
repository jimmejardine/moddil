//! The C side of `ffi`: C's types and signatures, the C functions imported, and the C-ABI
//! wrappers C calls a Moddil function through (a callback, an `#[export]`).

use moddil_cast::{Fit, Low};
use moddil_mir::CompileError;
use moddil_sema::{FnId, Ty};
use std::sync::Arc;

use cranelift_codegen::ir::{self, InstBuilder, Signature, types};
use cranelift_module::{FuncId, Linkage};
use moddil_ffi::CType;
use moddil_layout::c_abi::{self, CLayout, Part};
use moddil_lower::signed;
use moddil_mir::{Does, OnTrap, Shim};
use moddil_rt::RtFn;

use super::Compiler;
use super::abi::{Pass, clif_type, copy_bytes, entry_block, load_pass, scratch, store_pass, zero};
use super::unwind::call_caught;
use crate::backend::{Returns, Target};
use crate::lower::clif;
use moddil_layout::Shape;

impl<M: Target> Compiler<'_, M> {
    /// `ty` as C takes or gives it (`ffi.types.1`, `ffi.types.2`).
    pub(super) fn c_type(&mut self, ty: &Ty) -> Result<CType, CompileError> {
        // A refined value crosses as its base's.
        let ty = &self.items.plain(ty);
        if matches!(ty, Ty::Adt(..)) {
            return Ok(CType::Struct(Arc::new(self.c_layout(ty)?)));
        }
        Ok(
            match moddil_layout::scalar_of(ty, self.layouts.word())?.map(clif) {
                None => CType::Void,
                Some(t) if t == types::I8 => CType::I8,
                Some(t) if t == types::I16 => CType::I16,
                Some(t) if t == types::I32 => CType::I32,
                Some(t) if t == types::F32 => CType::F32,
                Some(t) if t == types::F64 => CType::F64,
                Some(_) => CType::I64,
            },
        )
    }

    /// The C layout of `#[repr(C)]` struct type `ty`: its scalars by offset, nested structs
    /// flattened.
    fn c_layout(&mut self, ty: &Ty) -> Result<CLayout, CompileError> {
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
        Ok(flat)
    }

    /// The C signature of a function taking `params` and giving `ret`.
    pub(super) fn c_sig(&mut self, params: &[Ty], ret: &Ty) -> Result<Signature, CompileError> {
        let cparams = params
            .iter()
            .map(|p| self.c_type(p))
            .collect::<Result<Vec<_>, _>>()?;
        if cparams.contains(&CType::Void) {
            return Err(CompileError::unsupported(
                "a C function's parameter of type `()`",
            ));
        }
        let cret = self.c_type(ret)?;
        let cc = self.module.isa().default_call_conv();
        let on = self.c_target()?;
        Ok(moddil_ffi::c_signature(cc, on, &cparams, &cret))
    }

    /// How the target's C passes structs.
    pub(super) fn c_target(&self) -> Result<c_abi::Convention, CompileError> {
        self.spec
            .c_abi()
            .ok_or_else(|| CompileError::unsupported(format!("C code on {}", self.spec.name())))
    }

    /// How the target's C passes a variadic function's further arguments.
    pub(super) fn c_varargs(&self) -> Result<c_abi::VarArgs, CompileError> {
        self.spec
            .c_varargs()
            .ok_or_else(|| CompileError::unsupported(format!("C code on {}", self.spec.name())))
    }

    /// The thunk a call of variadic C function `f`, imported as `id`, goes through where the
    /// call must set `al` (System V x86-64, `moddil_ffi::variadic`): made the first time.
    pub(super) fn variadic_thunk(&mut self, f: FnId, id: FuncId) -> Result<FuncId, CompileError> {
        if let Some(&thunk) = self.va_thunks.get(&f) {
            return Ok(thunk);
        }
        let name = format!("moddil_va_{}", self.items.fns[f].name);
        let sig = Signature::new(self.module.isa().default_call_conv());
        let thunk = self
            .module
            .declare_function(&name, Linkage::Local, &sig)
            .map_err(|e| CompileError::internal(format!("Cranelift: {e:?}")))?;
        let reloc = cranelift_module::ModuleReloc {
            offset: moddil_ffi::variadic::SYSV_THUNK_GOT,
            kind: cranelift_codegen::binemit::Reloc::X86GOTPCRel4,
            name: cranelift_module::ModuleRelocTarget::user(0, id.as_u32()),
            addend: -4,
        };
        self.module
            .define_function_bytes(thunk, 16, &moddil_ffi::variadic::SYSV_THUNK, &[reloc])
            .map_err(|e| CompileError::internal(format!("Cranelift: {e:?}")))?;
        self.va_thunks.insert(f, thunk);
        Ok(thunk)
    }

    /// C function `f` (`ffi.extern.1`), imported by its symbol with the platform's C signature
    /// (8- and 16-bit integers as 32, structs as [`moddil_ffi::abi`] says), the first time it is
    /// called.
    pub(super) fn foreign_fn(&mut self, f: FnId) -> Result<FuncId, CompileError> {
        if let Some(id) = self.made.foreign(f) {
            return Ok(id);
        }
        let sig = &self.items.fns[f];
        let (name, params, ret) = (
            sig.name.clone(),
            sig.params.iter().map(|p| p.ty.clone()).collect::<Vec<_>>(),
            sig.ret.clone(),
        );
        let s = self.c_sig(&params, &ret)?;
        let id = self
            .module
            .declare_function(&name, Linkage::Import, &s)
            .map_err(|e| CompileError::internal(format!("Cranelift: {e:?}")))?;
        self.made.add_foreign(f, id);
        Ok(id)
    }

    /// The C-ABI wrapper of Moddil function `f`, through which C calls it when it is given C as
    /// a function pointer (`type.fnptr.1`): made the first time it is.
    pub(super) fn callback_fn(&mut self, f: FnId) -> Result<FuncId, CompileError> {
        if let Some(id) = self.made.shim(&Shim::Callback(f)) {
            return Ok(id);
        }
        // One for the whole program, as C may compare what it is given: in a part of the
        // program's code, the wrapper is of the part that has the function.
        let code = self.mono.from_c(f);
        let (target, params, ret) = self.declare_body(&code)?;
        let id = if self.part.as_ref().is_some_and(|part| !part.has(&code)) {
            let name = Shim::Callback(f).symbol(self.items, self.declared.names());
            let sig = self.c_sig(&params, &ret)?;
            self.module
                .declare_function(&name, Linkage::Import, &sig)
                .map_err(|e| CompileError::internal(format!("{name}: {e}")))?
        } else {
            self.c_wrapper(target, &params, &ret, &Shim::Callback(f))?
        };
        self.made.add_shim(Shim::Callback(f), id);
        Ok(id)
    }

    /// `#[export]` function `f`'s wrapper (`ffi.export.1`): under its own name, with C's types
    /// in the platform's C convention ([`Compiler::c_wrapper`]).
    pub(super) fn export_wrapper(
        &mut self,
        f: FnId,
        target: FuncId,
        params: &[Ty],
        ret: &Ty,
    ) -> Result<FuncId, CompileError> {
        self.c_wrapper(target, params, ret, &Shim::Export(f))
    }

    /// The C-ABI function `shim`, which calls Moddil function `target` (taking `params`,
    /// giving `ret`): C's types (8- and 16-bit integers as 32, as C passes them; structs as
    /// [`moddil_ffi::abi`] says) in the platform's C convention. It starts the runtime, calls
    /// `target`, and if that traps, does as the shim says ([`moddil_mir::Mono::shim`]).
    fn c_wrapper(
        &mut self,
        target: FuncId,
        params: &[Ty],
        ret: &Ty,
        shim: &Shim,
    ) -> Result<FuncId, CompileError> {
        let Does::Wrap(_, on_trap) = self.mono.shim(shim) else {
            return Err(CompileError::unsupported(
                "a shim that is no wrapper of C's",
            ));
        };
        let params: &[Ty] = &(params.iter().map(|p| self.items.plain(p))).collect::<Vec<_>>();
        let ret = &self.items.plain(ret);
        let name = &shim.symbol(self.items, self.declared.names());
        let shared = self.part.is_some() && matches!(shim, Shim::Callback(_));
        let linkage = if shim.exported() || shared {
            Linkage::Export
        } else {
            Linkage::Local
        };
        let wide = |t: ir::Type| {
            if t == types::I8 || t == types::I16 {
                types::I32
            } else {
                t
            }
        };
        let on = self.c_target()?;
        let sig = self.c_sig(params, ret)?;
        let id = self
            .module
            .declare_function(name, linkage, &sig)
            .map_err(|e| CompileError::internal(format!("Cranelift: {e:?}")))?;
        let begin = self.rt.func(RtFn::ExportBegin);
        // Where code finds the handlers of exceptions through a table, the table, which a
        // library's first call registers.
        let table = self.unwinding.as_ref().map(|u| u.table());
        let register = self.rt.func(RtFn::RegisterTable);
        let trapped = self.rt.func(match on_trap {
            OnTrap::End => RtFn::CallbackTrapped,
            _ => RtFn::ExportTrapped,
        });
        let ptr = self.module.target_config().pointer_type();
        // How each struct crosses, worked out before the builder borrows the context.
        let mut cparams = Vec::new();
        let mut passes = Vec::new();
        for p in params {
            cparams.push(self.c_type(p)?);
            passes.push(self.pass(p)?);
        }
        let cret = self.c_type(ret)?;
        let ret_pass = self.pass(ret)?;
        self.define_fn(id, sig, Returns::Value, |this, b| {
            let mut args = entry_block(b);
            let flags = ir::MemFlagsData::trusted();
            // A struct result given through a hidden pointer: the first parameter.
            let sret = match &cret {
                CType::Struct(l) if c_abi::ret(on, l) == c_abi::Ret::Indirect => {
                    Some(args.remove(0))
                }
                _ => None,
            };
            if let Some(t) = table {
                let gv = this.module.declare_data_in_func(t, b.func);
                let at = b.ins().symbol_value(ptr, gv);
                let register = this.module.declare_func_in_func(register, b.func);
                b.ins().call(register, &[at]);
            }
            let begin = this.module.declare_func_in_func(begin, b.func);
            b.ins().call(begin, &[]);
            let mut vals = Vec::new();
            let mut args = args.into_iter();
            for ((p, cp), pass) in params.iter().zip(&cparams).zip(&passes) {
                if let CType::Struct(l) = cp {
                    // The struct, assembled in a slot of its own, then passed as Moddil passes it.
                    let slot = scratch(b, l.padded() + 8, ptr);
                    match c_abi::arg(on, l) {
                        c_abi::Arg::Parts(parts) => {
                            for (off, _) in parts {
                                let v = args.next().ok_or("a struct's part")?;
                                b.ins().store(flags, v, slot, off.fit::<i32>());
                            }
                        }
                        c_abi::Arg::Pointer | c_abi::Arg::Stack => {
                            let at = args.next().ok_or("a struct's address")?;
                            copy_bytes(b, slot, at, l.size);
                        }
                    }
                    vals.extend(load_pass(b, pass, slot));
                    continue;
                }
                let a = args.next().ok_or("a parameter")?;
                let t = clif_type(p, ptr)?.expect("a C scalar");
                vals.push(if wide(t) == t {
                    a
                } else {
                    b.ins().ireduce(t, a)
                });
            }
            // Where Moddil gives a struct result.
            let rslot = match &cret {
                CType::Struct(l) => Some(scratch(b, l.padded() + 8, ptr)),
                _ => None,
            };
            if let (Some(r), Pass::Indirect) = (rslot, &ret_pass) {
                vals.push(r);
            }
            // Room for an error, which an export cannot give.
            let fails = this.returns_status(target);
            if fails {
                vals.push(scratch(b, 64, ptr));
            }
            let target = this.module.declare_func_in_func(target, b.func);
            let entered = this.enter(b);
            let results = call_caught(b, target, &vals, ptr, fails);
            entered.leave(b);
            let ok = b.create_block();
            let bad = b.create_block();
            b.ins().brif(results[0], bad, &[], ok, &[]);
            b.switch_to_block(bad);
            let trapped = this.module.declare_func_in_func(trapped, b.func);
            match on_trap {
                // `#[export(status)]` (`ffi.export.2`): the caller is told, with 2.
                OnTrap::Status => {
                    let two = b.ins().iconst(types::I32, 2);
                    b.ins().return_(&[two]);
                }
                // A function pointer's call has nothing to give (`type.fnptr.1`).
                OnTrap::End => {
                    b.ins().call(trapped, &[]);
                    b.ins().trap(ir::TrapCode::unwrap_user(1));
                }
                // An export gives its result type's zero, or `on_trap` (`ffi.export.3`), and
                // `moddil_trapped()` says it trapped.
                OnTrap::Give(v) => {
                    b.ins().call(trapped, &[]);
                    match &cret {
                        CType::Struct(l) => match c_abi::ret(on, l) {
                            c_abi::Ret::Parts(parts) => {
                                let out: Vec<ir::Value> =
                                    parts.iter().map(|(_, t)| zero(b, clif(*t))).collect();
                                b.ins().return_(&out);
                            }
                            c_abi::Ret::Indirect => {
                                let at = sret.ok_or("the hidden result pointer")?;
                                let z = b.ins().iconst(types::I8, 0);
                                for off in 0..l.size {
                                    b.ins().store(flags, z, at, off.fit::<i32>());
                                }
                                b.ins().return_(&[]);
                            }
                        },
                        _ => match clif_type(ret, ptr)? {
                            Some(t) => {
                                let t = wide(t);
                                let r = match v {
                                    // In the result's bits: a `u64` past `i64::MAX` too.
                                    Some(v) => b.ins().iconst(t, v.low::<i64>()),
                                    None => zero(b, t),
                                };
                                b.ins().return_(&[r]);
                            }
                            None => {
                                b.ins().return_(&[]);
                            }
                        },
                    }
                }
            }
            b.switch_to_block(ok);
            if let (CType::Struct(l), Some(r)) = (&cret, rslot) {
                store_pass(b, &ret_pass, &results[1..], r);
                match c_abi::ret(on, l) {
                    c_abi::Ret::Parts(parts) => {
                        let out: Vec<ir::Value> = parts
                            .iter()
                            .map(|(off, t)| b.ins().load(clif(*t), flags, r, (*off).fit::<i32>()))
                            .collect();
                        b.ins().return_(&out);
                    }
                    c_abi::Ret::Indirect => {
                        let at = sret.ok_or("the hidden result pointer")?;
                        copy_bytes(b, at, r, l.size);
                        b.ins().return_(&[]);
                    }
                }
            } else {
                match clif_type(ret, ptr)? {
                    Some(t) if wide(t) != t => {
                        let v = if signed(ret) {
                            b.ins().sextend(wide(t), results[1])
                        } else {
                            b.ins().uextend(wide(t), results[1])
                        };
                        b.ins().return_(&[v]);
                    }
                    Some(_) => {
                        b.ins().return_(&[results[1]]);
                    }
                    None => {
                        b.ins().return_(&[]);
                    }
                }
            }
            Ok(id)
        })
    }
}
