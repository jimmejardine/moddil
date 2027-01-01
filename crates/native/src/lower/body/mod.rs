//! One MIR body lowered ([`Lower`]): where its locals are, its frame and blocks, and its
//! statements and terminators. The child modules lower what those are made of.

mod emit;
mod ffi;
mod simd;
mod trap;

use moddil_cast::Fit;
use moddil_mir::CompileError;
use std::collections::{HashMap, HashSet};

use cranelift_codegen::ir::{self, InstBuilder, types};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_module::FuncId;
use moddil_lower::{Ctx, Emit, Ir, Steps};
use moddil_mir::{BlockId, Code, Instance, Terminator};
use moddil_sema::{FileId, Item, Ty};
use moddil_syntax::TextRange;

use super::Compiler;
use super::abi::{Pass, entry_block, pass_of, store_pass, zero};
use crate::backend::{Returns, Target};
use crate::lower::clif;
use moddil_layout::Shape;

/// Where a local is.
#[derive(Clone)]
enum Loc {
    /// It has no bytes.
    Nothing,
    /// A Cranelift variable: a scalar nothing borrows.
    Var(Variable),
    /// Memory, at this address.
    Mem(ir::Value),
    /// A `Simd` nothing borrows or projects into (`simd.*`): its 128-bit chunks in vector
    /// variables, and a slot to write it through where a write needs an address. A `Mask`
    /// kept so (`mask`) has a lane of all ones for each `true`, as wide as its `Simd`'s lanes;
    /// in memory, it is a byte each.
    Vecs {
        vars: Vec<Variable>,
        slot: ir::Value,
        mask: bool,
    },
}

/// Where a whole local that is not in memory is kept ([`Loc`]).
#[derive(Clone, Copy)]
enum Kept {
    /// In this variable.
    Var(Variable),
    /// In vector variables: local `i`'s.
    Vecs(usize),
}

/// One body being lowered.
struct Lower<'a, 'c, 'db, M: Target> {
    c: &'a mut Compiler<'db, M>,
    /// The body, and where in it the lowering is.
    cx: Ctx<'a>,
    /// The source location of the statement or terminator being lowered.
    loc: ir::SourceLoc,
    b: FunctionBuilder<'c>,
    locs: Vec<Loc>,
    /// Each MIR block's Cranelift block (`None` for one nothing reaches).
    blocks: Vec<Option<ir::Block>>,
    /// Where an error this body raises goes.
    err_ptr: Option<ir::Value>,
    /// How deep the task's calls were as this frame began, in a body with cleanup code: what
    /// an exception that lands in the frame writes back ([`crate::lower::frames`]).
    depth: Option<ir::Value>,
    /// For each cleanup block an exception lands at, the block it lands in first, which
    /// writes the depth back and goes on there.
    landings: Vec<(ir::Block, ir::Block)>,
    /// The paths out of the function that its code shares.
    cold: trap::ColdPaths,
    /// The runtime's functions and the module's own, as this function has imported them.
    imported: HashMap<FuncId, ir::FuncRef>,
    /// The `Simd` locals in vector variables just written through their slots, to read back
    /// once the write is done.
    through_slot: HashSet<usize>,
}

