//! ThreadSanitizer over compiled code (`--cfg moddil_tsan`, `ci.py tsan`). Cranelift emits no
//! calls to the sanitizer, so before the JIT compiles a function, [`instrument`] adds them, as
//! LLVM's pass does for the runtime's Rust:
//! - A plain load or store first calls `__tsan_readN` or `__tsan_writeN` with its address,
//!   unless that address is one of the function's own stack slots (the slot's address, moved by
//!   a constant or an index) or in its task's block of frame words (the pinned register's
//!   address, `moddil_rt::frames`): a frame is its task's alone, as the block is, and most of
//!   the code's accesses are to its slots. A slot another task borrows is seen where that task
//!   reads or writes it, through an address that came as a parameter, an indirect result's place or
//!   from memory; the frame's own accesses to it are not, so a race between those and the
//!   borrower's goes unreported.
//! - A load of one of the runtime's words (`RtData`), which the runtime writes atomically and the
//!   code reads with a load (a relaxed atomic one on the targets the JIT compiles for), is left
//!   alone.
//! - An atomic instruction becomes a call of `__tsan_atomicN_*`, which makes it, sequentially
//!   consistent as Cranelift's are, and orders the accesses around it as it does the runtime's.
//!
//! The JIT binds the entry points from `moddil_rt::symbols`.

use moddil_mir::CompileError;
use std::collections::HashMap;

use cranelift_codegen::CodegenError;
use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::ir::{
    self, AbiParam, AtomicRmwOp, ExternalName, GlobalValueData, InstBuilder, InstructionData,
    Opcode, ValueDef, types,
};
use cranelift_module::{DataId, FuncOrDataId, Linkage, Module, ModuleError, ModuleResult};
use moddil_rt::RtData;

/// `__tsan_memory_order_seq_cst`.
const SEQ_CST: i64 = 5;

/// The namespace `cranelift-module` names its data objects in.
const DATA: u32 = 1;

/// A call that tells the sanitizer of an access, or makes an atomic one.
struct Call {
    /// The entry point.
    name: String,
    /// The address, then the operands.
    args: Vec<ir::Value>,
    /// What is added to the address.
    offset: i64,
    /// How many memory orders follow the operands.
    orders: usize,
    /// Whether it makes the access, in place of the instruction.
    replaces: bool,
}

/// Adds the calls to `func`, which `module` is to compile, importing the entry points it calls.
///
/// # Errors
///
/// An access the sanitizer has no entry point for: one of another size, an atomic read-modify-
/// write other than an exchange, a fence.
#[allow(clippy::result_large_err)] // Cranelift's own error, as its `Module` gives it.
pub(crate) fn instrument<M: Module>(module: &mut M, func: &mut ir::Function) -> ModuleResult<()> {
    let words: Vec<DataId> = RtData::ALL
        .iter()
        .filter_map(|d| match module.get_name(d.symbol()) {
            Some(FuncOrDataId::Data(id)) => Some(id),
            _ => None,
        })
        .collect();
    let mut imported: HashMap<String, ir::FuncRef> = HashMap::new();
    let mut pos = FuncCursor::new(func);
    while pos.next_block().is_some() {
        while let Some(inst) = pos.next_inst() {
            let call = call_for(pos.func, inst, &words).map_err(|what| {
                ModuleError::Compilation(CodegenError::Unsupported(format!(
                    "{what} under ThreadSanitizer"
                )))
            })?;
            let Some(call) = call else {
                continue;
            };
            pos.set_srcloc(pos.func.srcloc(inst));
            let mut args = call.args;
            if call.offset != 0 {
                args[0] = pos.ins().iadd_imm_s(args[0], call.offset);
            }
            for _ in 0..call.orders {
                args.push(pos.ins().iconst(types::I32, SEQ_CST));
            }
            let f = match imported.get(&call.name) {
                Some(&f) => f,
                None => {
                    let mut sig = module.make_signature();
                    sig.params.extend(
                        args.iter()
                            .map(|&a| AbiParam::new(pos.func.dfg.value_type(a))),
                    );
                    if call.replaces {
                        sig.returns.extend(
                            pos.func
                                .dfg
                                .inst_results(inst)
                                .iter()
                                .map(|&r| AbiParam::new(pos.func.dfg.value_type(r))),
                        );
                    }
                    let id = module.declare_function(&call.name, Linkage::Import, &sig)?;
                    let f = module.declare_func_in_func(id, pos.func);
                    imported.insert(call.name, f);
                    f
                }
            };
            let made = pos.ins().call(f, &args);
            if call.replaces {
                pos.func.dfg.replace_with_aliases(inst, made);
                pos.remove_inst_and_step_back();
            }
        }
    }
    Ok(())
}

