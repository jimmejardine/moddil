//! How values are held and passed: a scalar's Cranelift type, the slots and copies a value in
//! memory takes, how a value crosses a call ([`Pass`]), and a Moddil function's signature.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{self, AbiParam, InstBuilder, Signature, types};
use cranelift_codegen::isa::CallConv;
use cranelift_frontend::FunctionBuilder;
use moddil_sema::{Num, Ty};

use super::Compiler;
use crate::backend::Target;
use crate::layout::{Layout, Shape};

/// The Cranelift type of a scalar `ty` on a target whose pointers are `word`s: `None` for `()`,
/// an error for a type that is not a scalar.
pub(crate) fn clif_type(ty: &Ty, word: ir::Type) -> Result<Option<ir::Type>, String> {
    Ok(Some(match ty {
        Ty::Unit | Ty::Never => return Ok(None),
        Ty::Int => types::I64,
        // A borrow is a pointer, a word.
        Ty::Ref(..) | Ty::Ptr(..) | Ty::FnPtr(..) => word,
        Ty::Bool => types::I8,
        Ty::Char => types::I32,
        Ty::Num(n) => match n {
            Num::I8 | Num::U8 => types::I8,
            // A 16-bit float is its bits: its arithmetic is the runtime's, on `f64`s.
            Num::I16 | Num::U16 | Num::F16 | Num::Bf16 => types::I16,
            Num::I32 | Num::U32 => types::I32,
            Num::U64 => types::I64,
            // As wide as a pointer (`num.types.2`).
            Num::Usize | Num::Isize => word,
            Num::I128 | Num::U128 => types::I128,
            Num::F32 => types::F32,
            Num::F64 => types::F64,
            // An odd width, in the next standard one (`num.types.3`).
            Num::Odd { .. } => match n.storage() {
                Some(s) => return clif_type(&Ty::Num(s), word),
                None => types::I64,
            },
        },
        t => return Err(format!("a value of type `{t}`")),
    }))
}

/// A stack slot of `size` bytes (at least one), aligned to `align` (at least 8): its address, a
/// `ptr`.
pub(super) fn stack_slot(
    b: &mut FunctionBuilder<'_>,
    size: u32,
    align: u32,
    ptr: ir::Type,
) -> ir::Value {
    let slot = b.create_sized_stack_slot(ir::StackSlotData::new(
        ir::StackSlotKind::ExplicitSlot,
        size.max(1),
        align.max(8).trailing_zeros() as u8,
    ));
    b.ins().stack_addr(ptr, slot, 0)
}

/// A slot of `size` bytes, 8-byte aligned: its address, a `ptr`.
pub(super) fn scratch(b: &mut FunctionBuilder<'_>, size: u32, ptr: ir::Type) -> ir::Value {
    stack_slot(b, size, 8, ptr)
}

/// The first block of the function `b` builds, begun: its parameters.
pub(super) fn entry_block(b: &mut FunctionBuilder<'_>) -> Vec<ir::Value> {
    let block = b.create_block();
    b.append_block_params_for_function_params(block);
    b.switch_to_block(block);
    b.block_params(block).to_vec()
}

/// Copies `size` bytes from `src` to `dest`, reading none past them.
pub(super) fn copy_bytes(b: &mut FunctionBuilder<'_>, dest: ir::Value, src: ir::Value, size: u32) {
    let flags = ir::MemFlagsData::trusted();
    let mut at = 0u32;
    // A large value's 8-byte words in a loop, so the code stays small; the rest one by one.
    if size > 256 {
        let words = size / 8;
        let head = b.create_block();
        let body = b.create_block();
        let done = b.create_block();
        // The offset is an address's type.
        let pt = b.func.dfg.value_type(src);
        b.append_block_param(head, pt);
        let zero = b.ins().iconst(pt, 0);
        b.ins().jump(head, &[ir::BlockArg::Value(zero)]);
        b.switch_to_block(head);
        let i = b.block_params(head)[0];
        let more = b
            .ins()
            .icmp_imm_s(IntCC::SignedLessThan, i, i64::from(words));
        b.ins().brif(more, body, &[], done, &[]);
        b.switch_to_block(body);
        let off = b.ins().imul_imm_s(i, 8);
        let from = b.ins().iadd(src, off);
        let to = b.ins().iadd(dest, off);
        let v = b.ins().load(types::I64, flags, from, 0);
        b.ins().store(flags, v, to, 0);
        let next = b.ins().iadd_imm_s(i, 1);
        b.ins().jump(head, &[ir::BlockArg::Value(next)]);
        b.switch_to_block(done);
        at = words * 8;
    }
    for (n, t) in [
        (8, types::I64),
        (4, types::I32),
        (2, types::I16),
        (1, types::I8),
    ] {
        while size - at >= n {
            let v = b.ins().load(t, flags, src, at as i32);
            b.ins().store(flags, v, dest, at as i32);
            at += n;
        }
    }
}

