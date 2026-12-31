//! One MIR body lowered ([`Lower`]): its frame and blocks, its statements and terminators,
//! and how it is left by a trap or by unwinding.

use std::sync::Arc;

use moddil_layout::{Layout, Pass, Shape, pass_of};
use moddil_mir::{
    Body, Code, Instance, Local, Place, Rvalue, Site, Statement, Terminator, TrapClass,
};
use moddil_native::Threads;
use moddil_rt::frames::{DEPTH, SITES};
use moddil_rt::unwind::{ABORT, UNWIND};
use moddil_rt::{RtData, RtFn};
use moddil_sema::{Item, Ty};
use moddil_syntax::TextRange;

use super::{Compiler, Func, scalar_type};
use crate::ffi::{self, Block, Value};

/// A place, found: where it is and its type.
pub(super) struct PlaceRef {
    /// A field of a packed struct (`num.packed.1`): the struct's place, and the field's
    /// lowest bit in it.
    pub(super) bits: Option<(Box<PlaceRef>, u32)>,
    /// Its address: for a value without bytes, one that is never read.
    pub(super) addr: Value,
    pub(super) ty: Ty,
    /// After a `Downcast`: the variant its fields are of.
    pub(super) variant: Option<u32>,
    /// For an unsized place (`str`, `[T]`, `dyn Trait`): its length (an `i64`), or its
    /// vtable.
    pub(super) meta: Option<Value>,
    /// For a `[dyn Trait]` place: its elements' vtable.
    pub(super) vtable: Option<Value>,
}

impl PlaceRef {
    /// The place of a `ty` at `addr`.
    pub(super) fn at(addr: Value, ty: Ty) -> PlaceRef {
        PlaceRef {
            bits: None,
            addr,
            ty,
            variant: None,
            meta: None,
            vtable: None,
        }
    }
}

/// A value, as an operand gives it.
#[derive(Clone, Copy)]
pub(super) enum Val {
    /// `()` or another value without bytes.
    Unit,
    /// A scalar: an integer (a `bool` is an `i8`), a float, or a `ptr`.
    Scalar(Value),
    /// An aggregate, at this address.
    Mem(Value),
}

/// One body being lowered.
pub(super) struct Lower<'a, 'db> {
    pub(super) c: &'a mut Compiler<'db>,
    pub(super) body: &'a Body,
    /// The instance's type arguments, which a `const { }` block's value is computed for.
    pub(super) targs: &'a [Ty],
    /// The function being built.
    pub(super) f: Value,
    pub(super) file: u32,
    /// Whether it is `#[track_caller]`, the prelude's or derived code.
    pub(super) tracked: bool,
    closure: bool,
    /// Whether its loops and calls are safe points.
    safe_points: bool,
    /// Where the terminator being lowered is.
    pub(super) span: TextRange,
    /// The function's first block, which only makes the frame's slots.
    entry: Block,
    /// The running task's block.
    pub(super) task: Value,
    /// Each local's address.
    pub(super) locs: Vec<Value>,
    /// Each local's layout ([`Body::layouts`]).
    pub(super) frame: Vec<Arc<Layout>>,
    /// Each MIR block's block (`None` for one nothing reaches).
    blocks: Vec<Option<Block>>,
    /// Where an error this body raises goes.
    err_ptr: Option<Value>,
    /// Whether the function returns a status.
    status: bool,
    /// How deep the task's calls were as this frame began, in a body with cleanup code.
    depth: Option<Value>,
    /// For each cleanup block an exception lands at, its landing pad.
    landings: Vec<(usize, Block)>,
    /// The block and statement being lowered.
    pub(super) point: (usize, usize),
    /// For each block, the call put in place that it is of ([`Body::inlined`]), if any.
    put_in: Vec<Option<u32>>,
    /// Where the call is, if the block being lowered is of a call put in place.
    pub(super) in_call: Option<TextRange>,
}

