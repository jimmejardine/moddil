//! The tile (`gpu.tile.1`): `Tile::set` writes a pixel of the image, and `Tile::each` runs its
//! closure for the pixel of the tile this thread draws.

use moddil_mir::CompileError;
use moddil_mir::{Call, Operand};
use moddil_sema::{Def, Ty};
use naga::{BinaryOperator, Expression, Handle, ScalarKind};

use super::FnLowering;

impl FnLowering<'_, '_, '_> {
    /// The pixel type of the tile `tile`.
    pub(super) fn pixel_ty(&self, tile: &Operand) -> Result<Ty, CompileError> {
        let (pixel, _, _) = self
            .l
            .types
            .tile_shape(&self.concrete(&self.operand_ty(tile)))?;
        Ok(pixel)
    }

    /// `tile.each(closure)`, `vals` the tile and the closure's captures (if any): this thread's
    /// pixel of the tile, `closure(px, py)`.
    pub(super) fn each(
        &mut self,
        tile: &Operand,
        closure: &Operand,
        vals: &[Handle<Expression>],
    ) -> Result<(), CompileError> {
        let g = self.l.bindings;
        let ct = self
            .l
            .types
            .plain(&self.concrete(&self.operand_ty(closure)));
        let Ty::Closure(c) = &ct else {
            return Err(CompileError::unsupported(
                "a tile's `each` of other than a closure",
            ));
        };
        let closure = moddil_mir::Instance::closure(c);
        let h = self.function(closure.item, &closure.targs, &[])?;
        let pair_ty = self.l.module.functions[h]
            .arguments
            .last()
            .map(|a| a.ty)
            .ok_or("the closure's arguments")?;
        let at = *vals.first().ok_or("a tile")?;
        let mut arguments: Vec<Handle<Expression>> = vals.get(1).copied().into_iter().collect();
        let px = self.w.global_value(g.px);
        let py = self.w.global_value(g.py);
        let (px, py) = (self.wide_of_i32(px)?, self.wide_of_i32(py)?);
        arguments.push(self.w.emit(Expression::Compose {
            ty: pair_ty,
            components: vec![px, py],
        }));
        let colour = self.call_value(h, arguments);
        let pixel = self.pixel_ty(tile)?;
        self.set_pixel(&[at, px, py, colour], &pixel)
    }

    /// The word of `colour`, a pixel of type `pixel`: its `Pixel::word`.
    fn pixel_word(
        &mut self,
        colour: Handle<Expression>,
        pixel: &Ty,
    ) -> Result<Handle<Expression>, CompileError> {
        let items = self.l.items;
        let Some(Def::Trait(t)) = items.core_item("gpu", "Pixel") else {
            return Err(CompileError::unsupported("`core::gpu::Pixel`"));
        };
        let func = items
            .fns
            .iter()
            .enumerate()
            .find(|(i, f)| f.name == "word" && items.trait_of(*i as u32) == Some(t))
            .map(|(i, _)| i as u32)
            .ok_or("`Pixel::word`")?;
        let Call::Direct(word, _) = &*self.l.mono.method(func, vec![pixel.clone()]) else {
            return Err(CompileError::unsupported(format!(
                "a pixel of type `{pixel}`, which is not `Pixel`"
            )));
        };
        let h = self.function(word.item, &word.targs, &[])?;
        Ok(self.call_value(h, vec![colour]))
    }

    /// The tile's `set(px, py, colour)`, `vals` the tile and those: the image's pixel, of type
    /// `pixel`, if it is in the image.
    pub(super) fn set_pixel(
        &mut self,
        vals: &[Handle<Expression>],
        pixel: &Ty,
    ) -> Result<(), CompileError> {
        let g = self.l.bindings;
        let &[tile, px, py, colour] = vals else {
            return Err(CompileError::unsupported(
                "a tile's `set` with other arguments",
            ));
        };
        let tx = self.w.member(tile, 0);
        let ty = self.w.member(tile, 1);
        // Positions in the image are well within 32 bits.
        let (tx, ty, px, py) = (
            self.w.wide_i32(tx),
            self.w.wide_i32(ty),
            self.w.wide_i32(px),
            self.w.wide_i32(py),
        );
        let x = self.w.bin(BinaryOperator::Add, tx, px);
        let y = self.w.bin(BinaryOperator::Add, ty, py);
        let xu = self.w.value_as(x, ScalarKind::Uint);
        let yu = self.w.value_as(y, ScalarKind::Uint);
        let size = self.w.global(g.size);
        let wp = self.w.member(size, 0);
        let w = self.w.load(wp);
        let hp = self.w.member(size, 1);
        let h = self.w.load(hp);
        let inx = self.w.bin(BinaryOperator::Less, xu, w);
        let iny = self.w.bin(BinaryOperator::Less, yu, h);
        let inside = self.w.bin(BinaryOperator::LogicalAnd, inx, iny);
        let packed = self.pixel_word(colour, pixel)?;
        self.when(inside, |f| {
            // The pixel's index, `y * width + x`.
            let row = f.w.bin(BinaryOperator::Multiply, yu, w);
            let at = f.w.bin(BinaryOperator::Add, row, xu);
            let pixels = f.w.global(g.pixels);
            let p = f.w.emit(Expression::Access {
                base: pixels,
                index: at,
            });
            f.w.store(p, packed);
        });
        Ok(())
    }
}
