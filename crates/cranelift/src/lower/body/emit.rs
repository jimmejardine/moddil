//! What Cranelift emits for the lowering `moddil-lower` writes once: its instructions ([`Ir`]),
//! and what this backend does in its own way ([`Emit`]).

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{self, InstBuilder, types};
use cranelift_module::{DataId, FuncId};
use moddil_cast::{Fit, Low};
use moddil_layout::{Layout, Layouts, Scalar, TargetSpec};
use moddil_lower::{
    Cmp, Ctx, Emit, FloatCmp, FloatFn, Given, Home, Ir, PlaceRef, Run, Threads, Val,
};
use moddil_mir::CompileError;
use moddil_mir::{BlockId, Code, FnKind, Instance, Mono, Operand, Place, SimdOp, Site};
use moddil_rt::RtFn;
use moddil_rt::unwind::UNWIND;
use moddil_sema::{ClosureTy, Db, FnId, Item, ItemTree, Program, TraitRef, Ty};
use moddil_syntax::TextRange;

use super::trap::ColdPath;
use super::{Kept, Loc, Lower};
use crate::backend::Target;
use crate::lower::abi::{clif, copy_bytes, scalar_flags, scratch, stack_slot};
use crate::lower::unwind::{self, try_call};

/// The `by` of Cranelift's.
fn int_cc(by: Cmp) -> IntCC {
    match by {
        Cmp::Eq => IntCC::Equal,
        Cmp::Ne => IntCC::NotEqual,
        Cmp::Slt => IntCC::SignedLessThan,
        Cmp::Sle => IntCC::SignedLessThanOrEqual,
        Cmp::Sgt => IntCC::SignedGreaterThan,
        Cmp::Sge => IntCC::SignedGreaterThanOrEqual,
        Cmp::Ult => IntCC::UnsignedLessThan,
        Cmp::Ule => IntCC::UnsignedLessThanOrEqual,
        Cmp::Ugt => IntCC::UnsignedGreaterThan,
        Cmp::Uge => IntCC::UnsignedGreaterThanOrEqual,
    }
}

impl<M: Target> Lower<'_, '_, '_, M> {
    /// Address `at` and offset `off` as an instruction takes them, whose offset is signed: one
    /// past 2 GiB is added to the address first.
    fn reach(&mut self, at: ir::Value, off: u32) -> (ir::Value, i32) {
        match i32::try_from(off) {
            Ok(off) => (at, off),
            Err(_) => (self.offset(at, off), 0),
        }
    }

    /// The type of value `v`.
    pub(super) fn type_of(&self, v: ir::Value) -> ir::Type {
        self.b.func.dfg.value_type(v)
    }

    /// The constant of type `t` whose bits are `bits`'s low ones.
    fn bits_const(&mut self, t: ir::Type, bits: u128) -> ir::Value {
        match t {
            types::F32 => self
                .b
                .ins()
                .f32const(ir::immediates::Ieee32::with_bits(bits.low::<u32>())),
            types::F64 => self
                .b
                .ins()
                .f64const(ir::immediates::Ieee64::with_bits(bits.low::<u64>())),
            types::I128 => {
                let lo = self.b.ins().iconst(types::I64, bits.low::<i64>());
                let hi = self
                    .b
                    .ins()
                    .iconst(types::I64, ((bits >> 64) as u64).cast_signed());
                self.b.ins().iconcat(lo, hi)
            }
            // (As an immediate of its width, sign-extended.)
            t => {
                let k = 64 - t.bits();
                self.b.ins().iconst(t, ((bits.low::<i64>()) << k) >> k)
            }
        }
    }

    /// The `int` `v` as a word: an index or length, known to fit, to add to an address.
    pub(super) fn word_of(&mut self, v: ir::Value) -> ir::Value {
        let w = self.ptr();
        if self.type_of(v) == w {
            v
        } else {
            self.b.ins().ireduce(w, v)
        }
    }

    /// The word `v`, a length or an address, as an `int`.
    pub(super) fn int_of(&mut self, v: ir::Value) -> ir::Value {
        if self.type_of(v) == types::I64 {
            v
        } else {
            self.b.ins().uextend(types::I64, v)
        }
    }

    /// The address of `data`.
    fn data_addr(&mut self, data: DataId) -> ir::Value {
        let gv = self.c.module.declare_data_in_func(data, self.b.func);
        let ptr = self.ptr();
        self.b.ins().symbol_value(ptr, gv)
    }

    /// The address of function `f`.
    pub(super) fn func_addr(&mut self, f: FuncId) -> ir::Value {
        let fref = self.c.module.declare_func_in_func(f, self.b.func);
        let ptr = self.ptr();
        self.b.ins().func_addr(ptr, fref)
    }
}