impl Compiler<'_> {
    /// Compiles `code`'s body as function `func`.
    pub(super) fn body_of(&mut self, code: &Code, func: &Func) -> Result<(), String> {
        let body = self.mono.code(code).ok_or("a program with errors")?;
        // Glue is the lowering's own: it checks for preemption nowhere.
        let (targs, closure, bounded): (&[Ty], bool, bool) = match code {
            Code::Item(Instance { item, targs }) => (
                targs,
                matches!(item, Item::Closure(..)),
                matches!(item, Item::Fn(f) if self.items.fns[*f as usize].bounded),
            ),
            Code::Drop(_)
            | Code::Rebias(_)
            | Code::Shared(_)
            | Code::AnonThunk(..)
            | Code::KeptThunk(..) => (&[], false, true),
            Code::CallOnce(_) => (&[], true, true),
        };
        let safe_points = self.threads == Threads::Many && !bounded;
        let entry = self.ir.block(func.f);
        let task = self.ir.param(func.f, 0);
        let mut lw = Lower {
            body: &body,
            targs,
            f: func.f,
            file: body.src.file().unwrap_or(0),
            tracked: body.track_caller || !body.src.is_file(),
            closure,
            safe_points,
            span: TextRange::default(),
            entry,
            task,
            locs: Vec::new(),
            frame: Vec::new(),
            blocks: Vec::new(),
            err_ptr: None,
            status: func.status,
            depth: None,
            landings: Vec::new(),
            point: (0, 0),
            put_in: body.inlined_at(),
            in_call: None,
            c: self,
        };
        lw.function()
    }
}

impl Lower<'_, '_> {
    pub(super) fn layout(&mut self, ty: &Ty) -> Result<Arc<Layout>, String> {
        self.c.layouts.of(ty)
    }

    /// A slot of the frame for a value laid out as `l`.
    pub(super) fn slot(&mut self, l: &Layout) -> Value {
        self.c
            .ir
            .slot(self.entry, u64::from(l.size), l.align.max(8))
    }

    /// A slot of `size` bytes, 8-byte aligned.
    pub(super) fn scratch(&mut self, size: u32) -> Value {
        self.c.ir.slot(self.entry, u64::from(size), 8)
    }

    /// A new block of the function.
    pub(super) fn new_block(&self) -> Block {
        self.c.ir.block(self.f)
    }

    /// Whether `v`, an `i8` that is a `bool`, is true: an `i1`.
    pub(super) fn truth(&self, v: Value) -> Value {
        let ir = &self.c.ir;
        ir.icmp(ffi::int::NE, v, ir.zero(ir.type_of(v)))
    }

    /// The `i1` `v` as a `bool`, an `i8`.
    pub(super) fn boolean(&self, v: Value) -> Value {
        self.c.ir.zext(v, self.c.ir.i8)
    }

    /// The address of a value without bytes, aligned to `align`: nothing is read there.
    pub(super) fn dangling(&self, align: u32) -> Value {
        self.c.ir.address(align.max(1) as usize)
    }

