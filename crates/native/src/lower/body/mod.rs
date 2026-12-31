//! One MIR body lowered ([`Lower`]): where its locals are, its frame and blocks, and its
//! statements and terminators. The child modules lower what those are made of.

mod buf;
mod call;
mod core_mod;
pub(in crate::lower) use core_mod::atomic_type;
mod drop;
mod error;
mod ffi;
mod intrinsic;
mod num;
mod operand;
mod place;
mod rebias;
mod rvalue;
mod simd;
mod task;
mod text;
mod trap;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{self, InstBuilder, types};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_module::FuncId;
use moddil_mir::{Body, Code, Instance, Local, Place, Rvalue, Statement, Terminator};
use moddil_rt::RtFn;
use moddil_sema::{Item, Ty};
use moddil_syntax::TextRange;

use super::abi::{Pass, entry_block, pass_of, stack_slot, store_pass, zero};
use super::{Compiler, Site};
use crate::backend::{Returns, Target};
use crate::lower::clif;
use moddil_layout::{Layout, Shape};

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

/// A place, found: where it is and its type.
struct PlaceRef {
    /// A field of a packed struct (`num.packed.1`): the struct's place, and the field's lowest
    /// bit in it. Read and written by shifting and masking the struct's integer.
    bits: Option<(Box<PlaceRef>, u32)>,
    /// A variable, for a whole local that is one.
    var: Option<Variable>,
    /// Its address otherwise.
    addr: Option<ir::Value>,
    ty: Ty,
    /// After a `Downcast`: the variant its fields are of.
    variant: Option<u32>,
    /// For an unsized place (`str`, `[T]`, `dyn Trait`): its length, or its vtable.
    meta: Option<ir::Value>,
    /// For a `[dyn Trait]` place: its elements' vtable.
    vtable: Option<ir::Value>,
    /// For a whole local kept in vector variables: which.
    vecs: Option<usize>,
}

impl PlaceRef {
    /// The place of a `ty` at `addr`.
    fn at(addr: ir::Value, ty: Ty) -> PlaceRef {
        PlaceRef {
            bits: None,
            vecs: None,
            var: None,
            addr: Some(addr),
            ty,
            variant: None,
            meta: None,
            vtable: None,
        }
    }
}

/// A value, as an operand gives it.
#[derive(Clone, Copy)]
enum Val {
    /// `()` or another value without bytes.
    Unit,
    /// A scalar.
    Scalar(ir::Value),
    /// An aggregate, at this address.
    Mem(ir::Value),
}

