//! The entry point, `main`: a workgroup of `W` x `H` invocations per tile of that size, each of
//! which notes its pixel, reads the parameters from their words, and calls the kernel with them
//! and its tile (for a kernel without `Tile::each`, only the first).

use moddil_mir::Terminator;
use moddil_sema::{Callee, Item, Num, Ty};
use naga::{
    AtomicFunction, BinaryOperator, Binding, BuiltIn, EntryPoint, Expression, Handle, Literal,
    Scalar, ScalarKind, ShaderStage, Statement as S,
};

use crate::Lowering;
use crate::write::Writer;

/// The most invocations a workgroup may have, on any GPU.
const MAX_WORKGROUP: u32 = 256;

impl Lowering<'_> {
    /// Lowers kernel `kernel` and what it calls, and writes the entry point that calls it.
    pub(crate) fn entry(&mut self, kernel: u32) -> Result<(), String> {
        let sig = &self.items.fns[kernel as usize];
        if !sig.kernel {
            return Err(format!("`{}` is not a `#[kernel]`", sig.name));
        }
        let param_ty = sig.params[0].ty.clone();
        let tile_ty = sig.params[1].ty.clone();
        let (_, tw, th) = self.types.tile_shape(&tile_ty)?;
        if tw * th > MAX_WORKGROUP {
            return Err(format!(
                "a tile of {tw} x {th} pixels is a workgroup of {} threads, more than a GPU's {MAX_WORKGROUP}",
                tw * th
            ));
        }
        let each = self.draws_each(kernel)?;
        let k = self.function(Item::Fn(kernel), &[], &[])?;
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
        let params = self.decode(&mut w, &param_ty, 0)?;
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
    fn draws_each(&self, kernel: u32) -> Result<bool, String> {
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

    /// The value of type `t` (a borrow, as what it borrows) at byte `at` of the parameters'
    /// words, read in Moddil's own layout; nothing for `()`.
    fn decode(
        &mut self,
        w: &mut Writer,
        t: &Ty,
        at: u64,
    ) -> Result<Vec<Handle<Expression>>, String> {
        let t = self.types.plain(t);
        let params = self.bindings.params;
        let word = |w: &mut Writer, at: u64| w.word(params, (at / 4) as u32);
        Ok(match &t {
            Ty::Unit => Vec::new(),
            Ty::Int => {
                let lo = word(w, at);
                let hi = word(w, at + 4);
                let ty = self.types.wide()?;
                vec![w.wide(ty, lo, hi)]
            }
            Ty::Num(Num::I32 | Num::I16 | Num::I8) => {
                let bits = word(w, at);
                vec![w.bits_as(bits, ScalarKind::Sint)]
            }
            Ty::Num(Num::U32) | Ty::Char => vec![word(w, at)],
            Ty::Num(Num::F32) => {
                let bits = word(w, at);
                vec![w.bits_as(bits, ScalarKind::Float)]
            }
            Ty::Bool | Ty::Num(Num::U8) => {
                let bits = word(w, at);
                let shift = w.lit(Literal::U32(((at % 4) * 8) as u32));
                let shifted = w.bin(BinaryOperator::ShiftRight, bits, shift);
                let mask = w.lit(Literal::U32(255));
                let b = w.bin(BinaryOperator::And, shifted, mask);
                if t == Ty::Bool {
                    let zero = w.lit(Literal::U32(0));
                    vec![w.bin(BinaryOperator::NotEqual, b, zero)]
                } else {
                    vec![b]
                }
            }
            // An array: its elements, one stride apart.
            Ty::Array(elem, _) => {
                let offsets = self.layout(&t)?;
                let elems = vec![(**elem).clone(); offsets.len()];
                vec![self.decode_parts(w, &t, &elems, &offsets, at, "an array with no value")?]
            }
            Ty::Adt(..) | Ty::Tuple(_) if self.types.fields(&t).is_some() => {
                let fields = self.types.fields(&t).expect("fields");
                let offsets = self.layout(&t)?;
                vec![self.decode_parts(w, &t, &fields, &offsets, at, "a struct with no value")?]
            }
            t => return Err(format!("a kernel parameter of type `{t}`")),
        })
    }

    /// The byte offsets of the parts of a value of type `t`, in Moddil's own layout.
    fn layout(&mut self, t: &Ty) -> Result<Vec<u64>, String> {
        (self.offsets)(t).ok_or_else(|| format!("the layout of `{t}`"))
    }

    /// The value of type `t` at byte `at` of the parameters' words, from its parts: each a value
    /// of its type in `parts`, at its offset in `offsets`. `none` says what a `t` with no value
    /// is.
    fn decode_parts(
        &mut self,
        w: &mut Writer,
        t: &Ty,
        parts: &[Ty],
        offsets: &[u64],
        at: u64,
        none: &str,
    ) -> Result<Handle<Expression>, String> {
        let mut components = Vec::new();
        for (part, offset) in parts.iter().zip(offsets) {
            components.extend(self.decode(w, part, at + offset)?);
        }
        let ty = self.types.ty(t)?.ok_or(none)?;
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
