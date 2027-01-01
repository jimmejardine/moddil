//! Places and operands: a place is a pointer into its local's variable, by each field and
//! element it goes through; a borrow is the value it borrows, so a `Deref` goes nowhere. An
//! element of the CPU's memory is read into a variable of its own, which the place goes on
//! into: a kernel only reads that memory.

use moddil_cast::Low;
use moddil_mir::CompileError;
use moddil_mir::{Const, Local, Operand, Place, Projection};
use moddil_sema::{Num, Ty};
use naga::{BinaryOperator, Expression, Handle, Literal, ScalarKind, Statement as S};

use super::{Cap, FnLowering};
use crate::types::{SLICE_DATA, SLICE_LEN, SLICE_START};

impl FnLowering<'_, '_, '_> {
    /// The type of the part of `place` before its projection `upto`, as the MIR types it
    /// ([`moddil_mir::Body::prefix_ty`]), its associated types worked out.
    pub(super) fn prefix_ty(&self, place: &Place, upto: usize) -> Ty {
        self.concrete(&self.body.prefix_ty(self.l.items, place, upto))
    }

    /// The type of `place`.
    pub(super) fn place_ty(&self, place: &Place) -> Ty {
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
                Const::Char(_) => Ty::Char,
                Const::Str(_) => Ty::Str,
                _ => Ty::Unit,
            },
        }
    }

    /// A pointer to `place`, and the place's type; `None` for a place with no value.
    pub(super) fn place(
        &mut self,
        place: &Place,
    ) -> Result<Option<(Handle<Expression>, Ty)>, CompileError> {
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
                // A member of an error set: its value in the set's.
                Projection::Downcast(v)
                    if matches!(self.l.types.plain(&self.prefix_ty(place, k)), Ty::Errors(_)) =>
                {
                    let set = self.prefix_ty(place, k);
                    let Some(index) = self.l.types.error_member(&set, *v as usize)? else {
                        return Ok(None);
                    };
                    p = self.w.member(p, index);
                }
                Projection::Downcast(v) => variant = Some(*v),
                Projection::Field(f) => {
                    let t = self.prefix_ty(place, k);
                    // A field with no value: the place has none.
                    let Some(index) = self.l.types.member(&t, variant.take(), *f)? else {
                        return Ok(None);
                    };
                    p = self.w.member(p, index);
                }
                Projection::Index(l) => {
                    let of = Place {
                        local: place.local,
                        projection: place.projection[..k].to_vec(),
                    };
                    p = self.element(p, &of, *l)?;
                }
                Projection::Subslice(..) => {
                    return Err(CompileError::unsupported(
                        "a part of an array, other than borrowed, in a kernel",
                    ));
                }
            }
        }
        Ok(Some((p, self.place_ty(place))))
    }

    /// A pointer to the element at index `index` (a local) of the array or slice at place `of`,
    /// which `p` points to: of the array, or of the slice's array, past where the slice
    /// starts, or a variable the element is read into from the CPU's memory.
    fn element(
        &mut self,
        p: Handle<Expression>,
        of: &Place,
        index: Local,
    ) -> Result<Handle<Expression>, CompileError> {
        let ip = self.var(index.index());
        let wide = self.w.load(ip);
        let index = self.w.wide_i32(wide);
        match self.l.types.plain(&self.place_ty(of)) {
            Ty::Array(..) => Ok(self.w.emit(Expression::Access { base: p, index })),
            Ty::Slice(elem) if self.cap_of(of) == Some(Cap::Memory) => {
                let bp = self.w.member(p, SLICE_DATA);
                let buffer = self.w.load(bp);
                let sp = self.w.member(p, SLICE_START);
                let start = self.w.load(sp);
                let at = self.w.bin(BinaryOperator::Add, start, index);
                let function = self.l.memory_reader(&elem)?;
                let read = self.w.add(Expression::CallResult(function));
                self.w.push(S::Call {
                    function,
                    arguments: vec![buffer, at],
                    result: Some(read),
                });
                let ty = (self.l.types.ty(&elem)?).ok_or("an element with no value")?;
                let temp = self.w.local(format!("m{}", self.temps), ty);
                self.temps += 1;
                let tp = self.w.add(Expression::LocalVariable(temp));
                self.w.store(tp, read);
                Ok(tp)
            }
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
            other => Err(CompileError::unsupported(format!(
                "indexing a `{other}` in a kernel"
            ))),
        }
    }

    /// The length of the array or slice at `place`, as an `i32`.
    pub(super) fn len_of(&mut self, place: &Place) -> Result<Handle<Expression>, CompileError> {
        let (p, t) = self.place(place)?.ok_or("the length of `()`")?;
        match self.l.types.plain(&t) {
            Ty::Array(_, n) => match *n {
                Ty::Len(n) => Ok(self.w.lit(Literal::I32(n.low::<i32>()))),
                _ => Err(CompileError::unsupported(format!(
                    "an array of `{t}` in a kernel"
                ))),
            },
            Ty::Slice(_) => {
                let lp = self.w.member(p, SLICE_LEN);
                Ok(self.w.load(lp))
            }
            t => Err(CompileError::unsupported(format!(
                "the length of a `{t}` in a kernel"
            ))),
        }
    }

    /// `&base[a..b]`: a slice of the array or slice at `base`.
    pub(super) fn subslice(
        &mut self,
        base: &Place,
        a: Local,
        b: Local,
    ) -> Result<Option<Handle<Expression>>, CompileError> {
        let Some((bp, bt)) = self.place(base)? else {
            return Ok(None);
        };
        let bt = self.l.types.plain(&bt);
        let elem = match &bt {
            Ty::Array(e, _) | Ty::Slice(e) => (**e).clone(),
            t => {
                return Err(CompileError::unsupported(format!(
                    "a part of a `{t}` in a kernel"
                )));
            }
        };
        let cap = self
            .cap_of(base)
            .ok_or("a part of an array that is not the kernel's")?;
        let ty = match cap {
            Cap::Array(cap) => self.l.types.slice(&elem, cap)?,
            Cap::Memory => self.l.types.memory(),
        };
        let (ap, bpv) = (self.var(a.index()), self.var(b.index()));
        let aw = self.w.load(ap);
        let bw = self.w.load(bpv);
        let (av, bv) = (self.w.wide_i32(aw), self.w.wide_i32(bw));
        let len = self.w.bin(BinaryOperator::Subtract, bv, av);
        let (data, start) = match bt {
            Ty::Array(..) => (self.w.load(bp), av),
            // Of a slice: its array, or the number of its buffer.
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
    pub(super) fn operand(
        &mut self,
        op: &Operand,
    ) -> Result<Option<Handle<Expression>>, CompileError> {
        match op {
            Operand::Copy(p) | Operand::Move(p) => self.place_value(p),
            Operand::Const(c) => Ok(match c {
                Const::Unit => None,
                Const::Int(i) => Some(self.const_wide(*i)?),
                Const::Bool(b) => Some(self.w.lit(Literal::Bool(*b))),
                Const::Char(c) => Some(self.w.lit(Literal::U32(*c as u32))),
                // The greatest `f32` is written from its bits: its shortest decimal, which
                // is how WGSL would be written of it, is past it, and no `f32` to a browser.
                Const::Num(Num::F32, bits)
                    if (*bits).low::<u32>() & 0x7FFF_FFFF == f32::MAX.to_bits() =>
                {
                    let bits = self.w.lit(Literal::U32((*bits).low::<u32>()));
                    Some(self.w.bits_as(bits, ScalarKind::Float))
                }
                // A NaN and the infinities are written as no WGSL literal, nor as an
                // expression a browser works out as it compiles: their bits, from a variable.
                Const::Num(Num::F32, bits) if !f32::from_bits((*bits).low::<u32>()).is_finite() => {
                    let u32t = self.l.types.scalar(naga::Scalar::U32);
                    let held = self.w.local(format!("f{}", self.temps), u32t);
                    self.temps += 1;
                    let at = self.w.add(Expression::LocalVariable(held));
                    let bits = self.w.lit(Literal::U32((*bits).low::<u32>()));
                    self.w.store(at, bits);
                    let bits = self.w.load(at);
                    Some(self.w.bits_as(bits, ScalarKind::Float))
                }
                Const::Num(n, bits) => Some(self.w.lit(match n {
                    Num::F32 => Literal::F32(f32::from_bits((*bits).low::<u32>())),
                    // Its bits are those of its width: a narrower one's sign is its highest.
                    Num::I8 | Num::I16 | Num::I32 => {
                        let above = 32 - n.bits();
                        Literal::I32(((*bits).low::<u32>() << above).cast_signed() >> above)
                    }
                    Num::U8 | Num::U16 | Num::U32 => Literal::U32((*bits).low::<u32>()),
                    n => {
                        return Err(CompileError::unsupported(format!(
                            "a `{n:?}` constant in a kernel"
                        )));
                    }
                })),
                // A literal: its bytes are the kernel's own (`gpu.text.1`).
                Const::Str(k) => {
                    let text = (self.body.strs.get(*k as usize)).ok_or("a literal's text")?;
                    Some(self.l.text_literal(&mut self.w, text)?)
                }
                Const::Target(_) => {
                    return Err(CompileError::unsupported(
                        "an undecided `if const` in a kernel",
                    ));
                }
            }),
        }
    }

    /// The value at `place`, if it has one.
    pub(super) fn place_value(
        &mut self,
        place: &Place,
    ) -> Result<Option<Handle<Expression>>, CompileError> {
        Ok(self.place(place)?.map(|(ptr, _)| self.w.load(ptr)))
    }
}
