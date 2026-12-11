//! One MIR body lowered ([`Lower`]): where its locals are, its frame and blocks, and its
//! statements and terminators. The child modules lower what those are made of.

mod buf;
mod call;
mod core_mod;
mod drop;
mod error;
mod ffi;
mod intrinsic;
mod num;
mod operand;
mod place;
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
use cranelift_module::{FuncId, Module};
use moddil_mir::{Body, Local, Operand, Place, Projection, Rvalue, Statement, Terminator};
use moddil_rt::RtFn;
use moddil_sema::{Item, Ty};
use moddil_syntax::TextRange;

use super::abi::{Pass, pass_of, stack_slot, store_pass};
use super::{Compiler, Site};
use crate::layout::{Layout, Shape};

/// Each operand of `r`.
fn rvalue_operands(r: &Rvalue, f: &mut impl FnMut(&Operand)) {
    match r {
        Rvalue::Use(a)
        | Rvalue::Unary(_, a)
        | Rvalue::NegOverflows(a)
        | Rvalue::Unsize(a, _)
        | Rvalue::Widen(a, _)
        | Rvalue::Repeat(a, _)
        | Rvalue::InBounds(a, _) => f(a),
        Rvalue::Binary(_, a, b) | Rvalue::Overflows(_, a, b) | Rvalue::SpanOk(a, b, _) => {
            f(a);
            f(b);
        }
        Rvalue::Aggregate(_, xs) => xs.iter().for_each(f),
        _ => {}
    }
}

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
    /// variables, and a slot to write it through where a write needs an address.
    Vecs {
        vars: Vec<Variable>,
        slot: ir::Value,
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
struct Lower<'a, 'c, 'db, M: Module> {
    c: &'a mut Compiler<'db, M>,
    body: &'a Body,
    /// Its type arguments.
    targs: &'a [Ty],
    /// Its locals' types, concrete.
    tys: Vec<Ty>,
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
    b: FunctionBuilder<'c>,
    locs: Vec<Loc>,
    /// Each MIR block's Cranelift block (`None` for cleanup code, which only unwinding runs).
    blocks: Vec<Option<ir::Block>>,
    /// The drop flags: for each local that may need dropping, and each part of one that is
    /// moved out of, whether it holds a value.
    flags: HashMap<Place, Variable>,
    /// Where an error this body raises goes.
    err_ptr: Option<ir::Value>,
    /// The block and statement being lowered (the statement past the last: the terminator),
    /// which says where unwinding from here goes.
    point: (usize, usize),
    /// Each local assigned once, and what it is assigned (to trace a `select`'s arms).
    defs: HashMap<u32, Rvalue>,
    /// The `Simd` locals in vector variables just written through their slots, to read back
    /// once the write is done.
    through_slot: std::cell::RefCell<HashSet<usize>>,
}

