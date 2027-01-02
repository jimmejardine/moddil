//! The code of a function body being written, and the locals its values are in.

use cranelift_codegen::entity::SecondaryMap;
use cranelift_codegen::ir::{Function, Immediate, Type, Value, types};
use moddil_cast::{Fit, Low};
use moddil_mir::CompileError;
use wasm_encoder::{Instruction as I, ValType};

use super::{Op, vals};

/// The code written so far, with its locals: every value of the function is in locals of its
/// own, made the first time it is seen.
pub(super) struct Code<'a> {
    func: &'a Function,
    nparams: u32,
    locals: Vec<ValType>,
    ops: Vec<Op>,
    /// Each value's local, and for an `i128` its high word's, once it has been seen. An alias
    /// has the locals of the value it stands for, so a value is resolved where its locals are
    /// looked up, and nowhere else.
    values: SecondaryMap<Value, Option<(u32, Option<u32>)>>,
}

impl<'a> Code<'a> {
    /// No code yet, of `func`, whose parameters are the first locals: the values `given`, those
    /// of its entry block, are in them.
    pub(super) fn new(func: &'a Function, given: &[Value]) -> Result<Self, CompileError> {
        let mut code = Code {
            func,
            nparams: 0,
            locals: Vec::new(),
            ops: Vec::new(),
            values: SecondaryMap::with_capacity(func.dfg.num_values()),
        };
        for &p in given {
            let w = vals(code.ty(p))?.len().fit::<u32>();
            let n = code.nparams;
            code.values[p] = Some((n, (w == 2).then_some(n + 1)));
            code.nparams += w;
        }
        Ok(code)
    }

    /// The locals past the parameters, and the code.
    pub(super) fn finish(self) -> (Vec<ValType>, Vec<Op>) {
        (self.locals, self.ops)
    }

    pub(super) fn op(&mut self, op: Op) {
        self.ops.push(op);
    }

    pub(super) fn e(&mut self, i: I<'static>) {
        self.ops.push(Op::I(i));
    }

    pub(super) fn local(&mut self, vt: ValType) -> u32 {
        self.locals.push(vt);
        self.nparams + (self.locals.len() - 1).fit::<u32>()
    }

    pub(super) fn ty(&self, v: Value) -> Type {
        self.func.dfg.value_type(v)
    }

    /// The bytes of the function's immediate `imm`.
    pub(super) fn immediate(&self, imm: Immediate) -> Option<&'a [u8]> {
        self.func.dfg.immediates.get(imm).map(|c| c.as_slice())
    }

    /// Value `v`'s locals, made the first time it is seen.
    pub(super) fn slot_of(&mut self, v: Value) -> Result<(u32, Option<u32>), CompileError> {
        let v = self.func.dfg.resolve_aliases(v);
        if let Some(l) = self.values[v] {
            return Ok(l);
        }
        let vs = vals(self.ty(v))?;
        let lo = self.local(vs[0]);
        let hi = if vs.len() == 2 {
            Some(self.local(vs[1]))
        } else {
            None
        };
        self.values[v] = Some((lo, hi));
        Ok((lo, hi))
    }

    /// Pushes `v` (an `i128`'s low word, then its high one).
    pub(super) fn get(&mut self, v: Value) -> Result<(), CompileError> {
        let (lo, hi) = self.slot_of(v)?;
        self.e(I::LocalGet(lo));
        if let Some(h) = hi {
            self.e(I::LocalGet(h));
        }
        Ok(())
    }

    /// Pushes an `i128`'s low word or high one.
    pub(super) fn get_lo(&mut self, v: Value) -> Result<(), CompileError> {
        let (lo, _) = self.slot_of(v)?;
        self.e(I::LocalGet(lo));
        Ok(())
    }

    pub(super) fn get_hi(&mut self, v: Value) -> Result<(), CompileError> {
        let (_, hi) = self.slot_of(v)?;
        self.e(I::LocalGet(hi.ok_or("the high word of a narrow value")?));
        Ok(())
    }

    /// Stores what is on the stack in `v`.
    pub(super) fn set(&mut self, v: Value) -> Result<(), CompileError> {
        let (lo, hi) = self.slot_of(v)?;
        if let Some(h) = hi {
            self.e(I::LocalSet(h));
        }
        self.e(I::LocalSet(lo));
        Ok(())
    }

    /// Pushes narrow `v` sign-extended to 32 bits (an `i32`, as it is).
    pub(super) fn get_signed(&mut self, v: Value) -> Result<(), CompileError> {
        self.get(v)?;
        match self.ty(v) {
            types::I8 => self.e(I::I32Extend8S),
            types::I16 => self.e(I::I32Extend16S),
            _ => {}
        }
        Ok(())
    }

    /// Masks the `i32` on the stack to type `t`'s bits, if it is narrow.
    pub(super) fn canon(&mut self, t: Type) {
        if let Some(m) = mask(t) {
            self.e(I::I32Const(m));
            self.e(I::I32And);
        }
    }

    /// Converts the value on the stack from wasm type `have` to `want` (an address: an `i64`
    /// and an `i32`, unsigned).
    pub(super) fn convert(&mut self, have: ValType, want: ValType) {
        match (have, want) {
            (ValType::I64, ValType::I32) => self.e(I::I32WrapI64),
            (ValType::I32, ValType::I64) => self.e(I::I64ExtendI32U),
            _ => {}
        }
    }

    /// Pushes condition `v` as an `i32` that is not zero when it holds.
    pub(super) fn cond(&mut self, v: Value) -> Result<(), CompileError> {
        match self.ty(v) {
            types::I64 => {
                self.get(v)?;
                self.e(I::I64Const(0));
                self.e(I::I64Ne);
            }
            types::I128 => {
                self.get_lo(v)?;
                self.get_hi(v)?;
                self.e(I::I64Or);
                self.e(I::I64Const(0));
                self.e(I::I64Ne);
            }
            _ => self.get(v)?,
        }
        Ok(())
    }

    /// Pushes the address `p` (an `i64`) plus `offset`, as an `i32`, and the offset left for
    /// the access.
    pub(super) fn address(&mut self, p: Value, offset: i32) -> Result<u64, CompileError> {
        self.get(p)?;
        if self.ty(p) == types::I64 {
            self.e(I::I32WrapI64);
        }
        Ok(if let Ok(offset) = u64::try_from(offset) {
            offset
        } else {
            self.e(I::I32Const(offset));
            self.e(I::I32Add);
            0
        })
    }

    /// The address `p` plus `offset` in a new local, for more than one access.
    pub(super) fn address_local(&mut self, p: Value, offset: i32) -> Result<u32, CompileError> {
        let off = self.address(p, offset)?;
        if off > 0 {
            self.e(I::I32Const(off.low::<i32>()));
            self.e(I::I32Add);
        }
        let a = self.local(ValType::I32);
        self.e(I::LocalSet(a));
        Ok(a)
    }
}

/// The mask that keeps a narrow integer's bits, if `t` is one.
pub(super) fn mask(t: Type) -> Option<i32> {
    match t {
        types::I8 => Some(0xFF),
        types::I16 => Some(0xFFFF),
        _ => None,
    }
}
