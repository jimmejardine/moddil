//! The `core` mod's `atomic`, `ptr`, `gpu` and `os` modules.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{self, InstBuilder, types};
use cranelift_module::Module;
use moddil_mir::{Operand, TrapClass};
use moddil_sema::{Src, Ty};

use super::call::Run;
use super::{Lower, PlaceRef, Val};
use crate::layout::Shape;
use crate::lower::abi::clif_type;

impl<M: Module> Lower<'_, '_, '_, M> {
    /// A call of the `core` mod's `atomic` module's `load`, `store`, `swap` or `cas`, as one
    /// atomic instruction (`core.atomic.1`), into `d`: whether it is one, for a value of a number
    /// type (not a float), `bool`, `char` or a pointer. Cranelift's atomics are all sequentially
    /// consistent, as strong as any ordering asks. Other calls run the module's code.
    pub(super) fn atomic(
        &mut self,
        f: u32,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef,
    ) -> Result<bool, String> {
        let sig = &self.c.items.fns[f as usize];
        if sig.src != Src::Prelude || self.c.items.modules[sig.module as usize].path != ["atomic"] {
            return Ok(false);
        }
        let name = sig.name.as_str();
        if !matches!(name, "load" | "store" | "swap" | "cas") {
            return Ok(false);
        }
        let word = self.ptr();
        let t = match targs.first().map(|t| clif_type(t, word)) {
            Some(Ok(Some(t))) if t.is_int() && t.bits() <= 64 => t,
            _ => return Ok(false),
        };
        let flags = ir::MemFlagsData::trusted();
        let p = self.value(&args[0])?;
        let v = match name {
            "load" => self.b.ins().atomic_load(t, flags, p),
            "store" => {
                let v = self.value(&args[1])?;
                self.b.ins().atomic_store(flags, v, p);
                return Ok(true);
            }
            "swap" => {
                let v = self.value(&args[1])?;
                self.b
                    .ins()
                    .atomic_rmw(t, flags, ir::AtomicRmwOp::Xchg, p, v)
            }
            _ => {
                let current = self.value(&args[1])?;
                let new = self.value(&args[2])?;
                self.b.ins().atomic_cas(flags, p, current, new)
            }
        };
        self.write(d, Val::Scalar(v))?;
        Ok(true)
    }

    /// A call of the `core` mod's `ptr` module, `name`, into `d` (`core.ptr.2`): null pointers,
    /// a pointer's distance on in values of its type, and casts, which keep the address.
    pub(super) fn ptr_op(
        &mut self,
        name: &str,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef,
    ) -> Result<(), String> {
        // A pointer's address: a wide one's first word.
        let addr = |lw: &mut Self, o: &Operand| -> Result<ir::Value, String> {
            Ok(match lw.operand(o)? {
                Val::Scalar(p) => p,
                Val::Mem(w) => lw.load_word(w, 0),
                Val::Unit => return Err("a pointer without bytes".to_string()),
            })
        };
        let v = match name {
            "null" | "null_mut" => {
                let ptr = self.ptr();
                self.b.ins().iconst(ptr, 0)
            }
            // The value dropped where it is: a `dyn` one by its vtable's drop (`core.ptr.1`).
            "drop_in_place" => {
                let t = targs
                    .first()
                    .cloned()
                    .ok_or("`drop_in_place` without its type")?;
                if let Ty::Dyn(..) = t {
                    let Val::Mem(w) = self.operand(&args[0])? else {
                        return Err("a `dyn` pointer not in memory".to_string());
                    };
                    let wb = self.wb();
                    let p = self.load_word(w, 0);
                    let vt = self.load_word(w, wb);
                    let glue = self.load_word(vt, wb);
                    let params = vec![Ty::reference(true, Ty::Unit)];
                    let span = self.span;
                    self.emit_call(Run::Indirect(glue, params, Ty::Unit), vec![p], None, span)?;
                } else {
                    let p = self.value(&args[0])?;
                    self.drop_value(p, &t)?;
                }
                return Ok(());
            }
            // The value at the pointer, moved out (`core.ptr.1`).
            "read" => {
                let t = targs.first().cloned().ok_or("`read` without its type")?;
                let p = self.value(&args[0])?;
                let v = self.take_at(p, &t)?;
                return self.write(d, v);
            }
            "is_null" => {
                let p = self.value(&args[0])?;
                self.b.ins().icmp_imm_s(IntCC::Equal, p, 0)
            }
            "add" | "add_mut" => {
                let t = targs.first().ok_or("`ptr::add` without its type")?;
                let size = i64::from(self.layout(t)?.size);
                let p = self.value(&args[0])?;
                let n = self.value(&args[1])?;
                let by = self.b.ins().imul_imm_s(n, size);
                let by = self.word_of(by);
                self.b.ins().iadd(p, by)
            }
            "addr_eq" => {
                let a = addr(self, &args[0])?;
                let b = addr(self, &args[1])?;
                self.b.ins().icmp(IntCC::Equal, a, b)
            }
            "cast" | "cast_mut_to" => self.value(&args[0])?,
            _ => return Err(format!("the built-in function `ptr::{name}`")),
        };
        self.write(d, Val::Scalar(v))
    }

    /// A call of the `core` mod's `gpu` module, `name`, into `d` (`gpu.1`): a kernel's WGSL
    /// (made here, kept as text), a value's bytes, and the runtime's dispatch and frame.
    pub(super) fn gpu(
        &mut self,
        name: &str,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef,
    ) -> Result<(), String> {
        match name {
            "source" => {
                let (db, program) = (self.c.db, self.c.program);
                let k = moddil_gpu::kernel_of(db, program, &targs[0])
                    .ok_or("`gpu::source` of other than a `#[kernel]` named as a value")?;
                let layouts = &mut self.c.layouts;
                let mut offsets = |t: &Ty| match &layouts.of(t).ok()?.shape {
                    Shape::Fields(fs) => Some(fs.iter().map(|(o, _)| u64::from(*o)).collect()),
                    // An array's elements, one stride apart.
                    Shape::Array { stride, len, .. } => Some(
                        (0..u64::from(*len))
                            .map(|i| i * u64::from(*stride))
                            .collect(),
                    ),
                    _ => None,
                };
                let text = moddil_gpu::wgsl(db, program, k, &mut offsets)?;
                let data = self.c.text_data(&text)?;
                let gv = self.c.module.declare_data_in_func(data, self.b.func);
                let ptr = self.ptr();
                let p = self.b.ins().symbol_value(ptr, gv);
                let n = self.b.ins().iconst(types::I64, text.len() as i64);
                let w = self.wide(p, n);
                self.write(d, Val::Mem(w))
            }
            "bytes" => {
                let size = self.layout(&targs[0])?.size;
                let p = self.value(&args[0])?;
                let n = self.b.ins().iconst(types::I64, i64::from(size));
                let w = self.wide(p, n);
                self.write(d, Val::Mem(w))
            }
            "dispatch" => {
                let (sp, sn) = self.text(&args[0])?;
                let (pp, pn) = self.text(&args[1])?;
                let width = self.value(&args[2])?;
                let height = self.value(&args[3])?;
                let tile_width = self.value(&args[4])?;
                let tile_height = self.value(&args[5])?;
                let (op, on) = self.text(&args[6])?;
                let mode = self.value(&args[7])?;
                let r = self
                    .task_call(
                        "gpu_dispatch",
                        &[
                            sp,
                            sn,
                            pp,
                            pn,
                            width,
                            height,
                            tile_width,
                            tile_height,
                            op,
                            on,
                            mode,
                        ],
                    )
                    .expect("a code");
                self.write(d, Val::Scalar(r))
            }
            // A kernel's trap, reported by the GPU as its site (`gpu.trap.1`): trapped here, at
            // the check's own source.
            "trap" => {
                let (db, program) = (self.c.db, self.c.program);
                let k = moddil_gpu::kernel_of(db, program, &targs[0])
                    .ok_or("`gpu::trap` of other than a `#[kernel]` named as a value")?;
                let layouts = &mut self.c.layouts;
                let mut offsets = |t: &Ty| match &layouts.of(t).ok()?.shape {
                    Shape::Fields(fs) => Some(fs.iter().map(|(o, _)| u64::from(*o)).collect()),
                    Shape::Array { stride, len, .. } => Some(
                        (0..u64::from(*len))
                            .map(|i| i * u64::from(*stride))
                            .collect(),
                    ),
                    _ => None,
                };
                let (_, sites) = moddil_gpu::wgsl_sites(db, program, k, &mut offsets)?;
                let site = self.value(&args[1])?;
                let here = (self.file, self.span);
                for (i, (class, src, range)) in sites.iter().enumerate() {
                    let hit = self.b.create_block();
                    let next = self.b.create_block();
                    let is = self.b.ins().icmp_imm_s(IntCC::Equal, site, i as i64);
                    self.b.ins().brif(is, hit, &[], next, &[]);
                    self.b.switch_to_block(hit);
                    let (file, range) = match src {
                        Src::File(f) => (*f, *range),
                        _ => here,
                    };
                    self.trap_in(*class, file, range)?;
                    self.b.switch_to_block(next);
                }
                self.trap(TrapClass::Unreachable, here.1)?;
                // It does not return: what follows the call is never reached.
                let after = self.b.create_block();
                self.b.switch_to_block(after);
                Ok(())
            }
            "show" => {
                let (p, n) = self.text(&args[0])?;
                let width = self.value(&args[1])?;
                let height = self.value(&args[2])?;
                self.task_call("gpu_show", &[p, n, width, height]);
                Ok(())
            }
            "frame" => {
                let (p, _) = self.text(&args[0])?;
                self.task_call("gpu_frame", &[p]);
                Ok(())
            }
            _ => Err(format!("the built-in function `gpu::{name}`")),
        }
    }

    /// A call of the `core` mod's `os` module, `op`, into `d` (`os.1`): the runtime's function
    /// of the same name, with each `&str` and `&[u8]` as its address and length.
    pub(super) fn os(&mut self, op: &str, args: &[Operand], d: &PlaceRef) -> Result<(), String> {
        let flags = ir::MemFlagsData::trusted();
        // A channel the OS feeds: its id is the `Receiver`'s.
        let channel = |this: &mut Self, kind: i64, id: ir::Value| -> Result<(), String> {
            let k = this.b.ins().iconst(types::I64, kind);
            let c = this.task_call("os_channel", &[k, id]).expect("a channel");
            let a = this.addr_of(d)?;
            this.b.ins().store(flags, c, a, 0);
            Ok(())
        };
        match op {
            "os_arg_count" | "os_random" | "os_wall_clock" | "os_task_tree_len" => {
                let r = self.task_call(op, &[]).expect("a number");
                self.write(d, Val::Scalar(r))
            }
            "os_arg_len" | "os_listen" | "os_file_close" => {
                let x = self.value(&args[0])?;
                let r = self.task_call(op, &[x]).expect("a number");
                self.write(d, Val::Scalar(r))
            }
            "os_arg_copy" => {
                let i = self.value(&args[0])?;
                let (p, n) = self.text(&args[1])?;
                self.task_call(op, &[i, p, n]);
                Ok(())
            }
            "os_write_stderr" | "os_task_tree_copy" => {
                let (p, n) = self.text(&args[0])?;
                self.task_call(op, &[p, n]);
                Ok(())
            }
            "os_connect" => {
                let (p, n) = self.text(&args[0])?;
                let port = self.value(&args[1])?;
                let r = self.task_call(op, &[p, n, port]).expect("a handle");
                self.write(d, Val::Scalar(r))
            }
            "os_take" => {
                let conn = self.value(&args[0])?;
                let (p, n) = self.text(&args[1])?;
                let r = self.task_call(op, &[conn, p, n]).expect("a count");
                self.write(d, Val::Scalar(r))
            }
            "os_send" => {
                let conn = self.value(&args[0])?;
                let (p, n) = self.text(&args[1])?;
                let r = self.task_call(op, &[conn, p, n]).expect("a flag");
                self.write(d, Val::Scalar(r))
            }
            "os_web_crypto" => {
                let code = self.value(&args[0])?;
                let (ap, an) = self.text(&args[1])?;
                let (bp, bn) = self.text(&args[2])?;
                let (cp, cn) = self.text(&args[3])?;
                let (op_, on) = self.text(&args[4])?;
                let r = self
                    .task_call(op, &[code, ap, an, bp, bn, cp, cn, op_, on])
                    .expect("a count");
                self.write(d, Val::Scalar(r))
            }
            "os_close" => {
                let x = self.value(&args[0])?;
                self.task_call(op, &[x]);
                Ok(())
            }
            // The file system (`os.file.1`).
            "os_file_open" => {
                let (p, n) = self.text(&args[0])?;
                let mode = self.value(&args[1])?;
                let r = self.task_call(op, &[p, n, mode]).expect("a number");
                self.write(d, Val::Scalar(r))
            }
            "os_file_read" | "os_file_write" => {
                let file = self.value(&args[0])?;
                let (p, n) = self.text(&args[1])?;
                let r = self.task_call(op, &[file, p, n]).expect("a number");
                self.write(d, Val::Scalar(r))
            }
            "os_file_size" | "os_file_remove" | "os_dir_create" => {
                let what = match op {
                    "os_file_size" => 0,
                    "os_file_remove" => 1,
                    _ => 2,
                };
                let what = self.b.ins().iconst(types::I64, what);
                let (p, n) = self.text(&args[0])?;
                let r = self
                    .task_call("os_file_path", &[what, p, n])
                    .expect("a number");
                self.write(d, Val::Scalar(r))
            }
            "os_file_rename" | "os_dir_list" => {
                let (p, n) = self.text(&args[0])?;
                let (q, m) = self.text(&args[1])?;
                let r = self.task_call(op, &[p, n, q, m]).expect("a number");
                self.write(d, Val::Scalar(r))
            }
            "os_incoming" => {
                let x = self.value(&args[0])?;
                channel(self, 0, x)
            }
            "os_arrivals" => {
                let x = self.value(&args[0])?;
                channel(self, 1, x)
            }
            "os_signals" => {
                let zero = self.b.ins().iconst(types::I64, 0);
                channel(self, 2, zero)
            }
            _ => Err(format!("the `os` function `{op}`")),
        }
    }
}
