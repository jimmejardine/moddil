//! The Cranelift vector instructions `Simd`'s lowering uses (`simd.*`), as WASM's 128-bit SIMD:
//! each 128-bit vector is one `v128`.

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{InstructionData, Opcode, Type, Value, types};
use moddil_mir::CompileError;
use wasm_encoder::{Instruction as I, MemArg};

use super::Translator;

fn mem(offset: u64) -> MemArg {
    MemArg {
        offset,
        align: 0,
        target: wasm_encoder::MemArgTarget::Memory(0),
        ordering: None,
    }
}

impl Translator<'_> {
    /// Instruction `op`, whose value or operand is a vector.
    pub(super) fn vector_inst(
        &mut self,
        op: Opcode,
        data: InstructionData,
        args: &[Value],
        results: &[Value],
    ) -> Result<(), CompileError> {
        let ty = |t: Type| t;
        let vt = match results.first() {
            Some(r) if self.ty(*r).is_vector() => self.ty(*r),
            _ => ty(self.ty(args[0])),
        };
        let lane = vt.lane_type();
        match (op, data) {
            (Opcode::Load, InstructionData::Load { offset, .. }) => {
                let off = self.address(args[0], i32::from(offset))?;
                self.e(I::V128Load(mem(off)));
            }
            (Opcode::Store, InstructionData::Store { offset, .. }) => {
                let off = self.address(args[1], i32::from(offset))?;
                self.get(args[0])?;
                self.e(I::V128Store(mem(off)));
                return Ok(());
            }
            (Opcode::Splat, _) => {
                self.get(args[0])?;
                self.e(match lane {
                    types::I8 => I::I8x16Splat,
                    types::I16 => I::I16x8Splat,
                    types::I32 => I::I32x4Splat,
                    types::I64 => I::I64x2Splat,
                    types::F32 => I::F32x4Splat,
                    types::F64 => I::F64x2Splat,
                    t => return Err(CompileError::unsupported(format!("a splat of `{t}`"))),
                });
            }
            (Opcode::Extractlane, InstructionData::BinaryImm8 { imm, .. }) => {
                self.get(args[0])?;
                let l: u8 = imm;
                self.e(match lane {
                    types::I8 => I::I8x16ExtractLaneU(l),
                    types::I16 => I::I16x8ExtractLaneU(l),
                    types::I32 => I::I32x4ExtractLane(l),
                    types::I64 => I::I64x2ExtractLane(l),
                    types::F32 => I::F32x4ExtractLane(l),
                    types::F64 => I::F64x2ExtractLane(l),
                    t => return Err(CompileError::unsupported(format!("a lane of `{t}`"))),
                });
            }
            (Opcode::Shuffle, InstructionData::Shuffle { imm, .. }) => {
                self.get(args[0])?;
                self.get(args[1])?;
                let bytes = self
                    .func
                    .dfg
                    .immediates
                    .get(imm)
                    .ok_or("a shuffle's lanes")?;
                let mut lanes = [0u8; 16];
                lanes.copy_from_slice(bytes.as_slice());
                self.e(I::I8x16Shuffle(lanes));
            }
            (Opcode::VhighBits, _) => {
                self.get(args[0])?;
                self.e(match self.ty(args[0]).lane_type() {
                    types::I8 => I::I8x16Bitmask,
                    types::I16 => I::I16x8Bitmask,
                    types::I32 => I::I32x4Bitmask,
                    types::I64 => I::I64x2Bitmask,
                    t => {
                        return Err(CompileError::unsupported(format!(
                            "the sign bits of `{t}` lanes"
                        )));
                    }
                });
                if self.ty(results[0]) == types::I64 {
                    self.e(I::I64ExtendI32U);
                }
            }
            (Opcode::VanyTrue, _) => {
                self.get(args[0])?;
                self.e(I::V128AnyTrue);
            }
            (Opcode::VallTrue, _) => {
                self.get(args[0])?;
                self.e(match self.ty(args[0]).lane_type() {
                    types::I8 => I::I8x16AllTrue,
                    types::I16 => I::I16x8AllTrue,
                    types::I32 => I::I32x4AllTrue,
                    types::I64 => I::I64x2AllTrue,
                    t => {
                        return Err(CompileError::unsupported(format!(
                            "whether all `{t}` lanes are set"
                        )));
                    }
                });
            }
            (Opcode::Bnot, _) => {
                self.get(args[0])?;
                self.e(I::V128Not);
            }
            (Opcode::Icmp, InstructionData::IntCompare { cond, .. }) => {
                self.get(args[0])?;
                self.get(args[1])?;
                use IntCC as C;
                let al = self.ty(args[0]).lane_type();
                self.e(match (al, cond) {
                    (types::I8, C::Equal) => I::I8x16Eq,
                    (types::I8, C::NotEqual) => I::I8x16Ne,
                    (types::I8, C::SignedLessThan) => I::I8x16LtS,
                    (types::I8, C::SignedLessThanOrEqual) => I::I8x16LeS,
                    (types::I8, C::SignedGreaterThan) => I::I8x16GtS,
                    (types::I8, C::SignedGreaterThanOrEqual) => I::I8x16GeS,
                    (types::I8, C::UnsignedLessThan) => I::I8x16LtU,
                    (types::I8, C::UnsignedLessThanOrEqual) => I::I8x16LeU,
                    (types::I8, C::UnsignedGreaterThan) => I::I8x16GtU,
                    (types::I8, C::UnsignedGreaterThanOrEqual) => I::I8x16GeU,
                    (types::I16, C::Equal) => I::I16x8Eq,
                    (types::I16, C::NotEqual) => I::I16x8Ne,
                    (types::I16, C::SignedLessThan) => I::I16x8LtS,
                    (types::I16, C::SignedLessThanOrEqual) => I::I16x8LeS,
                    (types::I16, C::SignedGreaterThan) => I::I16x8GtS,
                    (types::I16, C::SignedGreaterThanOrEqual) => I::I16x8GeS,
                    (types::I16, C::UnsignedLessThan) => I::I16x8LtU,
                    (types::I16, C::UnsignedLessThanOrEqual) => I::I16x8LeU,
                    (types::I16, C::UnsignedGreaterThan) => I::I16x8GtU,
                    (types::I16, C::UnsignedGreaterThanOrEqual) => I::I16x8GeU,
                    (types::I32, C::Equal) => I::I32x4Eq,
                    (types::I32, C::NotEqual) => I::I32x4Ne,
                    (types::I32, C::SignedLessThan) => I::I32x4LtS,
                    (types::I32, C::SignedLessThanOrEqual) => I::I32x4LeS,
                    (types::I32, C::SignedGreaterThan) => I::I32x4GtS,
                    (types::I32, C::SignedGreaterThanOrEqual) => I::I32x4GeS,
                    (types::I32, C::UnsignedLessThan) => I::I32x4LtU,
                    (types::I32, C::UnsignedLessThanOrEqual) => I::I32x4LeU,
                    (types::I32, C::UnsignedGreaterThan) => I::I32x4GtU,
                    (types::I32, C::UnsignedGreaterThanOrEqual) => I::I32x4GeU,
                    (types::I64, C::Equal) => I::I64x2Eq,
                    (types::I64, C::NotEqual) => I::I64x2Ne,
                    (types::I64, C::SignedLessThan) => I::I64x2LtS,
                    (types::I64, C::SignedLessThanOrEqual) => I::I64x2LeS,
                    (types::I64, C::SignedGreaterThan) => I::I64x2GtS,
                    (types::I64, C::SignedGreaterThanOrEqual) => I::I64x2GeS,
                    (t, c) => {
                        return Err(CompileError::unsupported(format!(
                            "a vector `icmp {c}` of `{t}` lanes"
                        )));
                    }
                });
            }
            (Opcode::Fcmp, InstructionData::FloatCompare { cond, .. }) => {
                self.get(args[0])?;
                self.get(args[1])?;
                use FloatCC as C;
                let f64 = self.ty(args[0]).lane_type() == types::F64;
                self.e(match (f64, cond) {
                    (false, C::Equal) => I::F32x4Eq,
                    (false, C::NotEqual) => I::F32x4Ne,
                    (false, C::LessThan) => I::F32x4Lt,
                    (false, C::LessThanOrEqual) => I::F32x4Le,
                    (false, C::GreaterThan) => I::F32x4Gt,
                    (false, C::GreaterThanOrEqual) => I::F32x4Ge,
                    (true, C::Equal) => I::F64x2Eq,
                    (true, C::NotEqual) => I::F64x2Ne,
                    (true, C::LessThan) => I::F64x2Lt,
                    (true, C::LessThanOrEqual) => I::F64x2Le,
                    (true, C::GreaterThan) => I::F64x2Gt,
                    (true, C::GreaterThanOrEqual) => I::F64x2Ge,
                    (_, c) => {
                        return Err(CompileError::unsupported(format!("a vector `fcmp {c}`")));
                    }
                });
            }
            // A vector's bits as another's: `v128` either way.
            (Opcode::Bitcast, _) => self.get(args[0])?,
            (Opcode::Ineg, _) => {
                self.get(args[0])?;
                self.e(match lane {
                    types::I8 => I::I8x16Neg,
                    types::I16 => I::I16x8Neg,
                    types::I32 => I::I32x4Neg,
                    types::I64 => I::I64x2Neg,
                    t => {
                        return Err(CompileError::unsupported(format!(
                            "a negation of `{t}` lanes"
                        )));
                    }
                });
            }
            (Opcode::Snarrow, _) => {
                self.get(args[0])?;
                self.get(args[1])?;
                self.e(match self.ty(args[0]).lane_type() {
                    types::I16 => I::I8x16NarrowI16x8S,
                    types::I32 => I::I16x8NarrowI32x4S,
                    t => {
                        return Err(CompileError::unsupported(format!(
                            "a narrowing of `{t}` lanes"
                        )));
                    }
                });
            }
            (Opcode::Unarrow, _) => {
                self.get(args[0])?;
                self.get(args[1])?;
                self.e(match self.ty(args[0]).lane_type() {
                    types::I16 => I::I8x16NarrowI16x8U,
                    types::I32 => I::I16x8NarrowI32x4U,
                    t => {
                        return Err(CompileError::unsupported(format!(
                            "a narrowing of `{t}` lanes"
                        )));
                    }
                });
            }
            (Opcode::SwidenHigh | Opcode::UwidenLow | Opcode::UwidenHigh, _) => {
                self.get(args[0])?;
                let from = self.ty(args[0]).lane_type();
                self.e(match (op, from) {
                    (Opcode::SwidenHigh, types::I8) => I::I16x8ExtendHighI8x16S,
                    (Opcode::SwidenHigh, types::I16) => I::I32x4ExtendHighI16x8S,
                    (Opcode::SwidenHigh, types::I32) => I::I64x2ExtendHighI32x4S,
                    (Opcode::UwidenLow, types::I8) => I::I16x8ExtendLowI8x16U,
                    (Opcode::UwidenLow, types::I16) => I::I32x4ExtendLowI16x8U,
                    (Opcode::UwidenLow, types::I32) => I::I64x2ExtendLowI32x4U,
                    (Opcode::UwidenHigh, types::I8) => I::I16x8ExtendHighI8x16U,
                    (Opcode::UwidenHigh, types::I16) => I::I32x4ExtendHighI16x8U,
                    (Opcode::UwidenHigh, types::I32) => I::I64x2ExtendHighI32x4U,
                    (_, t) => {
                        return Err(CompileError::unsupported(format!(
                            "a widening of `{t}` lanes"
                        )));
                    }
                });
            }
            (Opcode::Imul, _) => {
                self.get(args[0])?;
                self.get(args[1])?;
                self.e(match lane {
                    types::I16 => I::I16x8Mul,
                    types::I32 => I::I32x4Mul,
                    types::I64 => I::I64x2Mul,
                    t => {
                        return Err(CompileError::unsupported(format!(
                            "a product of `{t}` lanes"
                        )));
                    }
                });
            }
            (Opcode::SwidenLow, _) => {
                self.get(args[0])?;
                self.e(match self.ty(args[0]).lane_type() {
                    types::I8 => I::I16x8ExtendLowI8x16S,
                    types::I16 => I::I32x4ExtendLowI16x8S,
                    types::I32 => I::I64x2ExtendLowI32x4S,
                    t => {
                        return Err(CompileError::unsupported(format!(
                            "a widening of `{t}` lanes"
                        )));
                    }
                });
            }
            (Opcode::Bitselect, _) => {
                // `v128.bitselect` takes the lanes chosen where the mask is set, the others,
                // then the mask.
                self.get(args[1])?;
                self.get(args[2])?;
                self.get(args[0])?;
                self.e(I::V128Bitselect);
            }
            (Opcode::Insertlane, InstructionData::TernaryImm8 { imm, .. }) => {
                self.get(args[0])?;
                self.get(args[1])?;
                let l: u8 = imm;
                self.e(match lane {
                    types::I8 => I::I8x16ReplaceLane(l),
                    types::I16 => I::I16x8ReplaceLane(l),
                    types::I32 => I::I32x4ReplaceLane(l),
                    types::I64 => I::I64x2ReplaceLane(l),
                    types::F32 => I::F32x4ReplaceLane(l),
                    types::F64 => I::F64x2ReplaceLane(l),
                    t => return Err(CompileError::unsupported(format!("a lane of `{t}`"))),
                });
            }
            (Opcode::Band | Opcode::Bor | Opcode::Bxor, _) => {
                self.get(args[0])?;
                self.get(args[1])?;
                self.e(match op {
                    Opcode::Band => I::V128And,
                    Opcode::Bor => I::V128Or,
                    _ => I::V128Xor,
                });
            }
            (Opcode::Iadd | Opcode::Isub, _) => {
                self.get(args[0])?;
                self.get(args[1])?;
                let add = op == Opcode::Iadd;
                self.e(match (lane, add) {
                    (types::I8, true) => I::I8x16Add,
                    (types::I8, false) => I::I8x16Sub,
                    (types::I16, true) => I::I16x8Add,
                    (types::I16, false) => I::I16x8Sub,
                    (types::I32, true) => I::I32x4Add,
                    (types::I32, false) => I::I32x4Sub,
                    (types::I64, true) => I::I64x2Add,
                    (types::I64, false) => I::I64x2Sub,
                    (t, _) => {
                        return Err(CompileError::unsupported(format!("`{op}` of `{t}` lanes")));
                    }
                });
            }
            (Opcode::Fadd | Opcode::Fsub | Opcode::Fmul | Opcode::Fdiv, _) => {
                self.get(args[0])?;
                self.get(args[1])?;
                let f64 = lane == types::F64;
                self.e(match (op, f64) {
                    (Opcode::Fadd, false) => I::F32x4Add,
                    (Opcode::Fsub, false) => I::F32x4Sub,
                    (Opcode::Fmul, false) => I::F32x4Mul,
                    (Opcode::Fdiv, false) => I::F32x4Div,
                    (Opcode::Fadd, true) => I::F64x2Add,
                    (Opcode::Fsub, true) => I::F64x2Sub,
                    (Opcode::Fmul, true) => I::F64x2Mul,
                    _ => I::F64x2Div,
                });
            }
            (
                Opcode::Fneg
                | Opcode::Fabs
                | Opcode::Sqrt
                | Opcode::Floor
                | Opcode::Ceil
                | Opcode::Trunc,
                _,
            ) => {
                self.get(args[0])?;
                let f64 = lane == types::F64;
                self.e(match (op, f64) {
                    (Opcode::Fneg, false) => I::F32x4Neg,
                    (Opcode::Fabs, false) => I::F32x4Abs,
                    (Opcode::Sqrt, false) => I::F32x4Sqrt,
                    (Opcode::Floor, false) => I::F32x4Floor,
                    (Opcode::Ceil, false) => I::F32x4Ceil,
                    (Opcode::Trunc, false) => I::F32x4Trunc,
                    (Opcode::Fneg, true) => I::F64x2Neg,
                    (Opcode::Fabs, true) => I::F64x2Abs,
                    (Opcode::Floor, true) => I::F64x2Floor,
                    (Opcode::Ceil, true) => I::F64x2Ceil,
                    (Opcode::Trunc, true) => I::F64x2Trunc,
                    _ => I::F64x2Sqrt,
                });
            }
            (op, _) => {
                return Err(CompileError::unsupported(format!(
                    "the Cranelift instruction `{op}` on vectors"
                )));
            }
        }
        self.set(results[0])
    }
}
