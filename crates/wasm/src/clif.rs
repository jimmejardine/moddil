//! A finished Cranelift IR function as a WASM function body.
//!
//! - **Values.** Each CLIF value is a wasm local: `i8`, `i16` and `i32` an `i32` (the narrow
//!   ones kept zero-extended, so their bits above are always clear), `i64` an `i64`, `i128` two
//!   `i64`s (low, then high), and the floats as themselves. A pointer is an `i32`, as `usize`
//!   and `isize` are: the lowering's layouts are wasm32's (`num.types.2`).
//! - **Blocks** are structured by [`crate::cfg`]; a branch's arguments are stored in the target's
//!   parameters on the edge, all read before any is written.
//! - **Stack slots** are a frame on the shadow stack (global [`SP`], growing down), made on entry
//!   and given back before each return.
//! - **Calls** to the runtime's functions are adapted to their wasm32 signatures, where they
//!   differ from the lowering's.
//! - **Exceptions** are WASM's (exnref): the runtime's `throw` is a `throw` of tag [`ABORT_TAG`]
//!   or [`UNWIND_TAG`], with the status, and a `try_call` is its call in a `try_table` that
//!   catches the tags its handlers name. Where one lands, the frames left have not given their
//!   shadow stack back: the landing frame's is restored, from its own address, so a function
//!   with a handler has a frame of its own. (How deep the calls are the code writes back
//!   itself, `moddil_rt::frames`.)

use moddil_cast::Low;
use moddil_mir::CompileError;
use std::borrow::Cow;

use cranelift_codegen::entity::SecondaryMap;
use cranelift_codegen::ir::{
    self, BlockArg, BlockCall, ExceptionTableItem, ExternalName, Function, GlobalValueData,
    InstructionData, Opcode, Type, Value, ValueDef, types,
};
use cranelift_module::{DataId, FuncId};
use moddil_cranelift::backend::Returns;
use moddil_rt::unwind::{ABORT, UNWIND};
use wasm_encoder::{BlockType, Catch, Instruction as I, ValType};

use crate::cfg::{self, Exit};

mod code;
mod frame;
mod numbers;
mod simd;

use code::{Code, mask};
use frame::Frame;

/// The shadow stack's pointer (mutable).
pub(crate) const SP: u32 = 0;
/// The lowest address the shadow stack may reach (mutable: each task's stack has its own).
pub(crate) const SP_LIMIT: u32 = 1;
/// Where the runtime's `i128` operations put their results (two words).
pub(crate) const I128_OUT: u32 = 2;

/// The tag of an exception for a trap that ends the run ([`ABORT`]): only the shims the host
/// and the runtime call catch it. Each tag carries the status, an `i32`.
pub(crate) const ABORT_TAG: u32 = 0;
/// The tag of an exception for unwinding ([`UNWIND`]), which each frame's cleanup catches.
pub(crate) const UNWIND_TAG: u32 = 1;

