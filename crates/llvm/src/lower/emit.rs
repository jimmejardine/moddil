//! What LLVM emits for the lowering `moddil-lower` writes once: its instructions ([`Ir`]), and
//! what this backend does in its own way ([`Emit`]).

use moddil_cast::Fit;
use moddil_mir::CompileError;
use std::convert::Infallible;

use moddil_layout::{Layout, Layouts, Pass, Scalar, TargetSpec};
use moddil_lower::{
    Cmp, Ctx, Emit, FloatCmp, FloatFn, Given, Home, Ir, PlaceRef, Run, Threads, Val,
};
use moddil_mir::{BlockId, Code, Instance, Mono, Operand, Site};
use moddil_rt::unwind::{ABORT, UNWIND};
use moddil_rt::{RtData, RtFn};
use moddil_sema::{ClosureTy, Db, FnId, Item, ItemTree, Program, TraitRef, Ty};
use moddil_syntax::TextRange;

use super::body::Lower;
use super::outside::abi_type;
use super::{Func, scalar_type};
use crate::ffi::{self, Block, Type, Value};

/// How many bytes an atomic of type `t` is aligned to: as many as it has.
fn atomic_align(ir: &crate::ir::Ir, t: Type) -> u32 {
    if t == ir.ptr { 8 } else { ir.width(t) / 8 }
}

impl Lower<'_, '_> {
    /// Scalar `v` as a value of LLVM type `want`: an address as an integer, or an integer as
    /// an address, where the two differ.
    fn as_type(&self, v: Value, want: Type) -> Value {
        let ir = &self.c.ir;
        let have = ir.type_of(v);
        if have == want {
            v
        } else if want == ir.ptr {
            ir.inttoptr(v, want)
        } else if have == ir.ptr {
            ir.ptrtoint(v, want)
        } else {
            v
        }
    }

    /// The constant of `v`'s type whose bits are `bits`'s low ones.
    fn constant_like(&self, v: Value, bits: u128) -> Value {
        let ir = &self.c.ir;
        let t = ir.type_of(v);
        if t == ir.ptr {
            ir.address(bits as usize)
        } else {
            ir.const_bits(t, bits)
        }
    }

    /// `y`, a shift's amount, as `x`'s type, within its width: a shift by more is checked for
    /// before it is made, and gives no value LLVM may assume anything of.
    fn shift_by(&self, x: Value, y: Value) -> Value {
        let ir = &self.c.ir;
        let t = ir.type_of(x);
        let y = ir.resize(y, t, false);
        ir.and(y, ir.const_int(t, u64::from(ir.width(t) - 1)))
    }

    /// Whether LLVM's arithmetic `name` (`sadd`, `umul`, …) of `l` and `r` overflows.
    fn with_overflow(&mut self, name: &str, l: Value, r: Value) -> Value {
        let t = self.c.ir.type_of(l);
        let (f, ty) = self.c.llvm_fn(&format!("llvm.{name}.with.overflow"), &[t]);
        let both = self.c.ir.call(ty, f, &[l, r]);
        self.c.ir.extract(both, 1)
    }

    /// A new block of the function.
    fn fresh_block(&self) -> Block {
        self.c.ir.block(self.f)
    }
}

/// A condition is an `i1`; a `bool` of the program's is an `i8`.
impl Ir for Lower<'_, '_> {
    type V = Value;
    type Cond = Value;
    type Block = Block;
    type Func = Func;
    /// Every local has an address.
    type Kept = Infallible;

    fn bits(&mut self, s: Scalar, bits: u128) -> Value {
        self.c.ir.const_bits(scalar_type(&self.c.ir, s), bits)
    }

    fn like(&mut self, v: Value, bits: u128) -> Value {
        self.constant_like(v, bits)
    }

    fn null(&mut self) -> Value {
        self.c.ir.null()
    }

    fn dangling(&mut self, align: u32) -> Value {
        self.c.ir.address(align.max(1) as usize)
    }

    fn width(&self, v: Value) -> u32 {
        let ir = &self.c.ir;
        let t = ir.type_of(v);
        if t == ir.ptr || t == ir.f64 {
            64
        } else if t == ir.f32 {
            32
        } else {
            ir.width(t)
        }
    }

    fn add(&mut self, l: Value, r: Value) -> Value {
        self.c.ir.add(l, r)
    }

    fn sub(&mut self, l: Value, r: Value) -> Value {
        self.c.ir.sub(l, r)
    }

