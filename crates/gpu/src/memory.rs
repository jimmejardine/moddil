//! The CPU's memory a kernel reads (`gpu.memory.1`): that of each `Vec` in its parameters (a
//! `Buf`, its memory, as a `Box`'s is) and of each slice they borrow, one after another in one
//! storage buffer, which the host fills when the launch starts with the memory it is given
//! beside the parameters' bytes (`gpu.memory.2`): however many there are, the kernel takes one
//! of the few buffers a GPU gives a shader. The kernel only reads it: its parameters are borrowed
//! shared.
//!
//! - **In the kernel** a `Buf`, and a slice of one, is which memory it is of, where in it the
//!   slice starts, and its length, in elements ([`crate::types::Types::memory`]): no more than
//!   the host gave, whatever the parameters say. An element is read from the buffer's words in
//!   Moddil's own layout by a function made for its type, which finds the memory by its
//!   number.
//! - **For the program**, each buffer has a [`Slot`]: where in the parameters' bytes its
//!   memory's address and length are, and its elements' stride ([`crate::memory_slots`]). The
//!   program gathers the memory from them (`core::gpu::memory`); the kernel reads only the
//!   length, and never the address.

use moddil_cast::Fit;
use moddil_mir::CompileError;
use std::collections::HashMap;
use std::num::NonZeroU32;

use moddil_layout::Tag;
use moddil_sema::{Num, Ty};
use naga::{
    BinaryOperator, Expression, Function, GlobalVariable, Handle, Literal, MathFunction, Scalar,
    ScalarKind, Statement as S,
};

use crate::entry::Bytes;
use crate::types::Types;
use crate::write::Writer;
use crate::{Lowering, Offsets, U, bindings};

/// The number, as a memory's, of the kernel's own text: its literals' bytes, which are no
/// memory of the host's but constants of the kernel's WGSL (`gpu.text.1`).
const LITERALS: u32 = u32::MAX;

/// Where a kernel's parameters say a `Vec`'s memory is, for the program that gives it to the
/// GPU beside them: bytes of the parameters, in Moddil's own layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    /// Where the memory's address is, a word.
    pub address: u64,
    /// Where its length is, in elements, a word.
    pub length: u64,
    /// How many bytes of the memory there are from one element to the next.
    pub stride: u32,
}

/// The memory a kernel reads: that of each `Vec` of its parameters, in the order they are in,
/// one after another in one buffer, each from a whole word on. The buffer's first words say
/// where: word `k` the byte the `k`th starts at, and the word after the last where it ends.
#[derive(Default)]
pub(crate) struct Memory {
    buffers: Vec<Buffer>,
    /// How many of them the entry point has read from the parameters, in the same order.
    read: usize,
    /// The function that reads an element of each type.
    readers: HashMap<Ty, Handle<Function>>,
    /// The bytes of the kernel's literals, one after another, and where each text's are.
    texts: Vec<u8>,
    text_at: HashMap<String, u32>,
}

struct Buffer {
    slot: Slot,
    global: Handle<GlobalVariable>,
    /// Its elements' type.
    elem: Ty,
}

