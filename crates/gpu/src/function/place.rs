//! Places and operands: a place is a pointer into its local's variable, by each field and
//! element it goes through; a borrow is the value it borrows, so a `Deref` goes nowhere.

use moddil_mir::{Const, Local, Operand, Place, Projection};
use moddil_sema::{Num, Ty};
use naga::{BinaryOperator, Expression, Handle, Literal};

use super::FnLowering;
use crate::types::{SLICE_DATA, SLICE_LEN, SLICE_START};

impl FnLowering<'_, '_, '_> {
    /// The type of the part of `place` before its projection `upto`, as the MIR types it
    /// ([`moddil_mir::Body::prefix_ty`]), with this instance's type arguments.
    pub(super) fn prefix_ty(&self, place: &Place, upto: usize) -> Ty {
        self.concrete(&self.body.prefix_ty(self.l.items, place, upto))
    }

    /// The type of `place`.
    fn place_ty(&self, place: &Place) -> Ty {
        self.prefix_ty(place, place.projection.len())
    }

    /// The type of `op`.
    pub(super) fn operand_ty(&self, op: &Operand) -> Ty {
        match op {
            Operand::Copy(p) | Operand::Move(p) => self.place_ty(p),
            Operand::Const(c) => match c {
                Const::Int(_) => Ty::Int,
                Const::Bool(_) => Ty::Bool,
                Const::Num(n, _) => Ty::Num(*n),
                _ => Ty::Unit,
            },
        }
    }

    /// A pointer to `place`, and the place's type; `None` for a place with no value.
    pub(super) fn place(
        &mut self,
        place: &Place,
    ) -> Result<Option<(Handle<Expression>, Ty)>, String> {
        let i = place.local.index();
        if self.vars[i].is_none() {
            return Ok(None);
        }
        let mut p = self.var(i);
        // The variant a downcast says the next field is of.
        let mut variant = None;
        for (k, proj) in place.projection.iter().enumerate() {
            match proj {
                Projection::Deref => {}
                Projection::Downcast(v) => variant = Some(*v),
                Projection::Field(f) => {
                    let t = self.prefix_ty(place, k);
                    let index = self
                        .l
                        .types
                        .member(&t, variant.take(), *f)
                        .ok_or_else(|| format!("a field of `{}`", self.l.types.plain(&t)))?;
                    p = self.w.member(p, index);
                }
                Projection::Index(l) => p = self.element(p, &self.prefix_ty(place, k), *l)?,
                Projection::Subslice(..) => {
                    return Err("a part of an array, other than borrowed, in a kernel".to_string());
                }
            }
        }
        Ok(Some((p, self.place_ty(place))))
    }

    /// A pointer to the element at index `index` (a local) of the array or slice of type `t`
    /// that `p` points to: of the array, or of the slice's array, past where the slice starts.
    fn element(
        &mut self,
        p: Handle<Expression>,
        t: &Ty,
        index: Local,
    ) -> Result<Handle<Expression>, String> {
        let ip = self.var(index.index());
        let wide = self.w.load(ip);
        let index = self.w.wide_i32(wide);
        match self.l.types.plain(t) {
            Ty::Array(..) => Ok(self.w.emit(Expression::Access { base: p, index })),
            Ty::Slice(_) => {
                let data = self.w.member(p, SLICE_DATA);
                let sp = self.w.member(p, SLICE_START);
                let start = self.w.load(sp);
                let at = self.w.bin(BinaryOperator::Add, start, index);
                Ok(self.w.emit(Expression::Access {
                    base: data,
                    index: at,
                }))
            }
            other => Err(format!("indexing a `{other}` in a kernel")),
        }
    }

    /// The length of the array or slice at `place`, as an `i32`.
    pub(super) fn len_of(&mut self, place: &Place) -> Result<Handle<Expression>, String> {
        let (p, t) = self.place(place)?.ok_or("the length of `()`")?;
        match self.l.types.plain(&t) {
            Ty::Array(_, n) => match *n {
                Ty::Len(n) => Ok(self.w.lit(Literal::I32(n as i32))),
                _ => Err(format!("an array of `{t}` in a kernel")),
            },
            Ty::Slice(_) => {
                let lp = self.w.member(p, SLICE_LEN);
                Ok(self.w.load(lp))
            }
            t => Err(format!("the length of a `{t}` in a kernel")),
        }
    }

    /// `&base[a..b]`: a slice of the array or slice at `base`.
    pub(super) fn subslice(
        &mut self,
        base: &Place,
        a: Local,
        b: Local,
    ) -> Result<Option<Handle<Expression>>, String> {
        let Some((bp, bt)) = self.place(base)? else {
            return Ok(None);
        };
        let bt = self.l.types.plain(&bt);
        let elem = match &bt {
            Ty::Array(e, _) | Ty::Slice(e) => (**e).clone(),
            t => return Err(format!("a part of a `{t}` in a kernel")),
        };
        let cap = self
            .cap_of(base)
            .ok_or("a part of an array that is not the kernel's")?;
        let ty = self.l.types.slice(&elem, cap)?;
        let (ap, bpv) = (self.var(a.index()), self.var(b.index()));
        let aw = self.w.load(ap);
        let bw = self.w.load(bpv);
        let (av, bv) = (self.w.wide_i32(aw), self.w.wide_i32(bw));
        let len = self.w.bin(BinaryOperator::Subtract, bv, av);
        let (data, start) = match bt {
            Ty::Array(..) => (self.w.load(bp), av),
            _ => {
                let dp = self.w.member(bp, SLICE_DATA);
                let data = self.w.load(dp);
                let sp = self.w.member(bp, SLICE_START);
                let s0 = self.w.load(sp);
                (data, self.w.bin(BinaryOperator::Add, s0, av))
            }
        };
        Ok(Some(self.w.emit(Expression::Compose {
            ty,
            components: vec![data, start, len],
        })))
    }

    /// `op`'s value, if it has one.
    pub(super) fn operand(&mut self, op: &Operand) -> Result<Option<Handle<Expression>>, String> {
        match op {
            Operand::Copy(p) | Operand::Move(p) => self.place_value(p),
            Operand::Const(c) => Ok(match c {
                Const::Unit => None,
                Const::Int(i) => Some(self.const_wide(*i)?),
                Const::Bool(b) => Some(self.w.lit(Literal::Bool(*b))),
                Const::Char(c) => Some(self.w.lit(Literal::U32(*c as u32))),
                Const::Num(n, bits) => Some(self.w.lit(match n {
                    Num::F32 => Literal::F32(f32::from_bits(*bits as u32)),
                    Num::I8 | Num::I16 | Num::I32 => Literal::I32(*bits as u32 as i32),
                    Num::U8 | Num::U16 | Num::U32 => Literal::U32(*bits as u32),
                    n => return Err(format!("a `{n:?}` constant in a kernel")),
                })),
                Const::Str(_) => return Err("text in a kernel".to_string()),
                Const::Target(_) => return Err("an undecided `if const` in a kernel".to_string()),
            }),
        }
    }

    /// The value at `place`, if it has one.
    pub(super) fn place_value(
        &mut self,
        place: &Place,
    ) -> Result<Option<Handle<Expression>>, String> {
        Ok(self.place(place)?.map(|(ptr, _)| self.w.load(ptr)))
    }
}
