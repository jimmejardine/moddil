//! Places: where one is ([`PlaceRef`]), reading and writing it, and a packed struct's fields.

use moddil_mir::CompileError;
use std::sync::Arc;

use moddil_layout::{ERROR_VALUE, Layout, Scalar, Shape, scalar_of, vtable, wide};
use moddil_mir::{Local, Place, Projection};
use moddil_sema::Ty;

use crate::{Emit, Ir, signed};

/// Where a place is.
pub enum Home<I: Ir> {
    /// In memory, at this address: for a value without bytes, one that is never read.
    At(I::V),
    /// A whole local, kept where the backend says.
    Kept(I::Kept),
    /// A field of a packed struct (`num.packed.1`): the struct's place, and the field's lowest
    /// bit in it. Read and written by shifting and masking the struct's integer.
    Bits(Box<PlaceRef<I>>, u32),
}

/// A place, found: where it is and its type.
pub struct PlaceRef<I: Ir> {
    /// Where it is.
    pub home: Home<I>,
    /// Its type.
    pub ty: Ty,
    /// After a `Downcast`: the variant its fields are of.
    pub variant: Option<u32>,
    /// For an unsized place (`str`, `[T]`, `dyn Trait`): its length (an `int`), or its vtable.
    pub meta: Option<I::V>,
    /// For a `[dyn Trait]` place: its elements' vtable.
    pub vtable: Option<I::V>,
}

impl<I: Ir> PlaceRef<I> {
    /// The place of a `ty` at `home`.
    fn new(home: Home<I>, ty: Ty) -> Self {
        PlaceRef {
            home,
            ty,
            variant: None,
            meta: None,
            vtable: None,
        }
    }

    /// The place of a `ty` at address `at`.
    pub fn at(at: I::V, ty: Ty) -> Self {
        PlaceRef::new(Home::At(at), ty)
    }

    /// The place of an unsized `ty` at address `at`, with its length or vtable.
    fn unsized_at(at: I::V, ty: Ty, meta: I::V) -> Self {
        PlaceRef {
            meta: Some(meta),
            ..PlaceRef::at(at, ty)
        }
    }
}

/// A value, as an operand gives it.
pub enum Val<I: Ir> {
    /// `()` or another value without bytes.
    Unit,
    /// A scalar: an integer (a `bool` is an `i8`), a float, or an address.
    Scalar(I::V),
    /// An aggregate, at this address.
    Mem(I::V),
}

impl<I: Ir> Clone for Val<I> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<I: Ir> Copy for Val<I> {}