/// The call instruction `inst` needs, if any; or what it does that the sanitizer has no entry
/// point for.
fn call_for(
    func: &ir::Function,
    inst: ir::Inst,
    words: &[DataId],
) -> Result<Option<Call>, CompileError> {
    let dfg = &func.dfg;
    let plain = |write: bool, bytes: u32, addr: ir::Value, offset: i32| {
        if !matches!(bytes, 1 | 2 | 4 | 8 | 16) {
            return Err(CompileError::unsupported(format!(
                "an access of {bytes} bytes"
            )));
        }
        if in_frame(dfg, addr) || is_word(func, addr, words) {
            return Ok(None);
        }
        Ok(Some(Call {
            name: format!("__tsan_{}{bytes}", if write { "write" } else { "read" }),
            args: vec![addr],
            offset: i64::from(offset),
            orders: 0,
            replaces: false,
        }))
    };
    let atomic = |op: &str, ty: ir::Type, args: Vec<ir::Value>, orders: usize| {
        if !matches!(ty, types::I8 | types::I16 | types::I32 | types::I64) {
            return Err(CompileError::unsupported(format!("an atomic `{ty}`")));
        }
        Ok(Some(Call {
            name: format!("__tsan_atomic{}_{op}", ty.bits()),
            args,
            offset: 0,
            orders,
            replaces: true,
        }))
    };
    match dfg.insts[inst] {
        InstructionData::Load {
            opcode,
            arg,
            offset,
            ..
        } => {
            let bytes = match opcode {
                Opcode::Load => dfg.value_type(dfg.first_result(inst)).bytes(),
                Opcode::Uload8 | Opcode::Sload8 => 1,
                Opcode::Uload16 | Opcode::Sload16 => 2,
                Opcode::Uload32 | Opcode::Sload32 => 4,
                // The loads that widen each lane: eight bytes.
                _ => 8,
            };
            plain(false, bytes, arg, offset.into())
        }
        InstructionData::Store {
            opcode,
            args: [x, p],
            offset,
            ..
        } => {
            let bytes = match opcode {
                Opcode::Istore8 => 1,
                Opcode::Istore16 => 2,
                Opcode::Istore32 => 4,
                _ => dfg.value_type(x).bytes(),
            };
            plain(true, bytes, p, offset.into())
        }
        InstructionData::LoadNoOffset {
            opcode: Opcode::AtomicLoad,
            arg,
            ..
        } => atomic("load", dfg.value_type(dfg.first_result(inst)), vec![arg], 1),
        InstructionData::StoreNoOffset {
            opcode: Opcode::AtomicStore,
            args: [x, p],
            ..
        } => atomic("store", dfg.value_type(x), vec![p, x], 1),
        InstructionData::AtomicRmw {
            op: AtomicRmwOp::Xchg,
            args: [p, x],
            ..
        } => atomic("exchange", dfg.value_type(x), vec![p, x], 1),
        InstructionData::AtomicCas {
            args: [p, expected, x],
            ..
        } => atomic(
            "compare_exchange_val",
            dfg.value_type(x),
            vec![p, expected, x],
            2,
        ),
        data if data.opcode().can_load()
            || data.opcode().can_store()
            || data.opcode() == Opcode::Fence =>
        {
            Err(CompileError::unsupported(format!("`{}`", data.opcode())))
        }
        _ => Ok(None),
    }
}

/// Whether `addr` is in one of the function's stack slots, or in its task's block of frame
/// words: a slot's address or the pinned register's, moved by a constant or by an index.
fn in_frame(dfg: &ir::DataFlowGraph, addr: ir::Value) -> bool {
    let ValueDef::Result(inst, _) = dfg.value_def(dfg.resolve_aliases(addr)) else {
        return false;
    };
    match dfg.insts[inst] {
        InstructionData::StackAddr { .. }
        | InstructionData::NullAry {
            opcode: Opcode::GetPinnedReg,
        } => true,
        InstructionData::Binary {
            opcode: Opcode::Iadd,
            args: [a, b],
        } => in_frame(dfg, a) || in_frame(dfg, b),
        _ => false,
    }
}

/// Whether `addr` is one of the runtime's `words`.
fn is_word(func: &ir::Function, addr: ir::Value, words: &[DataId]) -> bool {
    let dfg = &func.dfg;
    let ValueDef::Result(inst, _) = dfg.value_def(dfg.resolve_aliases(addr)) else {
        return false;
    };
    let InstructionData::UnaryGlobalValue {
        opcode: Opcode::SymbolValue,
        global_value,
    } = dfg.insts[inst]
    else {
        return false;
    };
    let GlobalValueData::Symbol {
        name: ExternalName::User(name),
        ..
    } = &func.global_values[global_value]
    else {
        return false;
    };
    let name = &func.params.user_named_funcs()[*name];
    name.namespace == DATA && words.contains(&DataId::from_u32(name.index))
}
