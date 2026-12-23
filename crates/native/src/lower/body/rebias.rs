//! Handing an `Rc`'s bias to the task it is moved to (`rc.task.2`): rebias glue, which finds the
//! `Rc`s a value owns (in its fields, its variant's, its arrays' and `Buf`s' elements, an error
//! set's member) and runs the prelude's `__rc_claim` on each. It stops at an `Rc`: what the `Rc`
//! shares is not looked into. A task runs it on what it is moved: a value it receives, its captures
//! as it starts, and the result of a task it joins, which no other task can hold or borrow.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{self, InstBuilder, types};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::FuncId;
use moddil_mir::{Body, LocalDecl};
use moddil_sema::{Lang, Src, Ty};

use super::call::Run;
use super::{Lower, PlaceRef};
use crate::backend::{Returns, Target};
use crate::lower::abi::entry_block;
use crate::lower::{Compiler, ERROR_VALUE};
use moddil_layout::Shape;

impl<M: Target> Compiler<'_, M> {
    /// Whether a value of type `ty` can own an `Rc` (not through a borrow, a raw pointer or a
    /// `dyn` value): whether rebias glue has anything to do for it.
    pub(in crate::lower) fn holds_rc(&mut self, ty: &Ty) -> Result<bool, String> {
        if let Some(&h) = self.holds_rc.get(ty) {
            return Ok(h);
        }
        // What can be reached from `ty` is found afresh, so a type that contains itself (through
        // a `Box`) is not taken for one without an `Rc` while it is being looked into.
        let rc = self.items.lang(Lang::Rc);
        let mut seen = std::collections::HashSet::new();
        let mut todo = vec![ty.clone()];
        let mut found = false;
        while let Some(t) = todo.pop() {
            if !seen.insert(t.clone()) {
                continue;
            }
            if matches!(&t, Ty::Adt(a, ..) if Some(*a) == rc) {
                found = true;
                break;
            }
            let l = self.layouts.of(&t)?;
            match &l.shape {
                Shape::Fields(fs) => todo.extend(fs.iter().map(|(_, t)| t.clone())),
                Shape::Enum { variants, .. } => {
                    todo.extend(variants.iter().flatten().map(|(_, t)| t.clone()));
                }
                Shape::Array { elem, .. } => todo.push(elem.clone()),
                Shape::Buf(elem) if !matches!(elem, Ty::Dyn(..)) => todo.push(elem.clone()),
                Shape::Errors(ms) => todo.extend(ms.iter().cloned()),
                _ => {}
            }
        }
        self.holds_rc.insert(ty.clone(), found);
        Ok(found)
    }

    /// `ty`'s rebias glue, `fn(*mut T)`: declared (and queued) the first time it is needed.
    pub(in crate::lower) fn rebias_glue(&mut self, ty: &Ty) -> Result<FuncId, String> {
        if let Some(f) = self.rebias_glues.get(ty) {
            return Ok(*f);
        }
        let id = self.declare_item("rebias", &[Ty::reference(true, Ty::Unit)], &Ty::Unit, false)?;
        self.rebias_glues.insert(ty.clone(), id);
        self.rebias_queue.push(ty.clone());
        Ok(id)
    }

    /// Compiles `ty`'s rebias glue.
    pub(in crate::lower) fn rebias_body(&mut self, ty: &Ty) -> Result<(), String> {
        let id = self.rebias_glues[ty];
        let body = Body {
            name: format!("rebias of `{ty}`"),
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
            cleanup_locals: 0..0,
            late: Vec::new(),
            escape: None,
            flags: Vec::new(),
        };
        let params = [Ty::reference(true, Ty::Unit)];
        let mut ctx = self.module.make_context();
        ctx.func.signature = self.signature(&params, &Ty::Unit, false)?;
        let mut fctx = FunctionBuilderContext::new();
        let b = FunctionBuilder::new(&mut ctx.func, &mut fctx);
        let mut lw = Lower::new(self, &body, &[], b, false, false);
        let params = entry_block(&mut lw.b);
        lw.err_ptr = Some(params[1]);
        lw.rebias_fields(params[0], ty)?;
        lw.return_status(0)?;
        lw.b.seal_all_blocks();
        let config = lw.c.module.target_config();
        lw.b.finalize(config);
        self.define(id, &mut ctx, Returns::Status)?;
        self.module.clear_context(&mut ctx);
        Ok(())
    }
}