impl<M: Target> Compiler<'_, M> {
    /// Compiles `code`'s body as function `id`: an instance's, its drops elaborated for its
    /// types (what it drops is what holds a value), or a type's drop or rebias glue.
    pub(super) fn body_of(
        &mut self,
        code: &Code,
        id: FuncId,
        params: &[Ty],
        ret: &Ty,
    ) -> Result<(), CompileError> {
        let body = self.mono.code(code).ok_or("a program with errors")?;
        let mut ctx = self.module.make_context();
        let status = self.returns_status(id);
        ctx.func.signature = self.signature(params, ret, moddil_lower::is_closure(code), status)?;
        let mut fctx = FunctionBuilderContext::new();
        let b = FunctionBuilder::new(&mut ctx.func, &mut fctx);
        // Where the function's name is, for its code that is of no one statement.
        let own = match code {
            Code::Item(Instance {
                item: Item::Fn(f), ..
            }) => {
                let sig = &self.items.fns[*f];
                let at = sig.name_range.start;
                sig.src.file().map(|file| self.srcloc(file, at))
            }
            _ => None,
        };
        let cold = trap::ColdPaths::new(
            own.unwrap_or_default(),
            self.lines.is_some() && matches!(code, Code::Item(_)),
        );
        let mut lw = Lower {
            cx: Ctx::new(self.items, code, &body, self.rt.preempt().is_some(), status),
            c: self,
            loc: ir::SourceLoc::default(),
            b,
            locs: Vec::new(),
            blocks: Vec::new(),
            err_ptr: None,
            depth: None,
            landings: Vec::new(),
            cold,
            imported: HashMap::new(),
            through_slot: HashSet::new(),
        };
        lw.function()?;
        // What the body's instance says it can do is what its code does: one that cannot
        // unwind has no path out but its return, and its callers have no landing pad for it.
        debug_assert!(
            !lw.cold.used || lw.c.mono.effects(code).unwinds,
            "`{}` unwinds, and `moddil_mir::Mono::effects` says it cannot",
            body.name
        );
        let config = lw.c.module.target_config();
        lw.b.finalize(config);
        self.define(id, &mut ctx, Returns::Moddil)?;
        if let (Code::Item(_), Some(lines), Some(code)) =
            (code, &mut self.lines, ctx.compiled_code())
        {
            let base = ctx.func.params.base_srcloc();
            let runs = code
                .buffer
                .get_srclocs_sorted()
                .iter()
                .map(|r| {
                    let loc = if r.loc.is_rel() {
                        r.loc.relocate(base)
                    } else {
                        r.loc.as_abs()
                    };
                    (r.start, (!loc.is_default()).then(|| loc.bits() - 1))
                })
                .collect();
            lines.push(crate::dwarf::FnLines {
                id,
                name: body.name.clone(),
                size: code.buffer.data().len().fit::<u32>(),
                runs,
            });
        }
        self.module.clear_context(&mut ctx);
        Ok(())
    }

    /// A source location for the counted call at site `site`, from offset `offset` of file
    /// `file`: the call's alone, so that its return address names the site.
    fn call_srcloc(&mut self, file: FileId, offset: u32, site: u32) -> ir::SourceLoc {
        self.places.push((file, offset));
        let loc = ir::SourceLoc::new(self.places.len().fit::<u32>());
        self.counted.insert(loc.bits(), site);
        loc
    }

    /// The source location of the code from offset `offset` of file `file`.
    fn srcloc(&mut self, file: FileId, offset: u32) -> ir::SourceLoc {
        let n = self.places.len().fit::<u32>();
        let id = *self.place_ids.entry((file, offset)).or_insert(n);
        if id == n {
            self.places.push((file, offset));
        }
        ir::SourceLoc::new(id + 1)
    }
}