/// The values a Moddil call passes, as `pass` says, for the value at `at`.
pub(super) fn load_pass(b: &mut FunctionBuilder<'_>, pass: &Pass, at: ir::Value) -> Vec<ir::Value> {
    let flags = ir::MemFlagsData::trusted();
    match pass {
        Pass::Nothing => Vec::new(),
        Pass::Scalar(t) => vec![b.ins().load(*t, flags, at, 0)],
        Pass::Words(ts) => {
            let mut off = 0;
            ts.iter()
                .map(|t| {
                    let v = b.ins().load(*t, flags, at, off);
                    off += t.bytes() as i32;
                    v
                })
                .collect()
        }
        Pass::Indirect => vec![at],
    }
}

/// Stores the values a Moddil call gave, as `pass` says, at `at`. (A result given through a
/// pointer is there already.)
pub(super) fn store_pass(
    b: &mut FunctionBuilder<'_>,
    pass: &Pass,
    vals: &[ir::Value],
    at: ir::Value,
) {
    let flags = ir::MemFlagsData::trusted();
    match pass {
        Pass::Scalar(_) => {
            b.ins().store(flags, vals[0], at, 0);
        }
        Pass::Words(ts) => {
            let mut off = 0;
            for (t, v) in ts.iter().zip(vals) {
                b.ins().store(flags, *v, at, off);
                off += t.bytes() as i32;
            }
        }
        Pass::Nothing | Pass::Indirect => {}
    }
}

/// For a shim the host or the runtime calls: calls Moddil function `f` with `vals`, its result
/// (which crosses as `pass` says) to be at `out` and an error at `err`, catching any exception
/// where code unwinds by them (`unwinds`): its status. A result it gives in registers is
/// stored at `out`.
pub(super) fn call_into(
    b: &mut FunctionBuilder<'_>,
    f: ir::FuncRef,
    mut vals: Vec<ir::Value>,
    pass: &Pass,
    out: ir::Value,
    err: ir::Value,
    unwinds: bool,
) -> ir::Value {
    if *pass == Pass::Indirect {
        vals.push(out);
    }
    vals.push(err);
    let results = super::unwind::call_caught(b, f, &vals, unwinds);
    store_pass(b, pass, &results[1..], out);
    results[0]
}

/// Number type `n` on a target whose pointers are `word`s: `usize` and `isize` as the
/// integers of that width (`num.types.2`), for the runtime's conversions and text.
pub(crate) fn word_num(n: Num, word: ir::Type) -> Num {
    match (n, word.bits()) {
        (Num::Usize, 32) => Num::U32,
        (Num::Isize, 32) => Num::I32,
        _ => n,
    }
}

/// For an integer of an odd width (`num.types.3`): its width.
pub(super) fn odd_width(ty: &Ty) -> Option<u32> {
    match ty {
        Ty::Num(n) if n.is_odd() => Some(n.bits()),
        _ => None,
    }
}

/// Whether `ty` is a signed integer type.
pub(super) fn signed(ty: &Ty) -> bool {
    match ty {
        Ty::Int => true,
        Ty::Num(n) => n.is_signed() && !n.is_float(),
        _ => false,
    }
}

pub(super) fn is_float(ty: &Ty) -> bool {
    matches!(ty, Ty::Num(Num::F32 | Num::F64))
}