    fn mul(&mut self, l: Value, r: Value) -> Value {
        self.c.ir.mul(l, r)
    }

    fn and(&mut self, l: Value, r: Value) -> Value {
        self.c.ir.and(l, r)
    }

    fn or(&mut self, l: Value, r: Value) -> Value {
        self.c.ir.or(l, r)
    }

    fn xor(&mut self, l: Value, r: Value) -> Value {
        self.c.ir.xor(l, r)
    }

    fn neg(&mut self, v: Value) -> Value {
        self.c.ir.neg(v)
    }

    fn not(&mut self, v: Value) -> Value {
        self.c.ir.not(v)
    }

    fn shl(&mut self, v: Value, by: u32) -> Value {
        self.c.ir.shl(v, self.constant_like(v, u128::from(by)))
    }

    fn lshr(&mut self, v: Value, by: u32) -> Value {
        self.c.ir.lshr(v, self.constant_like(v, u128::from(by)))
    }

    fn ashr(&mut self, v: Value, by: u32) -> Value {
        self.c.ir.ashr(v, self.constant_like(v, u128::from(by)))
    }

    fn div(&mut self, l: Value, r: Value, signed: bool) -> Value {
        if signed {
            self.c.ir.sdiv(l, r)
        } else {
            self.c.ir.udiv(l, r)
        }
    }

    /// (The least value's by -1 is 0, where `srem` has no value as the quotient overflows: by 1
    /// it is the same 0.)
    fn rem(&mut self, l: Value, r: Value, signed: bool) -> Value {
        if signed {
            let minus = self.constant_like(r, u128::MAX);
            let ir = &self.c.ir;
            let one = ir.const_int(ir.type_of(r), 1);
            let r = ir.select(ir.icmp(ffi::int::EQ, r, minus), one, r);
            ir.srem(l, r)
        } else {
            self.c.ir.urem(l, r)
        }
    }

    fn shl_by(&mut self, v: Value, by: Value) -> Value {
        self.c.ir.shl(v, self.shift_by(v, by))
    }

    fn shr_by(&mut self, v: Value, by: Value, signed: bool) -> Value {
        let by = self.shift_by(v, by);
        if signed {
            self.c.ir.ashr(v, by)
        } else {
            self.c.ir.lshr(v, by)
        }
    }

    fn rotl(&mut self, v: Value, by: Value) -> Value {
        let t = self.c.ir.type_of(v);
        let (f, ty) = self.c.llvm_fn("llvm.fshl", &[t]);
        let by = self.c.ir.resize(by, t, false);
        self.c.ir.call(ty, f, &[v, v, by])
    }

    fn add_overflows(&mut self, l: Value, r: Value, signed: bool) -> Value {
        self.with_overflow(if signed { "sadd" } else { "uadd" }, l, r)
    }

    fn sub_overflows(&mut self, l: Value, r: Value, signed: bool) -> Value {
        self.with_overflow(if signed { "ssub" } else { "usub" }, l, r)
    }

    fn mul_overflows(&mut self, l: Value, r: Value, signed: bool) -> Value {
        self.with_overflow(if signed { "smul" } else { "umul" }, l, r)
    }

    fn split(&mut self, v: Value) -> (Value, Value) {
        let ir = &self.c.ir;
        let hi = ir.lshr(v, ir.const_int(ir.i128, 64));
        (ir.trunc(v, ir.i64), ir.trunc(hi, ir.i64))
    }

    fn join(&mut self, lo: Value, hi: Value) -> Value {
        let ir = &self.c.ir;
        let hi = ir.shl(ir.zext(hi, ir.i128), ir.const_int(ir.i128, 64));
        ir.or(hi, ir.zext(lo, ir.i128))
    }

    fn resize(&mut self, v: Value, to: Scalar, signed: bool) -> Value {
        let v = if self.c.ir.type_of(v) == self.c.ir.ptr {
            self.as_type(v, self.c.ir.i64)
        } else {
            v
        };
        let ir = &self.c.ir;
        ir.resize(v, scalar_type(ir, to), signed)
    }

    fn add_int(&mut self, l: Value, r: i64) -> Value {
        self.c
            .ir
            .add(l, self.constant_like(l, i128::from(r).cast_unsigned()))
    }

    fn mul_int(&mut self, l: Value, r: i64) -> Value {
        self.c
            .ir
            .mul(l, self.constant_like(l, i128::from(r).cast_unsigned()))
    }