/// The `Buf`s and the borrowed slices in a value of type `t` at byte `at` of a kernel's
/// parameters, added to `found` in the order they are in: each one's slot and its elements'
/// type.
pub(crate) fn find(
    types: &Types<'_>,
    offsets: Offsets<'_>,
    t: &Ty,
    at: u64,
    found: &mut Vec<(Slot, Ty)>,
) -> Result<(), CompileError> {
    let t = types.plain(t);
    let layout = |offsets: Offsets<'_>, t: &Ty| {
        offsets
            .parts(t)
            .ok_or_else(|| CompileError::unsupported(format!("the layout of `{t}`")))
    };
    match &t {
        Ty::Buf(_) | Ty::Slice(_) | Ty::Str => {
            let byte = Ty::Num(Num::U8);
            let elem = match &t {
                Ty::Buf(elem) | Ty::Slice(elem) => &**elem,
                _ => &byte,
            };
            let &[address, length, stride] = &layout(offsets, &t)?[..] else {
                return Err(CompileError::unsupported(format!("the layout of `{t}`")));
            };
            let slot = Slot {
                address: at + address,
                length: at + length,
                stride: u32::try_from(stride)
                    .map_err(|_| CompileError::unsupported(format!("a `Vec` of `{elem}`")))?,
            };
            found.push((slot, types.plain(elem)));
        }
        Ty::Array(elem, _) => {
            for offset in layout(offsets, &t)? {
                find(types, offsets, elem, at + offset, found)?;
            }
        }
        Ty::Adt(..) | Ty::Tuple(_) => {
            if let Some(fields) = types.fields(&t) {
                for (field, offset) in fields.iter().zip(layout(offsets, &t)?) {
                    find(types, offsets, field, at + offset, found)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// Marks in `read` the bytes a kernel reads of a value of type `t` at byte `at` of its
/// parameters: those of its numbers, `bool`s and `char`s, and of the length of each memory, a
/// word of `word` bytes. The others it does not: an address, a `Vec`'s capacity, the bytes
/// between fields, and a value a kernel's parameters do not hold.
pub(crate) fn mark_read(
    types: &Types<'_>,
    offsets: Offsets<'_>,
    t: &Ty,
    at: u64,
    word: u64,
    read: &mut [bool],
) {
    let t = types.plain(t);
    let mut mark = |from: u64, bytes: u64| {
        for b in read
            .iter_mut()
            .skip(from.fit::<usize>())
            .take(bytes.fit::<usize>())
        {
            *b = true;
        }
    };
    match &t {
        Ty::Int => mark(at, 8),
        Ty::Num(Num::I32 | Num::U32 | Num::F32) | Ty::Char => mark(at, 4),
        Ty::Num(Num::I16 | Num::U16) => mark(at, 2),
        Ty::Num(Num::I8 | Num::U8) | Ty::Bool => mark(at, 1),
        Ty::Buf(_) | Ty::Slice(_) | Ty::Str => {
            if let Some(&[_, length, _]) = offsets.parts(&t).as_deref() {
                mark(at + length, word);
            }
        }
        Ty::Array(elem, _) => {
            for offset in offsets.parts(&t).unwrap_or_default() {
                mark_read(types, offsets, elem, at + offset, word, read);
            }
        }
        // An enum: what tells its variants apart, and every variant's fields.
        Ty::Adt(..) if types.variants(&t).is_some() => {
            let Some((tag, variants)) = offsets.variants(&t) else {
                return;
            };
            match tag {
                Tag::None => {}
                Tag::Direct { offset, ty } => mark(at + u64::from(offset), u64::from(ty.bytes())),
                Tag::Niche { niche, .. } => {
                    mark(at + u64::from(niche.offset), u64::from(niche.ty.bytes()));
                }
            }
            for (offset, field) in variants.iter().flatten() {
                mark_read(types, offsets, field, at + offset, word, read);
            }
        }
        Ty::Adt(..) | Ty::Tuple(_) => {
            if let Some(fields) = types.fields(&t) {
                let places = offsets.parts(&t).unwrap_or_default();
                for (field, offset) in fields.iter().zip(places) {
                    mark_read(types, offsets, field, at + offset, word, read);
                }
            }
        }
        _ => {}
    }
}

impl Lowering<'_> {
    /// Declares a buffer for each `Vec` in the kernel's parameters, of type `params`, and makes
    /// what reads their elements.
    pub(crate) fn declare_memory(&mut self, params: &Ty) -> Result<(), CompileError> {
        let mut found = Vec::new();
        find(&self.types, &mut *self.offsets, params, 0, &mut found)?;
        if found.is_empty() {
            return Ok(());
        }
        // One buffer holds them all, one after another ([`Memory`]).
        let global = bindings::memory(&mut self.module, &mut self.types);
        for (slot, elem) in found {
            self.memory.buffers.push(Buffer { slot, global, elem });
        }
        let elems: Vec<Ty> = self.memory.buffers.iter().map(|b| b.elem.clone()).collect();
        for elem in elems {
            self.declare_reader(&elem)?;
        }
        Ok(())
    }

    /// Makes the function that reads an element of type `elem`, if there is none yet.
    fn declare_reader(&mut self, elem: &Ty) -> Result<(), CompileError> {
        if !self.memory.readers.contains_key(elem) {
            let name = format!("memory_{}", self.memory.readers.len());
            let reader = self.reader(elem, name, None)?;
            let reader = self.module.functions.append(reader, U);
            self.memory.readers.insert(elem.clone(), reader);
        }
        Ok(())
    }

    /// The literal `text` as a kernel holds text: its bytes, among the kernel's own
    /// ([`LITERALS`]), where they start and how many they are.
    pub(crate) fn text_literal(
        &mut self,
        w: &mut Writer,
        text: &str,
    ) -> Result<Handle<Expression>, CompileError> {
        // What reads a byte of text reads the literals' too, once they are all known
        // ([`Self::finish_texts`]).
        self.declare_reader(&Ty::Num(Num::U8))?;
        let at = match self.memory.text_at.get(text) {
            Some(at) => *at,
            None => {
                let at = self.memory.texts.len().fit::<u32>();
                self.memory.texts.extend(text.bytes());
                self.memory.text_at.insert(text.to_string(), at);
                at
            }
        };
        let buffer = w.lit(Literal::U32(LITERALS));
        let start = w.lit(Literal::I32(at.fit::<i32>()));
        let len = w.lit(Literal::I32(text.len().fit::<i32>()));
        let ty = self.types.memory();
        Ok(w.emit(Expression::Compose {
            ty,
            components: vec![buffer, start, len],
        }))
    }

    /// Once the kernel is lowered: its literals' bytes as a constant array of the module's,
    /// words in Moddil's own layout as a buffer's are, which each thread has for itself, and
    /// the function that reads a byte made again to read them too.
    pub(crate) fn finish_texts(&mut self) -> Result<(), CompileError> {
        if self.memory.text_at.is_empty() {
            return Ok(());
        }
        // A word at least: an array has an element.
        let mut bytes = self.memory.texts.clone();
        bytes.resize(bytes.len().max(1).div_ceil(4) * 4, 0);
        let words: Vec<Handle<Expression>> = (bytes.as_chunks::<4>().0.iter())
            .map(|c| {
                let word = u32::from_le_bytes(*c);
                let literal = Expression::Literal(Literal::U32(word));
                self.module.global_expressions.append(literal, U)
            })
            .collect();
        let n = NonZeroU32::new(words.len().fit::<u32>()).expect("a word at least");
        let ty = self.types.fixed_words(n);
        let init = Expression::Compose {
            ty,
            components: words,
        };
        let init = self.module.global_expressions.append(init, U);
        let texts = self.module.global_variables.append(
            GlobalVariable {
                name: Some("texts".to_string()),
                space: naga::AddressSpace::Private,
                binding: None,
                ty,
                init: Some(init),
                memory_decorations: naga::MemoryDecorations::empty(),
            },
            U,
        );
        let byte = Ty::Num(Num::U8);
        let reader = *(self.memory.readers.get(&byte)).ok_or("text with nothing to read it")?;
        let name = self.module.functions[reader]
            .name
            .clone()
            .unwrap_or_default();
        *self.module.functions.get_mut(reader) = self.reader(&byte, name, Some(texts))?;
        Ok(())
    }

    /// The next `Buf` of the parameters, read in the order their buffers were declared in, as
    /// the kernel holds it: its buffer, all of it. Its length is the parameters', and no more
    /// elements than the buffer holds, so the kernel reads none the host did not give it. Its
    /// address in the parameters is not read: the host has none to give.
    pub(crate) fn memory_value(
        &mut self,
        w: &mut Writer,
    ) -> Result<Handle<Expression>, CompileError> {
        let k = self.memory.read;
        let buffer = self.memory.buffers.get(k).ok_or("a `Vec` of no buffer")?;
        let (slot, global) = (buffer.slot, buffer.global);
        self.memory.read += 1;
        let said = w.word(self.bindings.params, (slot.length / 4).fit::<u32>());
        // The buffer's words as elements, rounded down: `words * 4 / stride`, without the
        // product.
        let (from, to) = (
            w.word(global, k.fit::<u32>()),
            w.word(global, k.fit::<u32>() + 1),
        );
        let bytes = w.bin(BinaryOperator::Subtract, to, from);
        let two = w.lit(Literal::U32(2));
        let words = w.bin(BinaryOperator::ShiftRight, bytes, two);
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
        let buffer = w.lit(Literal::U32(k.fit::<u32>()));
        let start = w.lit(Literal::I32(0));
        let ty = self.types.memory();
        Ok(w.emit(Expression::Compose {
            ty,
            components: vec![buffer, start, len],
        }))
    }

    /// The function that reads an element of type `elem` of the CPU's memory: of the buffer
    /// its first argument numbers, at the index its second is.
    pub(crate) fn memory_reader(&self, elem: &Ty) -> Result<Handle<Function>, CompileError> {
        let elem = self.types.plain(elem);
        (self.memory.readers.get(&elem).copied()).ok_or_else(|| {
            CompileError::unsupported(format!(
                "a slice of `{elem}` of the CPU's memory in a kernel"
            ))
        })
    }

    /// The function, named `name`, that reads an element of type `elem`, of each buffer of
    /// them, and (a byte) of the kernel's literals, `texts`, once they are known.
    fn reader(
        &mut self,
        elem: &Ty,
        name: String,
        texts: Option<Handle<GlobalVariable>>,
    ) -> Result<Function, CompileError> {
        let no_value = || format!("a `Vec` of `{elem}` in a kernel's parameters");
        let ty = self.types.ty(elem)?.ok_or_else(no_value)?;
        let mut w = Writer::new(name);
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
            .chain(texts.map(|texts| (LITERALS as usize, texts, 1)))
            .collect();
        // Nothing to read yet: the literals' bytes, when they are known.
        if of.is_empty() {
            let nothing = w.add(Expression::ZeroValue(ty));
            w.push(S::Return {
                value: Some(nothing),
            });
        }
        // The last of them is read if none of the others is the buffer.
        for (n, &(k, global, stride)) in of.iter().enumerate() {
            let outer = (n + 1 < of.len()).then(|| w.take());
            let stride = w.lit(Literal::U32(stride));
            let mut from = w.bin(BinaryOperator::Multiply, index, stride);
            // A memory of the parameters starts where the buffer's `k`th word says.
            if Some(global) != texts {
                let start = w.word(global, k.fit::<u32>());
                from = w.bin(BinaryOperator::Add, start, from);
            }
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
                let this = w.lit(Literal::U32(k.fit::<u32>()));
                let is = w.bin(BinaryOperator::Equal, buffer, this);
                w.when(is, read);
            }
        }
        Ok(w.finish(Vec::new()))
    }
}
