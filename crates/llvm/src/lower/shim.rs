//! The functions the host and the runtime call, in the platform's C convention: an entry
//! point's trampoline and the drop of its result, and a type's drop glue for the runtime.
//! Each returns a status, catching any exception from the code it calls, so that unwinding
//! never reaches the runtime's frames. What each is called is `moddil-mir`'s to say
//! ([`Shim`]). And what only a built program has: its exit code and the tables a trap is
//! reported from.

use moddil_cast::Fit;
use moddil_mir::CompileError;
use std::sync::Arc;

use moddil_layout::{Data, Pass, Shape, Tag};
use moddil_mir::{Does, Helper, Instance, Rebias, Shim};
use moddil_rt::RtFn;
use moddil_rt::frames::{DEPTH, KEPT};
use moddil_sema::{ClosureTy, Item, LangType, Ty};

use super::{Compiler, Entry, Func, Link, scalar_type};
use crate::ffi::{self, Value};

/// The symbol of the table the runtime unwinds an object's code by, which
/// [`crate::eh::table`] writes from the object once its code is generated.
pub(crate) const FRAMES: &str = "moddil_frames";

/// A shim begun: its task's block, and what the block held as it began.
pub(super) struct Entered {
    task: Value,
    depth: Value,
    kept: Value,
}

