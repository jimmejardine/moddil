//! The error channel: an error written tagged, read back, and converted between sets.

use moddil_layout::{ERROR_VALUE, Scalar, error_id};
use moddil_mir::CompileError;
use moddil_mir::{Place, Site};
use moddil_sema::Ty;

use crate::{Cmp, Emit, Home, PlaceRef, Places, Val};

/// Errors, as they cross a call.
pub trait Errors<'a, 'db: 'a>: Emit<'a, 'db> {
    /// How many bytes an error of type `ty` (a set, or one type) takes in the error channel.
    fn error_room(&mut self, ty: &Ty) -> Result<u32, CompileError> {
        let l = self.layout(ty)?;
        Ok(match ty {
            Ty::Errors(_) => l.size,
            _ => ERROR_VALUE + l.size,
        })
    }

    /// The address of the table of the `Error` vtables of `set`, whose errors the runtime may
    /// keep, and which a report of them then finds.
    fn kept_errors(&mut self, set: &Ty) -> Result<Self::V, CompileError> {
        let (file, span) = (self.cx().file, self.cx().span);
        self.site(Site::Kept(file, span, set.clone()));
        self.error_vtables(set)
    }

    /// Writes the error `v` of type `ty` at `to`, tagged: a set as it is, a value after its
    /// type's id.
    fn write_error(&mut self, to: Self::V, v: Val<Self>, ty: &Ty) -> Result<(), CompileError> {
        if let Ty::Errors(ms) = ty {
            // Only as much as the member it holds: the caller's buffer may be for fewer of
            // them than this set has (its view of the errors).
            if let Val::Mem(a) = v {
                let n = self.error_size(a, ms)?;
                self.memmove(to, a, n);
            }
            return Ok(());
        }
        let tag = self.int(i64::from(error_id(self.items(), ty)));
        self.store(tag, to, 0);
        let at = self.offset(to, ERROR_VALUE);
        self.write(&PlaceRef::at(at, ty.clone()), v)
    }

    /// Error `v` of type `from` as `dest`'s type: through the tagged form, so a value of a set
    /// becomes its member's, a member's becomes the set's, and a set's another's.
    fn convert_error(
        &mut self,
        v: Val<Self>,
        from: &Ty,
        dest: &PlaceRef<Self>,
    ) -> Result<(), CompileError> {
        let room = self.error_room(from)?.max(self.error_room(&dest.ty)?);
        let buf = self.scratch(room);
        self.write_error(buf, v, from)?;
        self.untag_error(buf, dest)
    }

    /// The tagged error at `from` into error place `p`: all of it for a set, its value for one
    /// type.
    fn read_error(&mut self, from: Self::V, p: &Place) -> Result<(), CompileError> {
        let r = self.place(p)?;
        self.untag_error(from, &r)
    }

    /// The tagged error at `from`, which no one else reads, into `dest`.
    fn untag_error(&mut self, from: Self::V, dest: &PlaceRef<Self>) -> Result<(), CompileError> {
        let value = match dest.ty {
            Ty::Errors(_) => from,
            _ => self.offset(from, ERROR_VALUE),
        };
        if let Home::At(a) = dest.home {
            let size = self.layout(&dest.ty)?.size;
            self.copy(a, value, size);
            return Ok(());
        }
        let v = self.read(&PlaceRef::at(value, dest.ty.clone()))?;
        self.write(dest, v)
    }

    /// How many bytes the error in the set (of members `ms`) at `at` takes, tagged: its id and
    /// the member its id names.
    fn error_size(&mut self, at: Self::V, ms: &[Ty]) -> Result<Self::V, CompileError> {
        let id = self.load(Scalar::I64, at, 0);
        let mut n = self.int(i64::from(ERROR_VALUE));
        for m in ms {
            let size = self.layout(m)?.size;
            let is = self.cmp_int(Cmp::Eq, id, i64::from(error_id(self.items(), m)));
            let k = self.int(i64::from(ERROR_VALUE + size));
            n = self.pick(is, k, n);
        }
        Ok(n)
    }
}

impl<'a, 'db: 'a, E: Emit<'a, 'db>> Errors<'a, 'db> for E {}