/// An instruction of a body, some resolved only once the module is laid out.
#[derive(Clone, Debug)]
pub(crate) enum Op {
    I(I<'static>),
    /// A call of a function (one the module defines, or imports).
    Call(FuncId),
    /// A call of the runtime's function of this name.
    CallRuntime(&'static str),
    /// `i64.const` of the function's slot in the table (its address).
    FuncAddr(FuncId),
    /// `i64.const` of the data object's address plus this much.
    DataAddr(DataId, i64),
}

/// A translated function: its type and its code.
pub(crate) struct Body {
    pub(crate) params: Vec<ValType>,
    pub(crate) results: Vec<ValType>,
    /// Its locals past the parameters.
    pub(crate) locals: Vec<ValType>,
    pub(crate) code: Vec<Op>,
}

/// How a function is called.
pub(crate) enum Callee {
    /// As its signature says: one the module defines (or the host's, which takes what it is
    /// given).
    AsDeclared,
    /// With these wasm types, which the code's are adapted to: the runtime's.
    Adapted(&'static [ValType], &'static [ValType]),
    /// Not called: the runtime's `throw`, whose exception the engine throws.
    Throw,
}

/// What a translation asks of the module.
pub(crate) trait Env {
    /// How function `f` is called, or why it cannot be.
    fn callee(&mut self, f: FuncId) -> Result<Callee, CompileError>;
    /// The index of the function type with these parameters and results.
    fn type_index(&mut self, params: &[ValType], results: &[ValType]) -> u32;
}

/// The wasm values a CLIF value of type `t` is.
pub(crate) fn vals(t: Type) -> Result<&'static [ValType], CompileError> {
    Ok(match t {
        types::I8 | types::I16 | types::I32 => &[ValType::I32],
        types::I64 => &[ValType::I64],
        types::I128 => &[ValType::I64, ValType::I64],
        types::F32 => &[ValType::F32],
        types::F64 => &[ValType::F64],
        // A 128-bit vector (`simd.*`).
        t if t.is_vector() && t.bits() == 128 => &[ValType::V128],
        t => {
            return Err(CompileError::internal(format!(
                "a value of Cranelift type `{t}`"
            )));
        }
    })
}

/// A signature's wasm parameters and results.
pub(crate) fn signature(sig: &ir::Signature) -> Result<(Vec<ValType>, Vec<ValType>), CompileError> {
    let mut ps = Vec::new();
    for p in &sig.params {
        ps.extend_from_slice(vals(p.value_type)?);
    }
    let mut rs = Vec::new();
    for r in &sig.returns {
        rs.extend_from_slice(vals(r.value_type)?);
    }
    Ok((ps, rs))
}

/// Translates `func`, whose first result is what `returns` says, into a body.
pub(crate) fn translate(
    func: &Function,
    returns: Returns,
    env: &mut dyn Env,
) -> Result<Body, CompileError> {
    let (params, results) = signature(&func.signature)?;
    let entry = (func.layout.entry_block()).ok_or("a function without code")?;
    let mut code = Code::new(func, func.dfg.block_params(entry))?;
    let mut t = Translator {
        func,
        returns,
        env,
        frame: Frame::of(func, &mut code),
        code,
        order: Vec::new(),
        index: SecondaryMap::new(),
        rets: Vec::new(),
        exn: Vec::new(),
    };
    t.body(entry)?;
    let (locals, code) = t.code.finish();
    Ok(Body {
        params,
        results,
        locals,
        code,
    })
}

struct Translator<'a> {
    func: &'a Function,
    /// What the function returns first, as the lowering says.
    returns: Returns,
    env: &'a mut dyn Env,
    code: Code<'a>,
    /// The blocks, entry first, and each one's number.
    order: Vec<ir::Block>,
    index: SecondaryMap<ir::Block, usize>,
    frame: Frame,
    /// Of each block that ends in a call with a handler (by number), the locals its call's
    /// results are in, and the one its exception's status is in, once it has landed.
    rets: Vec<Vec<(u32, Option<u32>)>>,
    exn: Vec<Option<u32>>,
}