/// One body being lowered.
struct Lower<'a, 'c, 'db, M: Target> {
    c: &'a mut Compiler<'db, M>,
    /// An instance's body, or a type's glue: its types are concrete.
    body: &'a Body,
    /// The instance's type arguments, which a `const { }` block's value is computed for.
    targs: &'a [Ty],
    file: u32,
    /// Whether it is `#[track_caller]`, the prelude's or derived code.
    tracked: bool,
    /// Whether it is a closure's body, which takes its captures by pointer.
    closure: bool,
    /// Whether its loops check for preemption at their back-edges: in code that may run on
    /// several threads, unless the function is `#[bounded]` (`attr.bounded.1`).
    safe_points: bool,
    /// Where the terminator being lowered is.
    span: TextRange,
    /// The source location of the statement or terminator being lowered.
    loc: ir::SourceLoc,
    b: FunctionBuilder<'c>,
    locs: Vec<Loc>,
    /// Each MIR block's Cranelift block (`None` for one nothing reaches).
    blocks: Vec<Option<ir::Block>>,
    /// Where an error this body raises goes.
    err_ptr: Option<ir::Value>,
    /// Whether the function returns a status ([`Compiler::returns_status`]).
    status: bool,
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
    /// The block and statement being lowered (the statement past the last: the terminator),
    /// which says where unwinding from here goes.
    point: (usize, usize),
    /// The `Simd` locals in vector variables just written through their slots, to read back
    /// once the write is done.
    through_slot: std::cell::RefCell<HashSet<usize>>,
    /// Each local's layout ([`Body::layouts`]).
    frame: Vec<Arc<Layout>>,
    /// For each block, the call put in place that it is of ([`Body::inlined`]), if any.
    put_in: Vec<Option<u32>>,
    /// Where the call is, if the block being lowered is of a call put in place: its code is
    /// the callee's, tracked code, with the call's source for its own, so that is where a
    /// check of it fails and where a call it makes is made.
    in_call: Option<TextRange>,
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
    ) -> Result<(), String> {
        let body = self.mono.code(code).ok_or("a program with errors")?;
        // Glue is the lowering's own: it checks for preemption nowhere, and has no lines.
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
        let safe_points = self.rt.preempt().is_some() && !bounded;
        let mut ctx = self.module.make_context();
        let status = self.returns_status(id);
        ctx.func.signature = self.signature(params, ret, closure, status)?;
        let mut fctx = FunctionBuilderContext::new();
        let b = FunctionBuilder::new(&mut ctx.func, &mut fctx);
        // Where the function's name is, for its code that is of no one statement.
        let own = match code {
            Code::Item(Instance {
                item: Item::Fn(f), ..
            }) => {
                let sig = &self.items.fns[*f as usize];
                let at = sig.name_range.start;
                sig.src.file().map(|file| self.srcloc(file, at))
            }
            _ => None,
        };
        let mut lw = Lower::new(self, &body, targs, b, closure, safe_points);
        lw.status = status;
        lw.cold.own = own.unwrap_or_default();
        lw.cold.by_line = lw.c.lines.is_some() && matches!(code, Code::Item(_));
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
                size: code.buffer.data().len() as u32,
                runs,
            });
        }
        self.module.clear_context(&mut ctx);
        Ok(())
    }

    /// A source location for the counted call at site `site`, from offset `offset` of file
    /// `file`: the call's alone, so that its return address names the site.
    fn call_srcloc(&mut self, file: u32, offset: u32, site: u32) -> ir::SourceLoc {
        self.places.push((file, offset));
        let loc = ir::SourceLoc::new(self.places.len() as u32);
        self.counted.insert(loc.bits(), site);
        loc
    }

    /// The source location of the code from offset `offset` of file `file`.
    fn srcloc(&mut self, file: u32, offset: u32) -> ir::SourceLoc {
        let n = self.places.len() as u32;
        let id = *self.place_ids.entry((file, offset)).or_insert(n);
        if id == n {
            self.places.push((file, offset));
        }
        ir::SourceLoc::new(id + 1)
    }
}

impl<'a, 'c, 'db, M: Target> Lower<'a, 'c, 'db, M> {
    /// `body`, with type arguments `targs`, to be lowered into `b`, nothing of it lowered yet:
    /// a closure's body if `closure`, its loops checking for preemption if `safe_points`.
    fn new(
        c: &'a mut Compiler<'db, M>,
        body: &'a Body,
        targs: &'a [Ty],
        b: FunctionBuilder<'c>,
        closure: bool,
        safe_points: bool,
    ) -> Self {
        Lower {
            c,
            body,
            targs,
            file: body.src.file().unwrap_or(0),
            // Its traps are reported where untracked code called it.
            tracked: body.track_caller || !body.src.is_file(),
            closure,
            safe_points,
            span: TextRange::default(),
            loc: ir::SourceLoc::default(),
            b,
            locs: Vec::new(),
            blocks: Vec::new(),
            err_ptr: None,
            status: false,
            depth: None,
            landings: Vec::new(),
            cold: Default::default(),
            imported: HashMap::new(),
            point: (0, 0),
            through_slot: Default::default(),
            put_in: body.inlined_at(),
            in_call: None,
            frame: Vec::new(),
        }
    }
}