impl<M: Target> Ir for Lower<'_, '_, '_, M> {
    type V = ir::Value;
    type Cond = ir::Value;
    type Block = ir::Block;
    type Func = (FuncId, Vec<Ty>, Ty);
    type Kept = Kept;

    fn bits(&mut self, s: Scalar, bits: u128) -> ir::Value {
        self.bits_const(clif(s), bits)
    }

    fn like(&mut self, v: ir::Value, bits: u128) -> ir::Value {
        self.bits_const(self.type_of(v), bits)
    }

    fn null(&mut self) -> ir::Value {
        let ptr = self.ptr();
        self.b.ins().iconst(ptr, 0)
    }

    fn dangling(&mut self, align: u32) -> ir::Value {
        let ptr = self.ptr();
        self.b.ins().iconst(ptr, i64::from(align.max(1)))
    }

    fn width(&self, v: ir::Value) -> u32 {
        self.type_of(v).bits()
    }

    fn add(&mut self, l: ir::Value, r: ir::Value) -> ir::Value {
        self.b.ins().iadd(l, r)
    }

    fn sub(&mut self, l: ir::Value, r: ir::Value) -> ir::Value {
        self.b.ins().isub(l, r)
    }

    fn mul(&mut self, l: ir::Value, r: ir::Value) -> ir::Value {
        self.b.ins().imul(l, r)
    }

    fn and(&mut self, l: ir::Value, r: ir::Value) -> ir::Value {
        self.b.ins().band(l, r)
    }

    fn or(&mut self, l: ir::Value, r: ir::Value) -> ir::Value {
        self.b.ins().bor(l, r)
    }

    fn xor(&mut self, l: ir::Value, r: ir::Value) -> ir::Value {
        self.b.ins().bxor(l, r)
    }

    fn neg(&mut self, v: ir::Value) -> ir::Value {
        self.b.ins().ineg(v)
    }

    fn shl(&mut self, v: ir::Value, by: u32) -> ir::Value {
        self.b.ins().ishl_imm_u(v, i64::from(by))
    }

    fn lshr(&mut self, v: ir::Value, by: u32) -> ir::Value {
        self.b.ins().ushr_imm_u(v, i64::from(by))
    }

    fn ashr(&mut self, v: ir::Value, by: u32) -> ir::Value {
        self.b.ins().sshr_imm_u(v, i64::from(by))
    }

    fn div(&mut self, l: ir::Value, r: ir::Value, signed: bool) -> ir::Value {
        if signed {
            self.b.ins().sdiv(l, r)
        } else {
            self.b.ins().udiv(l, r)
        }
    }

    fn rem(&mut self, l: ir::Value, r: ir::Value, signed: bool) -> ir::Value {
        if signed {
            self.b.ins().srem(l, r)
        } else {
            self.b.ins().urem(l, r)
        }
    }

    // (Cranelift takes an amount modulo the width.)
    fn shl_by(&mut self, v: ir::Value, by: ir::Value) -> ir::Value {
        self.b.ins().ishl(v, by)
    }

    fn shr_by(&mut self, v: ir::Value, by: ir::Value, signed: bool) -> ir::Value {
        if signed {
            self.b.ins().sshr(v, by)
        } else {
            self.b.ins().ushr(v, by)
        }
    }

    fn rotl(&mut self, v: ir::Value, by: ir::Value) -> ir::Value {
        self.b.ins().rotl(v, by)
    }

    fn add_overflows(&mut self, l: ir::Value, r: ir::Value, signed: bool) -> ir::Value {
        if signed {
            self.b.ins().sadd_overflow(l, r).1
        } else {
            self.b.ins().uadd_overflow(l, r).1
        }
    }

    fn sub_overflows(&mut self, l: ir::Value, r: ir::Value, signed: bool) -> ir::Value {
        if signed {
            self.b.ins().ssub_overflow(l, r).1
        } else {
            self.b.ins().usub_overflow(l, r).1
        }
    }

    fn mul_overflows(&mut self, l: ir::Value, r: ir::Value, signed: bool) -> ir::Value {
        if signed {
            self.b.ins().smul_overflow(l, r).1
        } else {
            self.b.ins().umul_overflow(l, r).1
        }
    }

    fn split(&mut self, v: ir::Value) -> (ir::Value, ir::Value) {
        self.b.ins().isplit(v)
    }

    fn join(&mut self, lo: ir::Value, hi: ir::Value) -> ir::Value {
        self.b.ins().iconcat(lo, hi)
    }

    fn not(&mut self, v: ir::Value) -> ir::Value {
        self.b.ins().bnot(v)
    }

    fn fadd(&mut self, l: ir::Value, r: ir::Value) -> ir::Value {
        self.b.ins().fadd(l, r)
    }

    fn fsub(&mut self, l: ir::Value, r: ir::Value) -> ir::Value {
        self.b.ins().fsub(l, r)
    }

    fn fmul(&mut self, l: ir::Value, r: ir::Value) -> ir::Value {
        self.b.ins().fmul(l, r)
    }

    fn fdiv(&mut self, l: ir::Value, r: ir::Value) -> ir::Value {
        self.b.ins().fdiv(l, r)
    }

    fn float_fn(&mut self, f: FloatFn, v: ir::Value) -> ir::Value {
        let ins = self.b.ins();
        match f {
            FloatFn::Neg => ins.fneg(v),
            FloatFn::Abs => ins.fabs(v),
            FloatFn::Sqrt => ins.sqrt(v),
            FloatFn::Floor => ins.floor(v),
            FloatFn::Ceil => ins.ceil(v),
            FloatFn::Trunc => ins.trunc(v),
        }
    }

    fn fcmp(&mut self, by: FloatCmp, l: ir::Value, r: ir::Value) -> ir::Value {
        let by = match by {
            FloatCmp::Eq => FloatCC::Equal,
            FloatCmp::Ne => FloatCC::NotEqual,
            FloatCmp::Lt => FloatCC::LessThan,
            FloatCmp::Le => FloatCC::LessThanOrEqual,
            FloatCmp::Gt => FloatCC::GreaterThan,
            FloatCmp::Ge => FloatCC::GreaterThanOrEqual,
            FloatCmp::Unordered => FloatCC::Unordered,
        };
        self.b.ins().fcmp(by, l, r)
    }

    fn float_to(&mut self, v: ir::Value, to: Scalar) -> ir::Value {
        let to = clif(to);
        match self.width(v).cmp(&to.bits()) {
            std::cmp::Ordering::Equal => v,
            std::cmp::Ordering::Greater => self.b.ins().fdemote(to, v),
            std::cmp::Ordering::Less => self.b.ins().fpromote(to, v),
        }
    }

    fn float_of(&mut self, v: ir::Value, to: Scalar, signed: bool) -> ir::Value {
        if signed {
            self.b.ins().fcvt_from_sint(clif(to), v)
        } else {
            self.b.ins().fcvt_from_uint(clif(to), v)
        }
    }

    fn bitcast(&mut self, v: ir::Value, to: Scalar) -> ir::Value {
        self.b.ins().bitcast(clif(to), ir::MemFlagsData::new(), v)
    }

    fn resize(&mut self, v: ir::Value, to: Scalar, signed: bool) -> ir::Value {
        let to = clif(to);
        match (self.width(v).cmp(&to.bits()), signed) {
            (std::cmp::Ordering::Equal, _) => v,
            (std::cmp::Ordering::Greater, _) => self.b.ins().ireduce(to, v),
            (std::cmp::Ordering::Less, true) => self.b.ins().sextend(to, v),
            (std::cmp::Ordering::Less, false) => self.b.ins().uextend(to, v),
        }
    }

    fn add_int(&mut self, l: ir::Value, r: i64) -> ir::Value {
        self.b.ins().iadd_imm_s(l, r)
    }

    fn mul_int(&mut self, l: ir::Value, r: i64) -> ir::Value {
        self.b.ins().imul_imm_s(l, r)
    }

    fn cmp(&mut self, by: Cmp, l: ir::Value, r: ir::Value) -> ir::Value {
        self.b.ins().icmp(int_cc(by), l, r)
    }

    fn cmp_int(&mut self, by: Cmp, l: ir::Value, r: i64) -> ir::Value {
        self.b.ins().icmp_imm_s(int_cc(by), l, r)
    }

    // A comparison gives a `bool`, and any integer but 0 is true.
    fn truth(&mut self, v: ir::Value) -> ir::Value {
        v
    }

    fn boolean(&mut self, c: ir::Value) -> ir::Value {
        c
    }

    fn always(&mut self, holds: bool) -> ir::Value {
        self.b.ins().iconst(types::I8, i64::from(holds))
    }

    fn negated(&mut self, c: ir::Value) -> ir::Value {
        self.b.ins().icmp_imm_s(IntCC::Equal, c, 0)
    }

    fn both(&mut self, a: ir::Value, b: ir::Value) -> ir::Value {
        self.b.ins().band(a, b)
    }

    fn either(&mut self, a: ir::Value, b: ir::Value) -> ir::Value {
        self.b.ins().bor(a, b)
    }

    fn pick(&mut self, c: ir::Value, then: ir::Value, else_: ir::Value) -> ir::Value {
        self.b.ins().select(c, then, else_)
    }

    // An address is an integer.
    fn as_ptr(&mut self, v: ir::Value) -> ir::Value {
        v
    }

    fn as_int(&mut self, v: ir::Value) -> ir::Value {
        self.int_of(v)
    }

    fn as_scalar(&mut self, v: ir::Value, _ty: &Ty, _s: Scalar) -> ir::Value {
        v
    }

    fn offset(&mut self, at: ir::Value, off: u32) -> ir::Value {
        if off == 0 {
            at
        } else {
            self.b.ins().iadd_imm_s(at, i64::from(off))
        }
    }

    fn index(&mut self, at: ir::Value, off: ir::Value) -> ir::Value {
        let off = self.word_of(off);
        self.b.ins().iadd(at, off)
    }

    fn load(&mut self, s: Scalar, at: ir::Value, off: u32) -> ir::Value {
        let (at, off) = self.reach(at, off);
        let flags = ir::MemFlagsData::trusted();
        self.b.ins().load(clif(s), flags, at, off)
    }

    fn store(&mut self, v: ir::Value, at: ir::Value, off: u32) {
        let (at, off) = self.reach(at, off);
        let flags = ir::MemFlagsData::trusted();
        self.b.ins().store(flags, v, at, off);
    }

    fn load_value(&mut self, _ty: &Ty, s: Scalar, at: ir::Value) -> ir::Value {
        let t = clif(s);
        self.b.ins().load(t, scalar_flags(t), at, 0)
    }

    fn store_value(&mut self, v: ir::Value, at: ir::Value) {
        let flags = scalar_flags(self.type_of(v));
        self.b.ins().store(flags, v, at, 0);
    }

    fn load_word(&mut self, at: ir::Value, off: u32) -> ir::Value {
        let (at, off) = self.reach(at, off);
        let flags = ir::MemFlagsData::trusted();
        let w = self.ptr();
        self.b.ins().load(w, flags, at, off)
    }

    fn load_len(&mut self, at: ir::Value, off: u32) -> ir::Value {
        let v = self.load_word(at, off);
        self.int_of(v)
    }

    fn store_word(&mut self, v: ir::Value, at: ir::Value, off: u32) {
        let v = self.word_of(v);
        self.store(v, at, off);
    }

    fn atomic_load(&mut self, _ty: &Ty, s: Scalar, at: ir::Value) -> ir::Value {
        let flags = ir::MemFlagsData::trusted();
        self.b.ins().atomic_load(clif(s), flags, at)
    }

    fn atomic_store(&mut self, v: ir::Value, at: ir::Value) {
        let flags = ir::MemFlagsData::trusted();
        self.b.ins().atomic_store(flags, v, at);
    }

    /// On x86-64 any store releases, and Cranelift moves none past another access. (The
    /// sanitizer is told of it as the atomic it is.)
    fn release_store(&mut self, v: ir::Value, at: ir::Value) {
        if cfg!(all(target_arch = "x86_64", not(moddil_tsan))) {
            self.store(v, at, 0);
        } else {
            self.atomic_store(v, at);
        }
    }

    fn atomic_swap(&mut self, v: ir::Value, at: ir::Value) -> ir::Value {
        let flags = ir::MemFlagsData::trusted();
        let (t, op) = (self.type_of(v), ir::AtomicRmwOp::Xchg);
        self.b.ins().atomic_rmw(t, flags, op, at, v)
    }

    fn atomic_cas(&mut self, current: ir::Value, new: ir::Value, at: ir::Value) -> ir::Value {
        let flags = ir::MemFlagsData::trusted();
        self.b.ins().atomic_cas(flags, at, current, new)
    }

    fn slot(&mut self, l: &Layout) -> ir::Value {
        let ptr = self.ptr();
        stack_slot(&mut self.b, l.size, l.align, ptr)
    }

    fn scratch(&mut self, size: u32) -> ir::Value {
        let ptr = self.ptr();
        scratch(&mut self.b, size, ptr)
    }

    fn copy(&mut self, dest: ir::Value, src: ir::Value, size: u32) {
        copy_bytes(&mut self.b, dest, src, size);
    }

    fn memmove(&mut self, dest: ir::Value, src: ir::Value, size: ir::Value) {
        self.rt_call(RtFn::Memmove, &[dest, src, size]);
    }

    fn new_block(&mut self) -> ir::Block {
        self.b.create_block()
    }

    fn begin(&mut self, block: ir::Block) {
        self.b.switch_to_block(block);
    }

    fn jump(&mut self, to: ir::Block) {
        self.b.ins().jump(to, &[]);
    }

    fn branch(&mut self, c: ir::Value, then: ir::Block, else_: ir::Block) {
        self.b.ins().brif(c, then, &[], else_, &[]);
    }

    fn cold(&mut self, block: ir::Block) {
        self.b.set_cold_block(block);
    }

    fn loop_head(&mut self, init: ir::Value) -> (ir::Block, ir::Value) {
        let head = self.b.create_block();
        let v = self.b.append_block_param(head, self.type_of(init));
        self.b.ins().jump(head, &[ir::BlockArg::Value(init)]);
        self.b.switch_to_block(head);
        (head, v)
    }

    fn repeat(&mut self, head: (ir::Block, ir::Value), next: ir::Value) {
        self.b.ins().jump(head.0, &[ir::BlockArg::Value(next)]);
    }

    fn otherwise(
        &mut self,
        c: ir::Value,
        v: ir::Value,
        other: impl FnOnce(&mut Self) -> ir::Value,
    ) -> ir::Value {
        let (not, done) = (self.b.create_block(), self.b.create_block());
        let out = self.b.append_block_param(done, self.type_of(v));
        self.b
            .ins()
            .brif(c, done, &[ir::BlockArg::Value(v)], not, &[]);
        self.b.switch_to_block(not);
        let other = other(self);
        self.b.ins().jump(done, &[ir::BlockArg::Value(other)]);
        self.b.switch_to_block(done);
        out
    }

    /// A function that may record a trap, wait, or call compiled code is told where this frame
    /// is ([`crate::lower::frames`]).
    fn rt_call(&mut self, f: RtFn, args: &[ir::Value]) -> Option<ir::Value> {
        if !f.leaf() {
            self.c.frames.calls_out(&mut self.c.module, &mut self.b);
        }
        let f = self.c.rt.func(f);
        let f = self.import(f);
        let call = self.b.ins().call(f, args);
        self.b.inst_results(call).first().copied()
    }

    fn params(f: &(FuncId, Vec<Ty>, Ty)) -> &[Ty] {
        &f.1
    }

    fn result(f: &(FuncId, Vec<Ty>, Ty)) -> &Ty {
        &f.2
    }
}