impl Translator<'_> {
    fn body(&mut self, entry: ir::Block) -> Result<(), CompileError> {
        self.order.push(entry);
        for b in self.func.layout.blocks() {
            if b != entry {
                self.order.push(b);
            }
        }
        for (k, b) in self.order.iter().enumerate() {
            self.index[*b] = k;
        }
        self.rets = vec![Vec::new(); self.order.len()];
        self.exn = vec![None; self.order.len()];
        // A frame an exception lands in takes its shadow stack back from those it left by its
        // own address: so it has one.
        let catches = self.order.iter().any(|&b| {
            self.func.layout.last_inst(b).is_some_and(|i| {
                matches!(
                    self.func.dfg.insts[i].opcode(),
                    Opcode::TryCall | Opcode::TryCallIndirect
                )
            })
        });
        if catches {
            self.frame.exist();
        }
        if self.frame.exists() {
            self.frame.ask_room(&mut self.code);
            self.no_room()?;
            self.code.e(I::End);
            self.frame.enter(&mut self.code);
        }
        let mut succs = Vec::new();
        for &b in &self.order {
            succs.push(self.successors(b)?);
        }
        cfg::structure(&succs, self)?;
        self.code.e(I::Unreachable);
        Ok(())
    }

    /// The shadow stack has no room for the frame (the calls are counted, so it is a frame
    /// larger than the stack has left): a stack overflow, which the runtime records as a trap
    /// at the call that ran the function (at no place, for an entry's own frame or a task's
    /// first). A function of Moddil code throws it; a shim the host or the runtime calls
    /// returns its status; in one that returns none (C's convention: its first result is its
    /// value), the engine stops the run.
    fn no_room(&mut self) -> Result<(), CompileError> {
        let results = match self.returns {
            Returns::Moddil => {
                self.code.op(Op::CallRuntime("moddil_wasm_no_room"));
                let status = self.code.local(ValType::I32);
                self.code.e(I::LocalSet(status));
                self.throw_local(status);
                return Ok(());
            }
            Returns::Caught => &self.func.signature.returns[1..],
            Returns::Value => {
                self.code.e(I::Unreachable);
                return Ok(());
            }
        };
        self.code.op(Op::CallRuntime("moddil_wasm_no_room"));
        for r in results {
            for v in vals(r.value_type)? {
                self.code.e(match v {
                    ValType::I32 => I::I32Const(0),
                    ValType::I64 => I::I64Const(0),
                    ValType::F32 => I::F32Const(0.0.into()),
                    ValType::F64 => I::F64Const(0.0.into()),
                    _ => I::V128Const(0),
                });
            }
        }
        self.code.e(I::Return);
        Ok(())
    }

    /// The blocks block `b`'s terminator goes on at.
    fn successors(&self, b: ir::Block) -> Result<Vec<usize>, CompileError> {
        let Some(last) = self.func.layout.last_inst(b) else {
            return Ok(Vec::new());
        };
        let pool = &self.func.dfg.value_lists;
        Ok(match &self.func.dfg.insts[last] {
            InstructionData::Jump { destination, .. } => {
                vec![self.index[destination.block(pool)]]
            }
            InstructionData::Brif { blocks, .. } => vec![
                self.index[blocks[0].block(pool)],
                self.index[blocks[1].block(pool)],
            ],
            InstructionData::TryCall { exception, .. }
            | InstructionData::TryCallIndirect { exception, .. } => {
                let (normal, handler, _) = self.handlers(*exception)?;
                vec![
                    self.index[normal.block(pool)],
                    self.index[handler.block(pool)],
                ]
            }
            _ => Vec::new(),
        })
    }

    /// Where a call with exception table `exception` goes on: where it returns to, where an
    /// exception lands, and the tags of the exceptions that land there.
    fn handlers(
        &self,
        exception: ir::ExceptionTable,
    ) -> Result<(BlockCall, BlockCall, Vec<u32>), CompileError> {
        let pool = &self.func.dfg.value_lists;
        let table = &self.func.dfg.exception_tables[exception];
        let mut handler: Option<BlockCall> = None;
        let mut tags = Vec::new();
        for item in table.items() {
            let (these, call) = match item {
                ExceptionTableItem::Tag(tag, call) => match tag.as_u32() {
                    t if t == u32::from(ABORT) => (vec![ABORT_TAG], call),
                    t if t == u32::from(UNWIND) => (vec![UNWIND_TAG], call),
                    t => {
                        return Err(CompileError::unsupported(format!(
                            "a handler for exception tag {t}"
                        )));
                    }
                },
                ExceptionTableItem::Default(call) => (vec![ABORT_TAG, UNWIND_TAG], call),
                ExceptionTableItem::Context(_) => continue,
            };
            if handler.is_some_and(|h| h.block(pool) != call.block(pool)) {
                return Err(CompileError::unsupported(
                    "a call whose exceptions land in more than one block",
                ));
            }
            handler = Some(call);
            for t in these {
                if !tags.contains(&t) {
                    tags.push(t);
                }
            }
        }
        let handler = handler.ok_or("a call that catches nothing")?;
        Ok((*table.normal_return(), handler, tags))
    }

    /// Throws an exception of the status in local `status` (an `i32`): with the tag for
    /// unwinding if it is [`UNWIND`], else the tag for a trap that ends the run.
    fn throw_local(&mut self, status: u32) {
        self.code.e(I::LocalGet(status));
        self.code.e(I::I32Const(i32::from(UNWIND)));
        self.code.e(I::I32Eq);
        self.code.e(I::If(BlockType::Empty));
        self.code.e(I::LocalGet(status));
        self.code.e(I::Throw(UNWIND_TAG));
        self.code.e(I::End);
        self.code.e(I::LocalGet(status));
        self.code.e(I::Throw(ABORT_TAG));
    }

    /// The runtime's `throw` of status `status`: WASM's, with the status's tag, which is known
    /// where the status is a constant, as the lowering makes it.
    fn throw(&mut self, status: Value) -> Result<(), CompileError> {
        let dfg = &self.func.dfg;
        let known = match dfg.value_def(dfg.resolve_aliases(status)) {
            ValueDef::Result(i, 0) => match dfg.insts[i] {
                InstructionData::UnaryImm {
                    opcode: Opcode::Iconst,
                    imm,
                } => Some(imm.bits()),
                _ => None,
            },
            _ => None,
        };
        match known {
            Some(s) => {
                self.code.e(I::I32Const(s.low::<i32>()));
                self.code.e(I::Throw(if s == i64::from(UNWIND) {
                    UNWIND_TAG
                } else {
                    ABORT_TAG
                }));
            }
            None => {
                let (l, _) = self.code.slot_of(status)?;
                self.throw_local(l);
            }
        }
        Ok(())
    }

    /// Block `n`'s call with a handler, `last`: in a `try_table` catching the tags its handlers
    /// name, inside a `block` (left open) that an exception leaves with its status; its results
    /// in locals of its own, for the edge to where it returns to.
    fn try_call(&mut self, n: usize, last: ir::Inst) -> Result<Exit, CompileError> {
        let func = self.func;
        let dfg = &func.dfg;
        let pool = &dfg.value_lists;
        let (exception, direct) = match dfg.insts[last] {
            InstructionData::TryCall {
                exception,
                func_ref,
                ..
            } => (exception, Some(func_ref)),
            InstructionData::TryCallIndirect { exception, .. } => (exception, None),
            _ => return Err(CompileError::unsupported("a call with a handler")),
        };
        let (normal, handler, tags) = self.handlers(exception)?;
        let catches: Vec<Catch> = tags
            .into_iter()
            .map(|tag| Catch::One { tag, label: 0 })
            .collect();
        self.code.e(I::Block(BlockType::Result(ValType::I32)));
        self.code
            .e(I::TryTable(BlockType::Empty, Cow::Owned(catches)));
        let args = dfg.inst_args(last);
        let sig = dfg.exception_tables[exception].signature();
        match direct {
            Some(func_ref) => {
                let (_, index) = self.user_name(&dfg.ext_funcs[func_ref].name)?;
                let f = FuncId::from_u32(index);
                if !matches!(self.env.callee(f)?, Callee::AsDeclared) {
                    return Err(CompileError::unsupported(
                        "a call with a handler of the runtime",
                    ));
                }
                for &a in args {
                    self.code.get(a)?;
                }
                self.code.op(Op::Call(f));
            }
            None => {
                let (ps, rs) = signature(&dfg.signatures[sig])?;
                let ty = self.env.type_index(&ps, &rs);
                for &a in &args[1..] {
                    self.code.get(a)?;
                }
                self.code.get(args[0])?;
                if self.code.ty(args[0]) == types::I64 {
                    self.code.e(I::I32WrapI64);
                }
                self.code.e(I::CallIndirect {
                    type_index: ty,
                    table_index: 0,
                });
            }
        }
        let mut rets = Vec::new();
        for r in &dfg.signatures[sig].returns {
            let vs = vals(r.value_type)?;
            let lo = self.code.local(vs[0]);
            let hi = (vs.len() == 2).then(|| self.code.local(vs[1]));
            rets.push((lo, hi));
        }
        for &(lo, hi) in rets.iter().rev() {
            if let Some(h) = hi {
                self.code.e(I::LocalSet(h));
            }
            self.code.e(I::LocalSet(lo));
        }
        self.rets[n] = rets;
        self.code.e(I::End);
        Ok(Exit::Try(
            self.index[normal.block(pool)],
            self.index[handler.block(pool)],
        ))
    }

    fn inst(&mut self, inst: ir::Inst) -> Result<(), CompileError> {
        let func = self.func;
        let dfg = &func.dfg;
        let data = dfg.insts[inst];
        let op = data.opcode();
        let results = dfg.inst_results(inst);
        let args = dfg.inst_args(inst);
        let rty = results.first().map(|r| self.code.ty(*r));
        if rty.is_some_and(|t| t.is_vector()) || args.iter().any(|a| self.code.ty(*a).is_vector()) {
            return self.code.vector_inst(op, data, args, results);
        }
        match (op, data) {
            (Opcode::Nop, _) => {}
            (Opcode::Iconst, InstructionData::UnaryImm { imm, .. }) => {
                let v = imm.bits();
                match rty.ok_or("a constant without a result")? {
                    types::I64 => self.code.e(I::I64Const(v)),
                    types::I128 => {
                        self.code.e(I::I64Const(v));
                        self.code.e(I::I64Const(v >> 63));
                    }
                    t => self
                        .code
                        .e(I::I32Const(v.low::<i32>() & mask(t).unwrap_or(-1))),
                }
                self.code.set(results[0])?;
            }
            (Opcode::F32const, InstructionData::UnaryIeee32 { imm, .. }) => {
                self.code.e(I::F32Const(f32::from_bits(imm.bits()).into()));
                self.code.set(results[0])?;
            }
            (Opcode::F64const, InstructionData::UnaryIeee64 { imm, .. }) => {
                self.code.e(I::F64Const(f64::from_bits(imm.bits()).into()));
                self.code.set(results[0])?;
            }
            (
                Opcode::Iadd
                | Opcode::Isub
                | Opcode::Imul
                | Opcode::Udiv
                | Opcode::Sdiv
                | Opcode::Urem
                | Opcode::Srem
                | Opcode::Band
                | Opcode::Bor
                | Opcode::Bxor
                | Opcode::Smin
                | Opcode::Smax
                | Opcode::Umin
                | Opcode::Umax,
                _,
            ) => self.code.int_binary(op, args, results[0])?,
            (Opcode::Ishl | Opcode::Ushr | Opcode::Sshr | Opcode::Rotl | Opcode::Rotr, _) => {
                self.code.shift(op, args, results[0])?;
            }
            (Opcode::Ineg, _) => self.code.ineg(args[0], results[0])?,
            (Opcode::Bnot, _) => self.code.bnot(args[0], results[0])?,
            (Opcode::Popcnt | Opcode::Clz | Opcode::Ctz, _) => {
                self.code.count_bits(op, args[0], results[0])?;
            }
            (Opcode::Icmp, InstructionData::IntCompare { cond, .. }) => {
                self.code.icmp(cond, args[0], args[1])?;
                self.code.set(results[0])?;
            }
            (Opcode::Fcmp, InstructionData::FloatCompare { cond, .. }) => {
                self.code.fcmp(cond, args[0], args[1])?;
                self.code.set(results[0])?;
            }
            (Opcode::Select | Opcode::SelectSpectreGuard, _) => {
                self.code.select(args[0], args[1], args[2], results[0])?;
            }
            (Opcode::Uextend, _) => self.code.uextend(args[0], results[0])?,
            (Opcode::Sextend, _) => self.code.sextend(args[0], results[0])?,
            (Opcode::Ireduce, _) => {
                let (from, to) = (self.code.ty(args[0]), rty.ok_or("a reduction")?);
                if from == types::I128 {
                    self.code.get_lo(args[0])?;
                } else {
                    self.code.get(args[0])?;
                }
                if matches!(from, types::I64 | types::I128) && to != types::I64 {
                    self.code.e(I::I32WrapI64);
                }
                self.code.canon(to);
                self.code.set(results[0])?;
            }
            (Opcode::Iconcat, _) => {
                self.code.get(args[0])?;
                self.code.get(args[1])?;
                self.code.set(results[0])?;
            }
            (Opcode::Isplit, _) => {
                self.code.get_lo(args[0])?;
                self.code.set(results[0])?;
                self.code.get_hi(args[0])?;
                self.code.set(results[1])?;
            }
            (Opcode::Bitcast, _) => {
                let (from, to) = (self.code.ty(args[0]), rty.ok_or("a bit cast")?);
                self.code.get(args[0])?;
                match (from, to) {
                    (types::I64, types::F64) => self.code.e(I::F64ReinterpretI64),
                    (types::F64, types::I64) => self.code.e(I::I64ReinterpretF64),
                    (types::I32, types::F32) => self.code.e(I::F32ReinterpretI32),
                    (types::F32, types::I32) => self.code.e(I::I32ReinterpretF32),
                    (a, b) if a == b => {}
                    (a, b) => {
                        return Err(CompileError::unsupported(format!(
                            "a bit cast of `{a}` to `{b}`"
                        )));
                    }
                }
                self.code.set(results[0])?;
            }
            (
                Opcode::Fadd
                | Opcode::Fsub
                | Opcode::Fmul
                | Opcode::Fdiv
                | Opcode::Fmin
                | Opcode::Fmax
                | Opcode::Fcopysign,
                _,
            ) => self.code.float_binary(op, args[0], args[1], results[0])?,
            (
                Opcode::Fneg
                | Opcode::Fabs
                | Opcode::Sqrt
                | Opcode::Ceil
                | Opcode::Floor
                | Opcode::Trunc
                | Opcode::Nearest,
                _,
            ) => self.code.float_unary(op, args[0], results[0])?,
            (Opcode::Fpromote, _) => {
                self.code.get(args[0])?;
                self.code.e(I::F64PromoteF32);
                self.code.set(results[0])?;
            }
            (Opcode::Fdemote, _) => {
                self.code.get(args[0])?;
                self.code.e(I::F32DemoteF64);
                self.code.set(results[0])?;
            }
            (Opcode::FcvtFromSint | Opcode::FcvtFromUint, _) => {
                self.code.int_to_float(op, args[0], results[0])?;
            }
            (
                Opcode::FcvtToSint
                | Opcode::FcvtToUint
                | Opcode::FcvtToSintSat
                | Opcode::FcvtToUintSat,
                _,
            ) => self.code.float_to_int(op, args[0], results[0])?,
            (
                Opcode::SaddOverflow
                | Opcode::UaddOverflow
                | Opcode::SsubOverflow
                | Opcode::UsubOverflow
                | Opcode::SmulOverflow
                | Opcode::UmulOverflow,
                _,
            ) => self
                .code
                .overflow(op, args[0], args[1], results[0], results[1])?,
            (
                Opcode::Load
                | Opcode::Uload8
                | Opcode::Sload8
                | Opcode::Uload16
                | Opcode::Sload16
                | Opcode::Uload32
                | Opcode::Sload32,
                InstructionData::Load { offset, .. },
            ) => self.code.load(op, args[0], i32::from(offset), results[0])?,
            (
                Opcode::Store | Opcode::Istore8 | Opcode::Istore16 | Opcode::Istore32,
                InstructionData::Store { offset, .. },
            ) => self.code.store(op, args[0], args[1], i32::from(offset))?,
            (
                Opcode::StackAddr,
                InstructionData::StackAddr {
                    stack_slot, offset, ..
                },
            ) => {
                let offset = i32::from(offset);
                self.frame
                    .slot_addr(&mut self.code, stack_slot, offset, results[0])?;
            }
            (Opcode::SymbolValue, InstructionData::UnaryGlobalValue { global_value, .. }) => {
                let GlobalValueData::Symbol { name, offset, .. } =
                    &func.global_values[global_value]
                else {
                    return Err(CompileError::unsupported(
                        "a global value that is not a symbol",
                    ));
                };
                let (ns, index) = self.user_name(name)?;
                let off = offset.bits();
                self.code.op(match ns {
                    1 => Op::DataAddr(DataId::from_u32(index), off),
                    _ => Op::FuncAddr(FuncId::from_u32(index)),
                });
                self.code.set(results[0])?;
            }
            (Opcode::FuncAddr, InstructionData::FuncAddr { func_ref, .. }) => {
                let (_, index) = self.user_name(&dfg.ext_funcs[func_ref].name)?;
                self.code.op(Op::FuncAddr(FuncId::from_u32(index)));
                self.code.set(results[0])?;
            }
            (Opcode::Call, InstructionData::Call { func_ref, .. }) => {
                self.call(func_ref, args, results)?;
            }
            (Opcode::CallIndirect, InstructionData::CallIndirect { sig_ref, .. }) => {
                self.call_indirect(sig_ref, args, results)?;
            }
            (Opcode::GetStackPointer, _) => {
                // The frame's address on the shadow stack (or, with none, its caller's), which
                // orders frames as frame pointers do.
                self.frame.addr(&mut self.code);
                self.code.set(results[0])?;
            }
            (Opcode::Trapz | Opcode::Trapnz, _) => {
                self.code.cond(args[0])?;
                if op == Opcode::Trapz {
                    self.code.e(I::I32Eqz);
                }
                self.code.e(I::If(BlockType::Empty));
                self.code.e(I::Unreachable);
                self.code.e(I::End);
            }
            (op, _) => {
                return Err(CompileError::unsupported(format!(
                    "the Cranelift instruction `{op}`"
                )));
            }
        }
        Ok(())
    }

    /// A call of `func_ref` with `args`, giving `results`: as the callee is declared, or each
    /// argument and result converted to what a runtime function takes and gives.
    fn call(
        &mut self,
        func_ref: ir::FuncRef,
        args: &[Value],
        results: &[Value],
    ) -> Result<(), CompileError> {
        let func = self.func;
        let ext = &func.dfg.ext_funcs[func_ref];
        let (_, index) = self.user_name(&ext.name)?;
        let f = FuncId::from_u32(index);
        match self.env.callee(f)? {
            Callee::Throw => self.throw(args[0])?,
            Callee::AsDeclared => {
                for &a in args {
                    self.code.get(a)?;
                }
                self.code.op(Op::Call(f));
                for &r in results.iter().rev() {
                    self.code.set(r)?;
                }
            }
            Callee::Adapted(ps, rs) => {
                let mut k = 0;
                for &a in args {
                    let t = self.code.ty(a);
                    for (j, have) in vals(t)?.iter().enumerate() {
                        let (lo, hi) = self.code.slot_of(a)?;
                        self.code
                            .e(I::LocalGet(if j == 0 { lo } else { hi.unwrap_or(lo) }));
                        let want = *ps.get(k).ok_or("a runtime call's arguments")?;
                        self.code.convert(*have, want);
                        k += 1;
                    }
                }
                self.code.op(Op::Call(f));
                // The results, last first, each as the code wants it.
                let mut wants = Vec::new();
                for r in &func.dfg.signatures[ext.signature].returns {
                    for w in vals(r.value_type)? {
                        wants.push((*w, r.value_type));
                    }
                }
                if wants.len() != rs.len() {
                    return Err(CompileError::unsupported("a runtime call's results"));
                }
                let mut k = rs.len();
                for &r in results.iter().rev() {
                    let n = vals(self.code.ty(r))?.len();
                    let (lo, hi) = self.code.slot_of(r)?;
                    let locs = [lo, hi.unwrap_or(lo)];
                    for j in (0..n).rev() {
                        k -= 1;
                        self.code.convert(rs[k], wants[k].0);
                        self.code.canon(wants[k].1);
                        self.code.e(I::LocalSet(locs[j]));
                    }
                }
            }
        }
        Ok(())
    }

    /// A call through the table of the function `args[0]` points to, of type `sig_ref`, with the
    /// rest of `args`, giving `results`.
    fn call_indirect(
        &mut self,
        sig_ref: ir::SigRef,
        args: &[Value],
        results: &[Value],
    ) -> Result<(), CompileError> {
        let (ps, rs) = signature(&self.func.dfg.signatures[sig_ref])?;
        let ty = self.env.type_index(&ps, &rs);
        for &a in &args[1..] {
            self.code.get(a)?;
        }
        self.code.get(args[0])?;
        if self.code.ty(args[0]) == types::I64 {
            self.code.e(I::I32WrapI64);
        }
        self.code.e(I::CallIndirect {
            type_index: ty,
            table_index: 0,
        });
        for &r in results.iter().rev() {
            self.code.set(r)?;
        }
        Ok(())
    }

    /// A user name's namespace (0 for functions, 1 for data) and index.
    fn user_name(&self, name: &ExternalName) -> Result<(u32, u32), CompileError> {
        let ExternalName::User(r) = name else {
            return Err(CompileError::unsupported(format!("a call of `{name:?}`")));
        };
        let n = &self.func.params.user_named_funcs()[*r];
        Ok((n.namespace, n.index))
    }
}

