//! The `core` mod's `atomic`, `ptr`, `gpu` and `os` modules.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{self, InstBuilder, types};
use moddil_mir::{AtomicOp, GpuOp, Operand, OsOp, PtrOp, TrapClass};
use moddil_rt::RtFn;
use moddil_sema::{Src, Ty};

use super::{Lower, PlaceRef, Val};
use crate::backend::Target;
use crate::lower::abi::clif_type;
use moddil_layout::wide;

/// The type an atomic's one instruction reads and writes, for a call of one of the `atomic`
/// module's functions with the type arguments `targs`: a number's (not a float's), a `bool`'s,
/// a `char`'s or a pointer's. `None` if the call runs the module's code.
pub(in crate::lower) fn atomic_type(targs: &[Ty], word: ir::Type) -> Option<ir::Type> {
    match targs.first().map(|t| clif_type(t, word)) {
        Some(Ok(Some(t))) if t.is_int() && t.bits() <= 64 => Some(t),
        _ => None,
    }
}

impl<M: Target> Lower<'_, '_, '_, M> {
    /// The `core` mod's `atomic` module's `load`, `store`, `swap` or `cas` (`op`), as one
    /// atomic instruction (`core.atomic.1`), into `d`: whether it is one, for a value of a number
    /// type (not a float), `bool`, `char` or a pointer. Cranelift's atomics are all sequentially
    /// consistent, as strong as any ordering asks. Other calls run the module's code.
    pub(super) fn atomic(
        &mut self,
        op: AtomicOp,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef,
    ) -> Result<bool, String> {
        let Some(t) = atomic_type(targs, self.ptr()) else {
            return Ok(false);
        };
        let flags = ir::MemFlagsData::trusted();
        let p = self.value(&args[0])?;
        let v = match op {
            AtomicOp::Load => self.b.ins().atomic_load(t, flags, p),
            AtomicOp::Store => {
                let v = self.value(&args[1])?;
                self.b.ins().atomic_store(flags, v, p);
                return Ok(true);
            }
            AtomicOp::Swap => {
                let v = self.value(&args[1])?;
                self.b
                    .ins()
                    .atomic_rmw(t, flags, ir::AtomicRmwOp::Xchg, p, v)
            }
            AtomicOp::Cas => {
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
        op: PtrOp,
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
        let v = match op {
            PtrOp::Null | PtrOp::NullMut => {
                let ptr = self.ptr();
                self.b.ins().iconst(ptr, 0)
            }
            // The value dropped where it is: a `dyn` one by its vtable's drop (`core.ptr.1`).
            PtrOp::DropInPlace => {
                let t = targs
                    .first()
                    .cloned()
                    .ok_or("`drop_in_place` without its type")?;
                if let Ty::Dyn(..) = t {
                    let Val::Mem(w) = self.operand(&args[0])? else {
                        return Err("a `dyn` pointer not in memory".to_string());
                    };
                    let p = self.load_word(w, 0);
                    let vt = self.load_word(w, self.wide_at(wide::META));
                    self.drop_dyn(p, vt)?;
                } else {
                    let p = self.value(&args[0])?;
                    self.drop_value(p, &t)?;
                }
                return Ok(());
            }
            // The value at the pointer, moved out (`core.ptr.1`).
            PtrOp::Read => {
                let t = targs.first().cloned().ok_or("`read` without its type")?;
                let p = self.value(&args[0])?;
                let v = self.take_at(p, &t)?;
                return self.write(d, v);
            }
            // The value moved to where the pointer points, what was there not dropped
            // (`core.ptr.1`).
            PtrOp::Write => {
                let t = targs.first().cloned().ok_or("`write` without its type")?;
                let p = self.value(&args[0])?;
                let v = self.operand(&args[1])?;
                return self.write(&PlaceRef::at(p, t), v);
            }
            PtrOp::IsNull => {
                let p = self.value(&args[0])?;
                self.b.ins().icmp_imm_s(IntCC::Equal, p, 0)
            }
            PtrOp::Add | PtrOp::AddMut => {
                let t = targs.first().ok_or("`ptr::add` without its type")?;
                let size = i64::from(self.layout(t)?.size);
                let p = self.value(&args[0])?;
                let n = self.value(&args[1])?;
                let by = self.b.ins().imul_imm_s(n, size);
                let by = self.word_of(by);
                self.b.ins().iadd(p, by)
            }
            PtrOp::AddrEq => {
                let a = addr(self, &args[0])?;
                let b = addr(self, &args[1])?;
                self.b.ins().icmp(IntCC::Equal, a, b)
            }
            PtrOp::Cast | PtrOp::CastMutTo => self.value(&args[0])?,
            // The same pointer, to change through (`core.ptr.1`).
            PtrOp::CastMut => {
                let v = self.operand(&args[0])?;
                return self.write(d, v);
            }
        };
        self.write(d, Val::Scalar(v))
    }

    /// Where a value of type `t` keeps the memory a kernel reads beside it (`gpu.memory.2`).
    fn memory_slots(&mut self, t: &Ty) -> Result<Vec<moddil_gpu::Slot>, String> {
        let (db, program) = (self.c.db, self.c.program);
        let layouts = &mut self.c.layouts;
        moddil_gpu::memory_slots(db, program, t, layouts)
    }

    /// A call of the `core` mod's `gpu` module, `op`, into `d` (`gpu.1`): a kernel's WGSL
    /// (made here, kept as text), a value's bytes and its memory, and the runtime's dispatch
    /// and frame.
    pub(super) fn gpu(
        &mut self,
        op: GpuOp,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef,
    ) -> Result<(), String> {
        match op {
            GpuOp::Source => {
                let (db, program) = (self.c.db, self.c.program);
                let k = moddil_gpu::kernel_of(db, program, &targs[0])
                    .ok_or("`gpu::source` of other than a `#[kernel]` named as a value")?;
                let layouts = &mut self.c.layouts;
                let text = moddil_gpu::wgsl(db, program, k, layouts)?;
                let data = self.c.text_data(&text)?;
                let gv = self.c.module.declare_data_in_func(data, self.b.func);
                let ptr = self.ptr();
                let p = self.b.ins().symbol_value(ptr, gv);
                let n = self.b.ins().iconst(types::I64, text.len() as i64);
                let w = self.wide(p, n);
                self.write(d, Val::Mem(w))
            }
            GpuOp::Bytes => {
                let size = self.layout(&targs[0])?.size;
                let p = self.value(&args[0])?;
                let n = self.b.ins().iconst(types::I64, i64::from(size));
                let w = self.wide(p, n);
                self.write(d, Val::Mem(w))
            }
            GpuOp::Memories => {
                let n = self.memory_slots(&targs[0])?.len();
                let n = self.b.ins().iconst(types::I64, n as i64);
                self.write(d, Val::Scalar(n))
            }
            // The `k`th memory of the value: where its slot says, as long as it says. An
            // empty slice, at the value itself, for a `k` that is none.
            GpuOp::Memory => {
                let slots = self.memory_slots(&targs[0])?;
                let v = self.value(&args[0])?;
                let k = self.value(&args[1])?;
                let mut p = v;
                let mut n = self.b.ins().iconst(types::I64, 0);
                for (i, slot) in slots.iter().enumerate() {
                    let is = self.b.ins().icmp_imm_s(IntCC::Equal, k, i as i64);
                    let address = self.load_word(v, slot.address as u32);
                    let length = self.load_len(v, slot.length as u32);
                    let bytes = self.b.ins().imul_imm_s(length, i64::from(slot.stride));
                    p = self.b.ins().select(is, address, p);
                    n = self.b.ins().select(is, bytes, n);
                }
                let w = self.wide(p, n);
                self.write(d, Val::Mem(w))
            }
            // A byte for each of the value's: 1 for one a kernel reads. Kept with the texts,
            // which it is (of the characters 0 and 1), so one serves every call.
            GpuOp::Crossing => {
                let size = u64::from(self.layout(&targs[0])?.size);
                let word = u64::from(self.wb());
                let (db, program) = (self.c.db, self.c.program);
                let layouts = &mut self.c.layouts;
                let read = moddil_gpu::bytes_read(db, program, &targs[0], layouts, size, word);
                let text: String = read.iter().map(|r| char::from(u8::from(*r))).collect();
                let data = self.c.text_data(&text)?;
                let gv = self.c.module.declare_data_in_func(data, self.b.func);
                let ptr = self.ptr();
                let p = self.b.ins().symbol_value(ptr, gv);
                let n = self.b.ins().iconst(types::I64, text.len() as i64);
                let w = self.wide(p, n);
                self.write(d, Val::Mem(w))
            }
            GpuOp::Start => {
                let (sp, sn) = self.text(&args[0])?;
                let (pp, pn) = self.text(&args[1])?;
                let (mp, mn) = self.text(&args[2])?;
                let width = self.value(&args[3])?;
                let height = self.value(&args[4])?;
                let tile_width = self.value(&args[5])?;
                let tile_height = self.value(&args[6])?;
                let mode = self.value(&args[7])?;
                let r = self
                    .rt_call(
                        RtFn::GpuStart,
                        &[
                            sp,
                            sn,
                            pp,
                            pn,
                            mp,
                            mn,
                            width,
                            height,
                            tile_width,
                            tile_height,
                            mode,
                        ],
                    )
                    .expect("a launch");
                self.write(d, Val::Scalar(r))
            }
            // The channel the scheduler brings the launch's completion on: its id is the
            // `Receiver`'s, as for a channel the OS feeds.
            GpuOp::Completion => {
                let launch = self.value(&args[0])?;
                let kind = self.b.ins().iconst(types::I64, 4);
                let c = self
                    .rt_call(RtFn::OsChannel, &[kind, launch])
                    .expect("a channel");
                let a = self.addr_of(d)?;
                self.b.ins().store(ir::MemFlagsData::trusted(), c, a, 0);
                Ok(())
            }
            GpuOp::Collect => {
                let launch = self.value(&args[0])?;
                let (op, on) = self.text(&args[1])?;
                let r = self
                    .rt_call(RtFn::GpuCollect, &[launch, op, on])
                    .expect("a count");
                self.write(d, Val::Scalar(r))
            }
            GpuOp::Release => {
                let launch = self.value(&args[0])?;
                self.rt_call(RtFn::GpuRelease, &[launch]);
                Ok(())
            }
            GpuOp::TrapTile => {
                let launch = self.value(&args[0])?;
                let r = self.rt_call(RtFn::GpuTrapTile, &[launch]).expect("a tile");
                self.write(d, Val::Scalar(r))
            }
            GpuOp::Instance => {
                let x = self.value(&args[0])?;
                let y = self.value(&args[1])?;
                self.rt_call(RtFn::GpuInstance, &[x, y]);
                Ok(())
            }
            GpuOp::InstanceEnd => {
                self.rt_call(RtFn::GpuInstanceEnd, &[]);
                Ok(())
            }
            // A kernel's trap, reported by the GPU as its site (`gpu.trap.1`): trapped here, at
            // the check's own source, in the instance for the tile it names (`gpu.trap.2`).
            GpuOp::Trap => {
                let x = self.value(&args[2])?;
                let y = self.value(&args[3])?;
                self.rt_call(RtFn::GpuInstance, &[x, y]);
                let (db, program) = (self.c.db, self.c.program);
                let k = moddil_gpu::kernel_of(db, program, &targs[0])
                    .ok_or("`gpu::trap` of other than a `#[kernel]` named as a value")?;
                let layouts = &mut self.c.layouts;
                let (_, sites) = moddil_gpu::wgsl_sites(db, program, k, layouts)?;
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
                    self.trap_there(*class, file, range)?;
                    self.b.switch_to_block(next);
                }
                self.trap(TrapClass::Unreachable, here.1)?;
                // It does not return: what follows the call is never reached.
                let after = self.b.create_block();
                self.b.switch_to_block(after);
                Ok(())
            }
            GpuOp::Show => {
                let (p, n) = self.text(&args[0])?;
                let width = self.value(&args[1])?;
                let height = self.value(&args[2])?;
                self.rt_call(RtFn::GpuShow, &[p, n, width, height]);
                Ok(())
            }
            GpuOp::Frame => {
                let (p, _) = self.text(&args[0])?;
                self.rt_call(RtFn::GpuFrame, &[p]);
                Ok(())
            }
        }
    }

    /// A call of the `core` mod's `os` module, `op`, into `d` (`os.1`): the runtime's function
    /// for it, with each `&str` and `&[u8]` as its address and length.
    pub(super) fn os(&mut self, op: OsOp, args: &[Operand], d: &PlaceRef) -> Result<(), String> {
        let flags = ir::MemFlagsData::trusted();
        let f = os_fn(op);
        // A channel the OS feeds: its id is the `Receiver`'s.
        let channel = |this: &mut Self, kind: i64, id: ir::Value| -> Result<(), String> {
            let k = this.b.ins().iconst(types::I64, kind);
            let c = this.rt_call(f, &[k, id]).expect("a channel");
            let a = this.addr_of(d)?;
            this.b.ins().store(flags, c, a, 0);
            Ok(())
        };
        match op {
            OsOp::ArgCount
            | OsOp::Random
            | OsOp::WallClock
            | OsOp::TaskTreeLen
            | OsOp::TermOpen
            | OsOp::StdinOpen
            | OsOp::TermSize => {
                let r = self.rt_call(f, &[]).expect("a number");
                self.write(d, Val::Scalar(r))
            }
            OsOp::ArgLen | OsOp::Listen | OsOp::FileClose | OsOp::Unsent | OsOp::TermRaw => {
                let x = self.value(&args[0])?;
                let r = self.rt_call(f, &[x]).expect("a number");
                self.write(d, Val::Scalar(r))
            }
            OsOp::ArgCopy => {
                let i = self.value(&args[0])?;
                let (p, n) = self.text(&args[1])?;
                self.rt_call(f, &[i, p, n]);
                Ok(())
            }
            OsOp::EnvLen => {
                let (p, n) = self.text(&args[0])?;
                let r = self.rt_call(f, &[p, n]).expect("a number");
                self.write(d, Val::Scalar(r))
            }
            OsOp::EnvCopy => {
                let (p, n) = self.text(&args[0])?;
                let (q, m) = self.text(&args[1])?;
                self.rt_call(f, &[p, n, q, m]);
                Ok(())
            }
            OsOp::WriteStderr | OsOp::WriteStdout | OsOp::TaskTreeCopy => {
                let (p, n) = self.text(&args[0])?;
                self.rt_call(f, &[p, n]);
                Ok(())
            }
            OsOp::FlushStdout => {
                self.rt_call(f, &[]);
                Ok(())
            }
            OsOp::Connect => {
                let (p, n) = self.text(&args[0])?;
                let port = self.value(&args[1])?;
                let r = self.rt_call(f, &[p, n, port]).expect("a handle");
                self.write(d, Val::Scalar(r))
            }
            OsOp::Fetch => {
                let (mp, mn) = self.text(&args[0])?;
                let (up, un) = self.text(&args[1])?;
                let (hp, hn) = self.text(&args[2])?;
                let (bp, bn) = self.text(&args[3])?;
                let r = self
                    .rt_call(f, &[mp, mn, up, un, hp, hn, bp, bn])
                    .expect("a handle");
                self.write(d, Val::Scalar(r))
            }
            OsOp::Take | OsOp::TakeLine => {
                let conn = self.value(&args[0])?;
                let (p, n) = self.text(&args[1])?;
                let r = self.rt_call(f, &[conn, p, n]).expect("a count");
                self.write(d, Val::Scalar(r))
            }
            OsOp::Send => {
                let conn = self.value(&args[0])?;
                let (p, n) = self.text(&args[1])?;
                let r = self.rt_call(f, &[conn, p, n]).expect("a flag");
                self.write(d, Val::Scalar(r))
            }
            OsOp::WebCrypto => {
                let code = self.value(&args[0])?;
                let (ap, an) = self.text(&args[1])?;
                let (bp, bn) = self.text(&args[2])?;
                let (cp, cn) = self.text(&args[3])?;
                let (op_, on) = self.text(&args[4])?;
                let r = self
                    .rt_call(f, &[code, ap, an, bp, bn, cp, cn, op_, on])
                    .expect("a count");
                self.write(d, Val::Scalar(r))
            }
            OsOp::Close => {
                let x = self.value(&args[0])?;
                self.rt_call(f, &[x]);
                Ok(())
            }
            // The file system (`os.file.1`): what the runtime's function shared by several
            // is asked first.
            OsOp::FileOpen => {
                let at = self.value(&args[0])?;
                let (p, n) = self.text(&args[1])?;
                let mode = self.value(&args[2])?;
                let r = self.rt_call(f, &[at, p, n, mode]).expect("a number");
                self.write(d, Val::Scalar(r))
            }
            OsOp::FileRead | OsOp::FileWrite => {
                let file = self.value(&args[0])?;
                let (p, n) = self.text(&args[1])?;
                let r = self.rt_call(f, &[file, p, n]).expect("a number");
                self.write(d, Val::Scalar(r))
            }
            OsOp::FileSeek | OsOp::FileSync | OsOp::FileSyncData => {
                let what = self.b.ins().iconst(types::I64, file_what(op));
                let file = self.value(&args[0])?;
                let (a, b) = if op == OsOp::FileSeek {
                    (self.value(&args[1])?, self.value(&args[2])?)
                } else {
                    let z = self.b.ins().iconst(types::I64, 0);
                    (z, z)
                };
                let r = self.rt_call(f, &[what, file, a, b]).expect("a number");
                self.write(d, Val::Scalar(r))
            }
            OsOp::FileReadAt | OsOp::FileWriteAt => {
                let what = self.b.ins().iconst(types::I64, file_what(op));
                let file = self.value(&args[0])?;
                let offset = self.value(&args[1])?;
                let (p, n) = self.text(&args[2])?;
                let r = self
                    .rt_call(f, &[what, file, offset, p, n])
                    .expect("a number");
                self.write(d, Val::Scalar(r))
            }
            OsOp::FileStatOpen => {
                let what = self.b.ins().iconst(types::I64, file_what(op));
                let file = self.value(&args[0])?;
                let zero = self.b.ins().iconst(types::I64, 0);
                let (p, n) = self.text(&args[1])?;
                let r = self
                    .rt_call(f, &[what, file, zero, p, n])
                    .expect("a number");
                self.write(d, Val::Scalar(r))
            }
            OsOp::FileSetTimes | OsOp::FileSetReadOnly | OsOp::FileSetMode => {
                let what = self.b.ins().iconst(types::I64, file_what(op));
                let at = self.value(&args[0])?;
                let (p, n) = self.text(&args[1])?;
                let a = self.value(&args[2])?;
                let b = match args.get(3) {
                    Some(b) => self.value(b)?,
                    None => self.b.ins().iconst(types::I64, 0),
                };
                let r = self.rt_call(f, &[what, at, p, n, a, b]).expect("a number");
                self.write(d, Val::Scalar(r))
            }
            OsOp::FileSetTimesOpen | OsOp::FileSetReadOnlyOpen | OsOp::FileSetModeOpen => {
                let what = self.b.ins().iconst(types::I64, file_what(op));
                let file = self.value(&args[0])?;
                let zero = self.b.ins().iconst(types::I64, 0);
                let ptr = self.ptr();
                let null = self.b.ins().iconst(ptr, 0);
                let a = self.value(&args[1])?;
                let b = match args.get(2) {
                    Some(b) => self.value(b)?,
                    None => zero,
                };
                let r = self
                    .rt_call(f, &[what, file, null, zero, a, b])
                    .expect("a number");
                self.write(d, Val::Scalar(r))
            }
            OsOp::FileSize | OsOp::FileRemove | OsOp::DirCreate | OsOp::FileRoot => {
                let what = self.b.ins().iconst(types::I64, file_what(op));
                let at = self.value(&args[0])?;
                let (p, n) = self.text(&args[1])?;
                let r = self.rt_call(f, &[what, at, p, n]).expect("a number");
                self.write(d, Val::Scalar(r))
            }
            OsOp::FileRename
            | OsOp::DirList
            | OsOp::FileStat
            | OsOp::LinkStat
            | OsOp::Symlink
            | OsOp::ReadLink
            | OsOp::HardLink => {
                let what = self.b.ins().iconst(types::I64, file_what(op));
                let at = self.value(&args[0])?;
                let (p, n) = self.text(&args[1])?;
                let (q, m) = self.text(&args[2])?;
                let r = self.rt_call(f, &[what, at, p, n, q, m]).expect("a number");
                self.write(d, Val::Scalar(r))
            }
            OsOp::Incoming => {
                let x = self.value(&args[0])?;
                channel(self, 0, x)
            }
            OsOp::Arrivals => {
                let x = self.value(&args[0])?;
                channel(self, 1, x)
            }
            OsOp::Room => {
                let x = self.value(&args[0])?;
                channel(self, 3, x)
            }
            OsOp::Signals => {
                let zero = self.b.ins().iconst(types::I64, 0);
                channel(self, 2, zero)
            }
        }
    }
}

/// The runtime's function for `op`: its own, or one it shares (a channel the OS feeds, what is
/// asked of a path).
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

/// What the runtime's function shared by several file operations is asked: as `moddil-rt`'s
/// `os_file_ctl`, `os_file_at`, `os_file_path` and `os_file_paths` number them.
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
