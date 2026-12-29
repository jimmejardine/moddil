//! The CPU's memory a kernel reads (`gpu.memory.1`): each `Vec` in its parameters (a `Buf`, its
//! memory, as a `Box`'s is) and each slice they borrow is a storage buffer of its own, which the
//! host fills from the memory when the launch starts. The kernel only reads it: its parameters
//! are borrowed shared.
//!
//! - **In the kernel** a `Buf`, and a slice of one, is which buffer it is in, where in it the
//!   slice starts, and its length, in elements ([`crate::types::Types::memory`]): no more than
//!   the buffer holds, whatever the parameters say. An element is read from its buffer's words
//!   in Moddil's own layout by a function made for its type, which finds the buffer by its
//!   number.
//! - **For the host**, each buffer has a [`Slot`]: where in the parameters' bytes its memory's
//!   address and length are, and its elements' stride. The WGSL's first line lists them
//!   ([`header`]).

use std::collections::HashMap;

use moddil_sema::Ty;
use naga::{
    BinaryOperator, Expression, Function, GlobalVariable, Handle, Literal, MathFunction, Scalar,
    ScalarKind, Statement as S,
};

use crate::entry::Bytes;
use crate::write::Writer;
use crate::{Lowering, U, bindings};

/// The most `Vec`s, `Box`es and slices a kernel's parameters hold: with the kernel's own four, the storage buffers
/// every WebGPU device gives a shader (`maxStorageBuffersPerShaderStage`, at least 8).
const MAX_BUFFERS: usize = 4;

/// Where a kernel's parameters say a `Vec`'s memory is, for the host that copies it to the
/// `Vec`'s buffer: bytes of the parameters, in Moddil's own layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    /// Where the memory's address is, a word.
    pub address: u64,
    /// Where its length is, in elements, a word.
    pub length: u64,
    /// How many bytes of the memory there are from one element to the next.
    pub stride: u32,
}

/// The memory a kernel reads: a buffer a `Vec` of its parameters, in the order they are in.
#[derive(Default)]
pub(crate) struct Memory {
    buffers: Vec<Buffer>,
    /// How many of them the entry point has read from the parameters, in the same order.
    read: usize,
    /// The function that reads an element of each type.
    readers: HashMap<Ty, Handle<Function>>,
}

struct Buffer {
    slot: Slot,
    global: Handle<GlobalVariable>,
    /// Its elements' type.
    elem: Ty,
}

impl Memory {
    /// Each buffer's slot, by buffer.
    pub(crate) fn slots(&self) -> Vec<Slot> {
        self.buffers.iter().map(|b| b.slot).collect()
    }
}

/// The first line of a kernel's WGSL whose buffers of memory have `slots`: a comment the host
/// reads (`gpu.memory.2`). Nothing for a kernel with none.
pub(crate) fn header(slots: &[Slot]) -> String {
    if slots.is_empty() {
        return String::new();
    }
    let mut line = "// memory:".to_string();
    for s in slots {
        line += &format!(" {}:{}:{}", s.address, s.length, s.stride);
    }
    line + "\n"
}