    fn function(&mut self) -> Result<(), String> {
        let ir_param = |c: &Compiler<'_>, f: Value, k: usize| c.ir.param(f, k);
        let start = self.new_block();
        self.c.ir.at(start);
        self.frame = self.body.layouts(&mut self.c.layouts)?;
        // The task's block is parameter 0.
        let mut k = 1;
        for i in 0..self.body.locals.len() {
            let layout = self.frame[i].clone();
            let arg = (1..=self.body.arg_count).contains(&i);
            let ty = self.body.locals[i].ty.clone();
            let loc = if self.closure && i == 1 {
                // A closure works on its captures where they are.
                k += 1;
                ir_param(self.c, self.f, k - 1)
            } else if layout.size == 0 || matches!(layout.shape, Shape::Empty) {
                self.dangling(layout.align)
            } else if arg {
                match pass_of(&layout) {
                    Pass::Nothing => self.dangling(layout.align),
                    // The caller's copy is the parameter's own.
                    Pass::Indirect => {
                        k += 1;
                        ir_param(self.c, self.f, k - 1)
                    }
                    Pass::Scalar(_) => {
                        let at = self.slot(&layout);
                        let v = ir_param(self.c, self.f, k);
                        k += 1;
                        self.c.ir.store(v, at, layout.align);
                        at
                    }
                    Pass::Words(ts) => {
                        let at = self.slot(&layout);
                        let mut off = 0;
                        for t in ts {
                            let v = ir_param(self.c, self.f, k);
                            k += 1;
                            let to = self.c.ir.offset(at, off);
                            self.c.ir.store(v, to, 1);
                            off += u64::from(t.bytes());
                        }
                        at
                    }
                }
            } else {
                let _ = &ty;
                self.slot(&layout)
            };
            self.locs.push(loc);
        }
        // A result returned through a pointer is written where the caller says.
        if pass_of(&self.frame[0]) == Pass::Indirect {
            self.locs[0] = ir_param(self.c, self.f, k);
            k += 1;
        }
        // Where an error goes, the last parameter of a function that returns a status.
        if self.status {
            self.err_ptr = Some(ir_param(self.c, self.f, k));
        }
        if !self.body.cleanups.is_empty() {
            let at = self.c.ir.offset(self.task, DEPTH as u64);
            self.depth = Some(self.c.ir.load(self.c.ir.i32, at, 4));
        }
        for r in self.reachable() {
            let block = r.then(|| self.new_block());
            self.blocks.push(block);
        }
        let first = self.block(0)?;
        self.c.ir.br(first);
        for i in 0..self.body.blocks.len() {
            let bb = &self.body.blocks[i];
            let Some(block) = self.blocks[i] else {
                continue;
            };
            self.c.ir.at(block);
            // A call put in place is counted as any call is: where it begins, and taken off
            // where it returns (`crates/mir`: `inline`).
            let call = self.put_in[i].map(|k| &self.body.inlined[k as usize]);
            self.in_call = call.map(|c| c.call);
            if let Some(call) = call.filter(|c| c.entry() == i) {
                self.point = (i, 0);
                self.count_call(call.call)?;
            } else if call.is_some_and(|c| c.exit() == i) {
                self.uncount();
            }
            for (k, s) in bb.statements.iter().enumerate() {
                self.point = (i, k);
                self.statement(s)?;
            }
            self.point = (i, bb.statements.len());
            self.terminator(&bb.terminator, bb.terminator_span)?;
        }
        // Where an exception lands: the calls of the frames it left are over.
        for (cleanup, pad) in std::mem::take(&mut self.landings) {
            self.c.ir.at(pad);
            self.c.ir.landing_pad(false);
            let depth = self.depth.ok_or("cleanup code in a body without any")?;
            let at = self.c.ir.offset(self.task, DEPTH as u64);
            self.c.ir.store(depth, at, 4);
            let to = self.block(cleanup)?;
            self.c.ir.br(to);
        }
        self.c.ir.at(self.entry);
        self.c.ir.br(start);
        Ok(())
    }

    /// Where an exception from a call at the point being lowered lands: a pad that writes
    /// back the depth of calls this frame began with, then runs the point's cleanup code; or
    /// nowhere in this frame, if the point has none.
    pub(super) fn landing(&mut self) -> Option<Block> {
        let cleanup = self.cleanup_index()?;
        if let Some(&(_, pad)) = self.landings.iter().find(|(c, _)| *c == cleanup) {
            return Some(pad);
        }
        let pad = self.new_block();
        self.landings.push((cleanup, pad));
        Some(pad)
    }

