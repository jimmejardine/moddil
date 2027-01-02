//! What the runtime does for compiled code beside its tasks: the allocators and observers in
//! scope, a `catch` arm's errors, the log, the GPU and the OS.

use moddil_cast::Fit;
use moddil_layout::wide;
use moddil_mir::CompileError;
use moddil_mir::{AllocOp, CatchOp, GpuOp, Helper, LogOp, Operand, OsOp, RuntimeOp, TrapClass};
use moddil_rt::RtFn;
use moddil_rt::asked::{Channel as Kind, FileAt, FileCtl, FilePath, FilePaths, FileSet};
use moddil_sema::{Src, Ty};
use moddil_syntax::TextRange;

use crate::{
    Calls, Catch, Cmp, Drops, Emit, Operands, PlaceRef, Places, Run, Tasks, Val, unsupported,
};

/// An argument of one of the runtime's OS functions.
#[derive(Clone, Copy)]
enum Arg {
    /// The value of the call's argument.
    V(usize),
    /// The same, or 0 if the call has none there.
    Or0(usize),
    /// The address and the length of the text or bytes the call's argument is.
    T(usize),
    /// A number.
    N(i64),
    /// No address.
    Null,
}

/// What becomes of what one of the runtime's OS functions gives.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Gives {
    /// Nothing.
    Nothing,
    /// It is the call's result.
    Result,
    /// A channel the OS feeds: its id is the call's `Receiver`'s.
    Channel,
}

