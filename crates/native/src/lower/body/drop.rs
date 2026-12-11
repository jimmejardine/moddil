//! Drops: the drop flags, a `Drop` of a place by them, and drop glue (a type's `Drop` impl,
//! then its fields).

use std::collections::HashMap;

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{self, InstBuilder, types};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{FuncId, Module};
use moddil_mir::{Body, Local, LocalDecl, Operand, Place, Statement, Terminator};
use moddil_sema::{Solver, Src, Ty};
use moddil_syntax::TextRange;

use super::call::Run;
use super::{Loc, Lower, PlaceRef, rvalue_operands};
use crate::layout::Shape;
use crate::lower::{Compiler, ERROR_VALUE};

impl<M: Module> Compiler<'_, M> {
    /// `ty`'s drop glue, `fn(*mut T) -> i8`: declared (and queued) the first time it is needed.
    pub(in crate::lower) fn glue(&mut self, ty: &Ty) -> Result<FuncId, String> {
        if let Some(f) = self.glues.get(ty) {
            return Ok(*f);
        }
        let id = self.declare_item("drop", &[Ty::reference(true, Ty::Unit)], &Ty::Unit, false)?;
        self.glues.insert(ty.clone(), id);
        self.glue_queue.push(ty.clone());
        Ok(id)
    }

    /// Compiles `ty`'s drop glue.
    pub(in crate::lower) fn glue_body(&mut self, ty: &Ty) -> Result<(), String> {
        let id = self.glues[ty];
        let body = Body {
            name: format!("drop of `{ty}`"),
            src: Src::Prelude,
            track_caller: false,
            locals: vec![
                LocalDecl {
                    ty: Ty::Unit,
                    name: None,
                },
                LocalDecl {
                    ty: Ty::reference(true, Ty::Unit),
                    name: None,
                },
            ],
            arg_count: 1,
            blocks: Vec::new(),
            strs: Vec::new(),
            targets: Vec::new(),
            cleanups: Vec::new(),
            cleanup_locals: 0,
            late: Vec::new(),
            escape: None,
        };
        let params = [Ty::reference(true, Ty::Unit)];
        let mut ctx = self.module.make_context();
        ctx.func.signature = self.signature(&params, &Ty::Unit, false)?;
        let mut fctx = FunctionBuilderContext::new();
        let mut lw = Lower {
            c: self,
            body: &body,
            targs: &[],
            tys: vec![Ty::Unit, Ty::reference(true, Ty::Unit)],
            file: 0,
            tracked: true,
            closure: false,
            safe_points: false,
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
        let entry = lw.b.create_block();
        lw.b.append_block_params_for_function_params(entry);
        lw.b.switch_to_block(entry);
        let addr = lw.b.block_params(entry)[0];
        lw.err_ptr = Some(lw.b.block_params(entry)[1]);
        lw.drop_own(addr, ty)?;
        lw.return_status(0)?;
        lw.b.seal_all_blocks();
        let config = lw.c.module.target_config();
        lw.b.finalize(config);
        self.module
            .define_function(id, &mut ctx)
            .map_err(|e| format!("Cranelift: {e:?}"))?;
        self.module.clear_context(&mut ctx);
        Ok(())
    }
}