/// For `f16` or `bf16`: the runtime's code for it, 0 or 1. Such a float is its bits, an `I16`,
/// and its arithmetic is done on the `f64` it is, rounded back once (`moddil_rt::half`).
pub(super) fn half_code(ty: &Ty) -> Option<i64> {
    match ty {
        Ty::Num(Num::F16) => Some(0),
        Ty::Num(Num::Bf16) => Some(1),
        _ => None,
    }
}

/// How a value crosses a call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Pass {
    /// It has no bytes.
    Nothing,
    /// A scalar.
    Scalar(ir::Type),
    /// Its bytes, as these pieces (each at the offset the ones before it end at).
    Words(Vec<ir::Type>),
    /// A pointer to it.
    Indirect,
}

/// How a value of layout `l` crosses a call.
pub(crate) fn pass_of(l: &Layout) -> Pass {
    match &l.shape {
        Shape::Empty => Pass::Nothing,
        Shape::Scalar(t) => Pass::Scalar(*t),
        _ if l.size == 0 => Pass::Nothing,
        _ if l.size <= 16 => {
            let mut pieces = Vec::new();
            let mut left = l.size;
            for (n, t) in [
                (8, types::I64),
                (4, types::I32),
                (2, types::I16),
                (1, types::I8),
            ] {
                while left >= n {
                    pieces.push(t);
                    left -= n;
                }
            }
            if pieces.len() <= 2 {
                Pass::Words(pieces)
            } else {
                Pass::Indirect
            }
        }
        _ => Pass::Indirect,
    }
}

/// A zero of type `t`.
pub(super) fn zero(b: &mut FunctionBuilder, t: ir::Type) -> ir::Value {
    match t {
        types::F32 => b.ins().f32const(0.0),
        types::F64 => b.ins().f64const(0.0),
        types::I128 => {
            let z = b.ins().iconst(types::I64, 0);
            b.ins().uextend(types::I128, z)
        }
        t => b.ins().iconst(t, 0),
    }
}

impl<M: Target> Compiler<'_, M> {
    pub(super) fn pass(&mut self, ty: &Ty) -> Result<Pass, String> {
        let l = self.layouts.of(ty)?;
        Ok(pass_of(&l))
    }

    /// The signature of a function with these parameters and result. A closure's body takes its
    /// captures (its first parameter) by pointer, whatever their size: so a call through a
    /// borrow works on the closure in place, and a `dyn` borrow's address is its captures'.
    pub(super) fn signature(
        &mut self,
        params: &[Ty],
        ret: &Ty,
        closure: bool,
    ) -> Result<Signature, String> {
        let ptr = self.module.target_config().pointer_type();
        let mut sig = self.module.make_signature();
        sig.call_conv = CallConv::Tail;
        for (i, p) in params.iter().enumerate() {
            if closure && i == 0 {
                sig.params.push(AbiParam::new(ptr));
                continue;
            }
            match self.pass(p)? {
                Pass::Nothing => {}
                Pass::Scalar(t) => sig.params.push(AbiParam::new(t)),
                Pass::Words(ts) => sig.params.extend(ts.into_iter().map(AbiParam::new)),
                Pass::Indirect => sig.params.push(AbiParam::new(ptr)),
            }
        }
        sig.returns.push(AbiParam::new(types::I8));
        match self.pass(ret)? {
            Pass::Nothing => {}
            Pass::Scalar(t) => sig.returns.push(AbiParam::new(t)),
            Pass::Words(ts) => sig.returns.extend(ts.into_iter().map(AbiParam::new)),
            // Where the caller wants the result.
            Pass::Indirect => sig.params.push(AbiParam::new(ptr)),
        }
        // Where an error goes, last (null for a call that cannot fail).
        sig.params.push(AbiParam::new(ptr));
        Ok(sig)
    }

    /// The signature, in the platform's C convention, of a function the host or the runtime
    /// calls with `params` for a status.
    pub(super) fn status_sig(&mut self, params: &[ir::Type]) -> Signature {
        let mut sig = self.module.make_signature();
        sig.params.extend(params.iter().copied().map(AbiParam::new));
        sig.returns.push(AbiParam::new(types::I8));
        sig
    }
}