impl Compiler<'_> {
    /// Begins a shim the host, the runtime or C calls, before the first call of compiled
    /// code in it: the running task's block, which every function of Moddil code is given,
    /// and which says from here on that its calls' sites are kept in it.
    pub(super) fn enter(&mut self) -> Entered {
        let (f, ty) = self.rt_fn(RtFn::Frames);
        let ir = &self.ir;
        let task = ir.call(ty, f, &[]);
        let depth = ir.load(ir.i32, ir.offset(task, DEPTH as u64), 4);
        let kept_at = ir.offset(task, KEPT as u64);
        let kept = ir.load(ir.i32, kept_at, 4);
        ir.store(ir.i32(1), kept_at, 4);
        Entered { task, depth, kept }
    }

    /// Ends the shim: the block as it was found, however the code it called was left.
    pub(super) fn leave(&self, e: &Entered) {
        let ir = &self.ir;
        ir.store(e.depth, ir.offset(e.task, DEPTH as u64), 4);
        ir.store(e.kept, ir.offset(e.task, KEPT as u64), 4);
    }

    /// In a shim, calls `f` with `vals` after its task's block, its result's bytes stored
    /// at `out` and its error at `err`: the status it returned (0 for a function that
    /// returns none), or the one of the exception it was left by. Ends the shim's function.
    fn call_into(
        &mut self,
        shim: Value,
        f: &Func,
        vals: Vec<Value>,
        out: Value,
        err: Value,
    ) -> Result<(), CompileError> {
        let entered = self.enter();
        let status = self.caught(shim, &entered, f, vals, out, err)?;
        self.leave(&entered);
        self.ir.ret(Some(status));
        Ok(())
    }

    /// In shim `shim`, begun as `entered`, calls `f` with `vals` after its task's block,
    /// its result's bytes stored at `out` and its error at `err`: the status it returned (0
    /// for a function that returns none), or the one of the exception it was left by.
    pub(super) fn caught(
        &mut self,
        shim: Value,
        entered: &Entered,
        f: &Func,
        vals: Vec<Value>,
        out: Value,
        err: Value,
    ) -> Result<Value, CompileError> {
        let pass = self.pass(&f.ret)?;
        let ir = &self.ir;
        let mut all = vec![entered.task];
        all.extend(vals);
        if pass == Pass::Indirect {
            all.push(out);
        }
        if f.status {
            all.push(err);
        }
        let (then, pad, done) = (ir.block(shim), ir.block(shim), ir.block(shim));
        let call = ir.invoke(f.ty, f.f, &all, then, pad);
        ir.attribute_call(call, 1, ir.attribute("swiftself", 0));
        ir.at(then);
        let parts = usize::from(f.status)
            + match &pass {
                Pass::Scalar(_) => 1,
                Pass::Words(ts) => ts.len(),
                Pass::Nothing | Pass::Indirect => 0,
            };
        let part = |k: usize| {
            if parts == 1 {
                call
            } else {
                ir.extract(call, k.fit::<u32>())
            }
        };
        let first = usize::from(f.status);
        match &pass {
            Pass::Scalar(_) => {
                ir.store(part(first), out, 1);
            }
            Pass::Words(ts) => {
                let mut off = 0;
                for (k, t) in ts.iter().enumerate() {
                    ir.store(part(first + k), ir.offset(out, off), 1);
                    off += u64::from(t.bytes());
                }
            }
            Pass::Nothing | Pass::Indirect => {}
        }
        let returned = if f.status { part(0) } else { ir.i8(0) };
        let from = ir.current();
        ir.br(done);
        // Whatever is thrown: its status.
        ir.at(pad);
        let caught = ir.landing_pad(true);
        let thrown = ir.trunc(ir.ptrtoint(ir.extract(caught, 0), ir.i64), ir.i8);
        ir.br(done);
        ir.at(done);
        Ok(ir.phi(ir.i8, &[(returned, from), (thrown, pad)]))
    }

    /// In a shim, calls `f`, which takes nothing, returns nothing and throws nothing.
    fn told(&self, entered: &Entered, f: &Func, args: &[Value]) {
        let ir = &self.ir;
        let mut all = vec![entered.task];
        all.extend_from_slice(args);
        let call = ir.call(f.ty, f.f, &all);
        ir.attribute_call(call, 1, ir.attribute("swiftself", 0));
    }

    /// A task's code, for closure type `c` ([`moddil_rt::TaskFn`]): its body, given the
    /// captures and the argument (a scope's borrow, for a scope's body), its result written
    /// to `out` and an error to `err`.
    pub(super) fn task_tramp(&mut self, c: &ClosureTy) -> Result<Value, CompileError> {
        let key = Ty::Closure(Arc::new(c.clone()));
        let shim = Shim::Task(key.clone());
        if let Some(f) = self.made.shim(&shim) {
            return Ok(f);
        }
        // Named after its closure's body, which is declared first.
        let body = self.declare_once(c)?;
        let name = shim.symbol(self.items, self.declared.names());
        let name = self.fresh(&name);
        let ir = &self.ir;
        let ty = ir.fn_type(ir.i8, &[ir.ptr, ir.i64, ir.ptr, ir.ptr]);
        let back = ir.current();
        let f = self.c_fn(&name, ty, false);
        self.made.add_shim(shim, f);
        // A child task's captures, moved to it, take their `Rc`s' bias as it starts
        // (`rc.task.2`). And a channel's end among them is the task's from then on, and
        // its spawner's no more.
        let rebias = match self.mono.rebias(&key) {
            Some(Rebias::Glue(code)) => Some(self.glue_fn(&code)?),
            _ => None,
        };
        // A spawned task is a span a tracer is told of (`obs.span.5`): the prelude's
        // `__task_begin` before its closure, and `__task_end` after, however it returned.
        let told = match (
            Helper::TaskBegin.func(self.items),
            Helper::TaskEnd.func(self.items),
        ) {
            (Some(begin), Some(end)) if c.params.is_empty() => {
                Some((self.declare_fn(begin, &[])?, self.declare_fn(end, &[])?))
            }
            _ => None,
        };
        let arg_pass = match body.params.get(1) {
            Some(p) => Some((self.pass(p)?, p.clone())),
            None => None,
        };
        self.ir.at(self.ir.block(f));
        let ir = &self.ir;
        let (captures, arg, out, err) = (
            ir.param(f, 0),
            ir.param(f, 1),
            ir.param(f, 2),
            ir.param(f, 3),
        );
        let mut vals = vec![captures];
        // A word, or anything narrower, in the 64 bits of the spec's argument.
        let narrowed = |want: ffi::Type| {
            if want == ir.ptr {
                ir.inttoptr(arg, want)
            } else {
                ir.resize(arg, want, false)
            }
        };
        match &arg_pass {
            None | Some((Pass::Nothing, _)) => {}
            Some((Pass::Scalar(t), p)) => vals.push(narrowed(self.scalar(p, *t))),
            Some((Pass::Words(ts), _)) if ts.len() == 1 => {
                vals.push(narrowed(scalar_type(ir, ts[0])));
            }
            _ => return Err(CompileError::unsupported("a task's argument")),
        }
        let entered = self.enter();
        if let Some(g) = &rebias {
            // Claiming a bias only stores.
            self.told(&entered, g, &[captures]);
        }
        if let Some((begin, _)) = &told {
            self.told(&entered, begin, &[]);
        }
        let status = self.caught(f, &entered, &body, vals, out, err)?;
        if let Some((_, end)) = &told {
            self.told(&entered, end, &[]);
        }
        self.leave(&entered);
        self.ir.ret(Some(status));
        self.ir.at(back);
        Ok(f)
    }

    /// In a function C or the host calls first, in an object a linker links: registers the
    /// table the runtime unwinds this object's code by ([`FRAMES`]), unless it is already.
    /// Code loaded into this process has its table registered as it is loaded.
    pub(super) fn register_frames(&mut self) {
        if self.link != Link::Object {
            return;
        }
        let ir = &self.ir;
        // In a part of the program's code: every part's table, which the object of the
        // program's tables has a function for.
        if self.part.is_some() {
            let fty = ir.fn_type(ir.void, &[]);
            let f = *self
                .register
                .get_or_insert_with(|| ir.function(crate::parts::REGISTER, fty));
            ir.call(fty, f, &[]);
            return;
        }
        let table = *self
            .frames_table
            .get_or_insert_with(|| ir.extern_global(FRAMES));
        let fty = ir.fn_type(ir.void, &[ir.ptr]);
        let f = *self
            .register
            .get_or_insert_with(|| ir.function("moddil_rt_register_frames", fty));
        ir.call(fty, f, &[table]);
    }

    /// `moddil_unwind_table`, which a built program registers as it starts: of no
    /// functions, since the runtime unwinds LLVM's code by its frames' table instead.
    pub(crate) fn no_unwind_table(&mut self) {
        self.emit(&Data::new(vec![0; 8], 8).named("moddil_unwind_table"));
        // And of no other object (`moddil_cranelift`'s objects, a mod's code each, have them).
        self.emit(&Data::new(vec![0; 8], 8).named("moddil_unwind_tables"));
    }

    /// The type of a shim that takes `n` addresses and returns a status.
    fn status_fn(&self, n: usize) -> ffi::Type {
        self.ir.fn_type(self.ir.i8, &vec![self.ir.ptr; n])
    }

    /// `fn(out: *mut u8, err: *mut u8) -> i8`, in the platform's C convention: calls
    /// `target`, storing its result's bytes at `out`, or its error at `err`.
    fn trampoline(&mut self, target: &Func, k: usize) -> Result<String, CompileError> {
        let shim = Shim::Entry(self.roots[k].clone(), k);
        let name = shim.symbol(self.items, self.declared.names());
        let f = self.c_fn(&name, self.status_fn(2), true);
        self.ir.at(self.ir.block(f));
        self.register_frames();
        let (out, err) = (self.ir.param(f, 0), self.ir.param(f, 1));
        // Each parameter (a root capability) zero.
        let mut vals = Vec::new();
        for p in &target.params {
            match self.pass(p)? {
                Pass::Nothing => {}
                Pass::Scalar(t) => vals.push(self.ir.zero(self.scalar(p, t))),
                Pass::Words(ts) => {
                    vals.extend(
                        ts.into_iter()
                            .map(|t| self.ir.zero(scalar_type(&self.ir, t))),
                    );
                }
                Pass::Indirect => {
                    let size = self.layouts.of(p)?.size;
                    let ir = &self.ir;
                    let a = ir.slot(ir.current(), u64::from(size), 16);
                    ir.memset(a, ir.i8(0), ir.i64(i64::from(size)));
                    vals.push(a);
                }
            }
        }
        self.call_into(f, target, vals, out, err)?;
        Ok(name)
    }

    /// `fn(out: *mut u8) -> i8`, in the platform's C convention: drops the entry's result,
    /// of type `ret`, at `out`.
    fn drop_result(&mut self, ret: &Ty, k: usize) -> Result<String, CompileError> {
        let shim = Shim::EntryDrop(ret.clone(), k);
        let name = shim.symbol(self.items, self.declared.names());
        let glue = match self.mono.shim(&shim) {
            Does::Drop(Some(_)) => Some(self.glue(ret)?),
            _ => None,
        };
        let f = self.c_fn(&name, self.status_fn(1), true);
        self.define_drop(f, glue.as_ref())?;
        Ok(name)
    }

    /// `fn(*mut T) -> i8` in the platform's C convention, for the runtime: `ty`'s drop glue.
    pub(super) fn c_drop(&mut self, ty: &Ty) -> Result<Value, CompileError> {
        let shim = Shim::Drop(ty.clone());
        if let Some(f) = self.made.shim(&shim) {
            return Ok(f);
        }
        // Named after the type's glue, which is declared first.
        let glue = self.glue(ty)?;
        let name = shim.symbol(self.items, self.declared.names());
        let name = self.fresh(&name);
        let back = self.ir.current();
        let f = self.c_fn(&name, self.status_fn(1), false);
        self.made.add_shim(shim, f);
        self.define_drop(f, Some(&glue))?;
        self.ir.at(back);
        Ok(f)
    }

    /// Defines function `f`, a `fn(*mut T) -> i8`, as a call of drop glue `glue` on the
    /// value its parameter points to: its status, or 0 for a value with nothing to drop.
    fn define_drop(&mut self, f: Value, glue: Option<&Func>) -> Result<(), CompileError> {
        self.ir.at(self.ir.block(f));
        let at = self.ir.param(f, 0);
        match glue {
            // Glue cannot fail: its status is an exception's, or 0.
            Some(g) => self.call_into(f, g, vec![at], self.ir.null(), self.ir.null()),
            None => {
                self.ir.ret(Some(self.ir.i8(0)));
                Ok(())
            }
        }
    }

    /// Compiles what `entries` (tests, or functions without parameters) reach: each one's
    /// trampoline and what drops its result.
    pub(crate) fn build(&mut self, entries: &[Item]) -> Result<Vec<Entry>, CompileError> {
        self.begin();
        let mut pending = Vec::new();
        for (k, &item) in entries.iter().enumerate() {
            self.roots.push(Instance::new(item, Vec::new()));
            let target = match item {
                Item::Test(_) => self.declare(&Instance::new(item, Vec::new()))?,
                Item::Fn(f) => {
                    let target = self.declare_fn(f, &[])?;
                    let roots = (target.params.iter())
                        .all(|p| matches!(p, Ty::Adt(a, ..) if self.items.adts[*a].root));
                    if !roots {
                        return Err(CompileError::unsupported("an entry point with parameters"));
                    }
                    target
                }
                Item::Closure(..) => {
                    return Err(CompileError::unsupported("a closure as an entry point"));
                }
            };
            let drop_result = self.drop_result(&target.ret, k)?;
            let errors = self.errors_of(item)?;
            pending.push((target, drop_result, errors));
        }
        self.compile_queued()?;
        let mut made = Vec::new();
        for (k, (target, drop_result, errors)) in pending.into_iter().enumerate() {
            made.push(Entry {
                entry: self.trampoline(&target, k)?,
                drop_result,
                ret: target.ret,
                errors,
            });
        }
        // A shim's glue, declared as the shim was made.
        self.compile_queued()?;
        Ok(made)
    }

    // ----- what a built program has ----------------------------------------------------------

    /// `moddil_exit_code(out) -> i32`, for a built program: `main`'s result at `out` as the
    /// process's exit code (`main.exit.1`): 0 for `()`, an `ExitCode`'s `sysexits.h` number,
    /// or `Other(n)`'s `n`, and 0 for any other result, which the program prints as
    /// `moddil run` does: the data `moddil_result_size` (its size) and
    /// `moddil_result_types` (the length of a `moddil_show::Types` table, the result's
    /// index in it, and the table; a length of 0 for `()` and `ExitCode`, which are not
    /// printed).
    pub(crate) fn exit_code(&mut self, ret: &Ty) -> Result<(), CompileError> {
        let exit = self.prelude_ty(LangType::ExitCode)?;
        let shown = *ret != Ty::Unit && ret.adt() != exit.adt();
        let size = self.layouts.of(ret).map_or(0, |l| u64::from(l.size));
        let mut types = Vec::new();
        if shown {
            let (table, root) = moddil_backend::show::Show::new(
                self.items,
                self.made.dyn_types(),
                self.layouts.word(),
            )
            .table(ret);
            let bytes = table.encode();
            types.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
            types.extend_from_slice(&u64::from(root).to_le_bytes());
            types.extend_from_slice(&bytes);
        } else {
            types.extend_from_slice(&0u64.to_le_bytes());
        }
        for (name, bytes) in [
            ("moddil_result_size", size.to_le_bytes().to_vec()),
            ("moddil_result_types", types),
        ] {
            self.emit(&Data::new(bytes, 8).named(name));
        }
        let fty = self.ir.fn_type(self.ir.i32, &[self.ir.ptr]);
        let f = self.c_fn("moddil_exit_code", fty, true);
        let l = self.layouts.of(&exit)?;
        let ir = &self.ir;
        ir.at(ir.block(f));
        let out = ir.param(f, 0);
        let code = if *ret == Ty::Unit || shown {
            ir.i32(0)
        } else {
            let Shape::Enum {
                tag: Tag::Direct { offset, ty },
                variants,
            } = &l.shape
            else {
                return Err(CompileError::unsupported("the prelude's `ExitCode`"));
            };
            let t = ir.load(scalar_type(ir, *ty), ir.offset(out, u64::from(*offset)), 1);
            let d = ir.resize(t, ir.i32, false);
            // The code each variant names; `Other(n)` its `n`.
            let other = variants.len() - 1;
            let at = variants[other].first().map_or(0, |f| f.0);
            let n = ir.load(ir.i64, ir.offset(out, u64::from(at)), 1);
            let mut code = ir.trunc(n, ir.i32);
            for (k, c) in moddil_sema::EXIT_CODES.iter().enumerate() {
                let is = ir.icmp(ffi::int::EQ, d, ir.i32(k.fit::<u32>()));
                code = ir.select(is, ir.i32(*c as u32), code);
            }
            code
        };
        ir.ret(Some(code));
        Ok(())
    }

    /// The tables a built program reports a trap from.
    pub(crate) fn site_tables(&mut self, files: &[(String, String)]) {
        for table in moddil_mir::site_tables(&self.sites, files) {
            let table = table
                .map(
                    |_: std::convert::Infallible| -> Result<Value, CompileError> { unreachable!() },
                )
                .expect("a table without addresses");
            self.emit(&table);
        }
    }

    /// `moddil_run_options`: whether a built `main`'s tasks run under the parallel runtime,
    /// and its workers (0 for one a core).
    pub(crate) fn run_options(&mut self, parallel: bool, workers: Option<usize>) {
        let mut words = u64::from(parallel).to_le_bytes().to_vec();
        words.extend_from_slice(&(workers.unwrap_or(0) as u64).to_le_bytes());
        words.push(0);
        self.emit(&Data::new(words, 8).named("moddil_run_options"));
    }
}