    /// Which blocks control can reach, or unwinding (cleanup code).
    fn reachable(&self) -> Vec<bool> {
        let mut seen = vec![false; self.body.blocks.len()];
        let mut todo: Vec<usize> = (0..self.body.blocks.len())
            .filter(|&b| self.body.blocks[b].cleanup)
            .collect();
        todo.push(0);
        while let Some(b) = todo.pop() {
            if !std::mem::replace(&mut seen[b], true) {
                let next = self.body.blocks[b].terminator.successors();
                todo.extend(next.into_iter().map(|b| b.index()));
            }
        }
        seen
    }

    pub(super) fn block(&self, b: usize) -> Result<Block, String> {
        self.blocks[b].ok_or_else(|| "unwinding".to_string())
    }

    /// Calls the runtime's function `f` with `args`: its result, if it gives one.
    pub(super) fn rt_call(&mut self, f: RtFn, args: &[Value]) -> Option<Value> {
        let (func, ty) = self.c.rt_fn(f);
        // Each argument as the runtime takes it: an address as a number or a number as
        // one, and a narrower number widened.
        let ir = &self.c.ir;
        let args: Vec<Value> = (args.iter().zip(f.params()))
            .map(|(a, p)| {
                let (have, want) = (ir.type_of(*a), self.c.abi_type(*p));
                if have == want {
                    *a
                } else if have == ir.ptr || want == ir.ptr {
                    self.as_type(*a, want)
                } else {
                    ir.resize(*a, want, false)
                }
            })
            .collect();
        let call = ir.call(ty, func, &args);
        f.result().map(|_| call)
    }

    // ----- statements ------------------------------------------------------------------------

    fn statement(&mut self, s: &Statement) -> Result<(), String> {
        match s {
            Statement::Assign(place, r) => self.assign(place, r)?,
            Statement::Suppressed(e) => {
                // A copy of the error, tagged, in memory the runtime keeps, with what drops
                // it and its members' `Error` vtables (`err.suppressed.1`).
                let ty = self.operand_ty(e)?;
                let set = match &ty {
                    t @ Ty::Errors(_) => t.clone(),
                    t => Ty::Errors(Arc::from([t.clone()])),
                };
                let v = self.operand(e)?;
                let room = self.error_room(&set)?;
                let size = self.c.ir.i64(i64::from(room));
                let align = self.c.ir.i64(16);
                let data = self
                    .rt_call(RtFn::Alloc, &[size, align])
                    .expect("an address");
                self.write_error(data, v, &ty)?;
                let glue = self.drop_fn(&set)?;
                let table = self.c.error_vtables(&set)?;
                self.rt_call(RtFn::Suppressed, &[data, size, align, glue, table]);
            }
            Statement::Trace { step, range, note } => {
                let site = self.c.site(Site::Trace(self.file, *range, None));
                let site = self.c.ir.i32(site);
                let start = self.c.ir.i8(step.code());
                // The note's text, a `&str`: its address and length (none: null).
                let (np, nn) = match note {
                    Some(n) => self.text(n)?,
                    None => (self.c.ir.null(), self.c.ir.i64(0)),
                };
                self.rt_call(RtFn::Trace, &[site, start, np, nn]);
            }
            Statement::Assert {
                cond,
                expected,
                trap,
                range,
                parts,
            } => {
                let c = self.value(cond)?;
                let c = self.truth(c);
                let (ok, fail) = (self.new_block(), self.new_block());
                if *expected {
                    self.c.ir.cond_br(c, ok, fail);
                } else {
                    self.c.ir.cond_br(c, fail, ok);
                }
                self.c.ir.at(fail);
                // Each part of the condition, with its value if it was evaluated, for the
                // report.
                for (k, p) in parts.iter().enumerate() {
                    let Val::Scalar(evaluated) = self.read_local(p.evaluated)? else {
                        continue;
                    };
                    let (yes, no, next) = (self.new_block(), self.new_block(), self.new_block());
                    let evaluated = self.truth(evaluated);
                    self.c.ir.cond_br(evaluated, yes, no);
                    self.c.ir.at(yes);
                    let r = self.place(&p.value)?;
                    let ty = r.ty.clone();
                    let v = self.read(&r)?;
                    let addr = self.spilled(v, &ty)?;
                    let site = self.c.site(Site::Part(p.range, Some(ty), k == 0));
                    self.observe_call(site, addr);
                    self.c.ir.br(next);
                    self.c.ir.at(no);
                    let site = self.c.site(Site::Part(p.range, None, k == 0));
                    let null = self.c.ir.null();
                    self.observe_call(site, null);
                    self.c.ir.br(next);
                    self.c.ir.at(next);
                }
                self.trap(*trap, *range)?;
                self.c.ir.at(ok);
            }
            Statement::Assume { .. }
            | Statement::Read(_)
            | Statement::StorageDead(_)
            | Statement::AllocTaint { .. }
            | Statement::Destructure(_) => {}
            Statement::Observe { range, value } => {
                let ty = self.operand_ty(value)?;
                let v = self.operand(value)?;
                let addr = self.spilled(v, &ty)?;
                let site = self.c.site(Site::Observe(self.file, *range, ty));
                self.observe_call(site, addr);
            }
        }
        Ok(())
    }