/// The runtime's function for `op` (its own, or one it shares with others, which is told first
/// what it is asked, as `moddil-rt`'s `os_file_ctl`, `os_file_at`, `os_file_set`,
/// `os_file_path` and `os_file_paths` number it), what it is given, and what becomes of what it
/// gives.
fn os_call(op: OsOp) -> (RtFn, &'static [Arg], Gives) {
    use Arg::{N, Null, Or0, T, V};
    use Gives::{Channel, Nothing, Result};
    match op {
        OsOp::ArgCount => (RtFn::OsArgCount, &[], Result),
        OsOp::ArgLen => (RtFn::OsArgLen, &[V(0)], Result),
        OsOp::ArgCopy => (RtFn::OsArgCopy, &[V(0), T(1)], Nothing),
        OsOp::EnvLen => (RtFn::OsEnvLen, &[T(0)], Result),
        OsOp::EnvCopy => (RtFn::OsEnvCopy, &[T(0), T(1)], Nothing),
        OsOp::WriteStderr => (RtFn::OsWriteStderr, &[T(0)], Nothing),
        OsOp::WriteStdout => (RtFn::OsWriteStdout, &[T(0)], Nothing),
        OsOp::FlushStdout => (RtFn::OsFlushStdout, &[], Nothing),
        OsOp::StdinOpen => (RtFn::OsStdinOpen, &[], Result),
        OsOp::TaskTreeLen => (RtFn::OsTaskTreeLen, &[], Result),
        OsOp::TaskTreeCopy => (RtFn::OsTaskTreeCopy, &[T(0)], Nothing),
        OsOp::Random => (RtFn::OsRandom, &[], Result),
        OsOp::WallClock => (RtFn::OsWallClock, &[], Result),
        OsOp::Listen => (RtFn::OsListen, &[V(0)], Result),
        OsOp::TermOpen => (RtFn::OsTermOpen, &[], Result),
        OsOp::TermSize => (RtFn::OsTermSize, &[], Result),
        OsOp::TermRaw => (RtFn::OsTermRaw, &[V(0)], Result),
        OsOp::Connect => (RtFn::OsConnect, &[T(0), V(1)], Result),
        OsOp::Fetch => (RtFn::OsFetch, &[T(0), T(1), T(2), T(3)], Result),
        OsOp::Incoming => (RtFn::OsChannel, &[N(Kind::Incoming as i64), V(0)], Channel),
        OsOp::Arrivals => (RtFn::OsChannel, &[N(Kind::Arrivals as i64), V(0)], Channel),
        OsOp::Signals => (RtFn::OsChannel, &[N(Kind::Signals as i64), N(0)], Channel),
        OsOp::Room => (RtFn::OsChannel, &[N(Kind::Room as i64), V(0)], Channel),
        OsOp::Take => (RtFn::OsTake, &[V(0), T(1)], Result),
        OsOp::TakeLine => (RtFn::OsTakeLine, &[V(0), T(1)], Result),
        OsOp::Unsent => (RtFn::OsUnsent, &[V(0)], Result),
        OsOp::Send => (RtFn::OsSend, &[V(0), T(1)], Result),
        OsOp::WebCrypto => (RtFn::OsWebCrypto, &[V(0), T(1), T(2), T(3), T(4)], Result),
        OsOp::Close => (RtFn::OsClose, &[V(0)], Nothing),
        // The file system (`os.file.1`).
        OsOp::FileOpen => (RtFn::OsFileOpen, &[V(0), T(1), V(2)], Result),
        OsOp::FileRead => (RtFn::OsFileRead, &[V(0), T(1)], Result),
        OsOp::FileWrite => (RtFn::OsFileWrite, &[V(0), T(1)], Result),
        OsOp::FileClose => (RtFn::OsFileClose, &[V(0)], Result),
        OsOp::FileSeek => (
            RtFn::OsFileCtl,
            &[N(FileCtl::Seek as i64), V(0), V(1), V(2)],
            Result,
        ),
        OsOp::FileSync => (
            RtFn::OsFileCtl,
            &[N(FileCtl::Sync as i64), V(0), N(0), N(0)],
            Result,
        ),
        OsOp::FileSyncData => (
            RtFn::OsFileCtl,
            &[N(FileCtl::SyncData as i64), V(0), N(0), N(0)],
            Result,
        ),
        OsOp::FileReadAt => (
            RtFn::OsFileAt,
            &[N(FileAt::Read as i64), V(0), V(1), T(2)],
            Result,
        ),
        OsOp::FileWriteAt => (
            RtFn::OsFileAt,
            &[N(FileAt::Write as i64), V(0), V(1), T(2)],
            Result,
        ),
        OsOp::FileStatOpen => (
            RtFn::OsFileAt,
            &[N(FileAt::Stat as i64), V(0), N(0), T(1)],
            Result,
        ),
        OsOp::FileSetTimes => (
            RtFn::OsFileSet,
            &[N(FileSet::Times as i64), V(0), T(1), V(2), Or0(3)],
            Result,
        ),
        OsOp::FileSetReadOnly => (
            RtFn::OsFileSet,
            &[N(FileSet::ReadOnly as i64), V(0), T(1), V(2), Or0(3)],
            Result,
        ),
        OsOp::FileSetMode => (
            RtFn::OsFileSet,
            &[N(FileSet::Mode as i64), V(0), T(1), V(2), Or0(3)],
            Result,
        ),
        OsOp::FileSetTimesOpen => (
            RtFn::OsFileSet,
            &[N(FileSet::TimesOpen as i64), V(0), Null, N(0), V(1), Or0(2)],
            Result,
        ),
        OsOp::FileSetReadOnlyOpen => (
            RtFn::OsFileSet,
            &[
                N(FileSet::ReadOnlyOpen as i64),
                V(0),
                Null,
                N(0),
                V(1),
                Or0(2),
            ],
            Result,
        ),
        OsOp::FileSetModeOpen => (
            RtFn::OsFileSet,
            &[N(FileSet::ModeOpen as i64), V(0), Null, N(0), V(1), Or0(2)],
            Result,
        ),
        OsOp::FileSize => (
            RtFn::OsFilePath,
            &[N(FilePath::Size as i64), V(0), T(1)],
            Result,
        ),
        OsOp::FileRemove => (
            RtFn::OsFilePath,
            &[N(FilePath::Remove as i64), V(0), T(1)],
            Result,
        ),
        OsOp::DirCreate => (
            RtFn::OsFilePath,
            &[N(FilePath::CreateDir as i64), V(0), T(1)],
            Result,
        ),
        OsOp::FileRoot => (
            RtFn::OsFilePath,
            &[N(FilePath::Root as i64), V(0), T(1)],
            Result,
        ),
        OsOp::FileRename => (
            RtFn::OsFilePaths,
            &[N(FilePaths::Rename as i64), V(0), T(1), T(2)],
            Result,
        ),
        OsOp::DirList => (
            RtFn::OsFilePaths,
            &[N(FilePaths::List as i64), V(0), T(1), T(2)],
            Result,
        ),
        OsOp::FileStat => (
            RtFn::OsFilePaths,
            &[N(FilePaths::Stat as i64), V(0), T(1), T(2)],
            Result,
        ),
        OsOp::LinkStat => (
            RtFn::OsFilePaths,
            &[N(FilePaths::LinkStat as i64), V(0), T(1), T(2)],
            Result,
        ),
        OsOp::Symlink => (
            RtFn::OsFilePaths,
            &[N(FilePaths::Symlink as i64), V(0), T(1), T(2)],
            Result,
        ),
        OsOp::ReadLink => (
            RtFn::OsFilePaths,
            &[N(FilePaths::ReadLink as i64), V(0), T(1), T(2)],
            Result,
        ),
        OsOp::HardLink => (
            RtFn::OsFilePaths,
            &[N(FilePaths::HardLink as i64), V(0), T(1), T(2)],
            Result,
        ),
    }
}

