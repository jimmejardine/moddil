//! A function's frame on the shadow stack (global [`SP`], growing down), which holds its stack
//! slots.

use cranelift_codegen::entity::SecondaryMap;
use cranelift_codegen::ir::{Function, StackSlot, Value, types};
use moddil_cast::{Fit, Low};
use moddil_mir::CompileError;
use wasm_encoder::{BlockType, Instruction as I, ValType};

use super::code::Code;
use super::{SP, SP_LIMIT};

pub(super) struct Frame {
    /// The local holding its address.
    fp: u32,
    size: u32,
    /// Each stack slot's offset in it.
    slots: SecondaryMap<StackSlot, u32>,
}

impl Frame {
    /// That of `func`, whose code is `code`: each stack slot at its alignment.
    pub(super) fn of(func: &Function, code: &mut Code<'_>) -> Frame {
        let mut slots = SecondaryMap::new();
        let mut size = 0u32;
        for (slot, data) in &func.sized_stack_slots {
            let align = 1u32 << data.align_shift.min(4);
            let at = size.div_ceil(align) * align;
            slots[slot] = at;
            size = at + data.size;
        }
        Frame {
            fp: code.local(ValType::I32),
            size: size.div_ceil(16) * 16,
            slots,
        }
    }

    /// There is a frame, though no slot is in it.
    pub(super) fn exist(&mut self) {
        self.size = self.size.max(16);
    }

    pub(super) fn exists(&self) -> bool {
        self.size > 0
    }

    /// Opens an `if` of what is done where the shadow stack has no room for it.
    pub(super) fn ask_room(&self, code: &mut Code<'_>) {
        // The room left is compared with the frame, not the new pointer with the limit:
        // a frame larger than the stack would take the pointer below zero.
        code.e(I::GlobalGet(SP));
        code.e(I::GlobalGet(SP_LIMIT));
        code.e(I::I32Sub);
        code.e(I::I32Const(self.size.fit::<i32>()));
        code.e(I::I32LtU);
        code.e(I::If(BlockType::Empty));
    }

    /// Makes it, on entry.
    pub(super) fn enter(&self, code: &mut Code<'_>) {
        code.e(I::GlobalGet(SP));
        code.e(I::I32Const(self.size.fit::<i32>()));
        code.e(I::I32Sub);
        code.e(I::LocalTee(self.fp));
        code.e(I::GlobalSet(SP));
    }

    /// Gives it back, before a return.
    pub(super) fn leave(&self, code: &mut Code<'_>) {
        if self.exists() {
            code.e(I::LocalGet(self.fp));
            code.e(I::I32Const(self.size.fit::<i32>()));
            code.e(I::I32Add);
            code.e(I::GlobalSet(SP));
        }
    }

    /// The shadow stack ends at it again: the frames an exception left did not give theirs back.
    pub(super) fn take_back(&self, code: &mut Code<'_>) {
        code.e(I::LocalGet(self.fp));
        code.e(I::GlobalSet(SP));
    }

    /// Pushes its address on the shadow stack (or, with none, its caller's).
    pub(super) fn addr(&self, code: &mut Code<'_>) {
        code.e(if self.exists() {
            I::LocalGet(self.fp)
        } else {
            I::GlobalGet(SP)
        });
    }

    /// `r` is the address `offset` into stack slot `slot`.
    pub(super) fn slot_addr(
        &self,
        code: &mut Code<'_>,
        slot: StackSlot,
        offset: i32,
        r: Value,
    ) -> Result<(), CompileError> {
        let at = i64::from(self.slots[slot]) + i64::from(offset);
        code.e(I::LocalGet(self.fp));
        if at != 0 {
            code.e(I::I32Const(at.low::<i32>()));
            code.e(I::I32Add);
        }
        // The lowering's pointers are 32-bit; an `i64` one only where asked for.
        if code.ty(r) == types::I64 {
            code.e(I::I64ExtendI32U);
        }
        code.set(r)
    }
}