    /// The address of value `v` of type `ty`: its memory, a slot it is stored in, or null
    /// for one without bytes.
    pub(super) fn spilled(&mut self, v: Val, ty: &Ty) -> Result<Value, String> {
        Ok(match v {
            Val::Mem(a) => a,
            Val::Scalar(x) => {
                let l = self.layout(ty)?;
                let a = self.slot(&l);
                self.c.ir.store(x, a, l.align);
                a
            }
            Val::Unit => self.c.ir.null(),
        })
    }

    /// Hands the value at `addr` to the run's observer, for `site`.
    fn observe_call(&mut self, site: u32, addr: Value) {
        let site = self.c.ir.i32(site);
        self.rt_call(RtFn::Observe, &[site, addr]);
    }

    // ----- terminators -----------------------------------------------------------------------

    /// Before a jump to one of `targets`: if one is a loop's back-edge (a block at or before
    /// this one), a look at the limit word, calling the runtime to give way when it is 0.
    fn safe_point(&mut self, targets: &[usize]) {
        if !self.safe_points || self.in_call.is_some() || targets.iter().all(|&t| t > self.point.0)
        {
            return;
        }
        let ir = &self.c.ir;
        let (slow, on) = (ir.block(self.f), ir.block(self.f));
        let at = self.c.rt_word(RtData::Limit);
        let ir = &self.c.ir;
        let limit = ir.load(ir.i32, at, 4);
        let zero = ir.icmp(ffi::int::EQ, limit, ir.i32(0));
        ir.cond_br(zero, slow, on);
        ir.at(slow);
        self.rt_call(RtFn::SafePoint, &[]);
        self.c.ir.br(on);
        self.c.ir.at(on);
    }

    /// In a body whose calls are safe points: the address of the word they compare their
    /// depth with.
    fn limit(&mut self) -> Option<Value> {
        self.safe_points.then(|| self.c.rt_word(RtData::Limit))
    }