impl<M: Module> Lower<'_, '_, '_, M> {
    // ----- drops -----------------------------------------------------------------------------

    pub(super) fn needs_drop(&self, ty: &Ty) -> bool {
        Solver::new(self.c.items, &[]).needs_drop(ty)
    }

    /// The drop flags: one for each local whose type needs dropping, and one for each part of a
    /// local that is moved out of. A local's starts set if it is an argument; a part's starts
    /// set, as only its local's says whether there is anything there.
    pub(super) fn drop_flags(&mut self) {
        let mut moved: Vec<Place> = Vec::new();
        let mut note = |o: &Operand| {
            if let Operand::Move(p) = o
                && !p.is_indirect()
                && !p.projection.is_empty()
                && !moved.contains(p)
            {
                moved.push(p.clone());
            }
        };
        for bb in &self.body.blocks {
            for st in &bb.statements {
                match st {
                    Statement::Assign(_, r) => rvalue_operands(r, &mut note),
                    Statement::Observe { value, .. } => note(value),
                    Statement::Assert { cond, .. } => note(cond),
                    _ => {}
                }
            }
            match &bb.terminator {
                Terminator::Call { args, .. } => args.iter().for_each(&mut note),
                Terminator::SwitchBool { cond, .. } => note(cond),
                _ => {}
            }
        }
        for i in 0..self.tys.len() {
            if self.needs_drop(&self.tys[i].clone()) {
                let set = (1..=self.body.arg_count).contains(&i);
                let v = self.b.declare_var(types::I8);
                let x = self.b.ins().iconst(types::I8, i64::from(set));
                self.b.def_var(v, x);
                self.flags.insert(Place::local(Local(i as u32)), v);
            }
        }
        for p in moved {
            if !self.flags.contains_key(&Place::local(p.local)) {
                continue;
            }
            let v = self.b.declare_var(types::I8);
            let x = self.b.ins().iconst(types::I8, 1);
            self.b.def_var(v, x);
            self.flags.insert(p, v);
        }
    }

    pub(super) fn set_flag(&mut self, p: &Place, to: bool) {
        if let Some(&v) = self.flags.get(p) {
            let x = self.b.ins().iconst(types::I8, i64::from(to));
            self.b.def_var(v, x);
        }
    }

    /// After `place` is assigned: it, and each part of it, holds a value.
    pub(super) fn set_init(&mut self, place: &Place) {
        if place.is_indirect() {
            return;
        }
        // A `Simd` in vector variables written through its slot: read back (`addr_of`).
        let i = place.local.index();
        if place.projection.is_empty() && self.through_slot.borrow_mut().remove(&i) {
            let Loc::Vecs { slot, .. } = &self.locs[i] else {
                unreachable!("a local in vector variables")
            };
            let slot = *slot;
            self.vecs_from(i, slot);
        }
        let parts: Vec<Place> = self
            .flags
            .keys()
            .filter(|p| p.local == place.local && p.projection.starts_with(&place.projection))
            .cloned()
            .collect();
        for p in parts {
            self.set_flag(&p, true);
        }
    }

    /// A `Drop` of `place`: what of it is still there, by its flags; only its fields if
    /// `glue_only`.
    pub(super) fn drop_place(&mut self, place: &Place, glue_only: bool) -> Result<(), String> {
        let r = self.place(place)?;
        if !self.needs_drop(&r.ty) {
            return Ok(());
        }
        if place.is_indirect() {
            let a = self.addr_or_dangling(&r)?;
            return if glue_only {
                self.glue_fields(a, &r.ty)
            } else {
                self.drop_value(a, &r.ty)
            };
        }
        self.drop_path(place, glue_only)?;
        let parts: Vec<Place> = self
            .flags
            .keys()
            .filter(|p| p.local == place.local && p.projection.starts_with(&place.projection))
            .cloned()
            .collect();
        for p in parts {
            self.set_flag(&p, false);
        }
        Ok(())
    }

    fn drop_path(&mut self, place: &Place, glue_only: bool) -> Result<(), String> {
        let r = self.place(place)?;
        let ty = r.ty.clone();
        if !self.needs_drop(&ty) {
            return Ok(());
        }
        let join = self.b.create_block();
        if let Some(&flag) = self.flags.get(place) {
            let set = self.b.use_var(flag);
            let yes = self.b.create_block();
            self.b.ins().brif(set, yes, &[], join, &[]);
            self.b.switch_to_block(yes);
        }
        let addr = self.addr_or_dangling(&r)?;
        let parts: Vec<Place> = self
            .flags
            .keys()
            .filter(|p| {
                p.local == place.local
                    && p.projection.len() > place.projection.len()
                    && p.projection.starts_with(&place.projection)
            })
            .cloned()
            .collect();
        if parts.is_empty() {
            if glue_only {
                self.glue_fields(addr, &ty)?;
            } else {
                self.drop_value(addr, &ty)?;
            }
        } else {
            // Parts of it are moved out of: each field by its own flags.
            let l = self.layout(&ty)?;
            match &l.shape {
                Shape::Fields(fs) => {
                    for i in (0..fs.len()).rev() {
                        self.drop_path(&place.field(i as u32), false)?;
                    }
                }
                Shape::Enum { variants, .. } => {
                    let d = self.discriminant(&r)?;
                    for (v, fs) in variants.iter().enumerate() {
                        let down = place.downcast(v as u32);
                        if !parts
                            .iter()
                            .any(|p| p.projection.starts_with(&down.projection))
                        {
                            continue;
                        }
                        let yes = self.b.create_block();
                        let no = self.b.create_block();
                        let is = self.b.ins().icmp_imm_s(IntCC::Equal, d, v as i64);
                        self.b.ins().brif(is, yes, &[], no, &[]);
                        self.b.switch_to_block(yes);
                        for i in (0..fs.len()).rev() {
                            self.drop_path(&down.field(i as u32), false)?;
                        }
                        self.b.ins().jump(join, &[]);
                        self.b.switch_to_block(no);
                    }
                    // A variant none of whose parts is moved out of: all of it.
                    if glue_only {
                        self.glue_fields(addr, &ty)?;
                    } else {
                        self.drop_value(addr, &ty)?;
                    }
                }
                // An error set holds one member: if it is the one moved out of whole (a caught
                // error, `err as Missing`), nothing is left (`err.catch.1`).
                Shape::Errors(ms) => {
                    let id = self
                        .b
                        .ins()
                        .load(types::I64, ir::MemFlagsData::trusted(), addr, 0);
                    for (k, m) in ms.iter().enumerate() {
                        let (Some(&flag), Some(n)) =
                            (self.flags.get(&place.downcast(k as u32)), m.adt())
                        else {
                            continue;
                        };
                        let set = self.b.use_var(flag);
                        let is = self.b.ins().icmp_imm_s(IntCC::Equal, id, i64::from(n));
                        let unset = self.b.ins().icmp_imm_u(IntCC::Equal, set, 0);
                        let gone = self.b.ins().band(is, unset);
                        let next = self.b.create_block();
                        self.b.ins().brif(gone, join, &[], next, &[]);
                        self.b.switch_to_block(next);
                    }
                    self.drop_value(addr, &ty)?;
                }
                _ => self.drop_value(addr, &ty)?,
            }
        }
        self.b.ins().jump(join, &[]);
        self.b.switch_to_block(join);
        Ok(())
    }

    /// Drops the value of type `ty` at `addr`: calls its drop glue.
    pub(super) fn drop_value(&mut self, addr: ir::Value, ty: &Ty) -> Result<(), String> {
        if !self.needs_drop(ty) {
            return Ok(());
        }
        let f = self.c.glue(ty)?;
        let span = self.span;
        self.emit_call(Run::Direct(f, Ty::Unit), vec![addr], None, span)
    }

    /// A type's drop glue, at `addr`: its `Drop` impl if it has one (which then drops the
    /// fields), or else its fields'.
    fn drop_own(&mut self, addr: ir::Value, ty: &Ty) -> Result<(), String> {
        if let Ty::Adt(a, ..) = ty
            && let Some(drop) = self.c.items.destructor_trait(*a)
        {
            let items = self.c.items;
            let decl = items.traits[drop.trait_ as usize].methods[0];
            let (f, targs) = Solver::new(items, &[])
                .impl_method(decl, ty, &drop)
                .ok_or("a destructor")?;
            if items.fns[f as usize].intrinsic {
                return self.native_drop(addr, ty);
            }
            let (id, params, ret) = self.c.declare_fn(f, &targs)?;
            let at = PlaceRef::at(addr, ty.clone());
            let v = self.read(&at)?;
            let vals = self.pass_value(v, &params[0])?;
            let span = self.span;
            return self.emit_call(Run::Direct(id, ret), vals, None, span);
        }
        self.glue_fields(addr, ty)
    }

    /// Drops the fields of the value of type `ty` at `addr`: last to first (a variant's, for an
    /// enum), an array's and a `Buf`'s elements first to last, and then a `Buf`'s memory.
    fn glue_fields(&mut self, addr: ir::Value, ty: &Ty) -> Result<(), String> {
        let l = self.layout(ty)?;
        match &l.shape {
            Shape::Fields(fs) => {
                for (off, t) in fs.iter().rev() {
                    let a = self.offset(addr, *off);
                    self.drop_value(a, t)?;
                }
            }
            Shape::Enum { variants, .. } => {
                let at = PlaceRef::at(addr, ty.clone());
                let d = self.discriminant(&at)?;
                let join = self.b.create_block();
                for (v, fs) in variants.iter().enumerate() {
                    if !fs.iter().any(|(_, t)| self.needs_drop(t)) {
                        continue;
                    }
                    let yes = self.b.create_block();
                    let no = self.b.create_block();
                    let is = self.b.ins().icmp_imm_s(IntCC::Equal, d, v as i64);
                    self.b.ins().brif(is, yes, &[], no, &[]);
                    self.b.switch_to_block(yes);
                    for (off, t) in fs.iter().rev() {
                        let a = self.offset(addr, *off);
                        self.drop_value(a, t)?;
                    }
                    self.b.ins().jump(join, &[]);
                    self.b.switch_to_block(no);
                }
                self.b.ins().jump(join, &[]);
                self.b.switch_to_block(join);
            }
            Shape::Array { elem, stride, len } => {
                let (elem, stride, len) = (elem.clone(), *stride, *len);
                let n = self.b.ins().iconst(types::I64, i64::from(len));
                self.each(addr, n, stride, &elem)?;
            }
            Shape::Buf(elem) => {
                let elem = elem.clone();
                let w = self.wb();
                let p = self.load_word(addr, 0);
                let n = self.load_len(addr, w);
                let cap = self.load_len(addr, 2 * w);
                if matches!(elem, Ty::Dyn(..)) {
                    // A `Box<dyn Trait>`'s: its value is dropped by its vtable's glue.
                    let vt = self.load_word(addr, 3 * w);
                    let has = self.b.ins().icmp_imm_s(IntCC::NotEqual, n, 0);
                    let yes = self.b.create_block();
                    let join = self.b.create_block();
                    self.b.ins().brif(has, yes, &[], join, &[]);
                    self.b.switch_to_block(yes);
                    let glue = self.load_word(vt, w);
                    let params = vec![Ty::reference(true, Ty::Unit)];
                    let span = self.span;
                    self.emit_call(Run::Indirect(glue, params, Ty::Unit), vec![p], None, span)?;
                    self.b.ins().jump(join, &[]);
                    self.b.switch_to_block(join);
                    self.free_dyn(p, vt, Some(cap))?;
                } else {
                    let e = self.layout(&elem)?;
                    let stride = e.size.div_ceil(e.align) * e.align;
                    self.each(p, n, stride, &elem)?;
                    let bytes = self.b.ins().imul_imm_s(cap, i64::from(stride));
                    let align = self.b.ins().iconst(types::I64, i64::from(e.align));
                    self.heap_free(p, bytes, align)?;
                }
            }
            // An error set: the member it holds, by its id.
            Shape::Errors(ms) => {
                let ms = ms.clone();
                let id = self
                    .b
                    .ins()
                    .load(types::I64, ir::MemFlagsData::trusted(), addr, 0);
                let join = self.b.create_block();
                for m in &ms {
                    let Some(n) = m.adt() else { continue };
                    if !self.needs_drop(m) {
                        continue;
                    }
                    let yes = self.b.create_block();
                    let no = self.b.create_block();
                    let is = self.b.ins().icmp_imm_s(IntCC::Equal, id, i64::from(n));
                    self.b.ins().brif(is, yes, &[], no, &[]);
                    self.b.switch_to_block(yes);
                    let at = self.offset(addr, ERROR_VALUE);
                    self.drop_value(at, m)?;
                    self.b.ins().jump(join, &[]);
                    self.b.switch_to_block(no);
                }
                self.b.ins().jump(join, &[]);
                self.b.switch_to_block(join);
            }
            Shape::Scalar(_) | Shape::Empty | Shape::Wide => {}
            // Dropped field by field only through its owner (`Rc`'s `drop_in_place`).
            Shape::Tail(_) => return Err(format!("dropping a `{ty}` as a whole")),
        }
        Ok(())
    }

    /// Frees the memory of a `Buf<dyn Trait>` (of `cap` values, or one) at `p`, by its vtable's
    /// size and alignment.
    pub(super) fn free_dyn(
        &mut self,
        p: ir::Value,
        vt: ir::Value,
        cap: Option<ir::Value>,
    ) -> Result<(), String> {
        let w = self.wb();
        let size = self.load_len(vt, 2 * w);
        let align = self.load_len(vt, 3 * w);
        let bytes = match cap {
            Some(c) => self.b.ins().imul(size, c),
            None => size,
        };
        self.heap_free(p, bytes, align)
    }

    /// Drops each of the `n` values of type `elem` from `base`, `stride` apart, first to last.
    fn each(
        &mut self,
        base: ir::Value,
        n: ir::Value,
        stride: u32,
        elem: &Ty,
    ) -> Result<(), String> {
        if !self.needs_drop(elem) {
            return Ok(());
        }
        let head = self.b.create_block();
        let body = self.b.create_block();
        let done = self.b.create_block();
        self.b.append_block_param(head, types::I64);
        let zero = self.b.ins().iconst(types::I64, 0);
        self.b.ins().jump(head, &[ir::BlockArg::Value(zero)]);
        self.b.switch_to_block(head);
        let i = self.b.block_params(head)[0];
        let more = self.b.ins().icmp(IntCC::SignedLessThan, i, n);
        self.b.ins().brif(more, body, &[], done, &[]);
        self.b.switch_to_block(body);
        let off = self.b.ins().imul_imm_s(i, i64::from(stride));
        let off = self.word_of(off);
        let a = self.b.ins().iadd(base, off);
        self.drop_value(a, elem)?;
        let next = self.b.ins().iadd_imm_s(i, 1);
        self.b.ins().jump(head, &[ir::BlockArg::Value(next)]);
        self.b.switch_to_block(done);
        Ok(())
    }

    /// A C-ABI drop of `ty` for the runtime, or null if it needs no dropping.
    pub(super) fn drop_fn(&mut self, ty: &Ty) -> Result<ir::Value, String> {
        let ptr = self.ptr();
        if !self.needs_drop(ty) {
            return Ok(self.b.ins().iconst(ptr, 0));
        }
        let d = self.c.c_drop(ty)?;
        let fref = self.c.module.declare_func_in_func(d, self.b.func);
        Ok(self.b.ins().func_addr(ptr, fref))
    }
}