impl<M: Module> Compiler<'_, M> {
    /// Compiles `item`'s body, with type arguments `targs`, as function `id`.
    pub(super) fn body_of(
        &mut self,
        item: Item,
        targs: &[Ty],
        id: FuncId,
        params: &[Ty],
        ret: &Ty,
    ) -> Result<(), String> {
        let body = self.mir(item)?.clone();
        let file = body.src.file().unwrap_or(0);
        // Its traps are reported where untracked code called it.
        let tracked = body.track_caller || !body.src.is_file();
        let tys = body
            .locals
            .iter()
            .map(|l| self.concrete(&l.ty, targs))
            .collect();
        let closure = matches!(item, Item::Closure(..));
        let bounded = matches!(item, Item::Fn(f) if self.items.fns[f as usize].bounded);
        let safe_points = self.rt.preempt().is_some() && !bounded;
        let mut ctx = self.module.make_context();
        ctx.func.signature = self.signature(params, ret, closure)?;
        let mut fctx = FunctionBuilderContext::new();
        let mut lw = Lower {
            c: self,
            body: &body,
            targs,
            tys,
            file,
            tracked,
            closure,
            safe_points,
            span: TextRange::default(),
            b: FunctionBuilder::new(&mut ctx.func, &mut fctx),
            locs: Vec::new(),
            blocks: Vec::new(),
            flags: HashMap::new(),
            err_ptr: None,
            point: (0, 0),
            defs: HashMap::new(),
            through_slot: Default::default(),
        };
        lw.function()?;
        let config = lw.c.module.target_config();
        lw.b.finalize(config);
        self.module
            .define_function(id, &mut ctx)
            .map_err(|e| format!("Cranelift: {e:?}"))?;
        if let (Some(lines), Some(code)) = (&mut self.lines, ctx.compiled_code()) {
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

impl<M: Module> Lower<'_, '_, '_, M> {
    fn ptr(&self) -> ir::Type {
        self.c.layouts.word()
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

    fn layout(&mut self, ty: &Ty) -> Result<Arc<Layout>, String> {
        self.c.layouts.of(ty)
    }

    /// A stack slot of layout `l`'s size, at least 8-byte aligned, and its address.
    fn slot(&mut self, l: &Layout) -> ir::Value {
        let ptr = self.ptr();
        stack_slot(&mut self.b, l.size, l.align, ptr)
    }

    /// The locals some `&` or `&mut` takes the address of (not through a borrow they hold).
    fn borrowed(&self) -> HashSet<u32> {
        let mut out = HashSet::new();
        for bb in &self.body.blocks {
            for s in &bb.statements {
                if let Statement::Assign(_, Rvalue::Ref(_, p)) = s
                    && p.projection.first() != Some(&Projection::Deref)
                {
                    out.insert(p.local.0);
                }
            }
        }
        out
    }

    fn function(&mut self) -> Result<(), String> {
        let entry = self.b.create_block();
        self.b.append_block_params_for_function_params(entry);
        self.b.switch_to_block(entry);
        let params = self.b.block_params(entry).to_vec();
        let borrowed = self.borrowed();
        let vectors = self.vector_locals(&borrowed);
        let mut k = 0;
        for i in 0..self.tys.len() {
            let layout = self.c.layouts.of(&self.tys[i])?;
            let pass = pass_of(&layout);
            let arg = (1..=self.body.arg_count).contains(&i);
            // A `Simd` kept in vector variables, a 128-bit chunk each (`simd.*`); a parameter's
            // loaded from where it is passed, below.
            if let Some((vt, chunks)) = vectors.get(&i)
                && !arg
            {
                let zero = self.b.ins().iconst(types::I64, 0);
                let zero = self.b.ins().splat(types::I64X2, zero);
                let little = ir::MemFlagsData::new().with_endianness(ir::Endianness::Little);
                let zero = self.b.ins().bitcast(*vt, little, zero);
                let vars = (0..*chunks)
                    .map(|_| {
                        let v = self.b.declare_var(*vt);
                        self.b.def_var(v, zero);
                        v
                    })
                    .collect();
                let slot = self.slot(&layout);
                self.locs.push(Loc::Vecs { vars, slot });
                continue;
            }
            let loc = match (&layout.shape, borrowed.contains(&(i as u32))) {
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
                    let var = self.b.declare_var(*t);
                    let v = if arg {
                        k += 1;
                        params[k - 1]
                    } else {
                        self.zero(*t)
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
                (Loc::Mem(at), Some((vt, chunks))) if !(self.closure && i == 1) => {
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
                    Loc::Vecs { vars, slot }
                }
                (loc, _) => loc,
            };
            self.locs.push(loc);
        }
        // A result returned indirectly is written where the caller says, the last parameter.
        let ret_layout = self.c.layouts.of(&self.tys[0])?;
        if pass_of(&ret_layout) == Pass::Indirect {
            self.locs[0] = Loc::Mem(params[params.len() - 2]);
        }
        self.err_ptr = params.last().copied();
        let mut counts: HashMap<u32, usize> = HashMap::new();
        for bb in &self.body.blocks {
            for st in &bb.statements {
                if let Statement::Assign(p, r) = st
                    && p.projection.is_empty()
                {
                    *counts.entry(p.local.0).or_default() += 1;
                    self.defs.insert(p.local.0, r.clone());
                }
            }
        }
        self.defs.retain(|l, _| counts[l] == 1);
        self.drop_flags();
        let reachable = self.reachable()?;
        for r in reachable {
            self.blocks.push(r.then(|| self.b.create_block()));
        }
        let first = self.block(0)?;
        self.b.ins().jump(first, &[]);
        for (i, bb) in self.body.blocks.iter().enumerate() {
            let Some(block) = self.blocks[i] else {
                continue;
            };
            self.b.switch_to_block(block);
            for (k, s) in bb.statements.iter().enumerate() {
                self.point = (i, k);
                if let Some(span) = bb.spans.get(k) {
                    let loc = self.c.srcloc(self.file, span.start);
                    self.b.set_srcloc(loc);
                }
                self.statement(s)?;
            }
            self.point = (i, bb.statements.len());
            let loc = self.c.srcloc(self.file, bb.terminator_span.start);
            self.b.set_srcloc(loc);
            self.terminator(&bb.terminator, bb.terminator_span)?;
            // A write through a slot that `set_init` did not read back is on an edge that
            // left the value unwritten.
            self.through_slot.borrow_mut().clear();
        }
        self.b.seal_all_blocks();
        Ok(())
    }

    /// Which blocks control can reach: not cleanup code, and not the error edge of a call whose
    /// error is `!`.
    fn reachable(&mut self) -> Result<Vec<bool>, String> {
        let mut seen = vec![false; self.body.blocks.len()];
        // Cleanup code is reached by unwinding.
        let mut todo: Vec<usize> = (0..self.body.blocks.len())
            .filter(|&b| self.body.blocks[b].cleanup)
            .collect();
        todo.push(0);
        while let Some(b) = todo.pop() {
            if seen[b] {
                continue;
            }
            seen[b] = true;
            let t = &self.body.blocks[b].terminator;
            let next = match t {
                Terminator::Call {
                    target,
                    on_error: Some((p, _)),
                    ..
                } if self
                    .c
                    .concrete(&self.body.locals[p.local.index()].ty, self.targs)
                    == Ty::Never =>
                {
                    vec![*target]
                }
                t => t.successors(),
            };
            todo.extend(next.into_iter().map(|b| b.index()));
        }
        Ok(seen)
    }

    fn block(&self, b: usize) -> Result<ir::Block, String> {
        self.blocks[b].ok_or_else(|| "unwinding".to_string())
    }

    fn zero(&mut self, t: ir::Type) -> ir::Value {
        match t {
            types::F32 => self.b.ins().f32const(0.0),
            types::F64 => self.b.ins().f64const(0.0),
            types::I128 => {
                let z = self.b.ins().iconst(types::I64, 0);
                self.b.ins().uextend(types::I128, z)
            }
            t => self.b.ins().iconst(t, 0),
        }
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
                let data = self.rt_call(self.c.rt.func(RtFn::Alloc), &[size, align]);
                self.write_error(data, v, &ty)?;
                let glue = self.drop_fn(&set)?;
                let t = self.c.error_vtables(&set)?;
                let gv = self.c.module.declare_data_in_func(t, self.b.func);
                let ptr = self.ptr();
                let table = self.b.ins().symbol_value(ptr, gv);
                let f = self
                    .c
                    .module
                    .declare_func_in_func(self.c.rt.func(RtFn::Suppressed), self.b.func);
                self.b.ins().call(f, &[data, size, align, glue, table]);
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
                let f = self
                    .c
                    .module
                    .declare_func_in_func(self.c.rt.func(RtFn::Trace), self.b.func);
                self.b.ins().call(f, &[site, start, np, nn]);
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
            Statement::Read(_)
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

    /// Hands the value at `addr` to the run's observer, for `site`.
    fn observe_call(&mut self, site: ir::Value, addr: ir::Value) {
        let f = self
            .c
            .module
            .declare_func_in_func(self.c.rt.func(RtFn::Observe), self.b.func);
        self.b.ins().call(f, &[site, addr]);
    }

    // ----- terminators -----------------------------------------------------------------------

    /// Before a jump to one of `targets`: if one is a loop's back-edge (a block at or before
    /// this one), a check of the preemption word, calling the runtime to give way when it is set
    /// (`runtime.md`: a long CPU loop never yields).
    fn safe_point(&mut self, targets: &[usize]) -> Result<(), String> {
        let Some(word) = self.c.rt.preempt() else {
            return Ok(());
        };
        if !self.safe_points || targets.iter().all(|&t| t > self.point.0) {
            return Ok(());
        }
        let ptr = self.ptr();
        let gv = self.c.module.declare_data_in_func(word, self.b.func);
        let at = self.b.ins().symbol_value(ptr, gv);
        let set = self
            .b
            .ins()
            .load(types::I8, ir::MemFlagsData::trusted(), at, 0);
        let slow = self.b.create_block();
        let on = self.b.create_block();
        self.b.set_cold_block(slow);
        self.b.ins().brif(set, slow, &[], on, &[]);
        self.b.switch_to_block(slow);
        let f = self
            .c
            .module
            .declare_func_in_func(self.c.rt.func(RtFn::SafePoint), self.b.func);
        self.b.ins().call(f, &[]);
        self.b.ins().jump(on, &[]);
        self.b.seal_block(slow);
        self.b.switch_to_block(on);
        self.b.seal_block(on);
        Ok(())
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
            Terminator::Unreachable => self.return_status(1)?,
            Terminator::Drop {
                place,
                target,
                glue_only,
            } => {
                self.drop_place(place, *glue_only)?;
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
                // An error edge whose error is `!` is never taken.
                let catch = match on_error {
                    Some((p, b)) if self.place(p)?.ty != Ty::Never => Some((p.clone(), *b)),
                    _ => None,
                };
                self.call(callee, args, dest, *target, catch, *range)?;
            }
            Terminator::Fail(e) => {
                // The error, tagged, where the caller said; the site; the failed status.
                let ty = self.operand_ty(e)?;
                let v = self.operand(e)?;
                let to = self.err_ptr.ok_or("an error with nowhere to go")?;
                self.write_error(to, v, &ty)?;
                let site = self.site(Site::Fail(self.file, span));
                let f = self
                    .c
                    .module
                    .declare_func_in_func(self.c.rt.func(RtFn::FailAt), self.b.func);
                self.b.ins().call(f, &[site]);
                self.return_status(2)?;
            }
            // Unwinding goes on in the caller.
            Terminator::Resume => self.return_status(3)?,
            // `escape v` (`expr.escape.1`): the value into the function's slot, then this frame
            // unwinds, as cancelling does; the function's last cleanup finds it there.
            Terminator::Escape { slot, value } => {
                // Under the escape lock, written only if still `None`: of a scope's tasks, the
                // first to `escape` wins (`expr.escape.3`).
                let lock = (self.c.module)
                    .declare_func_in_func(self.c.rt.func(RtFn::EscapeLock), self.b.func);
                self.b.ins().call(lock, &[]);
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
                let unlock = (self.c.module)
                    .declare_func_in_func(self.c.rt.func(RtFn::EscapeUnlock), self.b.func);
                self.b.ins().call(unlock, &[]);
                self.unwind()?;
            }
        }
        Ok(())
    }

    fn ret(&mut self) -> Result<(), String> {
        let s = self.b.ins().iconst(types::I8, 0);
        let mut rets = vec![s];
        let ty = self.tys[0].clone();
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
                    rets.push(self.b.ins().load(t, ir::MemFlagsData::trusted(), a, at));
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
