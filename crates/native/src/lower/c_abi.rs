//! The C side of `ffi`: C's types and signatures, the C functions imported, and the C-ABI
//! wrappers C calls a Moddil function through (a callback, an `#[export]`).

use std::sync::Arc;

use cranelift_codegen::ir::{self, InstBuilder, Signature, types};
use cranelift_module::{FuncId, Linkage, Module};
use moddil_ffi::CType;
use moddil_ffi::abi::{CLayout, Part, Scalar as CScalar};
use moddil_sema::Ty;

use super::Compiler;
use super::abi::{Pass, clif_type, copy_bytes, load_pass, scratch, signed, store_pass, zero};
use crate::layout::Shape;

/// What a C-ABI wrapper does when the Moddil function it calls traps.
#[derive(Clone, Copy)]
enum OnTrap {
    /// Ends the process: a function pointer's call (`type.fnptr.1`).
    End,
    /// Gives 2: `#[export(status)]` (`ffi.export.2`).
    Status,
    /// Gives the result type's zero, or the value (`#[export(on_trap = v)]`), and records the
    /// trap for `moddil_trapped()` (`ffi.export.3`).
    Give(Option<i128>),
}

impl<M: Module> Compiler<'_, M> {
    /// `ty` as C takes or gives it (`ffi.types.1`, `ffi.types.2`).
    pub(super) fn c_type(&mut self, ty: &Ty) -> Result<CType, String> {
        if matches!(ty, Ty::Adt(..)) {
            return Ok(CType::Struct(Arc::new(self.c_layout(ty)?)));
        }
        Ok(match clif_type(ty, self.layouts.word())? {
            None => CType::Void,
            Some(t) if t == types::I8 => CType::I8,
            Some(t) if t == types::I16 => CType::I16,
            Some(t) if t == types::I32 => CType::I32,
            Some(t) if t == types::F32 => CType::F32,
            Some(t) if t == types::F64 => CType::F64,
            Some(_) => CType::I64,
        })
    }

    /// The C layout of `#[repr(C)]` struct type `ty`: its scalars by offset, nested structs
    /// flattened.
    fn c_layout(&mut self, ty: &Ty) -> Result<CLayout, String> {
        let l = self.layouts.of(ty)?;
        CLayout::flatten(l.size, l.align, ty, |t| {
            Ok(match &self.layouts.of(t)?.shape {
                Shape::Fields(fs) => Part::Fields(fs.clone()),
                Shape::Scalar(c) if *c == types::F32 => Part::Scalar(CScalar::F32),
                Shape::Scalar(c) if *c == types::F64 => Part::Scalar(CScalar::F64),
                Shape::Scalar(c) => Part::Scalar(CScalar::Int(c.bytes() as u8)),
                _ => return Err(format!("a `{ty}` in a struct given to C by value")),
            })
        })
    }

    /// The C signature of a function taking `params` and giving `ret`.
    pub(super) fn c_sig(&mut self, params: &[Ty], ret: &Ty) -> Result<Signature, String> {
        let cparams = params
            .iter()
            .map(|p| self.c_type(p))
            .collect::<Result<Vec<_>, _>>()?;
        if cparams.contains(&CType::Void) {
            return Err("a C function's parameter of type `()`".to_string());
        }
        let cret = self.c_type(ret)?;
        let cc = self.module.isa().default_call_conv();
        Ok(moddil_ffi::c_signature(cc, &cparams, &cret))
    }

    /// C function `f` (`ffi.extern.1`), imported by its symbol with the platform's C signature
    /// (8- and 16-bit integers as 32, structs as [`moddil_ffi::abi`] says), the first time it is
    /// called.
    pub(super) fn foreign_fn(&mut self, f: u32) -> Result<FuncId, String> {
        if let Some(&id) = self.foreigns.get(&f) {
            return Ok(id);
        }
        let sig = &self.items.fns[f as usize];
        let (name, params, ret) = (
            sig.name.clone(),
            sig.params.iter().map(|p| p.ty.clone()).collect::<Vec<_>>(),
            sig.ret.clone(),
        );
        let s = self.c_sig(&params, &ret)?;
        let id = self
            .module
            .declare_function(&name, Linkage::Import, &s)
            .map_err(|e| format!("Cranelift: {e:?}"))?;
        self.foreigns.insert(f, id);
        Ok(id)
    }

    /// The C-ABI wrapper of Moddil function `f`, through which C calls it when it is given C as
    /// a function pointer (`type.fnptr.1`): made the first time it is.
    pub(super) fn callback_fn(&mut self, f: u32) -> Result<FuncId, String> {
        if let Some(&id) = self.callbacks.get(&f) {
            return Ok(id);
        }
        let (target, params, ret) = self.declare_fn(f, &[])?;
        let name = format!("moddil_callback_{f}");
        let id = self.c_wrapper(target, &params, &ret, &name, Linkage::Local, OnTrap::End)?;
        self.callbacks.insert(f, id);
        Ok(id)
    }

    /// `#[export]` function `f`'s wrapper (`ffi.export.1`): under its own name, with C's types
    /// in the platform's C convention ([`Compiler::c_wrapper`]).
    pub(super) fn export_wrapper(
        &mut self,
        f: u32,
        target: FuncId,
        params: &[Ty],
        ret: &Ty,
    ) -> Result<FuncId, String> {
        let sig = &self.items.fns[f as usize];
        let name = sig.name.clone();
        let on_trap = if sig.export_status {
            OnTrap::Status
        } else {
            OnTrap::Give(sig.export_on_trap)
        };
        self.c_wrapper(target, params, ret, &name, Linkage::Export, on_trap)
    }

    /// A C-ABI function `name` that calls Moddil function `target` (taking `params`, giving
    /// `ret`): C's types (8- and 16-bit integers as 32, as C passes them; structs as
    /// [`moddil_ffi::abi`] says) in the platform's C convention. It starts the runtime, calls
    /// `target`, and if that traps, does as `on_trap` says.
    fn c_wrapper(
        &mut self,
        target: FuncId,
        params: &[Ty],
        ret: &Ty,
        name: &str,
        linkage: Linkage,
        on_trap: OnTrap,
    ) -> Result<FuncId, String> {
        let wide = |t: ir::Type| {
            if t == types::I8 || t == types::I16 {
                types::I32
            } else {
                t
            }
        };
        let on = moddil_ffi::abi::target();
        let sig = self.c_sig(params, ret)?;
        let id = self
            .module
            .declare_function(name, linkage, &sig)
            .map_err(|e| format!("Cranelift: {e:?}"))?;
        let import = |m: &mut M, n: &str| -> Result<FuncId, String> {
            let s = m.make_signature();
            m.declare_function(n, Linkage::Import, &s)
                .map_err(|e| e.to_string())
        };
        let begin = import(&mut self.module, "moddil_rt_export_begin")?;
        let trapped = import(
            &mut self.module,
            match on_trap {
                OnTrap::End => "moddil_rt_callback_trapped",
                _ => "moddil_rt_export_trapped",
            },
        )?;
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
        self.define_fn(id, sig, |this, b| {
            let block = b.create_block();
            b.append_block_params_for_function_params(block);
            b.switch_to_block(block);
            let mut args = b.block_params(block).to_vec();
            let flags = ir::MemFlagsData::trusted();
            // A struct result given through a hidden pointer: the first parameter.
            let sret = match &cret {
                CType::Struct(l)
                    if moddil_ffi::abi::ret(on, l) == moddil_ffi::abi::Ret::Indirect =>
                {
                    Some(args.remove(0))
                }
                _ => None,
            };
            let begin = this.module.declare_func_in_func(begin, b.func);
            b.ins().call(begin, &[]);
            let mut vals = Vec::new();
            let mut args = args.into_iter();
            for ((p, cp), pass) in params.iter().zip(&cparams).zip(&passes) {
                if let CType::Struct(l) = cp {
                    // The struct, assembled in a slot of its own, then passed as Moddil passes it.
                    let slot = scratch(b, l.padded() + 8, ptr);
                    match moddil_ffi::abi::arg(on, l) {
                        moddil_ffi::abi::Arg::Parts(parts) => {
                            for (off, _) in parts {
                                let v = args.next().ok_or("a struct's part")?;
                                b.ins().store(flags, v, slot, off as i32);
                            }
                        }
                        moddil_ffi::abi::Arg::Pointer | moddil_ffi::abi::Arg::Stack => {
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
            let slot = b.create_sized_stack_slot(ir::StackSlotData::new(
                ir::StackSlotKind::ExplicitSlot,
                64,
                3,
            ));
            let err = b.ins().stack_addr(ptr, slot, 0);
            vals.push(err);
            let target = this.module.declare_func_in_func(target, b.func);
            let call = b.ins().call(target, &vals);
            let results = b.inst_results(call).to_vec();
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
                        CType::Struct(l) => match moddil_ffi::abi::ret(on, l) {
                            moddil_ffi::abi::Ret::Parts(parts) => {
                                let out: Vec<ir::Value> =
                                    parts.iter().map(|(_, t)| zero(b, *t)).collect();
                                b.ins().return_(&out);
                            }
                            moddil_ffi::abi::Ret::Indirect => {
                                let at = sret.ok_or("the hidden result pointer")?;
                                let z = b.ins().iconst(types::I8, 0);
                                for off in 0..l.size {
                                    b.ins().store(flags, z, at, off as i32);
                                }
                                b.ins().return_(&[]);
                            }
                        },
                        _ => match clif_type(ret, ptr)? {
                            Some(t) => {
                                let t = wide(t);
                                let r = match v {
                                    // In the result's bits: a `u64` past `i64::MAX` too.
                                    Some(v) => b.ins().iconst(t, v as i64),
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
                match moddil_ffi::abi::ret(on, l) {
                    moddil_ffi::abi::Ret::Parts(parts) => {
                        let out: Vec<ir::Value> = parts
                            .iter()
                            .map(|(off, t)| b.ins().load(*t, flags, r, *off as i32))
                            .collect();
                        b.ins().return_(&out);
                    }
                    moddil_ffi::abi::Ret::Indirect => {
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