impl<M: Target> Lower<'_, '_, '_, M> {
    fn ptr(&self) -> ir::Type {
        clif(self.c.layouts.word())
    }

    /// How many bytes a word (a pointer, a length in a wide borrow or a `Buf`) is.
    fn wb(&self) -> u32 {
        self.c.layouts.word_bytes()
    }

    /// The `int` `v` as a word: an index or length, known to fit, to add to an address.
    fn word_of(&mut self, v: ir::Value) -> ir::Value {
        let w = self.ptr();
        if self.b.func.dfg.value_type(v) == w {
            v
        } else {
            self.b.ins().ireduce(w, v)
        }
    }

    /// The word `v`, a length or an address, as an `int`.
    fn int_of(&mut self, v: ir::Value) -> ir::Value {
        if self.b.func.dfg.value_type(v) == types::I64 {
            v
        } else {
            self.b.ins().uextend(types::I64, v)
        }
    }

    /// The length word at `off` from `at`, as an `int`.
    fn load_len(&mut self, at: ir::Value, off: u32) -> ir::Value {
        let w = self.ptr();
        let v = self
            .b
            .ins()
            .load(w, ir::MemFlagsData::trusted(), at, off as i32);
        self.int_of(v)
    }

    /// Stores the `int` `n` as the length word at `off` from `at`.
    fn store_len(&mut self, n: ir::Value, at: ir::Value, off: u32) {
        let n = self.word_of(n);
        self.b
            .ins()
            .store(ir::MemFlagsData::trusted(), n, at, off as i32);
    }

    /// The pointer word at `off` from `at`.
    fn load_word(&mut self, at: ir::Value, off: u32) -> ir::Value {
        let w = self.ptr();
        self.b
            .ins()
            .load(w, ir::MemFlagsData::trusted(), at, off as i32)
    }

    /// Where word `slot` of a vtable is ([`moddil_layout::vtable`]), in bytes.
    fn vtable_at(&self, slot: usize) -> u32 {
        self.wb() * slot as u32
    }

    /// Where word `word` of a wide pointer is ([`moddil_layout::wide`]), in bytes.
    fn wide_at(&self, word: u32) -> u32 {
        self.wb() * word
    }

    fn layout(&mut self, ty: &Ty) -> Result<Arc<Layout>, String> {
        self.c.layouts.of(ty)
    }

    /// A stack slot of layout `l`'s size, at least 8-byte aligned, and its address.
    fn slot(&mut self, l: &Layout) -> ir::Value {
        let ptr = self.ptr();
        stack_slot(&mut self.b, l.size, l.align, ptr)
    }

    fn function(&mut self) -> Result<(), String> {
        let mut params = entry_block(&mut self.b);
        // The code it begins with is the function's own. (And its location is the first set:
        // the code generator keeps each as its distance from the first, and reads the one
        // before the first as none.)
        self.loc = self.cold.own;
        self.b.set_srcloc(self.loc);
        // Where an error goes, the last parameter of a function that returns a status.
        if self.status {
            self.err_ptr = params.pop();
        }
        self.frame = self.body.layouts(&mut self.c.layouts)?;
        // The locals something else may write through a pointer live in memory.
        let borrowed = self.body.address_taken();
        let vectors = self.vector_locals();
        let mut k = 0;
        for i in 0..self.body.locals.len() {
            let layout = self.frame[i].clone();
            let pass = pass_of(&layout);
            let arg = (1..=self.body.arg_count).contains(&i);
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
                _ if self.closure && i == 1 => {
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
                _ if arg && (pass == Pass::Indirect || (self.closure && i == 1)) => {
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
                (Loc::Mem(at), Some((vt, chunks, false))) if !(self.closure && i == 1) => {
                    let vars = (0..*chunks)
                        .map(|j| {
                            let v = self.b.declare_var(*vt);
                            let flags = ir::MemFlagsData::new().with_notrap();
                            let x = self.b.ins().load(*vt, flags, at, (j * 16) as i32);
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
        let ret_layout = self.frame[0].clone();
        if pass_of(&ret_layout) == Pass::Indirect {
            self.locs[0] = Loc::Mem(params[params.len() - 1]);
        }
        if !self.body.cleanups.is_empty() {
            self.depth = Some(self.c.frames.depth(&mut self.c.module, &mut self.b));
        }
        let reachable = self.reachable();
        for r in reachable {
            self.blocks.push(r.then(|| self.b.create_block()));
        }
        let first = self.block(0)?;
        self.b.ins().jump(first, &[]);
        for i in self.laid_out() {
            let bb = &self.body.blocks[i];
            let Some(block) = self.blocks[i] else {
                continue;
            };
            self.b.switch_to_block(block);
            // A call put in place is counted as any call is: where it begins, and taken off
            // where it returns (`crates/mir`: `inline`).
            let call = self.put_in[i].map(|k| &self.body.inlined[k as usize]);
            self.in_call = call.map(|c| c.call);
            if let Some(call) = call.filter(|c| c.entry() == i) {
                self.point = (i, 0);
                self.loc = self.c.srcloc(self.file, call.call.start);
                self.b.set_srcloc(self.loc);
                self.count_call(call.call)?;
            } else if call.is_some_and(|c| c.exit() == i) {
                let frames = self.c.frames;
                frames.counted().leave(&mut self.c.module, &mut self.b);
            }
            for (k, s) in bb.statements.iter().enumerate() {
                self.point = (i, k);
                // A statement of no place of its own (what the body's end makes before it
                // returns) has the place of the code before it.
                if let Some(span) = bb.spans.get(k)
                    && *span != TextRange::default()
                {
                    self.loc = self.c.srcloc(self.file, span.start);
                    self.b.set_srcloc(self.loc);
                }
                self.statement(s)?;
            }
            self.point = (i, bb.statements.len());
            // A terminator of no place of its own (a return the body's end makes) has the
            // place of the code before it.
            if bb.terminator_span != TextRange::default() {
                self.loc = self.c.srcloc(self.file, bb.terminator_span.start);
                self.b.set_srcloc(self.loc);
            }
            self.terminator(&bb.terminator, bb.terminator_span)?;
            // A write through a slot that `written` did not read back is on an edge that
            // left the value unwritten.
            self.through_slot.borrow_mut().clear();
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

    /// Which blocks control can reach, or unwinding (cleanup code): not those the instance's
    /// body left empty (a branch for another target, the error edge of a call that cannot
    /// fail here).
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

    fn block(&self, b: usize) -> Result<ir::Block, String> {
        self.blocks[b].ok_or_else(|| "unwinding".to_string())
    }

    /// Calls the runtime's function `f` with `args`: its result, if it gives one. A function
    /// that may record a trap, wait, or call compiled code is told where this frame is
    /// ([`crate::lower::frames`]).
    fn rt_call(&mut self, f: RtFn, args: &[ir::Value]) -> Option<ir::Value> {
        if !f.leaf() {
            self.c.frames.calls_out(&mut self.c.module, &mut self.b);
        }
        let f = self.c.rt.func(f);
        let f = self.import(f);
        let call = self.b.ins().call(f, args);
        self.b.inst_results(call).first().copied()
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

    // ----- statements ------------------------------------------------------------------------

    fn statement(&mut self, s: &Statement) -> Result<(), String> {
        match s {
            Statement::Assign(place, r) => self.assign(place, r)?,
            Statement::Suppressed(e) => {
                // A copy of the error, tagged, in memory the runtime keeps, with what drops it and
                // its members' `Error` vtables (`err.suppressed.1`).
                let ty = self.operand_ty(e)?;
                let set = match &ty {
                    t @ Ty::Errors(_) => t.clone(),
                    t => Ty::Errors(Arc::from([t.clone()])),
                };
                let v = self.operand(e)?;
                let room = self.error_room(&set)?;
                let size = self.b.ins().iconst(types::I64, i64::from(room));
                let align = self.b.ins().iconst(types::I64, 16);
                let data = self
                    .rt_call(RtFn::Alloc, &[size, align])
                    .expect("an address");
                self.write_error(data, v, &ty)?;
                let glue = self.drop_fn(&set)?;
                let t = self.c.error_vtables(&set)?;
                let gv = self.c.module.declare_data_in_func(t, self.b.func);
                let ptr = self.ptr();
                let table = self.b.ins().symbol_value(ptr, gv);
                self.rt_call(RtFn::Suppressed, &[data, size, align, glue, table]);
            }
            Statement::Trace { step, range, note } => {
                let site = self.site(Site::Trace(self.file, *range, None));
                let start = self.b.ins().iconst(types::I8, i64::from(step.code()));
                // The note's text, a `&str`: its address and length (none: null).
                let (np, nn) = match note {
                    Some(n) => match self.operand(n)? {
                        Val::Mem(a) => (self.load_word(a, 0), self.load_len(a, self.wb())),
                        _ => return Err("a note not as a `&str`".to_string()),
                    },
                    None => {
                        let ptr = self.ptr();
                        (
                            self.b.ins().iconst(ptr, 0),
                            self.b.ins().iconst(types::I64, 0),
                        )
                    }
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
                let ok = self.b.create_block();
                let fail = self.b.create_block();
                if *expected {
                    self.b.ins().brif(c, ok, &[], fail, &[]);
                } else {
                    self.b.ins().brif(c, fail, &[], ok, &[]);
                }
                self.b.switch_to_block(fail);
                // Each part of the condition, with its value if it was evaluated, for the
                // report.
                for (k, p) in parts.iter().enumerate() {
                    let Val::Scalar(evaluated) = self.read_local(p.evaluated)? else {
                        continue;
                    };
                    let yes = self.b.create_block();
                    let no = self.b.create_block();
                    let next = self.b.create_block();
                    self.b.ins().brif(evaluated, yes, &[], no, &[]);
                    self.b.switch_to_block(yes);
                    // Its own local, or where it lives if it was borrowed there.
                    let r = self.place(&p.value)?;
                    let ty = r.ty.clone();
                    let v = self.read(&r)?;
                    let addr = self.spilled(v, &ty)?;
                    let site = self.site(Site::Part(p.range, Some(ty), k == 0));
                    self.observe_call(site, addr);
                    self.b.ins().jump(next, &[]);
                    self.b.switch_to_block(no);
                    let ptr = self.ptr();
                    let null = self.b.ins().iconst(ptr, 0);
                    let site = self.site(Site::Part(p.range, None, k == 0));
                    self.observe_call(site, null);
                    self.b.ins().jump(next, &[]);
                    self.b.switch_to_block(next);
                }
                self.trap(*trap, *range)?;
                self.b.switch_to_block(ok);
            }
            // (A mark is taken out of a body before it is lowered, or is an `Assert` there:
            // `moddil_mir`, marks. It runs nothing.)
            Statement::Assume { .. }
            | Statement::Read(_)
            | Statement::StorageDead(_)
            | Statement::AllocTaint { .. }
            | Statement::Destructure(_) => {}
            Statement::Observe { range, value } => {
                let ty = self.operand_ty(value)?;
                let v = self.operand(value)?;
                let addr = self.spilled(v, &ty)?;
                let site = self.site(Site::Observe(self.file, *range, ty));
                self.observe_call(site, addr);
            }
        }
        Ok(())
    }

    /// The address of value `v` of type `ty`: its memory, a slot it is stored in, or null for
    /// one without bytes.
    fn spilled(&mut self, v: Val, ty: &Ty) -> Result<ir::Value, String> {
        Ok(match v {
            Val::Mem(a) => a,
            Val::Scalar(x) => {
                let l = self.layout(ty)?;
                let a = self.slot(&l);
                self.b.ins().store(ir::MemFlagsData::trusted(), x, a, 0);
                a
            }
            Val::Unit => {
                let ptr = self.ptr();
                self.b.ins().iconst(ptr, 0)
            }
        })
    }

    /// The body's blocks in the order their code is laid out: as they are in the body, but
    /// the blocks of a call put in place after the block that goes to the call, where the
    /// call was, and not at the body's end, where a pass put them.
    fn laid_out(&self) -> Vec<usize> {
        let body = self.body;
        let n = body.blocks.len();
        let mut order = Vec::with_capacity(n);
        let mut done = vec![false; n];
        let mut todo: Vec<usize> = (0..n).rev().filter(|&b| self.put_in[b].is_none()).collect();
        while let Some(b) = todo.pop() {
            if std::mem::replace(&mut done[b], true) {
                continue;
            }
            order.push(b);
            // The call this block goes to, if it is where one begins.
            if let Terminator::Goto(to) = &body.blocks[b].terminator
                && let Some(k) = self.put_in[to.index()]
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

    /// Hands the value at `addr` to the run's observer, for `site`.
    fn observe_call(&mut self, site: ir::Value, addr: ir::Value) {
        self.rt_call(RtFn::Observe, &[site, addr]);
    }

    // ----- terminators -----------------------------------------------------------------------

    /// Before a jump to one of `targets`: if one is a loop's back-edge (a block at or before
    /// this one), a check of the preemption word, calling the runtime to give way when it is set
    /// (`runtime.md`: a long CPU loop never yields).
    fn safe_point(&mut self, targets: &[usize]) -> Result<(), String> {
        // No edge from the blocks of a call put in place is a loop's, wherever they are in
        // the body: its callee has no loop, and a loop of the body's that goes through the
        // call goes through where it is counted, which is a safe point.
        if self.in_call.is_some() || targets.iter().all(|&t| t > self.point.0) {
            return Ok(());
        }
        self.give_way();
        Ok(())
    }

    /// A loop's safe point, in a body that has them: a look at the limit word, calling the
    /// runtime to give way when it is 0, so that a loop does not keep a turn past its slice.
    /// (A call of a Moddil function is one too, by the comparison that counts it:
    /// [`Lower::limit`].)
    fn give_way(&mut self) {
        let Some(at) = self.limit() else {
            return;
        };
        let limit = self
            .b
            .ins()
            .load(types::I32, ir::MemFlagsData::trusted(), at, 0);
        let slow = self.b.create_block();
        let on = self.b.create_block();
        self.b.set_cold_block(slow);
        self.b.ins().brif(limit, on, &[], slow, &[]);
        self.b.switch_to_block(slow);
        self.rt_call(RtFn::SafePoint, &[]);
        self.b.ins().jump(on, &[]);
        self.b.seal_block(slow);
        self.b.switch_to_block(on);
        self.b.seal_block(on);
    }

    /// In a body that has safe points: the address of the word its calls compare their depth
    /// with, which the runtime makes 0 to ask the running task to give way.
    pub(super) fn limit(&mut self) -> Option<ir::Value> {
        let word = self.c.rt.preempt()?;
        if !self.safe_points {
            return None;
        }
        let ptr = self.ptr();
        let gv = self.c.module.declare_data_in_func(word, self.b.func);
        Some(self.b.ins().symbol_value(ptr, gv))
    }

    fn terminator(&mut self, t: &Terminator, span: TextRange) -> Result<(), String> {
        self.span = span;
        match t {
            Terminator::Goto(b) => {
                self.safe_point(&[b.index()])?;
                let b = self.block(b.index())?;
                self.b.ins().jump(b, &[]);
            }
            Terminator::SwitchBool { cond, then, else_ } => {
                self.safe_point(&[then.index(), else_.index()])?;
                let c = self.value(cond)?;
                let (y, n) = (self.block(then.index())?, self.block(else_.index())?);
                self.b.ins().brif(c, y, &[], n, &[]);
            }
            Terminator::Return => self.ret()?,
            Terminator::Trap(class, _) => self.trap(*class, span)?,
            Terminator::Unreachable => {
                // Where a correct program never is: the run ends, which runs no cleanup, so
                // it is not unwinding as a caller's landing pad sees it.
                let used = self.cold.used;
                self.give_up(moddil_rt::unwind::ABORT)?;
                self.cold.used = used;
            }
            Terminator::Drop {
                place,
                target,
                glue_only,
            } => {
                if *glue_only {
                    // An instance's body has none: its fields' drops stand for it.
                    return Err("a drop of a value's fields alone".to_string());
                }
                self.drop_place(place)?;
                let b = self.block(target.index())?;
                self.b.ins().jump(b, &[]);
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
                // Where the call is, as every runner reports a trap in what it calls
                // (`BasicBlock::call_site`): the compiler's own calls are where their code is.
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
                self.written(chosen);
                let b = self.block(target.index())?;
                self.b.ins().jump(b, &[]);
            }
            Terminator::Fail(e) => {
                // The error, tagged, where the caller said; the site; the failed status.
                let ty = self.operand_ty(e)?;
                if ty == Ty::Never {
                    // No value has this type, so nothing gets here: the error of a `select`
                    // arm's `t.join()?` in an instance whose task cannot fail.
                    self.give_up(moddil_rt::unwind::ABORT)?;
                } else {
                    let v = self.operand(e)?;
                    let to = self.err_ptr.ok_or("an error with nowhere to go")?;
                    self.write_error(to, v, &ty)?;
                    let site = self.site(Site::Fail(self.file, span));
                    self.rt_call(RtFn::FailAt, &[site]);
                    self.return_failed()?;
                }
            }
            // Unwinding goes on in the caller.
            Terminator::Resume => {
                // Cleanup code's end, which only unwinding reaches: it is no way out of its
                // own.
                let used = self.cold.used;
                self.give_up(moddil_rt::unwind::UNWIND)?;
                self.cold.used = used;
            }
            // `escape v` (`expr.escape.1`): the value into the function's slot, then this frame
            // unwinds, as cancelling does; the function's last cleanup finds it there.
            Terminator::Escape { slot, value } => {
                // Under the escape lock, written only if still `None`: of a scope's tasks, the
                // first to `escape` wins (`expr.escape.3`).
                self.rt_call(RtFn::EscapeLock, &[]);
                let target = self.place(slot)?;
                let d = self.discriminant(&target)?;
                let none = self.b.ins().icmp_imm_u(IntCC::Equal, d, 0);
                let write = self.b.create_block();
                let after = self.b.create_block();
                self.b.ins().brif(none, write, &[], after, &[]);
                self.b.switch_to_block(write);
                self.assign(slot, &Rvalue::Use(value.clone()))?;
                self.b.ins().jump(after, &[]);
                self.b.switch_to_block(after);
                self.rt_call(RtFn::EscapeUnlock, &[]);
                self.unwind()?;
            }
        }
        Ok(())
    }

    fn ret(&mut self) -> Result<(), String> {
        let mut rets = Vec::new();
        if self.status {
            rets.push(self.b.ins().iconst(types::I8, 0));
        }
        let ty = self.body.locals[0].ty.clone();
        let pass = self.c.pass(&ty)?;
        let r = self.place(&Place::local(Local(0)))?;
        match pass {
            Pass::Scalar(_) => match self.read(&r)? {
                Val::Scalar(v) => rets.push(v),
                _ => return Err("a result without a value".to_string()),
            },
            Pass::Words(ts) => {
                let a = self.addr_of(&r)?;
                let mut at = 0;
                for t in ts {
                    rets.push(
                        self.b
                            .ins()
                            .load(clif(t), ir::MemFlagsData::trusted(), a, at),
                    );
                    at += t.bytes() as i32;
                }
            }
            // An indirect result is already where the caller wants it.
            Pass::Nothing | Pass::Indirect => {}
        }
        self.b.ins().return_(&rets);
        Ok(())
    }
}