    fn fadd(&mut self, l: Value, r: Value) -> Value {
        self.c.ir.fadd(l, r)
    }

    fn fsub(&mut self, l: Value, r: Value) -> Value {
        self.c.ir.fsub(l, r)
    }

    fn fmul(&mut self, l: Value, r: Value) -> Value {
        self.c.ir.fmul(l, r)
    }

    fn fdiv(&mut self, l: Value, r: Value) -> Value {
        self.c.ir.fdiv(l, r)
    }

    fn float_fn(&mut self, f: FloatFn, v: Value) -> Value {
        let name = match f {
            FloatFn::Neg => return self.c.ir.fneg(v),
            FloatFn::Abs => "llvm.fabs",
            FloatFn::Sqrt => "llvm.sqrt",
            FloatFn::Floor => "llvm.floor",
            FloatFn::Ceil => "llvm.ceil",
            FloatFn::Trunc => "llvm.trunc",
        };
        let t = self.c.ir.type_of(v);
        let (f, ty) = self.c.llvm_fn(name, &[t]);
        self.c.ir.call(ty, f, &[v])
    }

    fn fcmp(&mut self, by: FloatCmp, l: Value, r: Value) -> Value {
        let by = match by {
            FloatCmp::Eq => ffi::real::OEQ,
            FloatCmp::Ne => ffi::real::UNE,
            FloatCmp::Lt => ffi::real::OLT,
            FloatCmp::Le => ffi::real::OLE,
            FloatCmp::Gt => ffi::real::OGT,
            FloatCmp::Ge => ffi::real::OGE,
            FloatCmp::Unordered => ffi::real::UNO,
        };
        self.c.ir.fcmp(by, l, r)
    }

    fn float_to(&mut self, v: Value, to: Scalar) -> Value {
        let have = self.width(v);
        let ir = &self.c.ir;
        let t = scalar_type(ir, to);
        match have.cmp(&to.bits()) {
            std::cmp::Ordering::Equal => v,
            std::cmp::Ordering::Greater => ir.fptrunc(v, t),
            std::cmp::Ordering::Less => ir.fpext(v, t),
        }
    }

    fn float_of(&mut self, v: Value, to: Scalar, signed: bool) -> Value {
        let ir = &self.c.ir;
        if signed {
            ir.sitofp(v, scalar_type(ir, to))
        } else {
            ir.uitofp(v, scalar_type(ir, to))
        }
    }

    fn bitcast(&mut self, v: Value, to: Scalar) -> Value {
        let ir = &self.c.ir;
        ir.bitcast(v, scalar_type(ir, to))
    }

    /// Addresses compare as the integers they are.
    fn cmp(&mut self, by: Cmp, l: Value, r: Value) -> Value {
        let by = match by {
            Cmp::Eq => ffi::int::EQ,
            Cmp::Ne => ffi::int::NE,
            Cmp::Slt => ffi::int::SLT,
            Cmp::Sle => ffi::int::SLE,
            Cmp::Sgt => ffi::int::SGT,
            Cmp::Sge => ffi::int::SGE,
            Cmp::Ult => ffi::int::ULT,
            Cmp::Ule => ffi::int::ULE,
            Cmp::Ugt => ffi::int::UGT,
            Cmp::Uge => ffi::int::UGE,
        };
        let ir = &self.c.ir;
        let (l, r) = if ir.type_of(l) == ir.ptr || ir.type_of(r) == ir.ptr {
            (self.as_type(l, ir.i64), self.as_type(r, ir.i64))
        } else {
            (l, r)
        };
        ir.icmp(by, l, r)
    }

    fn cmp_int(&mut self, by: Cmp, l: Value, r: i64) -> Value {
        let r = self.constant_like(l, i128::from(r).cast_unsigned());
        self.cmp(by, l, r)
    }

    fn truth(&mut self, v: Value) -> Value {
        let ir = &self.c.ir;
        ir.icmp(ffi::int::NE, v, ir.zero(ir.type_of(v)))
    }

    fn boolean(&mut self, c: Value) -> Value {
        self.c.ir.zext(c, self.c.ir.i8)
    }

    fn always(&mut self, holds: bool) -> Value {
        self.c.ir.bool(holds)
    }

    fn negated(&mut self, c: Value) -> Value {
        self.c.ir.not(c)
    }

    fn both(&mut self, a: Value, b: Value) -> Value {
        self.c.ir.and(a, b)
    }