/// What the runtime does.
pub trait Hosted<'a, 'db: 'a>: Emit<'a, 'db> {
    /// The runtime's operation `op`, its result written to `d`.
    fn runtime_op(
        &mut self,
        op: RuntimeOp,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef<Self>,
        range: TextRange,
        catch: &Catch,
    ) -> Result<(), CompileError> {
        match op {
            RuntimeOp::Os(op) => self.os(op, args, d),
            RuntimeOp::Gpu(op) => self.gpu(op, targs, args, d),
            RuntimeOp::Alloc(op) => self.alloc_op(op, args, d),
            RuntimeOp::Catch(op) => self.catch_op(op, args, d),
            RuntimeOp::Task(op) => self.task(op, targs, args, d, range, catch),
        }
    }

    /// Calls the runtime's function `f` with the call's arguments `args` as they are, those
    /// of `texts` each as the address and the length of its text: what it gives, if anything,
    /// is the call's result, into `d`.
    fn host_call(
        &mut self,
        f: RtFn,
        args: &[Operand],
        texts: &[usize],
        d: &PlaceRef<Self>,
    ) -> Result<(), CompileError> {
        let mut vals = Vec::new();
        for (k, a) in args.iter().enumerate() {
            if texts.contains(&k) {
                let (p, n) = self.text(a)?;
                vals.extend([p, n]);
            } else {
                vals.push(self.value(a)?);
            }
        }
        match self.rt_call(f, &vals) {
            Some(v) => self.write(d, Val::Scalar(v)),
            None => Ok(()),
        }
    }

    /// The handle the runtime gave, as the value (of one field, or one in each) at `d`.
    fn handle_into(&mut self, id: Self::V, d: &PlaceRef<Self>) -> Result<(), CompileError> {
        let a = self.addr_of(d)?;
        self.store(id, a, 0);
        Ok(())
    }

    /// The ambient log (`obs.log.1`): the message's text to standard error, then the message
    /// dropped.
    fn log(
        &mut self,
        op: LogOp,
        args: &[Operand],
        range: TextRange,
    ) -> Result<Val<Self>, CompileError> {
        let name = op.level();
        let msg_ty = self.operand_ty(&args[1])?;
        let Val::Mem(msg) = self.operand(&args[1])? else {
            return unsupported(name);
        };
        let as_str =
            (Helper::StringAsStr.func(self.items())).ok_or("the prelude's `String::as_str`")?;
        let f = self.declare_fn(as_str, &[])?;
        let ret = Self::result(&f).clone();
        let l = self.layout(&ret)?;
        let w = self.slot(&l);
        let vals = self.pass_value(Val::Scalar(msg), &Self::params(&f)[0])?;
        self.emit_call(Run::Direct(f), vals, Some(&PlaceRef::at(w, ret)), range)?;
        let p = self.load_word(w, 0);
        let n = self.load_len(w, self.wide_at(wide::META));
        let level = (moddil_rt::host::LEVELS.iter())
            .position(|l| *l == name)
            .unwrap_or(0);
        let level = self.int32(level.fit::<u32>());
        self.rt_call(RtFn::Log, &[level, p, n]);
        self.drop_value(msg, &msg_ty)?;
        Ok(Val::Unit)
    }

    /// The two words of the `&dyn Alloc` or `&dyn Logger` that `o` is, as numbers: its data and
    /// its vtable.
    fn dyn_words(&mut self, o: &Operand) -> Result<[Self::V; 2], CompileError> {
        let Val::Mem(w) = self.operand(o)? else {
            return Err(CompileError::unsupported(
                "an allocator not as a `&dyn Alloc`",
            ));
        };
        let data = self.load_word(w, 0);
        let vt = self.load_word(w, self.wide_at(wide::META));
        Ok([self.as_int(data), self.as_int(vt)])
    }

    /// The address a range of an allocator's starts at, `o`, as a number.
    fn range_start(&mut self, o: &Operand) -> Result<Self::V, CompileError> {
        let p = self.value(o)?;
        Ok(self.as_int(p))
    }

    /// The operation `op` on the allocators (`alloc.with.1`) and loggers (`obs.log.2`) in
    /// scope, on the ranges allocators own (`alloc.claim.1`), or on memory, its result written
    /// to `d`.
    fn alloc_op(
        &mut self,
        op: AllocOp,
        args: &[Operand],
        d: &PlaceRef<Self>,
    ) -> Result<(), CompileError> {
        // Those the runtime does as they are: the allocators, the observers, the trace the
        // task is in (`obs.trace.1`) and its spans (`obs.span.1`), and memory itself.
        let f = match op {
            AllocOp::Pop => RtFn::AllocPop,
            AllocOp::LoggerPop => RtFn::LoggerPop,
            AllocOp::TracerPop => RtFn::TracerPop,
            AllocOp::MeterPop => RtFn::MeterPop,
            AllocOp::TraceSet => RtFn::TraceSet,
            AllocOp::TracePart => RtFn::TracePart,
            AllocOp::TraceFresh => RtFn::TraceFresh,
            AllocOp::SpanPush => return self.host_call(RtFn::SpanPush, args, &[0], d),
            AllocOp::SpanPop => RtFn::SpanPop,
            AllocOp::SpanTop => RtFn::SpanTop,
            AllocOp::RawAlloc => RtFn::Alloc,
            AllocOp::RawTryAlloc => RtFn::TryAlloc,
            AllocOp::RawFree => RtFn::Free,
            AllocOp::RawMove => RtFn::Memmove,
            AllocOp::Push | AllocOp::LoggerPush | AllocOp::TracerPush | AllocOp::MeterPush => {
                let f = match op {
                    AllocOp::Push => RtFn::AllocPush,
                    AllocOp::LoggerPush => RtFn::LoggerPush,
                    AllocOp::TracerPush => RtFn::TracerPush,
                    _ => RtFn::MeterPush,
                };
                let words = self.dyn_words(&args[0])?;
                self.rt_call(f, &words);
                return Ok(());
            }
            AllocOp::PushNone => {
                let zero = self.int(0);
                self.rt_call(RtFn::AllocPush, &[zero, zero]);
                return Ok(());
            }
            AllocOp::Top | AllocOp::LoggerTop | AllocOp::TracerTop | AllocOp::MeterTop => {
                let f = match op {
                    AllocOp::Top => RtFn::AllocTop,
                    AllocOp::LoggerTop => RtFn::LoggerTop,
                    AllocOp::TracerTop => RtFn::TracerTop,
                    _ => RtFn::MeterTop,
                };
                let a = self.addr_of(d)?;
                self.rt_call(f, &[a]);
                return Ok(());
            }
            AllocOp::RangeAdd => {
                let p = self.range_start(&args[0])?;
                let len = self.value(&args[1])?;
                let [data, vt] = self.dyn_words(&args[2])?;
                self.rt_call(RtFn::RangeAdd, &[p, len, data, vt]);
                return Ok(());
            }
            AllocOp::RangeRemove => {
                let p = self.range_start(&args[0])?;
                self.rt_call(RtFn::RangeRemove, &[p]);
                return Ok(());
            }
            AllocOp::RangeOwner => {
                let p = self.range_start(&args[0])?;
                let a = self.addr_of(d)?;
                self.rt_call(RtFn::RangeOwner, &[p, a]);
                return Ok(());
            }
            AllocOp::RangeOwn => {
                let p = self.range_start(&args[0])?;
                let [data, vt] = self.dyn_words(&args[1])?;
                self.rt_call(RtFn::RangeOwn, &[p, data, vt]);
                return Ok(());
            }
        };
        self.host_call(f, args, &[], d)
    }

    /// A `catch` arm's operation `op` (`err.suppressed.1`), its result written to `d`.
    fn catch_op(
        &mut self,
        op: CatchOp,
        args: &[Operand],
        d: &PlaceRef<Self>,
    ) -> Result<(), CompileError> {
        let f = match op {
            CatchOp::Begin => RtFn::CatchBegin,
            CatchOp::End => RtFn::CatchEnd,
            CatchOp::SuppressedCount => RtFn::SuppressedCount,
            CatchOp::NoteCount => RtFn::NoteCount,
            CatchOp::SuppressedAt | CatchOp::NoteAt => {
                let f = match op {
                    CatchOp::SuppressedAt => RtFn::SuppressedAt,
                    _ => RtFn::NoteAt,
                };
                let i = self.value(&args[0])?;
                let a = self.addr_of(d)?;
                self.rt_call(f, &[i, a]);
                return Ok(());
            }
        };
        self.host_call(f, args, &[], d)
    }

    /// A call of the `core` mod's `gpu` module, `op`, into `d` (`gpu.1`): a kernel's WGSL (made
    /// here, kept as text), a value's bytes and its memory, and the runtime's dispatch and
    /// frame.
    fn gpu(
        &mut self,
        op: GpuOp,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef<Self>,
    ) -> Result<(), CompileError> {
        let (db, program) = self.program();
        let kernel = || {
            moddil_gpu::kernel_of(db, program, &targs[0]).ok_or_else(|| {
                let name = op.name();
                format!("`gpu::{name}` of other than a `#[kernel]` named as a value")
            })
        };
        let (f, texts): (RtFn, &[usize]) = match op {
            GpuOp::Start => (RtFn::GpuStart, &[0, 1, 2]),
            GpuOp::Collect => (RtFn::GpuCollect, &[1]),
            GpuOp::Release => (RtFn::GpuRelease, &[]),
            GpuOp::TrapTile => (RtFn::GpuTrapTile, &[]),
            GpuOp::Instance => (RtFn::GpuInstance, &[]),
            GpuOp::InstanceEnd => (RtFn::GpuInstanceEnd, &[]),
            GpuOp::Show => (RtFn::GpuShow, &[0]),
            GpuOp::Source => {
                let text = moddil_gpu::wgsl(db, program, kernel()?, self.layouts_mut())?;
                let w = self.text_const(&text)?;
                return self.write(d, Val::Mem(w));
            }
            GpuOp::Bytes => {
                let size = self.layout(&targs[0])?.size;
                let p = self.value(&args[0])?;
                let n = self.int(i64::from(size));
                let w = self.wide(p, n);
                return self.write(d, Val::Mem(w));
            }
            GpuOp::Memories => {
                let slots = moddil_gpu::memory_slots(db, program, &targs[0], self.layouts_mut())?;
                let n = self.int(slots.len().fit::<i64>());
                return self.write(d, Val::Scalar(n));
            }
            // The `k`th memory of the value: where its slot says, as long as it says. An empty
            // slice, at the value itself, for a `k` that is none.
            GpuOp::Memory => {
                let slots = moddil_gpu::memory_slots(db, program, &targs[0], self.layouts_mut())?;
                let v = self.value(&args[0])?;
                let v = self.as_ptr(v);
                let k = self.value(&args[1])?;
                let mut p = v;
                let mut n = self.int(0);
                for (i, slot) in slots.iter().enumerate() {
                    let is = self.cmp_int(Cmp::Eq, k, i.fit::<i64>());
                    let address = self.load_word(v, slot.address.fit::<u32>());
                    let length = self.load_len(v, slot.length.fit::<u32>());
                    let bytes = self.mul_int(length, i64::from(slot.stride));
                    p = self.pick(is, address, p);
                    n = self.pick(is, bytes, n);
                }
                let w = self.wide(p, n);
                return self.write(d, Val::Mem(w));
            }
            // A byte for each of the value's: 1 for one a kernel reads. Kept with the texts,
            // which it is (of the characters 0 and 1), so one serves every call.
            GpuOp::Crossing => {
                let size = u64::from(self.layout(&targs[0])?.size);
                let word = u64::from(self.wb());
                let layouts = self.layouts_mut();
                let read = moddil_gpu::bytes_read(db, program, &targs[0], layouts, size, word);
                let text: String = read.iter().map(|r| char::from(u8::from(*r))).collect();
                let w = self.text_const(&text)?;
                return self.write(d, Val::Mem(w));
            }
            // The channel the scheduler brings the launch's completion on: its id is the
            // `Receiver`'s, as for a channel the OS feeds.
            GpuOp::Completion => {
                let launch = self.value(&args[0])?;
                let kind = self.int(Kind::Launch as i64);
                let c = self
                    .rt_call(RtFn::OsChannel, &[kind, launch])
                    .expect("a channel");
                return self.handle_into(c, d);
            }
            // A kernel's trap, reported by the GPU as its site (`gpu.trap.1`): trapped here, at
            // the check's own source, in the instance for the tile it names (`gpu.trap.2`).
            GpuOp::Trap => {
                let x = self.value(&args[2])?;
                let y = self.value(&args[3])?;
                self.rt_call(RtFn::GpuInstance, &[x, y]);
                let layouts = self.layouts_mut();
                let (_, sites) = moddil_gpu::wgsl_sites(db, program, kernel()?, layouts)?;
                let site = self.value(&args[1])?;
                let (file, span) = (self.cx().file, self.cx().span);
                for (i, (class, src, range, reason)) in sites.iter().enumerate() {
                    let (hit, next) = (self.new_block(), self.new_block());
                    let is = self.cmp_int(Cmp::Eq, site, i.fit::<i64>());
                    self.branch(is, hit, next);
                    self.begin(hit);
                    match src {
                        Src::File(f) => self.trap_there(*class, *f, *range, reason.clone()),
                        _ => self.trap_there(*class, file, span, reason.clone()),
                    }
                    self.begin(next);
                }
                self.trap(TrapClass::Unreachable, span);
                // It does not return: what follows the call is never reached.
                let after = self.new_block();
                self.begin(after);
                return Ok(());
            }
            GpuOp::Frame => {
                let (p, _) = self.text(&args[0])?;
                self.rt_call(RtFn::GpuFrame, &[p]);
                return Ok(());
            }
        };
        self.host_call(f, args, texts, d)
    }

    /// A call of the `core` mod's `os` module, `op`, into `d` (`os.1`): the runtime's function
    /// for it, with each `&str` and `&[u8]` as its address and length.
    fn os(&mut self, op: OsOp, args: &[Operand], d: &PlaceRef<Self>) -> Result<(), CompileError> {
        let (f, given, gives) = os_call(op);
        let mut vals = Vec::new();
        for a in given.iter().copied() {
            match a {
                Arg::V(k) => vals.push(self.value(&args[k])?),
                Arg::Or0(k) => vals.push(match args.get(k) {
                    Some(a) => self.value(a)?,
                    None => self.int(0),
                }),
                Arg::T(k) => {
                    let (p, n) = self.text(&args[k])?;
                    vals.extend([p, n]);
                }
                Arg::N(n) => vals.push(self.int(n)),
                Arg::Null => vals.push(self.null()),
            }
        }
        match (self.rt_call(f, &vals), gives) {
            (Some(r), Gives::Result) => self.write(d, Val::Scalar(r)),
            (Some(c), Gives::Channel) => self.handle_into(c, d),
            _ => Ok(()),
        }
    }
}

impl<'a, 'db: 'a, E: Emit<'a, 'db>> Hosted<'a, 'db> for E {}