impl<M: Target> Lower<'_, '_, '_, M> {
    /// Hands the running task the bias of each `Rc` the value of type `ty` at `addr` owns
    /// (`rc.task.2`): nothing, for a type that cannot own one.
    pub(super) fn rebias(&mut self, addr: ir::Value, ty: &Ty) -> Result<(), String> {
        if !self.c.holds_rc(ty)? {
            return Ok(());
        }
        let span = self.span;
        if matches!(ty, Ty::Adt(a, ..) if Some(*a) == self.c.items.lang(Lang::Rc)) {
            let f = self
                .c
                .items
                .prelude_fn("__rc_claim")
                .ok_or("the prelude's `__rc_claim`")?;
            let (id, params, ret) = self.c.declare_fn(f, &[ty.args()[0].clone()])?;
            let vals = self.pass_value(super::Val::Scalar(addr), &params[0])?;
            return self.emit_call(Run::Direct(id, ret), vals, None, span);
        }
        let f = self.c.rebias_glue(ty)?;
        self.emit_call(Run::Direct(f, Ty::Unit), vec![addr], None, span)
    }

    /// The fields of the value of type `ty` at `addr`, each rebiased: a variant's, for an enum,
    /// an array's and a `Buf`'s elements, an error set's member.
    fn rebias_fields(&mut self, addr: ir::Value, ty: &Ty) -> Result<(), String> {
        let l = self.layout(ty)?;
        match &l.shape {
            Shape::Fields(fs) => {
                for (off, t) in fs.clone() {
                    let a = self.offset(addr, off);
                    self.rebias(a, &t)?;
                }
            }
            Shape::Enum { variants, .. } => {
                let variants = variants.clone();
                let at = PlaceRef::at(addr, ty.clone());
                let d = self.discriminant(&at)?;
                let join = self.b.create_block();
                for (v, fs) in variants.iter().enumerate() {
                    let mut any = false;
                    for (_, t) in fs {
                        any |= self.c.holds_rc(t)?;
                    }
                    if !any {
                        continue;
                    }
                    let yes = self.b.create_block();
                    let no = self.b.create_block();
                    let is = self.b.ins().icmp_imm_s(IntCC::Equal, d, v as i64);
                    self.b.ins().brif(is, yes, &[], no, &[]);
                    self.b.switch_to_block(yes);
                    for (off, t) in fs {
                        let a = self.offset(addr, *off);
                        self.rebias(a, t)?;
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
                self.rebias_each(addr, n, stride, &elem)?;
            }
            Shape::Buf(elem) if !matches!(elem, Ty::Dyn(..)) => {
                let elem = elem.clone();
                let w = self.wb();
                let p = self.load_word(addr, 0);
                let n = self.load_len(addr, w);
                let e = self.layout(&elem)?;
                let stride = e.size.div_ceil(e.align) * e.align;
                self.rebias_each(p, n, stride, &elem)?;
            }
            Shape::Errors(ms) => {
                let ms = ms.clone();
                let id = self
                    .b
                    .ins()
                    .load(types::I64, ir::MemFlagsData::trusted(), addr, 0);
                let join = self.b.create_block();
                for m in &ms {
                    let Some(n) = m.adt() else { continue };
                    if !self.c.holds_rc(m)? {
                        continue;
                    }
                    let yes = self.b.create_block();
                    let no = self.b.create_block();
                    let is = self.b.ins().icmp_imm_s(IntCC::Equal, id, i64::from(n));
                    self.b.ins().brif(is, yes, &[], no, &[]);
                    self.b.switch_to_block(yes);
                    let at = self.offset(addr, ERROR_VALUE);
                    self.rebias(at, m)?;
                    self.b.ins().jump(join, &[]);
                    self.b.switch_to_block(no);
                }
                self.b.ins().jump(join, &[]);
                self.b.switch_to_block(join);
            }
            _ => {}
        }
        Ok(())
    }

    /// Rebiases the `n` values of type `elem` from `base`, `stride` bytes apart.
    fn rebias_each(
        &mut self,
        base: ir::Value,
        n: ir::Value,
        stride: u32,
        elem: &Ty,
    ) -> Result<(), String> {
        if !self.c.holds_rc(elem)? {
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
        self.rebias(a, elem)?;
        let next = self.b.ins().iadd_imm_s(i, 1);
        self.b.ins().jump(head, &[ir::BlockArg::Value(next)]);
        self.b.switch_to_block(done);
        Ok(())
    }
}
