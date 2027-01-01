//! One MIR body lowered ([`Lower`]): its frame and blocks, where an exception lands in it, and
//! how its calls are counted. What its statements and terminators become is `moddil-lower`'s to
//! say, in the instructions of [`super::emit`].

use moddil_cast::Fit;
use moddil_layout::{Pass, Shape, pass_of};
use moddil_lower::{Ctx, Emit, Ir, Steps, Threads};
use moddil_mir::CompileError;
use moddil_mir::{BlockId, Code, Site};
use moddil_rt::RtFn;
use moddil_rt::frames::{DEPTH, SITES};
use moddil_syntax::TextRange;

use super::{Compiler, Func};
use crate::ffi::{self, Block, Value};

/// One body being lowered.
pub(super) struct Lower<'a, 'db> {
    pub(super) c: &'a mut Compiler<'db>,
    /// The body, and where in it the lowering is.
    pub(super) cx: Ctx<'a>,
    /// The function being built.
    pub(super) f: Value,
    /// The function's first block, which only makes the frame's slots.
    pub(super) entry: Block,
    /// The running task's block.
    pub(super) task: Value,
    /// Each local's address.
    pub(super) locs: Vec<Value>,
    /// Each MIR block's block (`None` for one nothing reaches).
    pub(super) blocks: Vec<Option<Block>>,
    /// Where an error this body raises goes.
    pub(super) err_ptr: Option<Value>,
    /// How deep the task's calls were as this frame began, in a body with cleanup code.
    depth: Option<Value>,
    /// For each cleanup block an exception lands at, its landing pad.
    landings: Vec<(usize, Block)>,
}

impl Compiler<'_> {
    /// Compiles `code`'s body as function `func`.
    pub(super) fn body_of(&mut self, code: &Code, func: &Func) -> Result<(), CompileError> {
        let body = self.mono.code(code).ok_or("a program with errors")?;
        let entry = self.ir.block(func.f);
        let task = self.ir.param(func.f, 0);
        let preempts = self.threads == Threads::Many;
        let mut lw = Lower {
            cx: Ctx::new(self.items, code, &body, preempts, func.status),
            f: func.f,
            entry,
            task,
            locs: Vec::new(),
            blocks: Vec::new(),
            err_ptr: None,
            depth: None,
            landings: Vec::new(),
            c: self,
        };
        lw.function()
    }
}

impl Lower<'_, '_> {
    fn function(&mut self) -> Result<(), CompileError> {
        let ir_param = |c: &Compiler<'_>, f: Value, k: usize| c.ir.param(f, k);
        let start = self.new_block();
        self.c.ir.at(start);
        self.cx.frame = self.cx.body.layouts(&mut self.c.layouts)?;
        // The task's block is parameter 0.
        let mut k = 1;
        for i in 0..self.cx.body.locals.len() {
            let layout = self.cx.frame[i].clone();
            let arg = (1..=self.cx.body.arg_count).contains(&i);
            let loc = if self.cx.closure && i == 1 {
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
                self.slot(&layout)
            };
            self.locs.push(loc);
        }
        // A result returned through a pointer is written where the caller says.
        if pass_of(&self.cx.frame[0]) == Pass::Indirect {
            self.locs[0] = ir_param(self.c, self.f, k);
            k += 1;
        }
        // Where an error goes, the last parameter of a function that returns a status.
        if self.cx.status {
            self.err_ptr = Some(ir_param(self.c, self.f, k));
        }
        if !self.cx.body.cleanups.is_empty() {
            let at = self.c.ir.offset(self.task, DEPTH as u64);
            self.depth = Some(self.c.ir.load(self.c.ir.i32, at, 4));
        }
        for r in self.cx.body.reachable() {
            let block = r.then(|| self.new_block());
            self.blocks.push(block);
        }
        let first = self.block(BlockId(0))?;
        self.c.ir.br(first);
        for i in 0..self.cx.body.blocks.len() {
            let bb = &self.cx.body.blocks[i];
            let Some(block) = self.blocks[i] else {
                continue;
            };
            self.c.ir.at(block);
            // A call put in place is counted as any call is: where it begins, and taken off
            // where it returns (`crates/mir`: `inline`).
            let call = self.cx.put_in[i].map(|k| &self.cx.body.inlined[k as usize]);
            self.cx.in_call = call.map(|c| c.call);
            if let Some(call) = call.filter(|c| c.entry() == i) {
                self.cx.point = (i, 0);
                self.count_call(call.call);
            } else if call.is_some_and(|c| c.exit() == i) {
                self.uncount();
            }
            for (k, s) in bb.statements.iter().enumerate() {
                self.cx.point = (i, k);
                let span = bb.spans.get(k).copied().unwrap_or_default();
                (self.statement(s)).map_err(|e| e.or_at(self.cx.body.src, span))?;
            }
            self.cx.point = (i, bb.statements.len());
            (self.terminator(&bb.terminator, bb.terminator_span))
                .map_err(|e| e.or_at(self.cx.body.src, bb.terminator_span))?;
        }
        // Where an exception lands: the calls of the frames it left are over.
        for (cleanup, pad) in std::mem::take(&mut self.landings) {
            self.c.ir.at(pad);
            self.c.ir.landing_pad(false);
            let depth = self.depth.ok_or("cleanup code in a body without any")?;
            let at = self.c.ir.offset(self.task, DEPTH as u64);
            self.c.ir.store(depth, at, 4);
            let to = self.block(BlockId(cleanup.fit::<u32>()))?;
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
        let cleanup = self.cleanup()?;
        if let Some(&(_, pad)) = self.landings.iter().find(|(c, _)| *c == cleanup) {
            return Some(pad);
        }
        let pad = self.new_block();
        self.landings.push((cleanup, pad));
        Some(pad)
    }

    /// The cleanup block that unwinding from the point being lowered runs, if it does anything
    /// but unwind on in the caller.
    pub(super) fn cleanup(&self) -> Option<usize> {
        (self.cx.cleanup()).filter(|&b| self.blocks[b].is_some())
    }

    // ----- counting calls --------------------------------------------------------------------

    /// Counts a call of a Moddil function at `range`, so that recursion without end traps:
    /// in the task's block, where its site is stored at its depth, the runtime called only
    /// for the call too deep. The code goes on where the call is made.
    pub(super) fn count_call(&mut self, range: TextRange) {
        let range = self.cx.in_call.unwrap_or(range);
        let site = self
            .c
            .site(Site::Call(self.cx.file, range, self.cx.tracked));
        let site = self.c.site_value(site);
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
        let args = [site, ir.i8(u8::from(self.cx.tracked))];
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
        ir.store(site, ir.index(self.task, off), 4);
        ir.store(next, at, 4);
    }

    /// Takes a call that has returned off the count.
    pub(super) fn uncount(&mut self) {
        let ir = &self.c.ir;
        let at = ir.offset(self.task, DEPTH as u64);
        let depth = ir.load(ir.i32, at, 4);
        ir.store(ir.sub(depth, ir.i32(1)), at, 4);
    }
}