    fn either(&mut self, a: Value, b: Value) -> Value {
        self.c.ir.or(a, b)
    }

    fn pick(&mut self, c: Value, then: Value, else_: Value) -> Value {
        let else_ = self.as_type(else_, self.c.ir.type_of(then));
        self.c.ir.select(c, then, else_)
    }

    fn as_ptr(&mut self, v: Value) -> Value {
        self.as_type(v, self.c.ir.ptr)
    }

    fn as_int(&mut self, v: Value) -> Value {
        self.as_type(v, self.c.ir.i64)
    }

    fn as_scalar(&mut self, v: Value, ty: &Ty, s: Scalar) -> Value {
        self.as_type(v, self.c.scalar(ty, s))
    }

    fn offset(&mut self, at: Value, off: u32) -> Value {
        self.c.ir.offset(at, u64::from(off))
    }

    fn index(&mut self, at: Value, off: Value) -> Value {
        self.c.ir.index(at, off)
    }

    fn index_any(&mut self, at: Value, off: Value) -> Value {
        self.c.ir.index_any(at, off)
    }

    fn load(&mut self, s: Scalar, at: Value, off: u32) -> Value {
        let ir = &self.c.ir;
        ir.load(scalar_type(ir, s), ir.offset(at, u64::from(off)), 1)
    }

    fn store(&mut self, v: Value, at: Value, off: u32) {
        let ir = &self.c.ir;
        ir.store(v, ir.offset(at, u64::from(off)), 1);
    }

    fn load_value(&mut self, ty: &Ty, s: Scalar, at: Value) -> Value {
        self.c.ir.load(self.c.scalar(ty, s), at, 1)
    }

    fn store_value(&mut self, v: Value, at: Value) {
        self.c.ir.store(v, at, 1);
    }

    fn load_word(&mut self, at: Value, off: u32) -> Value {
        let ir = &self.c.ir;
        ir.load(ir.ptr, ir.offset(at, u64::from(off)), 1)
    }

    fn load_len(&mut self, at: Value, off: u32) -> Value {
        self.load(Scalar::I64, at, off)
    }

    fn store_word(&mut self, v: Value, at: Value, off: u32) {
        self.store(v, at, off);
    }

    fn atomic_load(&mut self, ty: &Ty, s: Scalar, at: Value) -> Value {
        let ir = &self.c.ir;
        let t = self.c.scalar(ty, s);
        let v = ir.load(t, at, atomic_align(ir, t));
        ir.atomic(v);
        v
    }

    fn atomic_store(&mut self, v: Value, at: Value) {
        let ir = &self.c.ir;
        ir.atomic(ir.store(v, at, atomic_align(ir, ir.type_of(v))));
    }

    fn release_store(&mut self, v: Value, at: Value) {
        let ir = &self.c.ir;
        ir.releasing(ir.store(v, at, atomic_align(ir, ir.type_of(v))));
    }

    fn atomic_swap(&mut self, v: Value, at: Value) -> Value {
        self.c.ir.atomic_rmw(ffi::rmw::XCHG, at, v)
    }

    fn atomic_cas(&mut self, current: Value, new: Value, at: Value) -> Value {
        let ir = &self.c.ir;
        ir.extract(ir.cmpxchg(at, current, new), 0)
    }

    fn slot(&mut self, l: &Layout) -> Value {
        let size = u64::from(l.size);
        self.c.ir.slot(self.entry, size, l.align.max(8))
    }

    fn scratch(&mut self, size: u32) -> Value {
        self.c.ir.slot(self.entry, u64::from(size), 8)
    }

    /// (`memmove`: a value assigned to the place it is in is a copy onto itself.)
    fn copy(&mut self, dest: Value, src: Value, size: u32) {
        if size != 0 && dest != src {
            let ir = &self.c.ir;
            ir.memmove(dest, src, ir.i64(i64::from(size)));
        }
    }

    fn memmove(&mut self, dest: Value, src: Value, size: Value) {
        self.c.ir.memmove(dest, src, size);
    }

    fn new_block(&mut self) -> Block {
        self.fresh_block()
    }

    fn begin(&mut self, block: Block) {
        self.c.ir.at(block);
    }

    fn jump(&mut self, to: Block) {
        self.c.ir.br(to);
    }

    fn branch(&mut self, c: Value, then: Block, else_: Block) {
        self.c.ir.cond_br(c, then, else_);
    }