    fn terminator(&mut self, t: &Terminator, span: TextRange) -> Result<(), String> {
        self.span = span;
        match t {
            Terminator::Goto(b) => {
                self.safe_point(&[b.index()]);
                let b = self.block(b.index())?;
                self.c.ir.br(b);
            }
            Terminator::SwitchBool { cond, then, else_ } => {
                self.safe_point(&[then.index(), else_.index()]);
                let c = self.value(cond)?;
                let c = self.truth(c);
                let (y, n) = (self.block(then.index())?, self.block(else_.index())?);
                self.c.ir.cond_br(c, y, n);
            }
            Terminator::Return => self.ret()?,
            Terminator::Trap(class, _) => self.trap(*class, span)?,
            // Where a correct program never is: the run ends, which runs no cleanup.
            Terminator::Unreachable => self.raise(ABORT),
            Terminator::Drop {
                place,
                target,
                glue_only,
            } => {
                if *glue_only {
                    return Err("a drop of a value's fields alone".to_string());
                }
                self.drop_place(place)?;
                let b = self.block(target.index())?;
                self.c.ir.br(b);
            }
            Terminator::Call {
                callee,
                args,
                dest,
                target,
                on_error,
                range,
                ..
            } => {
                let site = if *range == TextRange::default() {
                    span
                } else {
                    *range
                };
                self.call(callee, args, dest, *target, on_error.clone(), site)?;
            }
            Terminator::Select {
                arms,
                chosen,
                target,
                range,
            } => {
                let d = self.place(chosen)?;
                self.select(arms, &d, *range)?;
                let b = self.block(target.index())?;
                self.c.ir.br(b);
            }
            Terminator::Fail(e) => {
                let ty = self.operand_ty(e)?;
                if ty == Ty::Never {
                    // No value has this type, so nothing gets here.
                    self.raise(ABORT);
                } else {
                    let v = self.operand(e)?;
                    let to = self.err_ptr.ok_or("an error with nowhere to go")?;
                    self.write_error(to, v, &ty)?;
                    let site = self.c.site(Site::Fail(self.file, span));
                    let site = self.c.ir.i32(site);
                    self.rt_call(RtFn::FailAt, &[site]);
                    self.return_failed()?;
                }
            }
            // Unwinding goes on in the caller.
            Terminator::Resume => self.raise(UNWIND),
            // `escape v` (`expr.escape.1`): the value into the function's slot, under the
            // escape lock and only if it is still `None`, then this frame unwinds.
            Terminator::Escape { slot, value } => {
                self.rt_call(RtFn::EscapeLock, &[]);
                let target = self.place(slot)?;
                let d = self.discriminant(&target)?;
                let none = self.c.ir.icmp(ffi::int::EQ, d, self.c.ir.i64(0));
                let (write, after) = (self.new_block(), self.new_block());
                self.c.ir.cond_br(none, write, after);
                self.c.ir.at(write);
                self.assign(slot, &Rvalue::Use(value.clone()))?;
                self.c.ir.br(after);
                self.c.ir.at(after);
                self.rt_call(RtFn::EscapeUnlock, &[]);
                self.unwind();
            }
        }
        Ok(())
    }

    /// The value a function returns: its status, if it returns one, and `parts` of its
    /// result.
    fn give(&mut self, status: Option<u8>, parts: &[Value]) {
        let ir = &self.c.ir;
        let mut all = Vec::new();
        if let Some(s) = status {
            all.push(ir.i8(s));
        }
        all.extend_from_slice(parts);
        match all.len() {
            0 => ir.ret(None),
            1 => ir.ret(Some(all[0])),
            _ => {
                let types: Vec<_> = all.iter().map(|v| ir.type_of(*v)).collect();
                let mut agg = ir.undef(ir.tuple(&types));
                for (k, v) in all.iter().enumerate() {
                    agg = ir.insert(agg, *v, k as u32);
                }
                ir.ret(Some(agg));
            }
        }
    }

    fn ret(&mut self) -> Result<(), String> {
        let ty = self.body.locals[0].ty.clone();
        let pass = self.c.pass(&ty)?;
        let r = self.place(&Place::local(Local(0)))?;
        let mut parts = Vec::new();
        match pass {
            Pass::Scalar(_) => match self.read(&r)? {
                Val::Scalar(v) => parts.push(v),
                _ => return Err("a result without a value".to_string()),
            },
            Pass::Words(ts) => {
                let mut off = 0;
                for t in ts {
                    let at = self.c.ir.offset(r.addr, off);
                    parts.push(self.c.ir.load(scalar_type(&self.c.ir, t), at, 1));
                    off += u64::from(t.bytes());
                }
            }
            // A result returned through a pointer is already where the caller wants it.
            Pass::Nothing | Pass::Indirect => {}
        }
        let status = self.status.then_some(0);
        self.give(status, &parts);
        Ok(())
    }

