//! The entry point, `main`: a workgroup of `W` x `H` invocations per tile of that size, each of
//! which notes its pixel, reads the parameters from their words, and calls the kernel with them
//! and its tile (for a kernel without `Tile::each`, only the first).

use moddil_cast::{Fit, Low};
use moddil_layout::Tag;
use moddil_mir::CompileError;
use moddil_mir::Terminator;
use moddil_sema::{Callee, FnId, Item, Num, Ty};
use naga::{
    AtomicFunction, BinaryOperator, Binding, BuiltIn, EntryPoint, Expression, GlobalVariable,
    Handle, Literal, Scalar, ScalarKind, ShaderStage, Statement as S,
};

use crate::Lowering;
use crate::write::Writer;

/// The most invocations a workgroup may have, on any GPU.
const MAX_WORKGROUP: u32 = 256;

/// Where a value's bytes are: a buffer of words, in Moddil's own layout.
#[derive(Clone, Copy)]
pub(crate) struct Bytes {
    pub(crate) buffer: Handle<GlobalVariable>,
    /// The byte of the buffer they are counted from (a `u32`), if not its first.
    pub(crate) from: Option<Handle<Expression>>,
}

impl Bytes {
    /// The byte `at`, as a `u32`, if it is not a constant.
    fn byte(self, w: &mut Writer, at: u64) -> Option<Handle<Expression>> {
        let from = self.from?;
        if at == 0 {
            return Some(from);
        }
        let at = w.lit(Literal::U32(at.fit::<u32>()));
        Some(w.bin(BinaryOperator::Add, from, at))
    }

    /// The word that byte `at` is in.
    fn word(self, w: &mut Writer, at: u64) -> Handle<Expression> {
        let Some(byte) = self.byte(w, at) else {
            return w.word(self.buffer, (at / 4).fit::<u32>());
        };
        let two = w.lit(Literal::U32(2));
        let index = w.bin(BinaryOperator::ShiftRight, byte, two);
        let base = w.global(self.buffer);
        let p = w.emit(Expression::Access { base, index });
        w.load(p)
    }

    /// How many bits up its word byte `at` is.
    fn shift(self, w: &mut Writer, at: u64) -> Handle<Expression> {
        let Some(byte) = self.byte(w, at) else {
            return w.lit(Literal::U32(((at % 4) * 8).fit::<u32>()));
        };
        let three = w.lit(Literal::U32(3));
        let within = w.bin(BinaryOperator::And, byte, three);
        let eight = w.lit(Literal::U32(8));
        w.bin(BinaryOperator::Multiply, within, eight)
    }
}