    /// (LLVM sees for itself that what ends in a `raise` is.)
    fn cold(&mut self, _block: Block) {}

    fn loop_head(&mut self, init: Value) -> (Block, Value) {
        let head = self.fresh_block();
        let ir = &self.c.ir;
        let from = ir.current();
        ir.br(head);
        ir.at(head);
        (head, ir.phi(ir.type_of(init), &[(init, from)]))
    }

    fn repeat(&mut self, head: (Block, Value), next: Value) {
        let ir = &self.c.ir;
        ir.add_incoming(head.1, next, ir.current());
        ir.br(head.0);
    }

    fn otherwise(&mut self, c: Value, v: Value, other: impl FnOnce(&mut Self) -> Value) -> Value {
        let (not, done) = (self.fresh_block(), self.fresh_block());
        let from = self.c.ir.current();
        self.c.ir.cond_br(c, done, not);
        self.c.ir.at(not);
        let other = other(self);
        let ir = &self.c.ir;
        let last = ir.current();
        ir.br(done);
        ir.at(done);
        ir.phi(ir.type_of(v), &[(v, from), (other, last)])
    }

    /// Each argument as the runtime takes it: an address as a number or a number as one, and a
    /// narrower number widened.
    fn rt_call(&mut self, f: RtFn, args: &[Value]) -> Option<Value> {
        let (func, ty) = self.c.rt_fn(f);
        let ir = &self.c.ir;
        let args: Vec<Value> = (args.iter().zip(f.params()))
            .map(|(a, p)| {
                let (have, want) = (ir.type_of(*a), abi_type(ir, *p));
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

    fn params(f: &Func) -> &[Ty] {
        &f.params
    }

    fn result(f: &Func) -> &Ty {
        &f.ret
    }
}

impl<'a, 'db: 'a> Emit<'a, 'db> for Lower<'a, 'db> {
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

    fn text_data(&mut self, text: &str) -> Result<Value, CompileError> {
        Ok(self.c.text_data(text))
    }

    fn vtable(&mut self, ty: &Ty, tr: &TraitRef) -> Result<Value, CompileError> {
        self.c.vtable(ty, tr)
    }

    fn error_vtables(&mut self, errors: &Ty) -> Result<Value, CompileError> {
        self.c.error_vtables(errors)
    }

    fn fn_pointer(&mut self, f: FnId) -> Result<Value, CompileError> {
        self.c.fn_pointer(f)
    }

    fn c_drop(&mut self, ty: &Ty) -> Result<Value, CompileError> {
        self.c.c_drop(ty)
    }

    fn static_slot(&mut self, f: FnId, targs: &[Ty], ty: &Ty) -> Result<Value, CompileError> {
        self.c.static_slot(f, targs, ty)
    }

    fn task_code(&mut self, c: &ClosureTy) -> Result<Value, CompileError> {
        self.c.task_tramp(c)
    }

    fn running_task(&mut self) -> Option<Value> {
        (self.c.threads == Threads::Many).then(|| self.c.rt_word(RtData::Task))
    }

    fn frozen_static(
        &mut self,
        f: FnId,
        targs: &[Ty],
        ty: &Ty,
    ) -> Result<Option<Value>, CompileError> {
        self.c.frozen_static(f, targs, ty)
    }

    fn frozen_block(&mut self, item: Item, targs: &[Ty], ty: &Ty) -> Result<Value, CompileError> {
        self.c.frozen_block(item, targs, ty)
    }

    fn declare_fn(&mut self, f: FnId, targs: &[Ty]) -> Result<Func, CompileError> {
        self.c.declare_fn(f, targs)
    }

    fn declare(&mut self, instance: &Instance) -> Result<Func, CompileError> {
        self.c.declare(instance)
    }

    fn declare_body(&mut self, code: &Code) -> Result<Func, CompileError> {
        self.c.declare_body(code)
    }

    fn glue_fn(&mut self, code: &Code) -> Result<Func, CompileError> {
        self.c.glue_fn(code)
    }

    fn fails(&self, f: &Func) -> bool {
        f.status
    }

    fn call_counted(
        &mut self,
        run: Run<Self>,
        vals: Vec<Value>,
        range: TextRange,
    ) -> Result<Given<Self>, CompileError> {
        // Its task's block first.
        let mut all = vec![self.task];
        all.extend(vals);
        self.count_call(range);
        let (f, ty, ret, fails, quiet) = match run {
            Run::Direct(f) => (f.f, f.ty, f.ret, f.status, f.quiet),
            Run::Indirect(fp, params, ret, fails) => {
                let ty = self.c.signature(&params, &ret, false, fails)?;
                (fp, ty, ret, fails, false)
            }
        };
        // An exception from the call runs this point's cleanup, if it has any, or passes
        // through; the status says only whether it failed. (Nothing unwinds out of a function
        // that cannot: `moddil_mir::Mono::effects`.)
        let landing = if quiet { None } else { self.landing() };
        let ir = &self.c.ir;
        let call = match landing {
            Some(pad) => {
                let then = ir.block(self.f);
                let call = ir.invoke(ty, f, &all, then, pad);
                ir.at(then);
                call
            }
            None => ir.call(ty, f, &all),
        };
        ir.attribute_call(call, 1, ir.attribute("swiftself", 0));
        self.uncount();
        // The status first, of a function that returns one, then the result's parts.
        let count = usize::from(fails)
            + match self.c.pass(&ret)? {
                Pass::Scalar(_) => 1,
                Pass::Words(ts) => ts.len(),
                Pass::Nothing | Pass::Indirect => 0,
            };
        let ir = &self.c.ir;
        let mut parts: Vec<Value> = match count {
            0 => Vec::new(),
            1 => vec![call],
            n => (0..n).map(|k| ir.extract(call, k.fit::<u32>())).collect(),
        };
        let status = fails.then(|| parts.remove(0));
        Ok(Given { status, parts })
    }

    fn give(&mut self, status: Option<u8>, parts: &[Value]) {
        let ir = &self.c.ir;
        let mut all = Vec::with_capacity(parts.len() + 1);
        if let Some(s) = status {
            all.push(ir.i8(s));
        }
        all.extend_from_slice(parts);
        match all.len() {
            0 => ir.ret(None),
            1 => ir.ret(Some(all[0])),
            _ => {
                let types: Vec<Type> = all.iter().map(|v| ir.type_of(*v)).collect();
                let mut agg = ir.undef(ir.tuple(&types));
                for (k, v) in all.iter().enumerate() {
                    agg = ir.insert(agg, *v, k.fit::<u32>());
                }
                ir.ret(Some(agg));
            }
        }
    }

    fn local(&mut self, i: usize, _whole: bool) -> Result<Home<Self>, CompileError> {
        Ok(Home::At(self.locs[i]))
    }

    fn read_kept(&mut self, k: Infallible, _ty: &Ty) -> Result<Val<Self>, CompileError> {
        match k {}
    }

    fn write_kept(&mut self, k: Infallible, _v: Val<Self>) -> Result<(), CompileError> {
        match k {}
    }

    fn kept_addr(&mut self, k: Infallible) -> Result<Value, CompileError> {
        match k {}
    }

    fn block(&self, b: BlockId) -> Result<Block, CompileError> {
        self.blocks[b.index()].ok_or_else(|| CompileError::internal("unwinding"))
    }

    fn error_out(&self) -> Option<Value> {
        self.err_ptr
    }

    fn number_site(&mut self, site: Site) -> u32 {
        self.c.site(site)
    }

    fn site_value(&mut self, n: u32) -> Value {
        self.c.site_value(n)
    }

    fn trap_at(&mut self, n: u32, rt: RtFn) {
        let site = self.site_value(n);
        let status = self.rt_call(rt, &[site]).expect("a status");
        self.not_returned(status);
    }

    fn raise(&mut self, status: u8) {
        let (f, ty) = self.c.raise_fn();
        let ir = &self.c.ir;
        ir.call(ty, f, &[ir.i8(status)]);
        ir.unreachable();
    }

    fn unwind(&mut self) {
        match self.cleanup().and_then(|b| self.blocks[b]) {
            Some(block) => self.c.ir.br(block),
            None => self.raise(UNWIND),
        }
    }

    fn not_returned(&mut self, status: Value) {
        let ir = &self.c.ir;
        let is = ir.icmp(ffi::int::EQ, status, ir.i8(3));
        let (unwind, abort) = (ir.block(self.f), ir.block(self.f));
        ir.cond_br(is, unwind, abort);
        ir.at(unwind);
        self.unwind();
        self.c.ir.at(abort);
        self.raise(ABORT);
    }

    fn limit(&mut self) -> Option<Value> {
        (self.cx.safe_points).then(|| self.c.rt_word(RtData::Limit))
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
}