    /// Returns status 2, failed, with a result the caller does not read.
    fn return_failed(&mut self) -> Result<(), String> {
        let ty = self.body.locals[0].ty.clone();
        let mut parts = Vec::new();
        match self.c.pass(&ty)? {
            Pass::Scalar(s) => parts.push(self.c.ir.zero(self.c.scalar(&ty, s))),
            Pass::Words(ts) => {
                for t in ts {
                    parts.push(self.c.ir.zero(scalar_type(&self.c.ir, t)));
                }
            }
            Pass::Nothing | Pass::Indirect => {}
        }
        self.give(Some(2), &parts);
        Ok(())
    }

    // ----- traps and unwinding ---------------------------------------------------------------

    /// Ends the block by throwing an exception of `status` from this frame: [`ABORT`], a
    /// trap that ends the run, which runs no cleanup; or [`UNWIND`], unwinding on in the
    /// caller.
    pub(super) fn raise(&mut self, status: u8) {
        let (f, ty) = self.c.raise_fn();
        let ir = &self.c.ir;
        ir.call(ty, f, &[ir.i8(status)]);
        ir.unreachable();
    }

    /// The index of the cleanup block that unwinding from the point being lowered runs, if
    /// it does anything but unwind on in the caller.
    fn cleanup_index(&self) -> Option<usize> {
        if self.body.cleanups.is_empty() {
            return None;
        }
        let (b, k) = self.point;
        let mut target = self.body.cleanup_at(b, k).index();
        // A block that only resumes in the caller does nothing.
        loop {
            let bb = &self.body.blocks[target];
            match bb.terminator {
                Terminator::Goto(next) if bb.statements.is_empty() => target = next.index(),
                Terminator::Resume if bb.statements.is_empty() => return None,
                _ => break,
            }
        }
        self.blocks.get(target).copied().flatten().map(|_| target)
    }

    fn cleanup(&self) -> Option<Block> {
        self.cleanup_index().and_then(|b| self.blocks[b])
    }

    /// Ends the block by unwinding from the point being lowered: its cleanup code, which
    /// ends by unwinding on in the caller; or, with none, on in the caller from here.
    pub(super) fn unwind(&mut self) {
        match self.cleanup() {
            Some(block) => self.c.ir.br(block),
            None => self.raise(UNWIND),
        }
    }

    /// Ends the block after a status other than 0 or 2: 3 unwinds from here, anything else
    /// (a trap) ends the run.
    pub(super) fn not_returned(&mut self, status: Value) {
        let ir = &self.c.ir;
        let is = ir.icmp(ffi::int::EQ, status, ir.i8(3));
        let (unwind, abort) = (ir.block(self.f), ir.block(self.f));
        ir.cond_br(is, unwind, abort);
        ir.at(unwind);
        self.unwind();
        self.c.ir.at(abort);
        self.raise(ABORT);
    }

    /// Goes on after `status` if it is 0; otherwise passes it on, as
    /// [`Lower::not_returned`].
    pub(super) fn passed_on(&mut self, status: Value) {
        let ir = &self.c.ir;
        let (ok, not) = (ir.block(self.f), ir.block(self.f));
        let zero = ir.icmp(ffi::int::EQ, status, ir.i8(0));
        ir.cond_br(zero, ok, not);
        ir.at(not);
        self.not_returned(status);
        self.c.ir.at(ok);
    }

    /// Ends the block with a trap of kind `class` at `range`.
    pub(super) fn trap(&mut self, class: TrapClass, range: TextRange) -> Result<(), String> {
        let (file, range) = match self.in_call {
            Some(call) => (self.file, call),
            None => (self.file, range),
        };
        self.trap_there(class, file, range)
    }