impl<M: Target> Lower<'_, '_, '_, M> {
    fn ptr(&self) -> ir::Type {
        clif(self.c.layouts.word())
    }

    fn function(&mut self) -> Result<(), CompileError> {
        let mut params = entry_block(&mut self.b);
        // The code it begins with is the function's own. (And its location is the first set:
        // the code generator keeps each as its distance from the first, and reads the one
        // before the first as none.)
        self.loc = self.cold.own;
        self.b.set_srcloc(self.loc);
        // Where an error goes, the last parameter of a function that returns a status.
        if self.cx.status {
            self.err_ptr = params.pop();
        }
        self.cx.frame = self.cx.body.layouts(&mut self.c.layouts)?;
        // The locals something else may write through a pointer live in memory.
        let borrowed = self.cx.body.address_taken();
        let vectors = self.vector_locals();
        let mut k = 0;
        for i in 0..self.cx.body.locals.len() {
            let layout = self.cx.frame[i].clone();
            let pass = pass_of(&layout);
            let arg = (1..=self.cx.body.arg_count).contains(&i);
            // A `Simd` kept in vector variables, a 128-bit chunk each (`simd.*`); a parameter's
            // loaded from where it is passed, below.
            if let Some(&(vt, chunks, mask)) = vectors.get(&i)
                && !arg
            {
                let zero = self.b.ins().iconst(types::I64, 0);
                let zero = self.b.ins().splat(types::I64X2, zero);
                let little = ir::MemFlagsData::new().with_endianness(ir::Endianness::Little);
                let zero = self.b.ins().bitcast(vt, little, zero);
                let vars = (0..chunks)
                    .map(|_| {
                        let v = self.b.declare_var(vt);
                        self.b.def_var(v, zero);
                        v
                    })
                    .collect();
                let slot = self.slot(&layout);
                self.locs.push(Loc::Vecs { vars, slot, mask });
                continue;
            }
            let loc = match (&layout.shape, borrowed[i]) {
                _ if self.cx.closure && i == 1 => {
                    k += 1;
                    if layout.size == 0 {
                        Loc::Nothing
                    } else {
                        Loc::Mem(params[k - 1])
                    }
                }
                (Shape::Empty, _) => Loc::Nothing,
                _ if layout.size == 0 => Loc::Nothing,
                (Shape::Scalar(t), false) => {
                    let var = self.b.declare_var(clif(*t));
                    let v = if arg {
                        k += 1;
                        params[k - 1]
                    } else {
                        zero(&mut self.b, clif(*t))
                    };
                    self.b.def_var(var, v);
                    Loc::Var(var)
                }
                _ if arg && (pass == Pass::Indirect || (self.cx.closure && i == 1)) => {
                    // The caller's copy is the parameter's own (and a closure works on its
                    // captures where they are).
                    k += 1;
                    Loc::Mem(params[k - 1])
                }
                _ => {
                    let addr = self.slot(&layout);
                    if arg {
                        store_pass(&mut self.b, &pass, &params[k..], addr);
                        k += match &pass {
                            Pass::Scalar(_) => 1,
                            Pass::Words(ts) => ts.len(),
                            Pass::Nothing | Pass::Indirect => 0,
                        };
                    }
                    Loc::Mem(addr)
                }
            };
            // A `Simd` parameter kept in vector variables: loaded once, here.
            let loc = match (loc, vectors.get(&i)) {
                // (A `Mask` parameter is not kept so.)
                (Loc::Mem(at), Some((vt, chunks, false))) if !(self.cx.closure && i == 1) => {
                    let vars = (0..*chunks)
                        .map(|j| {
                            let v = self.b.declare_var(*vt);
                            let flags = ir::MemFlagsData::new().with_notrap();
                            let x = self.b.ins().load(*vt, flags, at, (j * 16).fit::<i32>());
                            self.b.def_var(v, x);
                            v
                        })
                        .collect();
                    let slot = self.slot(&layout);
                    Loc::Vecs {
                        vars,
                        slot,
                        mask: false,
                    }
                }
                (loc, _) => loc,
            };
            self.locs.push(loc);
        }
        // A result returned indirectly is written where the caller says, the last parameter.
        let ret_layout = self.cx.frame[0].clone();
        if pass_of(&ret_layout) == Pass::Indirect {
            self.locs[0] = Loc::Mem(params[params.len() - 1]);
        }
        if !self.cx.body.cleanups.is_empty() {
            self.depth = Some(self.c.frames.depth(&mut self.c.module, &mut self.b));
        }
        let reachable = self.cx.body.reachable();
        for r in reachable {
            self.blocks.push(r.then(|| self.b.create_block()));
        }
        let first = self.block(BlockId(0))?;
        self.b.ins().jump(first, &[]);
        for i in self.laid_out() {
            let bb = &self.cx.body.blocks[i];
            let Some(block) = self.blocks[i] else {
                continue;
            };
            self.b.switch_to_block(block);
            // A call put in place is counted as any call is: where it begins, and taken off
            // where it returns (`crates/mir`: `inline`).
            let call = self.cx.put_in[i].map(|k| &self.cx.body.inlined[k as usize]);
            self.cx.in_call = call.map(|c| c.call);
            if let Some(call) = call.filter(|c| c.entry() == i) {
                self.cx.point = (i, 0);
                self.loc = self.c.srcloc(self.cx.file, call.call.start);
                self.b.set_srcloc(self.loc);
                self.count_call(call.call);
            } else if call.is_some_and(|c| c.exit() == i) {
                let frames = self.c.frames;
                frames.counted().leave(&mut self.c.module, &mut self.b);
            }
            for (k, s) in bb.statements.iter().enumerate() {
                self.cx.point = (i, k);
                // A statement of no place of its own (what the body's end makes before it
                // returns) has the place of the code before it.
                if let Some(span) = bb.spans.get(k)
                    && *span != TextRange::default()
                {
                    self.loc = self.c.srcloc(self.cx.file, span.start);
                    self.b.set_srcloc(self.loc);
                }
                let span = bb.spans.get(k).copied().unwrap_or_default();
                (self.statement(s)).map_err(|e| e.or_at(self.cx.body.src, span))?;
            }
            self.cx.point = (i, bb.statements.len());
            // A terminator of no place of its own (a return the body's end makes) has the
            // place of the code before it.
            if bb.terminator_span != TextRange::default() {
                self.loc = self.c.srcloc(self.cx.file, bb.terminator_span.start);
                self.b.set_srcloc(self.loc);
            }
            (self.terminator(&bb.terminator, bb.terminator_span))
                .map_err(|e| e.or_at(self.cx.body.src, bb.terminator_span))?;
            // A write through a slot that `written` did not read back is on an edge that
            // left the value unwritten.
            self.through_slot.clear();
        }
        self.cold_paths()?;
        // Where an exception lands: the calls of the frames it left are over. (Code of no
        // one statement.)
        self.loc = self.cold.own;
        self.b.set_srcloc(self.loc);
        for (cleanup, landing) in std::mem::take(&mut self.landings) {
            self.b.switch_to_block(landing);
            self.b.set_cold_block(landing);
            let depth = self.depth.ok_or("cleanup code in a body without any")?;
            self.c
                .frames
                .set_depth(&mut self.c.module, &mut self.b, depth);
            self.b.ins().jump(cleanup, &[]);
        }
        self.b.seal_all_blocks();
        Ok(())
    }

    /// Where an exception from a call at the point being lowered lands: a block that writes
    /// back the depth of calls this frame began with, then runs the point's cleanup code; or
    /// nowhere in this frame, if the point has none.
    fn landing(&mut self) -> Option<ir::Block> {
        let cleanup = self.cleanup()?;
        if let Some(&(_, landing)) = self.landings.iter().find(|(c, _)| *c == cleanup) {
            return Some(landing);
        }
        let landing = self.b.create_block();
        self.landings.push((cleanup, landing));
        Some(landing)
    }

    /// Function `f` of the module, to call from this one: imported once.
    fn import(&mut self, f: FuncId) -> ir::FuncRef {
        if let Some(&r) = self.imported.get(&f) {
            return r;
        }
        let r = self.c.module.declare_func_in_func(f, self.b.func);
        self.imported.insert(f, r);
        r
    }

    /// The body's blocks in the order their code is laid out: as they are in the body, but
    /// the blocks of a call put in place after the block that goes to the call, where the
    /// call was, and not at the body's end, where a pass put them.
    fn laid_out(&self) -> Vec<usize> {
        let body = self.cx.body;
        let n = body.blocks.len();
        let mut order = Vec::with_capacity(n);
        let mut done = vec![false; n];
        let mut todo: Vec<usize> = (0..n)
            .rev()
            .filter(|&b| self.cx.put_in[b].is_none())
            .collect();
        while let Some(b) = todo.pop() {
            if std::mem::replace(&mut done[b], true) {
                continue;
            }
            order.push(b);
            // The call this block goes to, if it is where one begins.
            if let Terminator::Goto(to) = &body.blocks[b].terminator
                && let Some(k) = self.cx.put_in[to.index()]
                && body.inlined[k as usize].entry() == to.index()
            {
                todo.extend(
                    body.inlined[k as usize]
                        .blocks
                        .clone()
                        .rev()
                        .map(|b| b as usize),
                );
            }
        }
        // (A call's blocks nothing goes to are not reached, and have no code.)
        order.extend((0..n).filter(|&b| !done[b]));
        order
    }
}