impl cfg::Emit for Translator<'_> {
    fn node(&mut self, n: usize) -> Result<Exit, CompileError> {
        let b = self.order[n];
        let func = self.func;
        let Some(last) = func.layout.last_inst(b) else {
            return Ok(Exit::Done);
        };
        for i in func.layout.block_insts(b) {
            if i != last {
                self.inst(i)?;
            }
        }
        let dfg = &func.dfg;
        let pool = &dfg.value_lists;
        match dfg.insts[last] {
            InstructionData::Jump { destination, .. } => {
                Ok(Exit::Goto(self.index[destination.block(pool)]))
            }
            InstructionData::Brif { arg, blocks, .. } => {
                let (t, f) = (
                    self.index[blocks[0].block(pool)],
                    self.index[blocks[1].block(pool)],
                );
                self.code.cond(arg)?;
                Ok(Exit::Branch(t, f))
            }
            InstructionData::MultiAry {
                opcode: Opcode::Return,
                ..
            } => {
                self.frame.leave(&mut self.code);
                for &a in dfg.inst_args(last) {
                    self.code.get(a)?;
                }
                self.code.e(I::Return);
                Ok(Exit::Done)
            }
            InstructionData::Trap { .. } => {
                self.code.e(I::Unreachable);
                Ok(Exit::Done)
            }
            InstructionData::TryCall { .. } | InstructionData::TryCallIndirect { .. } => {
                self.try_call(n, last)
            }
            _ => {
                let op = dfg.insts[last].opcode();
                Err(CompileError::unsupported(format!(
                    "a block that ends in `{op}`"
                )))
            }
        }
    }

    fn edge(&mut self, from: usize, k: usize) -> Result<(), CompileError> {
        let b = self.order[from];
        let func = self.func;
        let last = func.layout.last_inst(b).ok_or("an edge from nothing")?;
        let dfg = &func.dfg;
        let pool = &dfg.value_lists;
        let call = match dfg.insts[last] {
            InstructionData::Jump { destination, .. } => destination,
            InstructionData::Brif { blocks, .. } => blocks[k],
            InstructionData::TryCall { exception, .. }
            | InstructionData::TryCallIndirect { exception, .. } => {
                let (normal, handler, _) = self.handlers(exception)?;
                if k == 0 { normal } else { handler }
            }
            _ => return Ok(()),
        };
        // All read, then all written: an argument may be another parameter.
        for a in call.args(pool) {
            match a {
                BlockArg::Value(v) => self.code.get(v)?,
                BlockArg::TryCallRet(i) => {
                    let (lo, hi) = *self.rets[from]
                        .get(i as usize)
                        .ok_or("a call's result it does not give")?;
                    self.code.e(I::LocalGet(lo));
                    if let Some(h) = hi {
                        self.code.e(I::LocalGet(h));
                    }
                }
                BlockArg::TryCallExn(0) => {
                    let l = self.exn[from].ok_or("an exception's status before it landed")?;
                    self.code.e(I::LocalGet(l));
                }
                BlockArg::TryCallExn(_) => {
                    return Err(CompileError::unsupported("an exception's second payload"));
                }
            }
        }
        for &p in dfg.block_params(call.block(pool)).iter().rev() {
            self.code.set(p)?;
        }
        Ok(())
    }

    fn block(&mut self) {
        self.code.e(I::Block(BlockType::Empty));
    }
    fn loop_(&mut self) {
        self.code.e(I::Loop(BlockType::Empty));
    }
    fn if_(&mut self) {
        self.code.e(I::If(BlockType::Empty));
    }
    fn else_(&mut self) {
        self.code.e(I::Else);
    }
    fn end(&mut self) {
        self.code.e(I::End);
    }
    fn br(&mut self, depth: u32) {
        self.code.e(I::Br(depth));
    }

    fn landing(&mut self, from: usize) -> Result<(), CompileError> {
        // Code reaches the block's end only by the exception, which leaves its status.
        self.code.e(I::Unreachable);
        self.code.e(I::End);
        let b = self.order[from];
        let func = self.func;
        let last = func.layout.last_inst(b).ok_or("a landing of nothing")?;
        let (InstructionData::TryCall { exception, .. }
        | InstructionData::TryCallIndirect { exception, .. }) = func.dfg.insts[last]
        else {
            return Err(CompileError::unsupported(
                "a landing of a block without a call",
            ));
        };
        let (_, handler, _) = self.handlers(exception)?;
        let pool = &func.dfg.value_lists;
        if handler
            .args(pool)
            .any(|a| matches!(a, BlockArg::TryCallExn(_)))
        {
            let l = self.code.local(ValType::I32);
            self.code.e(I::LocalSet(l));
            self.exn[from] = Some(l);
        } else {
            self.code.e(I::Drop);
        }
        // The frames left did not give their shadow stack back.
        self.frame.take_back(&mut self.code);
        Ok(())
    }
}