    /// Ends the block with a trap of kind `class` at `range` of `file`.
    pub(super) fn trap_there(
        &mut self,
        class: TrapClass,
        file: u32,
        range: TextRange,
    ) -> Result<(), String> {
        // A broken precondition is the caller's, wherever it is checked: but the code of a
        // call put in place has its caller's place already, the call's.
        let tracked = self.tracked || (class == TrapClass::Precondition && self.in_call.is_none());
        // A trap no isolated scope takes says so in its site's top bit.
        let mut n = self.c.site(Site::Trap(class, file, range));
        if class.ends_the_program() {
            n |= moddil_rt::UNCONTAINED;
        }
        let rt = if tracked {
            RtFn::TrapTracked
        } else {
            RtFn::Trap
        };
        let site = self.c.ir.i32(n);
        let status = self.rt_call(rt, &[site]).expect("a status");
        self.not_returned(status);
        Ok(())
    }

    /// Branches to a trap of `class` at `range` unless `ok` (an `i1`), and goes on where it
    /// holds.
    pub(super) fn check(
        &mut self,
        ok: Value,
        class: TrapClass,
        range: TextRange,
    ) -> Result<(), String> {
        let (good, bad) = (self.new_block(), self.new_block());
        self.c.ir.cond_br(ok, good, bad);
        self.c.ir.at(bad);
        self.trap(class, range)?;
        self.c.ir.at(good);
        Ok(())
    }

    // ----- counting calls --------------------------------------------------------------------

    /// Counts a call of a Moddil function at `range`, so that recursion without end traps:
    /// in the task's block, where its site is stored at its depth, the runtime called only
    /// for the call too deep. The code goes on where the call is made.
    pub(super) fn count_call(&mut self, range: TextRange) -> Result<(), String> {
        let range = self.in_call.unwrap_or(range);
        let site = self.c.site(Site::Call(self.file, range, self.tracked));
        let limit = self.limit();
        let ir = &self.c.ir;
        let at = ir.offset(self.task, DEPTH as u64);
        let depth = ir.load(ir.i32, at, 4);
        let next = ir.add(depth, ir.i32(1));
        let bound = match limit {
            Some(word) => ir.load(ir.i32, word, 4),
            None => ir.i32(moddil_rt::MAX_DEPTH),
        };
        let too_deep = ir.icmp(ffi::int::UGE, next, bound);
        let (made, refused) = (ir.block(self.f), ir.block(self.f));
        ir.cond_br(too_deep, refused, made);
        ir.at(refused);
        let args = [ir.i32(site), ir.i8(u8::from(self.tracked))];
        match limit {
            // The limit word is 0 when the task is to give way: the runtime says which it
            // is, and lets the call be made if it is that.
            Some(_) => {
                let status = self.rt_call(RtFn::AtLimit, &args).expect("a status");
                let ir = &self.c.ir;
                let refused = ir.block(self.f);
                let zero = ir.icmp(ffi::int::EQ, status, ir.i8(0));
                ir.cond_br(zero, made, refused);
                ir.at(refused);
                self.not_returned(status);
            }
            None => {
                let status = self.rt_call(RtFn::TooDeep, &args).expect("a status");
                self.not_returned(status);
            }
        }
        let ir = &self.c.ir;
        ir.at(made);
        let index = ir.zext(depth, ir.i64);
        let off = ir.add(ir.shl(index, ir.i64(2)), ir.i64(i64::from(SITES)));
        ir.store(ir.i32(site), ir.index(self.task, off), 4);
        ir.store(next, at, 4);
        Ok(())
    }

    /// Takes a call that has returned off the count.
    pub(super) fn uncount(&mut self) {
        let ir = &self.c.ir;
        let at = ir.offset(self.task, DEPTH as u64);
        let depth = ir.load(ir.i32, at, 4);
        ir.store(ir.sub(depth, ir.i32(1)), at, 4);
    }
}