impl Lowering<'_> {
    /// Lowers kernel `kernel` and what it calls, and writes the entry point that calls it.
    pub(crate) fn entry(&mut self, kernel: FnId) -> Result<(), CompileError> {
        let sig = &self.items.fns[kernel];
        if !sig.is_kernel() {
            return Err(CompileError::unsupported(format!(
                "`{}` is not a `#[kernel]`",
                sig.name
            )));
        }
        let param_ty = sig.params[0].ty.clone();
        let tile_ty = sig.params[1].ty.clone();
        let (_, tw, th) = self.types.tile_shape(&tile_ty)?;
        if tw * th > MAX_WORKGROUP {
            return Err(CompileError::limit(format!(
                "a tile of {tw} x {th} pixels is a workgroup of {} threads, more than a GPU's {MAX_WORKGROUP}",
                tw * th
            )));
        }
        let each = self.draws_each(kernel)?;
        self.declare_memory(&param_ty)?;
        let k = self.function(Item::Fn(kernel), &[], &[], None)?;
        let triple = self.types.u32_triple();
        let mut w = Writer::new("main".to_string());
        let built_in = |w: &mut Writer, name: &str, b| {
            let k = w.argument(name.to_string(), triple, Some(Binding::BuiltIn(b)));
            w.add(Expression::FunctionArgument(k))
        };
        let workgroup = built_in(&mut w, "tile", BuiltIn::WorkGroupId);
        let thread = built_in(&mut w, "pixel", BuiltIn::LocalInvocationId);
        let (x, y) = tile_origin(&mut w, workgroup, tw, th);
        self.note_tile(&mut w, workgroup, tw);
        self.note_pixel(&mut w, thread, each);
        let tile = self.types.ty(&tile_ty)?.expect("a tile type");
        let wide = self.types.wide()?;
        self.at = None;
        let bytes = Bytes {
            buffer: self.bindings.params,
            from: None,
        };
        let params = self.decode(&mut w, &param_ty, bytes, 0)?;
        self.read_trap_word(&mut w);
        let (x, y) = (w.wide_of_i32(wide, x), w.wide_of_i32(wide, y));
        let tile = w.emit(Expression::Compose {
            ty: tile,
            components: vec![x, y],
        });
        w.push(S::Call {
            function: k,
            arguments: params.into_iter().chain([tile]).collect(),
            result: None,
        });
        self.module.entry_points.push(EntryPoint {
            name: "main".to_string(),
            stage: ShaderStage::Compute,
            early_depth_test: None,
            workgroup_size: [tw, th, 1],
            workgroup_size_overrides: None,
            function: w.finish(Vec::new()),
            mesh_info: None,
            task_payload: None,
            incoming_ray_payload: None,
        });
        Ok(())
    }

    /// Whether kernel `kernel` draws with `Tile::each`, so each thread of a tile draws a pixel.
    fn draws_each(&self, kernel: FnId) -> Result<bool, CompileError> {
        let body = self
            .mono
            .body(Item::Fn(kernel))
            .ok_or("a program with errors")?;
        Ok(body.blocks.iter().any(|b| match &b.terminator {
            Terminator::Call {
                callee: Callee::Fn { func, .. },
                ..
            } => {
                moddil_mir::builtin(self.items, *func)
                    == Some(moddil_mir::Builtin::Tile(moddil_mir::TileOp::Each))
            }
            _ => false,
        }))
    }

    /// Notes which pixel of its tile this thread (`thread`, its place in the workgroup) draws.
    /// A kernel that draws its tile itself (not `each`) runs on the workgroup's first thread
    /// only: the others return here.
    fn note_pixel(&mut self, w: &mut Writer, thread: Handle<Expression>, each: bool) {
        let lx = w.member(thread, 0);
        let ly = w.member(thread, 1);
        let px = w.value_as(lx, ScalarKind::Sint);
        let py = w.value_as(ly, ScalarKind::Sint);
        for (g, v) in [(self.bindings.px, px), (self.bindings.py, py)] {
            let p = w.global(g);
            w.store(p, v);
        }
        if !each {
            let any = w.bin(BinaryOperator::InclusiveOr, lx, ly);
            let zero = w.lit(Literal::U32(0));
            let other = w.bin(BinaryOperator::NotEqual, any, zero);
            w.when(other, vec![S::Return { value: None }]);
        }
    }

    /// Notes which tile of the image workgroup `workgroup` draws, counted row by row, the tiles
    /// `tw` pixels wide: its trap word (`gpu.trap.2`).
    fn note_tile(&mut self, w: &mut Writer, workgroup: Handle<Expression>, tw: u32) {
        let width = w.word(self.bindings.size, 0);
        let tile_width = w.lit(Literal::U32(tw));
        let most = w.lit(Literal::U32(tw - 1));
        let padded = w.bin(BinaryOperator::Add, width, most);
        let across = w.bin(BinaryOperator::Divide, padded, tile_width);
        let wx = w.member(workgroup, 0);
        let wy = w.member(workgroup, 1);
        let rows = w.bin(BinaryOperator::Multiply, wy, across);
        let tile = w.bin(BinaryOperator::Add, rows, wx);
        let p = w.global(self.bindings.tile);
        w.store(p, tile);
    }

    /// Reads a trap word once: so every kernel's layout has them, used or not.
    fn read_trap_word(&mut self, w: &mut Writer) {
        let base = w.global(self.bindings.trap);
        let word = w.member(base, 0);
        let seen = w.add(Expression::AtomicResult {
            ty: self.types.scalar(Scalar::U32),
            comparison: false,
        });
        let nothing = w.lit(Literal::U32(0));
        w.push(S::Atomic {
            pointer: word,
            fun: AtomicFunction::Add,
            value: nothing,
            result: Some(seen),
        });
    }

    /// The value of type `t` (a borrow, as what it borrows) at byte `at` of `from`'s, read in
    /// Moddil's own layout; nothing for `()`. A `Buf` is one of the parameters' alone.
    pub(crate) fn decode(
        &mut self,
        w: &mut Writer,
        t: &Ty,
        from: Bytes,
        at: u64,
    ) -> Result<Vec<Handle<Expression>>, CompileError> {
        let t = self.types.plain(t);
        Ok(match &t {
            Ty::Unit => Vec::new(),
            // A struct or a tuple with no value.
            Ty::Adt(..) | Ty::Tuple(_) if self.types.ty(&t)?.is_none() => Vec::new(),
            Ty::Int => {
                let lo = from.word(w, at);
                let hi = from.word(w, at + 4);
                let ty = self.types.wide()?;
                vec![w.wide(ty, lo, hi)]
            }
            Ty::Num(Num::I32) => {
                let bits = from.word(w, at);
                vec![w.bits_as(bits, ScalarKind::Sint)]
            }
            Ty::Num(Num::U32) | Ty::Char => vec![from.word(w, at)],
            Ty::Num(Num::F32) => {
                let bits = from.word(w, at);
                vec![w.bits_as(bits, ScalarKind::Float)]
            }
            Ty::Bool | Ty::Num(Num::U8 | Num::U16 | Num::I8 | Num::I16) => {
                vec![self.decode_small(w, &t, from, at)]
            }
            // An array: its elements, one stride apart.
            Ty::Array(elem, _) => {
                let offsets = self.layout(&t)?;
                let elems = vec![(**elem).clone(); offsets.len()];
                vec![self.decode_parts(w, &t, &elems, &offsets, from, at)?]
            }
            // An enum: which variant it is, then every variant's fields, read where they are
            // (those of the variants it is not are bytes nothing looks at).
            Ty::Adt(..) if self.types.variants(&t).is_some() => {
                let (tag, variants) = (self.offsets.variants(&t))
                    .ok_or_else(|| CompileError::unsupported(format!("the layout of `{t}`")))?;
                let mut components = vec![self.decode_tag(w, &tag, variants.len(), from, at)?];
                let outer = std::mem::replace(&mut self.in_variant, true);
                for (offset, field) in variants.iter().flatten() {
                    components.extend(self.decode(w, field, from, at + offset)?);
                }
                self.in_variant = outer;
                let ty = (self.types.ty(&t)?)
                    .ok_or_else(|| CompileError::unsupported(format!("a `{t}` with no value")))?;
                vec![w.emit(Expression::Compose { ty, components })]
            }
            // The program gives a memory's bytes from where the parameters say it is, which
            // a variant the value is not does not say.
            Ty::Buf(_) | Ty::Slice(_) | Ty::Str if self.in_variant => {
                return Err(CompileError::unsupported(format!(
                    "a `{t}` in a variant of an enum, in a kernel's parameters"
                )));
            }
            Ty::Buf(_) | Ty::Slice(_) | Ty::Str if from.from.is_none() => {
                vec![self.memory_value(w)?]
            }
            Ty::Str => {
                return Err(CompileError::unsupported(
                    "text in the elements of a `Vec` or a slice, in a kernel's parameters",
                ));
            }
            Ty::Buf(elem) | Ty::Slice(elem) => {
                return Err(CompileError::unsupported(format!(
                    "a `Vec` or a slice of `{elem}` in the elements of one, in a kernel's \
                     parameters"
                )));
            }
            Ty::Adt(..) | Ty::Tuple(_) if self.types.fields(&t).is_some() => {
                let fields = self.types.fields(&t).expect("fields");
                let offsets = self.layout(&t)?;
                vec![self.decode_parts(w, &t, &fields, &offsets, from, at)?]
            }
            t => {
                return Err(CompileError::unsupported(format!(
                    "a `{t}` in a kernel's parameters"
                )));
            }
        })
    }

    /// Which variant the enum at byte `at` of `from`'s is, told apart by `tag`: its index, an
    /// `i32`, as a kernel keeps it. It has `variants` variants.
    fn decode_tag(
        &mut self,
        w: &mut Writer,
        tag: &Tag,
        variants: usize,
        from: Bytes,
        at: u64,
    ) -> Result<Handle<Expression>, CompileError> {
        // The integer at an offset: its low 32 bits, and the rest of one of 64.
        let mut read = |w: &mut Writer, offset: u32, ty: moddil_layout::Scalar| {
            let at = at + u64::from(offset);
            match ty.bytes() {
                1 => Ok((self.decode_small(w, &Ty::Num(Num::U8), from, at), None)),
                2 => Ok((self.decode_small(w, &Ty::Num(Num::U16), from, at), None)),
                4 => Ok((from.word(w, at), None)),
                8 => Ok((from.word(w, at), Some(from.word(w, at + 4)))),
                n => Err(CompileError::unsupported(format!(
                    "an enum told apart by {n} bytes"
                ))),
            }
        };
        let index = match tag {
            Tag::None => w.lit(Literal::U32(0)),
            Tag::Direct { offset, ty } => read(w, *offset, *ty)?.0,
            // The variant with a payload, unless the niche holds one of the values the
            // payload never is: the others, in order.
            Tag::Niche { dataful, niche } => {
                let (low, high) = read(w, niche.offset, niche.ty)?;
                let (first, rest) = (niche.first.low::<u32>(), (niche.first >> 32).low::<u32>());
                let others = variants.saturating_sub(1).fit::<u32>();
                if high.is_some() && u64::from(first) + u64::from(others) > 1 << 32 {
                    return Err(CompileError::unsupported(
                        "an enum whose niche is past a word's end",
                    ));
                }
                let first = w.lit(Literal::U32(first));
                let k = w.bin(BinaryOperator::Subtract, low, first);
                let others = w.lit(Literal::U32(others));
                let mut other = w.bin(BinaryOperator::Less, k, others);
                if let Some(high) = high {
                    let rest = w.lit(Literal::U32(rest));
                    let same = w.bin(BinaryOperator::Equal, high, rest);
                    other = w.bin(BinaryOperator::LogicalAnd, other, same);
                }
                // The `k`th other variant is variant `k`, or the next from the payload's on.
                let payload = w.lit(Literal::U32(*dataful));
                let one = w.lit(Literal::U32(1));
                let next = w.bin(BinaryOperator::Add, k, one);
                let after = w.bin(BinaryOperator::GreaterEqual, k, payload);
                let variant = w.emit(Expression::Select {
                    condition: after,
                    accept: next,
                    reject: k,
                });
                w.emit(Expression::Select {
                    condition: other,
                    accept: variant,
                    reject: payload,
                })
            }
        };
        Ok(w.bits_as(index, ScalarKind::Sint))
    }

    /// The `bool` or the number of one or two bytes, of type `t`, at byte `at` of `from`'s: a
    /// part of its word, a signed one with its sign.
    fn decode_small(&mut self, w: &mut Writer, t: &Ty, from: Bytes, at: u64) -> Handle<Expression> {
        let (bits, signed) = match t {
            Ty::Num(Num::U16) => (16, false),
            Ty::Num(Num::I16) => (16, true),
            Ty::Num(Num::I8) => (8, true),
            _ => (8, false),
        };
        let word = from.word(w, at);
        let shift = from.shift(w, at);
        let shifted = w.bin(BinaryOperator::ShiftRight, word, shift);
        let mask = w.lit(Literal::U32((1 << bits) - 1));
        let part = w.bin(BinaryOperator::And, shifted, mask);
        if *t == Ty::Bool {
            let zero = w.lit(Literal::U32(0));
            return w.bin(BinaryOperator::NotEqual, part, zero);
        }
        if !signed {
            return part;
        }
        // Its sign, taken to the word's top and back down.
        let up = w.lit(Literal::U32(32 - bits));
        let top = w.bin(BinaryOperator::ShiftLeft, part, up);
        let top = w.bits_as(top, ScalarKind::Sint);
        w.bin(BinaryOperator::ShiftRight, top, up)
    }

    /// The byte offsets of the parts of a value of type `t`, in Moddil's own layout.
    pub(crate) fn layout(&mut self, t: &Ty) -> Result<Vec<u64>, CompileError> {
        self.offsets
            .parts(t)
            .ok_or_else(|| CompileError::unsupported(format!("the layout of `{t}`")))
    }

    /// The value of type `t` at byte `at` of `from`'s, from its parts: each a value of its type
    /// in `parts`, at its offset in `offsets`.
    fn decode_parts(
        &mut self,
        w: &mut Writer,
        t: &Ty,
        parts: &[Ty],
        offsets: &[u64],
        from: Bytes,
        at: u64,
    ) -> Result<Handle<Expression>, CompileError> {
        let mut components = Vec::new();
        for (part, offset) in parts.iter().zip(offsets) {
            components.extend(self.decode(w, part, from, at + offset)?);
        }
        let ty = (self.types.ty(t)?)
            .ok_or_else(|| CompileError::unsupported(format!("a `{t}` with no value")))?;
        Ok(w.emit(Expression::Compose { ty, components }))
    }
}

/// The image's pixel at which workgroup `workgroup`'s tile starts, the tiles `tw` x `th` pixels:
/// its `x` and `y`, as `i32`s.
fn tile_origin(
    w: &mut Writer,
    workgroup: Handle<Expression>,
    tw: u32,
    th: u32,
) -> (Handle<Expression>, Handle<Expression>) {
    let width = w.lit(Literal::U32(tw));
    let height = w.lit(Literal::U32(th));
    let wx = w.member(workgroup, 0);
    let wy = w.member(workgroup, 1);
    let x = w.bin(BinaryOperator::Multiply, wx, width);
    let y = w.bin(BinaryOperator::Multiply, wy, height);
    (
        w.value_as(x, ScalarKind::Sint),
        w.value_as(y, ScalarKind::Sint),
    )
}