/// Finding, reading and writing places.
pub trait Places<'a, 'db: 'a>: Emit<'a, 'db> {
    /// Where place `p` is, and its type.
    fn place(&mut self, p: &Place) -> Result<PlaceRef<Self>, CompileError> {
        let i = p.local.index();
        let ty = self.cx().body.locals[i].ty.clone();
        let mut r = PlaceRef::new(self.local(i, p.projection.is_empty())?, ty);
        for proj in &p.projection {
            r = self.project(r, proj)?;
        }
        Ok(r)
    }

    /// The part of place `r` that `proj` is.
    fn project(
        &mut self,
        mut r: PlaceRef<Self>,
        proj: &Projection,
    ) -> Result<PlaceRef<Self>, CompileError> {
        // A refined value's parts are its base's (`refine.base.1`).
        if matches!(r.ty, Ty::Refined(..)) {
            r.ty = self.items().plain(&r.ty);
        }
        Ok(match proj {
            Projection::Deref => self.pointed_to(&r)?,
            // A member of an error set: the value after its id.
            Projection::Downcast(v) if matches!(r.ty, Ty::Errors(_)) => {
                let base = self.addr_of(&r)?;
                let Ty::Errors(ms) = r.ty else { unreachable!() };
                PlaceRef::at(self.offset(base, ERROR_VALUE), ms[*v as usize].clone())
            }
            Projection::Downcast(v) => {
                r.variant = Some(*v);
                r
            }
            // The last field of a struct whose last field is a `dyn`: where the others end,
            // aligned to the vtable's alignment, and a `dyn` place with that vtable
            // (`rc.dyn.1`).
            Projection::Field(i)
                if matches!(&*self.layout(&r.ty)?, Layout { shape: Shape::Tail(fs), .. }
                    if *i as usize == fs.len() - 1) =>
            {
                let l = self.layout(&r.ty)?;
                let Shape::Tail(fs) = &l.shape else {
                    unreachable!()
                };
                let (end, ty) = fs[*i as usize].clone();
                let vt = (r.meta).ok_or("a struct with a `dyn` field, without its vtable")?;
                let base = self.addr_of(&r)?;
                let at = self.vtable_at(vtable::ALIGN);
                let align = self.load_len(vt, at);
                let up = self.add_int(align, i64::from(end) - 1);
                let mask = self.neg(align);
                let off = self.and(up, mask);
                PlaceRef::unsized_at(self.index(base, off), ty, vt)
            }
            // Some of a packed struct's bits (`num.packed.1`); a field of a field adds its
            // offset to that field's.
            Projection::Field(i) if self.items().is_packed(&r.ty) => {
                let at = self.items().packed_fields(&r.ty)[*i as usize].0;
                let ty = self.items().field_types(&r.ty, 0)[*i as usize].clone();
                let home = match r.home {
                    Home::Bits(base, off) => Home::Bits(base, off + at),
                    _ => Home::Bits(Box::new(r), at),
                };
                PlaceRef::new(home, ty)
            }
            Projection::Field(i) => {
                let l = self.layout(&r.ty)?;
                let (off, ty) = match (&l.shape, r.variant) {
                    (Shape::Tail(fs) | Shape::Fields(fs), _) => fs[*i as usize].clone(),
                    (Shape::Enum { variants, .. }, Some(v)) => {
                        variants[v as usize][*i as usize].clone()
                    }
                    (Shape::Enum { variants, .. }, None) if variants.len() == 1 => {
                        variants[0][*i as usize].clone()
                    }
                    _ => return Err(CompileError::unsupported(format!("a field of `{}`", r.ty))),
                };
                let base = self.addr_of(&r)?;
                PlaceRef::at(self.offset(base, off), ty)
            }
            Projection::Index(i) => {
                let base = self.addr_of(&r)?;
                // An element of a `[dyn Trait]`: its size is in the vtable.
                if let Some(vt) = r.vtable {
                    let Ty::Slice(elem) = &r.ty else {
                        return Err(CompileError::unsupported(format!(
                            "an element of `{}`",
                            r.ty
                        )));
                    };
                    let index = self.bound(*i)?;
                    let at = self.vtable_at(vtable::SIZE);
                    let size = self.load_len(vt, at);
                    let off = self.mul(index, size);
                    return Ok(PlaceRef::unsized_at(
                        self.index(base, off),
                        (**elem).clone(),
                        vt,
                    ));
                }
                let (elem, stride) = self.element(&r.ty)?;
                let index = self.bound(*i)?;
                let off = self.mul_int(index, i64::from(stride));
                PlaceRef::at(self.index(base, off), elem)
            }
            Projection::Subslice(from, to) => {
                let (elem, stride) = self.element(&r.ty)?;
                let base = self.addr_of(&r)?;
                let (a, b) = (self.bound(*from)?, self.bound(*to)?);
                let len = self.sub(b, a);
                let off = self.mul_int(a, i64::from(stride));
                PlaceRef::unsized_at(self.index(base, off), Ty::Slice(Arc::new(elem)), len)
            }
        })
    }

    /// What the borrow or pointer at place `r` points to.
    fn pointed_to(&mut self, r: &PlaceRef<Self>) -> Result<PlaceRef<Self>, CompileError> {
        // A refinement of a borrow is dereferenced as its base (`refine.view.1`).
        let mut ty = r.ty.clone();
        while matches!(ty, Ty::Refined(..)) {
            ty = self.items().base(&ty);
        }
        let (Ty::Ref(_, inner) | Ty::Ptr(_, inner)) = ty else {
            return Err(CompileError::unsupported(format!(
                "dereferencing a `{}`",
                r.ty
            )));
        };
        Ok(match self.read(r)? {
            Val::Scalar(p) => PlaceRef::at(self.as_ptr(p), (*inner).clone()),
            // A wide borrow: the address, then the length or vtable (a borrow of a
            // `[dyn Trait]` has both).
            Val::Mem(a) => {
                let p = self.load_word(a, 0);
                // A length is an `int`; a vtable, an address (a struct with a `dyn` last
                // field's too, `rc.dyn.1`).
                let at = self.wide_at(wide::META);
                let meta = if matches!(&*inner, Ty::Dyn(..)) || self.layouts().unsized_adt(&inner) {
                    self.load_word(a, at)
                } else {
                    self.load_len(a, at)
                };
                let mut to = PlaceRef::unsized_at(p, (*inner).clone(), meta);
                if matches!(&*inner, Ty::Slice(e) if matches!(**e, Ty::Dyn(..))) {
                    let at = self.wide_at(wide::VTABLE);
                    to.vtable = Some(self.load_word(a, at));
                }
                to
            }
            Val::Unit => return Err(CompileError::internal("a borrow of a value without bytes")),
        })
    }

    /// The index or bound local `i` holds.
    fn bound(&mut self, i: Local) -> Result<Self::V, CompileError> {
        match self.read_local(i)? {
            Val::Scalar(v) => Ok(v),
            _ => Err(CompileError::internal("an index without a value")),
        }
    }

    /// The element type of an array or slice type, and its stride.
    fn element(&mut self, ty: &Ty) -> Result<(Ty, u32), CompileError> {
        if let Ty::Slice(e) = ty {
            let l = self.layout(e)?;
            return Ok(((**e).clone(), l.size.div_ceil(l.align) * l.align));
        }
        let l = self.layout(ty)?;
        let Shape::Array { elem, stride, .. } = &l.shape else {
            return Err(CompileError::unsupported(format!("an element of `{ty}`")));
        };
        Ok((elem.clone(), *stride))
    }

    /// The length of the array or slice at a place, as an `int`.
    fn length(&mut self, r: &PlaceRef<Self>) -> Result<Self::V, CompileError> {
        if let Some(m) = r.meta {
            return Ok(m);
        }
        let l = self.layout(&r.ty)?;
        let Shape::Array { len, .. } = l.shape else {
            return Err(CompileError::unsupported(format!(
                "the length of a `{}`",
                r.ty
            )));
        };
        Ok(self.int(i64::from(len)))
    }

    /// `v`, of type `from`, as a `to`: a borrow of an array where a borrow of a slice is wanted
    /// becomes one, with the array's length (the interpreter treats the two alike).
    fn fit(&mut self, v: Val<Self>, from: &Ty, to: &Ty) -> Val<Self> {
        if let (Val::Scalar(p), Ty::Ref(_, a), Ty::Ref(_, b)) = (v, from, to)
            && let (Ty::Array(_, n), Ty::Slice(_)) = (&**a, &**b)
            && let Ty::Len(k) = **n
        {
            let n = self.int(k);
            return Val::Mem(self.wide(p, n));
        }
        v
    }

    /// A wide borrow, in a new slot: an address and its length (an `int`) or vtable.
    fn wide(&mut self, ptr: Self::V, meta: Self::V) -> Self::V {
        let w = self.wb();
        let a = self.scratch(2 * w);
        let ptr = self.as_ptr(ptr);
        self.store_word(ptr, a, w * wide::DATA);
        self.store_word(meta, a, w * wide::META);
        a
    }

    /// The address of a place.
    fn addr_of(&mut self, r: &PlaceRef<Self>) -> Result<Self::V, CompileError> {
        match r.home {
            Home::At(a) => Ok(a),
            Home::Kept(k) => self.kept_addr(k),
            Home::Bits(..) => Err(CompileError::unsupported(
                "the address of a packed struct's field, which has none",
            )),
        }
    }

    /// The value of local `l`.
    fn read_local(&mut self, l: Local) -> Result<Val<Self>, CompileError> {
        let r = self.place(&Place::local(l))?;
        self.read(&r)
    }

    /// The value at a place.
    fn read(&mut self, r: &PlaceRef<Self>) -> Result<Val<Self>, CompileError> {
        let at = match &r.home {
            Home::At(a) => *a,
            Home::Kept(k) => return self.read_kept(*k, &r.ty),
            Home::Bits(base, at) => {
                let Val::Scalar(x) = self.read(base)? else {
                    return Err(CompileError::unsupported(
                        "a packed struct that is not an integer",
                    ));
                };
                return Ok(Val::Scalar(self.packed_get(x, *at, &r.ty)?));
            }
        };
        let l = self.layout(&r.ty)?;
        Ok(match l.shape {
            Shape::Empty => Val::Unit,
            _ if l.size == 0 => Val::Unit,
            Shape::Scalar(s) => Val::Scalar(self.load_value(&r.ty, s, at)),
            _ => Val::Mem(at),
        })
    }

    /// The value of type `ty` at `at`, taken out: a scalar loaded, or a copy in a slot of its
    /// own (the memory it was in is about to change).
    fn take_at(&mut self, at: Self::V, ty: &Ty) -> Result<Val<Self>, CompileError> {
        let r = PlaceRef::at(at, ty.clone());
        Ok(match self.read(&r)? {
            Val::Mem(a) => {
                let l = self.layout(ty)?;
                let copy = self.slot(&l);
                self.copy(copy, a, l.size);
                Val::Mem(copy)
            }
            v => v,
        })
    }

    /// Stores `v` at the place.
    fn write(&mut self, r: &PlaceRef<Self>, v: Val<Self>) -> Result<(), CompileError> {
        let dest = match &r.home {
            Home::At(a) => *a,
            Home::Kept(k) => return self.write_kept(*k, v),
            Home::Bits(base, at) => {
                let (Val::Scalar(x), Val::Scalar(f)) = (self.read(base)?, v) else {
                    return Err(CompileError::unsupported(
                        "a packed struct's field that is not a scalar",
                    ));
                };
                let x = self.packed_set(x, *at, &r.ty, f)?;
                return self.write(base, Val::Scalar(x));
            }
        };
        match v {
            Val::Unit => {}
            Val::Scalar(x) => self.store_value(x, dest),
            Val::Mem(src) => {
                let l = self.layout(&r.ty)?;
                self.copy(dest, src, l.size);
            }
        }
        Ok(())
    }

    /// The address of value `v` of type `ty`: its memory, a slot it is stored in, or null for
    /// one without bytes.
    fn spilled(&mut self, v: Val<Self>, ty: &Ty) -> Result<Self::V, CompileError> {
        Ok(match v {
            Val::Mem(a) => a,
            Val::Scalar(x) => {
                let l = self.layout(ty)?;
                let a = self.slot(&l);
                self.store(x, a, 0);
                a
            }
            Val::Unit => self.null(),
        })
    }

    // ----- packed structs --------------------------------------------------------------------

    /// Field `ty`'s value at bit `at` of packed struct `x` (`num.packed.1`): its bits, as its
    /// storage holds them (sign-extended for a signed integer).
    fn packed_get(&mut self, x: Self::V, at: u32, ty: &Ty) -> Result<Self::V, CompileError> {
        let w = self.packed_width(ty)?;
        // What its storage is read as.
        let word = self.layouts().word();
        let s = if self.items().is_packed(ty) {
            scalar_of(&self.items().packed_bits(ty), word)?
        } else {
            scalar_of(ty, word)?
        }
        .ok_or("a packed field that is not a scalar")?;
        let v = self.lshr(x, at);
        let v = self.resize(v, s, false);
        Ok(self.narrowed(v, w, signed(ty)))
    }

    /// Packed struct `x` with field `ty` at bit `at` made `f` (`num.packed.1`).
    fn packed_set(
        &mut self,
        x: Self::V,
        at: u32,
        ty: &Ty,
        f: Self::V,
    ) -> Result<Self::V, CompileError> {
        let w = self.packed_width(ty)?;
        // Its bits alone, zero above them.
        let f = self.narrowed(f, w, false);
        let f = self.resize(f, Scalar::int(self.width(x) / 8), false);
        let f = self.shl(f, at);
        let ones = if w >= 128 {
            u128::MAX
        } else {
            (1u128 << w) - 1
        };
        let mask = self.like(x, !(ones << at));
        let kept = self.and(x, mask);
        Ok(self.or(kept, f))
    }

    /// How many bits a packed struct's field of type `ty` has.
    fn packed_width(&self, ty: &Ty) -> Result<u32, CompileError> {
        let w = self.items().packed_width(ty);
        w.ok_or_else(|| CompileError::unsupported("a packed field's width"))
    }

    /// The low `w` bits of `v`, the bits above copies of their sign if `signed`, zero if not.
    fn narrowed(&mut self, v: Self::V, w: u32, signed: bool) -> Self::V {
        let k = self.width(v) - w;
        if k == 0 {
            return v;
        }
        let up = self.shl(v, k);
        if signed {
            self.ashr(up, k)
        } else {
            self.lshr(up, k)
        }
    }
}

impl<'a, 'db: 'a, E: Emit<'a, 'db>> Places<'a, 'db> for E {}