impl<'a, 'db: 'a, M: Target> Emit<'a, 'db> for Lower<'a, '_, 'db, M> {
    fn cx(&self) -> &Ctx<'a> {
        &self.cx
    }

    fn cx_mut(&mut self) -> &mut Ctx<'a> {
        &mut self.cx
    }

    fn mono(&self) -> &Mono<'db> {
        &self.c.mono
    }

    fn program(&self) -> (&'db dyn Db, Program) {
        (self.c.db, self.c.program)
    }

    fn items(&self) -> &'db ItemTree {
        self.c.items
    }

    fn layouts(&self) -> &Layouts<'db> {
        &self.c.layouts
    }

    fn layouts_mut(&mut self) -> &mut Layouts<'db> {
        &mut self.c.layouts
    }

    fn spec(&self) -> &TargetSpec {
        &self.c.spec
    }

    fn threads(&self) -> Threads {
        self.c.threads
    }

    fn uses_alloc(&self) -> bool {
        self.c.uses_alloc
    }

    fn text_data(&mut self, text: &str) -> Result<ir::Value, CompileError> {
        let data = self.c.text_data(text)?;
        Ok(self.data_addr(data))
    }

    fn vtable(&mut self, ty: &Ty, tr: &TraitRef) -> Result<ir::Value, CompileError> {
        let data = self.c.vtable(ty, tr)?;
        Ok(self.data_addr(data))
    }

    fn error_vtables(&mut self, errors: &Ty) -> Result<ir::Value, CompileError> {
        let data = self.c.error_vtables(errors)?;
        Ok(self.data_addr(data))
    }

    fn fn_pointer(&mut self, f: FnId) -> Result<ir::Value, CompileError> {
        let id = if self.c.mono.kind(f) == FnKind::Foreign {
            self.c.foreign_fn(f)?
        } else {
            self.c.callback_fn(f)?
        };
        Ok(self.func_addr(id))
    }

    fn c_drop(&mut self, ty: &Ty) -> Result<ir::Value, CompileError> {
        let id = self.c.c_drop(ty)?;
        Ok(self.func_addr(id))
    }

    fn static_slot(&mut self, f: FnId, targs: &[Ty], ty: &Ty) -> Result<ir::Value, CompileError> {
        let l = self.c.layouts.of(ty)?;
        let data = self.c.static_slot(f, targs, &l)?;
        Ok(self.data_addr(data))
    }

    fn task_code(&mut self, c: &ClosureTy) -> Result<ir::Value, CompileError> {
        let id = self.c.task_tramp(c)?;
        Ok(self.func_addr(id))
    }

    fn running_task(&mut self) -> Option<ir::Value> {
        let word = self.c.rt.running()?;
        Some(self.data_addr(word))
    }

    fn frozen_static(
        &mut self,
        f: FnId,
        targs: &[Ty],
        ty: &Ty,
    ) -> Result<Option<ir::Value>, CompileError> {
        let data = self.c.frozen_static(f, targs, ty)?;
        Ok(data.map(|d| self.data_addr(d)))
    }

    fn frozen_block(
        &mut self,
        item: Item,
        targs: &[Ty],
        ty: &Ty,
    ) -> Result<ir::Value, CompileError> {
        let data = self.c.frozen_block(item, targs, ty)?;
        Ok(self.data_addr(data))
    }

    fn declare_fn(&mut self, f: FnId, targs: &[Ty]) -> Result<Self::Func, CompileError> {
        self.c.declare_fn(f, targs)
    }

    fn declare(&mut self, instance: &Instance) -> Result<Self::Func, CompileError> {
        self.c.declare(instance)
    }

    fn declare_body(&mut self, code: &Code) -> Result<Self::Func, CompileError> {
        self.c.declare_body(code)
    }

    fn glue_fn(&mut self, code: &Code) -> Result<Self::Func, CompileError> {
        let f = self.c.glue_fn(code)?;
        Ok((f, vec![Ty::reference(true, Ty::Unit)], Ty::Unit))
    }

    fn fails(&self, f: &Self::Func) -> bool {
        self.c.returns_status(f.0)
    }

    fn call_counted(
        &mut self,
        run: Run<Self>,
        vals: Vec<ir::Value>,
        range: TextRange,
    ) -> Result<Given<Self>, CompileError> {
        let (site, count) = self.count_call(range);
        // An exception from the call runs this point's cleanup, if it has any, or passes
        // through; the status says only whether it failed. (Nothing unwinds out of a function
        // that cannot: `moddil_mir::Mono::effects`.)
        let (callee, fails, quiet) = match run {
            Run::Direct((id, ..)) => (
                unwind::Callee::Direct(self.import(id)),
                self.c.returns_status(id),
                self.c.quiet.contains(&id),
            ),
            Run::Indirect(fp, params, ret, fails) => {
                let sig = self.c.signature(&params, &ret, false, fails)?;
                let sig = self.b.import_signature(sig);
                (unwind::Callee::Indirect(sig, fp), fails, false)
            }
        };
        let landing = if quiet { None } else { self.landing() };
        // The call's instruction has a source location of its own, by which its return
        // address is known for this site's.
        let here = self.c.locations.counted(self.cx.file, range.start, site);
        self.b.set_srcloc(here);
        let mut parts = try_call(&mut self.b, callee, &vals, landing);
        self.b.set_srcloc(self.loc);
        count.leave(&mut self.c.module, &mut self.b);
        // The status first, of a function that returns one.
        let status = fails.then(|| parts.remove(0));
        Ok(Given { status, parts })
    }

    fn give(&mut self, status: Option<u8>, parts: &[ir::Value]) {
        let mut all = Vec::with_capacity(parts.len() + 1);
        if let Some(s) = status {
            all.push(self.byte(s));
        }
        all.extend_from_slice(parts);
        self.b.ins().return_(&all);
    }

    fn local(&mut self, i: usize, whole: bool) -> Result<Home<Self>, CompileError> {
        Ok(match &self.locs[i] {
            Loc::Var(v) => Home::Kept(Kept::Var(*v)),
            Loc::Mem(a) => Home::At(*a),
            Loc::Vecs { .. } if whole => Home::Kept(Kept::Vecs(i)),
            Loc::Vecs { .. } => {
                return Err(CompileError::unsupported(
                    "a part of a `Simd` kept in registers",
                ));
            }
            // A value of no bytes is at a dangling address, as aligned as its type: nothing
            // is ever read or written there.
            Loc::Nothing => {
                let align = self.cx.frame[i].align;
                Home::At(self.dangling(align))
            }
        })
    }

    fn read_kept(&mut self, k: Kept, ty: &Ty) -> Result<Val<Self>, CompileError> {
        match k {
            Kept::Var(v) => Ok(Val::Scalar(self.b.use_var(v))),
            // Copied to memory of its own.
            Kept::Vecs(i) => {
                let l = self.layout(ty)?;
                let at = self.slot(&l);
                self.vecs_to(i, at);
                Ok(Val::Mem(at))
            }
        }
    }

    fn write_kept(&mut self, k: Kept, v: Val<Self>) -> Result<(), CompileError> {
        match (k, v) {
            (Kept::Var(var), Val::Scalar(x)) => self.b.def_var(var, x),
            (Kept::Vecs(i), Val::Mem(src)) => self.vecs_from(i, src),
            // (Of a call that never returns.)
            (Kept::Var(_), Val::Unit) => {}
            (Kept::Var(_), Val::Mem(_)) => {
                return Err(CompileError::unsupported("a scalar that is in memory"));
            }
            (Kept::Vecs(_), _) => {
                return Err(CompileError::unsupported("a `Simd` that is not in memory"));
            }
        }
        Ok(())
    }

    /// A `Simd` in vector variables is written through its slot, and read back from it once
    /// the write is done.
    fn kept_addr(&mut self, k: Kept) -> Result<ir::Value, CompileError> {
        if let Kept::Vecs(i) = k
            && let Loc::Vecs { slot, .. } = &self.locs[i]
        {
            self.through_slot.insert(i);
            return Ok(*slot);
        }
        Err(CompileError::unsupported(
            "the address of a value kept in a register",
        ))
    }

    /// One `Simd` in vector variables copied to another of the same vectors: the variables
    /// (`simd.*`). (`Mask`s kept for lanes of different widths go through memory.)
    fn copy_kept(&mut self, dest: &PlaceRef<Self>, from: &Place) -> bool {
        if let Home::Kept(Kept::Vecs(i)) = dest.home
            && from.projection.is_empty()
            && let (Loc::Vecs { vars: to, .. }, Loc::Vecs { vars: from, .. }) =
                (&self.locs[i], &self.locs[from.local.index()])
            && let (to, from) = (to.clone(), from.clone())
            && self.var_type(to[0]) == self.var_type(from[0])
        {
            for (t, f) in to.into_iter().zip(from) {
                let x = self.b.use_var(f);
                self.b.def_var(t, x);
            }
            return true;
        }
        false
    }

    fn written(&mut self, place: &Place) {
        let i = place.local.index();
        if place.projection.is_empty() && self.through_slot.remove(&i) {
            let Loc::Vecs { slot, .. } = &self.locs[i] else {
                unreachable!("a local in vector variables")
            };
            let slot = *slot;
            self.vecs_from(i, slot);
        }
    }

    fn block(&self, b: BlockId) -> Result<ir::Block, CompileError> {
        self.blocks[b.index()].ok_or_else(|| CompileError::internal("unwinding"))
    }

    fn error_out(&self) -> Option<ir::Value> {
        self.err_ptr
    }

    fn number_site(&mut self, site: Site) -> u32 {
        self.c.sites.push(site);
        (self.c.sites.len() - 1).fit::<u32>()
    }

    fn site_value(&mut self, n: u32) -> ir::Value {
        self.c.site_value(&mut self.b, n)
    }

    fn trap_at(&mut self, n: u32, rt: RtFn) {
        let site = self.site_value(n);
        let path = ColdPath::Trap(rt, self.cleanup());
        let block = self.cold.block(&mut self.b, path, self.loc);
        self.b.ins().jump(block, &[ir::BlockArg::Value(site)]);
    }

    /// The runtime's `throw`: natively it walks the frames; WASM's translation throws WASM's
    /// exception.
    fn raise(&mut self, status: u8) {
        let path = ColdPath::Throw(status);
        let block = self.cold.block(&mut self.b, path, self.loc);
        self.jump(block);
    }

    fn raise_on(&mut self, status: u8) {
        let used = self.cold.used;
        self.raise(status);
        self.cold.used = used;
    }

    fn unwind(&mut self) {
        match self.cleanup() {
            Some(block) => {
                self.cold.used = true;
                self.jump(block);
            }
            None => self.raise(UNWIND),
        }
    }

    fn not_returned(&mut self, status: ir::Value) {
        let cleanup = self.cleanup();
        self.left(status, cleanup);
    }

    fn limit(&mut self) -> Option<ir::Value> {
        let word = self.c.rt.preempt()?;
        self.cx.safe_points.then(|| self.data_addr(word))
    }

    fn foreign(
        &mut self,
        f: FnId,
        args: &[Operand],
        d: &PlaceRef<Self>,
    ) -> Result<(), CompileError> {
        self.call_c(f, args, d)
    }

    fn fn_ptr_call(
        &mut self,
        params: &[Ty],
        ret: &Ty,
        args: &[Operand],
        d: &PlaceRef<Self>,
    ) -> Result<(), CompileError> {
        self.call_c_pointer(params, ret, args, d)
    }

    fn on_vectors(
        &mut self,
        op: SimdOp,
        t: &Ty,
        n: usize,
        args: &[Operand],
        d: &PlaceRef<Self>,
        range: TextRange,
    ) -> Result<bool, CompileError> {
        self.with_vectors(op, t, n, args, d, range)
    }
}
