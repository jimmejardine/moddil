//! Places: where one is ([`PlaceRef`]), reading and writing it, and a packed struct's fields.

use std::sync::Arc;

use cranelift_codegen::ir::{self, InstBuilder, types};
use moddil_mir::{Local, Place, Projection};
use moddil_sema::Ty;

use super::{Loc, Lower, PlaceRef, Val};
use crate::backend::Target;
use crate::lower::ERROR_VALUE;
use crate::lower::abi::{clif_type, copy_bytes, scalar_flags, signed};
use crate::lower::clif;
use moddil_layout::{Layout, Shape, vtable, wide};

impl<M: Target> Lower<'_, '_, '_, M> {
    /// The value of type `ty` at `at`, taken out: a scalar loaded, or a copy in a slot of its
    /// own (the memory it was in is about to change).
    pub(super) fn take_at(&mut self, at: ir::Value, ty: &Ty) -> Result<Val, String> {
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

    // ----- places ----------------------------------------------------------------------------

    /// Where place `p` is, and its type.
    pub(super) fn place(&mut self, p: &Place) -> Result<PlaceRef, String> {
        let mut r = PlaceRef {
            bits: None,
            vecs: None,
            var: None,
            addr: None,
            ty: self.body.locals[p.local.index()].ty.clone(),
            variant: None,
            meta: None,
            vtable: None,
        };
        match &self.locs[p.local.index()] {
            Loc::Var(v) => r.var = Some(*v),
            Loc::Mem(a) => r.addr = Some(*a),
            Loc::Vecs { .. } if p.projection.is_empty() => r.vecs = Some(p.local.index()),
            Loc::Vecs { .. } => return Err("a part of a `Simd` kept in registers".to_string()),
            // A value of no bytes is at a dangling address, as aligned as its type: nothing
            // is ever read or written there.
            Loc::Nothing => {
                let align = self.frame[p.local.index()].align.max(1);
                let ptr = self.ptr();
                r.addr = Some(self.b.ins().iconst(ptr, align as i64));
            }
        }
        for proj in &p.projection {
            match proj {
                Projection::Deref => {
                    // A refinement of a borrow is dereferenced as its base (`refine.view.1`).
                    let mut ty = r.ty.clone();
                    while matches!(ty, Ty::Refined(..)) {
                        ty = self.c.items.base(&ty);
                    }
                    let (Ty::Ref(_, inner) | Ty::Ptr(_, inner)) = ty else {
                        return Err(format!("dereferencing a `{}`", r.ty));
                    };
                    let dyn_slice = matches!(&*inner, Ty::Slice(e) if matches!(**e, Ty::Dyn(..)));
                    let (ptr, meta, vtable) = match self.read(&r)? {
                        Val::Scalar(p) => (p, None, None),
                        // A wide borrow: the address, then the length or vtable (a borrow of
                        // a `[dyn Trait]` has both).
                        Val::Mem(a) => {
                            let p = self.load_word(a, 0);
                            // A length is an `int`; a vtable, an address (a struct with a `dyn`
                            // last field's too, `rc.dyn.1`).
                            let m = if matches!(&*inner, Ty::Dyn(..))
                                || self.c.layouts.unsized_adt(&inner)
                            {
                                self.load_word(a, self.wide_at(wide::META))
                            } else {
                                self.load_len(a, self.wide_at(wide::META))
                            };
                            let v =
                                dyn_slice.then(|| self.load_word(a, self.wide_at(wide::VTABLE)));
                            (p, Some(m), v)
                        }
                        Val::Unit => return Err("a borrow of a value without bytes".to_string()),
                    };
                    r = PlaceRef {
                        bits: None,
                        vecs: None,
                        meta,
                        vtable,
                        var: None,
                        addr: Some(ptr),
                        ty: (*inner).clone(),
                        variant: None,
                    };
                }
                // A member of an error set: the value after its id.
                Projection::Downcast(v) if matches!(r.ty, Ty::Errors(_)) => {
                    let Ty::Errors(ms) = r.ty.clone() else {
                        unreachable!()
                    };
                    let base = self.addr_of(&r)?;
                    r = PlaceRef::at(self.offset(base, ERROR_VALUE), ms[*v as usize].clone());
                }
                Projection::Downcast(v) => r.variant = Some(*v),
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
                    let vt = r
                        .meta
                        .ok_or("a struct with a `dyn` field, without its vtable")?;
                    let base = self.addr_of(&r)?;
                    let align = self.load_word(vt, self.vtable_at(vtable::ALIGN));
                    let up = self.b.ins().iadd_imm_s(align, i64::from(end) - 1);
                    let mask = self.b.ins().ineg(align);
                    let off = self.b.ins().band(up, mask);
                    let addr = self.b.ins().iadd(base, off);
                    r = PlaceRef {
                        bits: None,
                        vecs: None,
                        var: None,
                        addr: Some(addr),
                        ty,
                        variant: None,
                        meta: Some(vt),
                        vtable: None,
                    };
                }
                // Some of a packed struct's bits (`num.packed.1`); a field of a field adds its
                // offset to that field's.
                Projection::Field(i) if self.c.items.is_packed(&r.ty) => {
                    let at = self.c.items.packed_fields(&r.ty)[*i as usize].0;
                    let ty = self.c.items.field_types(&r.ty, 0)[*i as usize].clone();
                    let bits = match r.bits.take() {
                        Some((base, off)) => (base, off + at),
                        None => (Box::new(r), at),
                    };
                    r = PlaceRef {
                        bits: Some(bits),
                        vecs: None,
                        var: None,
                        addr: None,
                        ty,
                        variant: None,
                        meta: None,
                        vtable: None,
                    };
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
                        _ => return Err(format!("a field of `{}`", r.ty)),
                    };
                    let base = self.addr_of(&r)?;
                    r = PlaceRef {
                        bits: None,
                        vecs: None,
                        var: None,
                        addr: Some(self.offset(base, off)),
                        ty,
                        variant: None,
                        meta: None,
                        vtable: None,
                    };
                }
                Projection::Index(i) if r.vtable.is_some() => {
                    // An element of a `[dyn Trait]`: its size is in the vtable.
                    let vt = r.vtable.expect("a vtable");
                    let Ty::Slice(elem) = r.ty.clone() else {
                        return Err(format!("an element of `{}`", r.ty));
                    };
                    let base = self.addr_of(&r)?;
                    let Val::Scalar(index) = self.read_local(*i)? else {
                        return Err("an index without a value".to_string());
                    };
                    let size = self.load_word(vt, self.vtable_at(vtable::SIZE));
                    let index = self.word_of(index);
                    let off = self.b.ins().imul(index, size);
                    let addr = self.b.ins().iadd(base, off);
                    r = PlaceRef {
                        bits: None,
                        vecs: None,
                        var: None,
                        addr: Some(addr),
                        ty: (*elem).clone(),
                        variant: None,
                        meta: Some(vt),
                        vtable: None,
                    };
                }
                Projection::Index(i) => {
                    let (elem, stride) = self.element(&r.ty)?;
                    let base = self.addr_of(&r)?;
                    let Val::Scalar(index) = self.read_local(*i)? else {
                        return Err("an index without a value".to_string());
                    };
                    let index = self.word_of(index);
                    let scaled = self.b.ins().imul_imm_s(index, i64::from(stride));
                    let addr = self.b.ins().iadd(base, scaled);
                    r = PlaceRef::at(addr, elem);
                }
                Projection::Subslice(from, to) => {
                    let (elem, stride) = self.element(&r.ty)?;
                    let base = self.addr_of(&r)?;
                    let (Val::Scalar(a), Val::Scalar(b)) =
                        (self.read_local(*from)?, self.read_local(*to)?)
                    else {
                        return Err("a part without bounds".to_string());
                    };
                    let len = self.b.ins().isub(b, a);
                    let a = self.word_of(a);
                    let scaled = self.b.ins().imul_imm_s(a, i64::from(stride));
                    let addr = self.b.ins().iadd(base, scaled);
                    r = PlaceRef {
                        bits: None,
                        vecs: None,
                        var: None,
                        addr: Some(addr),
                        ty: Ty::Slice(Arc::new(elem)),
                        variant: None,
                        meta: Some(len),
                        vtable: None,
                    };
                }
            }
        }
        Ok(r)
    }

    /// The element type of an array or slice type, and its stride.
    fn element(&mut self, ty: &Ty) -> Result<(Ty, u32), String> {
        if let Ty::Slice(e) = ty {
            let l = self.layout(e)?;
            return Ok(((**e).clone(), l.size.div_ceil(l.align) * l.align));
        }
        let l = self.layout(ty)?;
        let Shape::Array { elem, stride, .. } = &l.shape else {
            return Err(format!("an element of `{ty}`"));
        };
        Ok((elem.clone(), *stride))
    }

    /// The length of the array or slice at a place, as an `int`.
    pub(super) fn length(&mut self, r: &PlaceRef) -> Result<ir::Value, String> {
        if let Some(m) = r.meta {
            return Ok(m);
        }
        let l = self.layout(&r.ty)?;
        let Shape::Array { len, .. } = l.shape else {
            return Err(format!("the length of a `{}`", r.ty));
        };
        Ok(self.b.ins().iconst(types::I64, i64::from(len)))
    }

    /// `v`, of type `from`, as a `to`: a borrow of an array where a borrow of a slice is wanted
    /// becomes one, with the array's length (the interpreter treats the two alike).
    pub(super) fn fit(&mut self, v: Val, from: &Ty, to: &Ty) -> Val {
        if let (Val::Scalar(p), Ty::Ref(_, a), Ty::Ref(_, b)) = (v, from, to)
            && let (Ty::Array(_, n), Ty::Slice(_)) = (&**a, &**b)
            && let Ty::Len(k) = **n
        {
            let n = self.b.ins().iconst(types::I64, k);
            return Val::Mem(self.wide(p, n));
        }
        v
    }

    /// A wide borrow, in a new slot: an address and its length (an `int`) or vtable.
    pub(super) fn wide(&mut self, ptr: ir::Value, meta: ir::Value) -> ir::Value {
        let w = self.wb();
        let l = Layout {
            size: 2 * w,
            align: w,
            shape: Shape::Wide,
            niche: None,
        };
        let a = self.slot(&l);
        let flags = ir::MemFlagsData::trusted();
        self.b.ins().store(flags, ptr, a, (w * wide::DATA) as i32);
        let meta = self.word_of(meta);
        self.b.ins().store(flags, meta, a, (w * wide::META) as i32);
        a
    }

    pub(super) fn offset(&mut self, base: ir::Value, off: u32) -> ir::Value {
        if off == 0 {
            base
        } else {
            self.b.ins().iadd_imm_s(base, i64::from(off))
        }
    }

    /// The address of a place in memory, or, for a value without bytes, one that is never read.
    pub(super) fn addr_or_dangling(&mut self, r: &PlaceRef) -> Result<ir::Value, String> {
        match (r.addr, r.var) {
            (Some(a), _) => Ok(a),
            (None, None) => {
                let ptr = self.ptr();
                Ok(self.b.ins().iconst(ptr, 8))
            }
            (None, Some(_)) => Err("dropping a value kept in a register".to_string()),
        }
    }

    /// The address of a place that is in memory.
    pub(super) fn addr_of(&self, r: &PlaceRef) -> Result<ir::Value, String> {
        if r.bits.is_some() {
            return Err("the address of a packed struct's field, which has none".to_string());
        }
        // A `Simd` in vector variables is written through its slot, and read back from it
        // once the write is done (`set_init`).
        if let Some(i) = r.vecs
            && let Loc::Vecs { slot, .. } = &self.locs[i]
        {
            self.through_slot.borrow_mut().insert(i);
            return Ok(*slot);
        }
        r.addr
            .ok_or_else(|| "the address of a value kept in a register".to_string())
    }

    pub(super) fn read_local(&mut self, l: Local) -> Result<Val, String> {
        let r = self.place(&Place::local(l))?;
        self.read(&r)
    }

    /// The value at a place.
    pub(super) fn read(&mut self, r: &PlaceRef) -> Result<Val, String> {
        if let Some((base, at)) = &r.bits {
            let Val::Scalar(x) = self.read(base)? else {
                return Err("a packed struct that is not an integer".to_string());
            };
            return Ok(Val::Scalar(self.packed_get(x, *at, &r.ty)?));
        }
        // A `Simd` in vector variables, copied to memory of its own.
        if let Some(i) = r.vecs {
            let Loc::Vecs { vars, mask, .. } = &self.locs[i] else {
                unreachable!("a local in vector variables")
            };
            let (vars, mask) = (vars.clone(), *mask);
            let l = self.layout(&r.ty)?;
            let at = self.slot(&l);
            for (j, v) in vars.into_iter().enumerate() {
                let x = self.b.use_var(v);
                if mask {
                    let per = self.b.func.dfg.value_type(x).lane_count();
                    self.store_mask(x, at, (j as u32 * per) as i32);
                    continue;
                }
                self.b.ins().store(
                    ir::MemFlagsData::new().with_notrap(),
                    x,
                    at,
                    (j * 16) as i32,
                );
            }
            return Ok(Val::Mem(at));
        }
        if let Some(v) = r.var {
            return Ok(Val::Scalar(self.b.use_var(v)));
        }
        let l = self.layout(&r.ty)?;
        Ok(match (&l.shape, r.addr) {
            (Shape::Empty, _) | (_, None) => Val::Unit,
            _ if l.size == 0 => Val::Unit,
            (Shape::Scalar(t), Some(a)) => {
                let t = clif(*t);
                Val::Scalar(self.b.ins().load(t, scalar_flags(t), a, 0))
            }
            (_, Some(a)) => Val::Mem(a),
        })
    }

    /// Stores `v` at the place.
    pub(super) fn write(&mut self, r: &PlaceRef, v: Val) -> Result<(), String> {
        if let Some((base, at)) = &r.bits {
            let (Val::Scalar(x), Val::Scalar(f)) = (self.read(base)?, v) else {
                return Err("a packed struct's field that is not a scalar".to_string());
            };
            let x = self.packed_set(x, *at, &r.ty, f)?;
            return self.write(base, Val::Scalar(x));
        }
        if let Some(i) = r.vecs {
            let Val::Mem(src) = v else {
                return Err("a `Simd` that is not in memory".to_string());
            };
            self.vecs_from(i, src);
            return Ok(());
        }
        if let (Some(var), Val::Scalar(x)) = (r.var, v) {
            self.b.def_var(var, x);
            return Ok(());
        }
        let Some(dest) = r.addr else {
            return Ok(());
        };
        match v {
            Val::Unit => {}
            Val::Scalar(x) => {
                let flags = scalar_flags(self.b.func.dfg.value_type(x));
                self.b.ins().store(flags, x, dest, 0);
            }
            Val::Mem(src) => {
                let l = self.layout(&r.ty)?;
                self.copy(dest, src, l.size);
            }
        }
        Ok(())
    }

    /// Local `i`'s vector variables loaded from the `Simd` (or `Mask`) at `src`.
    pub(super) fn vecs_from(&mut self, i: usize, src: ir::Value) {
        let Loc::Vecs { vars, mask, .. } = &self.locs[i] else {
            unreachable!("a local in vector variables")
        };
        let (vars, mask) = (vars.clone(), *mask);
        for (j, v) in vars.into_iter().enumerate() {
            let cur = self.b.use_var(v);
            let t = self.b.func.dfg.value_type(cur);
            if mask {
                let x = self.vector_mask(t, src, (j as u32 * t.lane_count()) as i32);
                self.b.def_var(v, x);
                continue;
            }
            let x = self.b.ins().load(
                t,
                ir::MemFlagsData::new().with_notrap(),
                src,
                (j * 16) as i32,
            );
            self.b.def_var(v, x);
        }
    }

    /// Copies `size` bytes from `src` to `dest`, which do not overlap.
    pub(super) fn copy(&mut self, dest: ir::Value, src: ir::Value, size: u32) {
        copy_bytes(&mut self.b, dest, src, size);
    }

    /// Field `ty`'s value at bit `at` of packed struct `x` (`num.packed.1`): its bits, as its
    /// storage holds them (sign-extended for a signed integer).
    fn packed_get(&mut self, x: ir::Value, at: u32, ty: &Ty) -> Result<ir::Value, String> {
        let w = self
            .c
            .items
            .packed_width(ty)
            .ok_or("a packed field's width")?;
        let ft = self.packed_field_type(ty)?;
        let t = self.b.func.dfg.value_type(x);
        let v = self.b.ins().ushr_imm_u(x, i64::from(at));
        let v = if t.bits() > ft.bits() {
            self.b.ins().ireduce(ft, v)
        } else {
            v
        };
        let k = i64::from(ft.bits() - w);
        if k == 0 {
            return Ok(v);
        }
        let up = self.b.ins().ishl_imm_u(v, k);
        Ok(
            if matches!(ty, Ty::Int) || (matches!(ty, Ty::Num(_)) && signed(ty)) {
                self.b.ins().sshr_imm_u(up, k)
            } else {
                self.b.ins().ushr_imm_u(up, k)
            },
        )
    }

    /// Packed struct `x` with field `ty` at bit `at` made `f` (`num.packed.1`).
    pub(super) fn packed_set(
        &mut self,
        x: ir::Value,
        at: u32,
        ty: &Ty,
        f: ir::Value,
    ) -> Result<ir::Value, String> {
        let w = self
            .c
            .items
            .packed_width(ty)
            .ok_or("a packed field's width")?;
        let t = self.b.func.dfg.value_type(x);
        let ft = self.b.func.dfg.value_type(f);
        // Its bits alone, zero above them.
        let k = i64::from(ft.bits() - w);
        let up = self.b.ins().ishl_imm_u(f, k);
        let f = self.b.ins().ushr_imm_u(up, k);
        let f = if t.bits() > ft.bits() {
            self.b.ins().uextend(t, f)
        } else {
            f
        };
        let f = self.b.ins().ishl_imm_u(f, i64::from(at));
        let ones = if w >= 128 {
            u128::MAX
        } else {
            (1u128 << w) - 1
        };
        let mask = self.bits_const(t, !(ones << at));
        let kept = self.b.ins().band(x, mask);
        Ok(self.b.ins().bor(kept, f))
    }

    /// The Cranelift type a packed struct's field of type `ty` is read as.
    fn packed_field_type(&self, ty: &Ty) -> Result<ir::Type, String> {
        if self.c.items.is_packed(ty) {
            return clif_type(&self.c.items.packed_bits(ty), self.ptr())
                .map(|t| t.expect("an integer"));
        }
        clif_type(ty, self.ptr()).map(|t| t.expect("a scalar"))
    }
}
