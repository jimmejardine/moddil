//! The error channel: an error written tagged, read back, and converted between sets.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{self, InstBuilder, types};
use cranelift_module::Module;
use moddil_mir::Place;
use moddil_rt::RtFn;
use moddil_sema::Ty;

use super::{Lower, PlaceRef, Val};
use crate::layout::{Layout, Shape};
use crate::lower::ERROR_VALUE;

impl<M: Module> Lower<'_, '_, '_, M> {
    // ----- errors ----------------------------------------------------------------------------

    /// How many bytes an error of type `ty` (a set, or one type) takes in the error channel.
    pub(super) fn error_room(&mut self, ty: &Ty) -> Result<u32, String> {
        let l = self.layout(ty)?;
        Ok(match ty {
            Ty::Errors(_) => l.size,
            _ => ERROR_VALUE + l.size,
        })
    }

    /// Writes the error `v` of type `ty` at `to`, tagged: a set as it is, a value after its
    /// type's id.
    pub(super) fn write_error(&mut self, to: ir::Value, v: Val, ty: &Ty) -> Result<(), String> {
        if let Ty::Errors(ms) = ty {
            // Only as much as the member it holds: the caller's buffer may be for fewer of
            // them than this set has (its view of the errors).
            if let Val::Mem(a) = v {
                let n = self.error_size(a, ms)?;
                let f = self
                    .c
                    .module
                    .declare_func_in_func(self.c.rt.func(RtFn::Memmove), self.b.func);
                self.b.ins().call(f, &[to, a, n]);
            }
            return Ok(());
        }
        let id = ty.adt().ok_or_else(|| format!("an error of type `{ty}`"))?;
        let tag = self.b.ins().iconst(types::I64, i64::from(id));
        self.b.ins().store(ir::MemFlagsData::trusted(), tag, to, 0);
        let at = self.offset(to, ERROR_VALUE);
        let place = PlaceRef::at(at, ty.clone());
        self.write(&place, v)
    }

    /// Error `v` of type `from` as `dest`'s type: through the tagged form, so a value of a set
    /// becomes its member's, a member's becomes the set's, and a set's another's.
    pub(super) fn convert_error(
        &mut self,
        v: Val,
        from: &Ty,
        dest: &PlaceRef,
    ) -> Result<(), String> {
        let room = self.error_room(from)?.max(self.error_room(&dest.ty)?);
        let buf = self.slot(&Layout {
            size: room,
            align: 8,
            shape: Shape::Wide,
            niche: None,
        });
        self.write_error(buf, v, from)?;
        let l = self.layout(&dest.ty)?;
        let a = self.addr_or_dangling(dest)?;
        if let Ty::Errors(_) = dest.ty {
            self.copy(a, buf, l.size);
            return Ok(());
        }
        let at = self.offset(buf, ERROR_VALUE);
        let v = self.take_at(at, &dest.ty)?;
        self.write(dest, v)
    }

    /// How many bytes the error in the set (of members `ms`) at `at` takes, tagged: its id and
    /// the member its id names.
    fn error_size(&mut self, at: ir::Value, ms: &[Ty]) -> Result<ir::Value, String> {
        let id = self
            .b
            .ins()
            .load(types::I64, ir::MemFlagsData::trusted(), at, 0);
        let mut n = self.b.ins().iconst(types::I64, i64::from(ERROR_VALUE));
        for m in ms {
            let Some(a) = m.adt() else { continue };
            let size = self.layout(m)?.size;
            let is = self.b.ins().icmp_imm_s(IntCC::Equal, id, i64::from(a));
            let k = self
                .b
                .ins()
                .iconst(types::I64, i64::from(ERROR_VALUE + size));
            n = self.b.ins().select(is, k, n);
        }
        Ok(n)
    }

    /// The tagged error at `from` into error place `p`: all of it for a set, its value for one
    /// type.
    pub(super) fn read_error(&mut self, from: ir::Value, p: &Place) -> Result<(), String> {
        let r = self.place(p)?;
        let l = self.layout(&r.ty)?;
        let a = self.addr_or_dangling(&r)?;
        if let Ty::Errors(_) = r.ty {
            self.copy(a, from, l.size);
            return Ok(());
        }
        let at = self.offset(from, ERROR_VALUE);
        if r.var.is_some() {
            let v = self.take_at(at, &r.ty)?;
            return self.write(&r, v);
        }
        self.copy(a, at, l.size);
        Ok(())
    }
}