impl Lowering<'_> {
    /// Declares a buffer for each `Vec` in the kernel's parameters, of type `params`, and makes
    /// what reads their elements.
    pub(crate) fn declare_memory(&mut self, params: &Ty) -> Result<(), String> {
        self.find_memory(params, 0)?;
        let elems: Vec<Ty> = self.memory.buffers.iter().map(|b| b.elem.clone()).collect();
        for elem in elems {
            if !self.memory.readers.contains_key(&elem) {
                let reader = self.reader(&elem)?;
                self.memory.readers.insert(elem, reader);
            }
        }
        Ok(())
    }

    /// Finds the `Buf`s and the borrowed slices in a value of type `t` at byte `at` of the
    /// parameters.
    fn find_memory(&mut self, t: &Ty, at: u64) -> Result<(), String> {
        let t = self.types.plain(t);
        match &t {
            Ty::Buf(elem) | Ty::Slice(elem) => {
                let &[address, length, stride] = &self.layout(&t)?[..] else {
                    return Err(format!("the layout of `{t}`"));
                };
                let k = self.memory.buffers.len();
                if k == MAX_BUFFERS {
                    return Err(format!(
                        "more than {MAX_BUFFERS} `Vec`s, `Box`es and slices in a kernel's \
                         parameters"
                    ));
                }
                let global = bindings::memory(&mut self.module, &mut self.types, k as u32);
                self.memory.buffers.push(Buffer {
                    slot: Slot {
                        address: at + address,
                        length: at + length,
                        stride: u32::try_from(stride)
                            .map_err(|_| format!("a `Vec` of `{elem}`"))?,
                    },
                    global,
                    elem: self.types.plain(elem),
                });
            }
            Ty::Array(elem, _) => {
                for offset in self.layout(&t)? {
                    self.find_memory(elem, at + offset)?;
                }
            }
            Ty::Adt(..) | Ty::Tuple(_) => {
                if let Some(fields) = self.types.fields(&t) {
                    let offsets = self.layout(&t)?;
                    for (field, offset) in fields.iter().zip(offsets) {
                        self.find_memory(field, at + offset)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// The next `Buf` of the parameters, read in the order their buffers were declared in, as
    /// the kernel holds it: its buffer, all of it. Its length is the parameters', and no more
    /// elements than the buffer holds, so the kernel reads none the host did not give it.
    pub(crate) fn memory_value(&mut self, w: &mut Writer) -> Result<Handle<Expression>, String> {
        let k = self.memory.read;
        let buffer = self.memory.buffers.get(k).ok_or("a `Vec` of no buffer")?;
        let (slot, global) = (buffer.slot, buffer.global);
        self.memory.read += 1;
        let said = w.word(self.bindings.params, (slot.length / 4) as u32);
        // The buffer's words as elements, rounded down: `words * 4 / stride`, without the
        // product.
        let p = w.global(global);
        let words = w.emit(Expression::ArrayLength(p));
        let stride = w.lit(Literal::U32(slot.stride.max(1)));
        let four = w.lit(Literal::U32(4));
        let strides = w.bin(BinaryOperator::Divide, words, stride);
        let whole = w.bin(BinaryOperator::Multiply, strides, four);
        let over = w.bin(BinaryOperator::Modulo, words, stride);
        let bytes = w.bin(BinaryOperator::Multiply, over, four);
        let rest = w.bin(BinaryOperator::Divide, bytes, stride);
        let held = w.bin(BinaryOperator::Add, whole, rest);
        let len = w.emit(Expression::Math {
            fun: MathFunction::Min,
            arg: said,
            arg1: Some(held),
            arg2: None,
            arg3: None,
        });
        let len = w.bits_as(len, ScalarKind::Sint);
        let buffer = w.lit(Literal::U32(k as u32));
        let start = w.lit(Literal::I32(0));
        let ty = self.types.memory();
        Ok(w.emit(Expression::Compose {
            ty,
            components: vec![buffer, start, len],
        }))
    }

    /// The function that reads an element of type `elem` of the CPU's memory: of the buffer
    /// its first argument numbers, at the index its second is.
    pub(crate) fn memory_reader(&self, elem: &Ty) -> Result<Handle<Function>, String> {
        let elem = self.types.plain(elem);
        (self.memory.readers.get(&elem).copied())
            .ok_or_else(|| format!("a slice of `{elem}` of the CPU's memory in a kernel"))
    }

    /// Makes the function that reads an element of type `elem`, of each buffer of them.
    fn reader(&mut self, elem: &Ty) -> Result<Handle<Function>, String> {
        let no_value = || format!("a `Vec` of `{elem}` in a kernel's parameters");
        let ty = self.types.ty(elem)?.ok_or_else(no_value)?;
        let mut w = Writer::new(format!("memory_{}", self.memory.readers.len()));
        let u32t = self.types.scalar(Scalar::U32);
        let i32t = self.types.scalar(Scalar::I32);
        let buffer = w.argument("buffer".to_string(), u32t, None);
        let index = w.argument("index".to_string(), i32t, None);
        w.result(ty);
        let buffer = w.add(Expression::FunctionArgument(buffer));
        let index = w.add(Expression::FunctionArgument(index));
        let index = w.bits_as(index, ScalarKind::Uint);
        let of: Vec<(usize, Handle<GlobalVariable>, u32)> = (self.memory.buffers.iter())
            .enumerate()
            .filter(|(_, b)| b.elem == *elem)
            .map(|(k, b)| (k, b.global, b.slot.stride))
            .collect();
        // The last of them is read if none of the others is the buffer.
        for (n, &(k, global, stride)) in of.iter().enumerate() {
            let outer = (n + 1 < of.len()).then(|| w.take());
            let stride = w.lit(Literal::U32(stride));
            let from = w.bin(BinaryOperator::Multiply, index, stride);
            let bytes = Bytes {
                buffer: global,
                from: Some(from),
            };
            let value = self
                .decode(&mut w, elem, bytes, 0)?
                .pop()
                .ok_or_else(no_value)?;
            w.push(S::Return { value: Some(value) });
            if let Some(outer) = outer {
                let read = w.resume(outer);
                let this = w.lit(Literal::U32(k as u32));
                let is = w.bin(BinaryOperator::Equal, buffer, this);
                w.when(is, read);
            }
        }
        Ok(self.module.functions.append(w.finish(Vec::new()), U))
    }
}
