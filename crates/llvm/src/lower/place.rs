//! Places and operands: where a place is, reading and writing it, a packed struct's fields,
//! constants, the error channel, and drops.

use std::sync::Arc;

use moddil_layout::{ERROR_VALUE, Layout, Shape, scalar_of, statics, vtable, wide};
use moddil_mir::{Const, Local, Operand, Place, Projection};
use moddil_native::Threads;
use moddil_rt::RtFn;
use moddil_sema::{Callee, Num, Ty};

use super::body::{Lower, PlaceRef, Val};
use super::call::Run;
use crate::ffi::{self, Type, Value};

/// For an integer of an odd width (`num.types.3`): its width.
pub(super) fn odd_width(ty: &Ty) -> Option<u32> {
    match ty {
        Ty::Num(n) if n.is_odd() => Some(n.bits()),
        _ => None,
    }
}

/// Whether `ty` is a signed integer type.
pub(super) fn signed(ty: &Ty) -> bool {
    match ty {
        Ty::Int => true,
        Ty::Num(n) => n.is_signed() && !n.is_float(),
        _ => false,
    }
}

pub(super) fn is_float(ty: &Ty) -> bool {
    matches!(ty, Ty::Num(Num::F32 | Num::F64))
}

/// For `f16` or `bf16`: the runtime's code for it, 0 or 1.
pub(super) fn half_code(ty: &Ty) -> Option<u32> {
    match ty {
        Ty::Num(Num::F16) => Some(0),
        Ty::Num(Num::Bf16) => Some(1),
        _ => None,
    }
}

impl Lower<'_, '_> {
    /// The LLVM type of a scalar of type `ty`.
    pub(super) fn scalar_ty(&self, ty: &Ty) -> Result<Type, String> {
        let s = scalar_of(ty, self.c.layouts.word())?.ok_or("a scalar without bytes")?;
        Ok(self.c.scalar(ty, s))
    }

    /// Scalar `v` as a value of LLVM type `want`: an address as an integer, or an integer as
    /// an address, where the two differ.
    pub(super) fn as_type(&self, v: Value, want: Type) -> Value {
        let ir = &self.c.ir;
        let have = ir.type_of(v);
        if have == want {
            v
        } else if want == ir.ptr {
            ir.inttoptr(v, want)
        } else if have == ir.ptr {
            ir.ptrtoint(v, want)
        } else {
            v
        }
    }

    pub(super) fn as_ptr(&self, v: Value) -> Value {
        self.as_type(v, self.c.ir.ptr)
    }

    /// The pointer word at `off` from `at`.
    pub(super) fn load_word(&self, at: Value, off: u32) -> Value {
        let ir = &self.c.ir;
        ir.load(ir.ptr, ir.offset(at, u64::from(off)), 1)
    }

    /// The length word at `off` from `at`, an `i64`.
    pub(super) fn load_len(&self, at: Value, off: u32) -> Value {
        let ir = &self.c.ir;
        ir.load(ir.i64, ir.offset(at, u64::from(off)), 1)
    }

    /// Stores `v` (a word: a length or an address) at `off` from `at`.
    pub(super) fn store_word(&self, v: Value, at: Value, off: u32) {
        let ir = &self.c.ir;
        ir.store(v, ir.offset(at, u64::from(off)), 1);
    }

    /// Where word `slot` of a vtable is, in bytes.
    pub(super) fn vtable_at(&self, slot: usize) -> u32 {
        8 * slot as u32
    }

    /// The value of type `ty` at `at`, taken out: a scalar loaded, or a copy in a slot of
    /// its own (the memory it was in is about to change).
    pub(super) fn take_at(&mut self, at: Value, ty: &Ty) -> Result<Val, String> {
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
        let mut r = PlaceRef::at(
            self.locs[p.local.index()],
            self.body.locals[p.local.index()].ty.clone(),
        );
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
                    let (ptr, meta, vt) = match self.read(&r)? {
                        Val::Scalar(p) => (self.as_ptr(p), None, None),
                        // A wide borrow: the address, then the length or vtable (a borrow
                        // of a `[dyn Trait]` has both).
                        Val::Mem(a) => {
                            let p = self.load_word(a, 0);
                            let m = if matches!(&*inner, Ty::Dyn(..))
                                || self.c.layouts.unsized_adt(&inner)
                            {
                                self.load_word(a, 8 * wide::META)
                            } else {
                                self.load_len(a, 8 * wide::META)
                            };
                            let v = dyn_slice.then(|| self.load_word(a, 8 * wide::VTABLE));
                            (p, Some(m), v)
                        }
                        Val::Unit => return Err("a borrow of a value without bytes".to_string()),
                    };
                    r = PlaceRef {
                        bits: None,
                        addr: ptr,
                        ty: (*inner).clone(),
                        variant: None,
                        meta,
                        vtable: vt,
                    };
                }
                // A member of an error set: the value after its id.
                Projection::Downcast(v) if matches!(r.ty, Ty::Errors(_)) => {
                    let Ty::Errors(ms) = r.ty.clone() else {
                        unreachable!()
                    };
                    let base = self.addr_of(&r)?;
                    let at = self.c.ir.offset(base, u64::from(ERROR_VALUE));
                    r = PlaceRef::at(at, ms[*v as usize].clone());
                }
                Projection::Downcast(v) => r.variant = Some(*v),
                // The last field of a struct whose last field is a `dyn`: where the others
                // end, aligned to the vtable's alignment (`rc.dyn.1`).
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
                    let align = self.load_len(vt, self.vtable_at(vtable::ALIGN));
                    let ir = &self.c.ir;
                    let up = ir.add(align, ir.i64(i64::from(end) - 1));
                    let off = ir.and(up, ir.neg(align));
                    r = PlaceRef {
                        bits: None,
                        addr: ir.index(base, off),
                        ty,
                        variant: None,
                        meta: Some(vt),
                        vtable: None,
                    };
                }
                // Some of a packed struct's bits (`num.packed.1`).
                Projection::Field(i) if self.c.items.is_packed(&r.ty) => {
                    let at = self.c.items.packed_fields(&r.ty)[*i as usize].0;
                    let ty = self.c.items.field_types(&r.ty, 0)[*i as usize].clone();
                    let addr = r.addr;
                    let bits = match r.bits.take() {
                        Some((base, off)) => (base, off + at),
                        None => (Box::new(r), at),
                    };
                    r = PlaceRef {
                        bits: Some(bits),
                        addr,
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
                    r = PlaceRef::at(self.c.ir.offset(base, u64::from(off)), ty);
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
                    let size = self.load_len(vt, self.vtable_at(vtable::SIZE));
                    let ir = &self.c.ir;
                    r = PlaceRef {
                        bits: None,
                        addr: ir.index(base, ir.mul(index, size)),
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
                    let ir = &self.c.ir;
                    let off = ir.mul(index, ir.i64(i64::from(stride)));
                    r = PlaceRef::at(ir.index(base, off), elem);
                }
                Projection::Subslice(from, to) => {
                    let (elem, stride) = self.element(&r.ty)?;
                    let base = self.addr_of(&r)?;
                    let (Val::Scalar(a), Val::Scalar(b)) =
                        (self.read_local(*from)?, self.read_local(*to)?)
                    else {
                        return Err("a part without bounds".to_string());
                    };
                    let ir = &self.c.ir;
                    let len = ir.sub(b, a);
                    let off = ir.mul(a, ir.i64(i64::from(stride)));
                    r = PlaceRef {
                        bits: None,
                        addr: ir.index(base, off),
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
    pub(super) fn element(&mut self, ty: &Ty) -> Result<(Ty, u32), String> {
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

    /// The length of the array or slice at a place, an `i64`.
    pub(super) fn length(&mut self, r: &PlaceRef) -> Result<Value, String> {
        if let Some(m) = r.meta {
            return Ok(m);
        }
        let l = self.layout(&r.ty)?;
        let Shape::Array { len, .. } = l.shape else {
            return Err(format!("the length of a `{}`", r.ty));
        };
        Ok(self.c.ir.i64(i64::from(len)))
    }

    /// `v`, of type `from`, as a `to`: a borrow of an array where a borrow of a slice is
    /// wanted becomes one, with the array's length.
    pub(super) fn fit(&mut self, v: Val, from: &Ty, to: &Ty) -> Val {
        if let (Val::Scalar(p), Ty::Ref(_, a), Ty::Ref(_, b)) = (v, from, to)
            && let (Ty::Array(_, n), Ty::Slice(_)) = (&**a, &**b)
            && let Ty::Len(k) = **n
        {
            let n = self.c.ir.i64(k);
            return Val::Mem(self.wide(p, n));
        }
        v
    }

    /// A wide borrow, in a new slot: an address and its length (an `i64`) or vtable.
    pub(super) fn wide(&mut self, ptr: Value, meta: Value) -> Value {
        let a = self.scratch(16);
        self.store_word(self.as_ptr(ptr), a, 8 * wide::DATA);
        self.store_word(meta, a, 8 * wide::META);
        a
    }

    /// The address of a place in memory.
    pub(super) fn addr_of(&self, r: &PlaceRef) -> Result<Value, String> {
        if r.bits.is_some() {
            return Err("the address of a packed struct's field, which has none".to_string());
        }
        Ok(r.addr)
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
        let l = self.layout(&r.ty)?;
        Ok(match &l.shape {
            Shape::Empty => Val::Unit,
            _ if l.size == 0 => Val::Unit,
            Shape::Scalar(t) => {
                let t = self.c.scalar(&r.ty, *t);
                Val::Scalar(self.c.ir.load(t, r.addr, 1))
            }
            _ => Val::Mem(r.addr),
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
        match v {
            Val::Unit => {}
            Val::Scalar(x) => {
                self.c.ir.store(x, r.addr, 1);
            }
            Val::Mem(src) => {
                let l = self.layout(&r.ty)?;
                self.copy(r.addr, src, l.size);
            }
        }
        Ok(())
    }

    /// Copies `size` bytes from `src` to `dest`, which do not overlap or are the same.
    pub(super) fn copy(&mut self, dest: Value, src: Value, size: u32) {
        if size == 0 || dest == src {
            return;
        }
        // (`memmove`: a value assigned to the place it is in is a copy onto itself.)
        let ir = &self.c.ir;
        ir.memmove(dest, src, ir.i64(i64::from(size)));
    }

    /// Field `ty`'s value at bit `at` of packed struct `x` (`num.packed.1`): its bits, as
    /// its storage holds them (sign-extended for a signed integer).
    fn packed_get(&mut self, x: Value, at: u32, ty: &Ty) -> Result<Value, String> {
        let w = self
            .c
            .items
            .packed_width(ty)
            .ok_or("a packed field's width")?;
        let ft = self.packed_field_type(ty)?;
        let ir = &self.c.ir;
        let t = ir.type_of(x);
        let v = ir.lshr(x, ir.const_int(t, u64::from(at)));
        let v = ir.resize(v, ft, false);
        let k = ir.width(ft) - w;
        if k == 0 {
            return Ok(v);
        }
        let k = ir.const_int(ft, u64::from(k));
        let up = ir.shl(v, k);
        Ok(
            if matches!(ty, Ty::Int) || (matches!(ty, Ty::Num(_)) && signed(ty)) {
                ir.ashr(up, k)
            } else {
                ir.lshr(up, k)
            },
        )
    }

    /// Packed struct `x` with field `ty` at bit `at` made `f` (`num.packed.1`).
    pub(super) fn packed_set(
        &mut self,
        x: Value,
        at: u32,
        ty: &Ty,
        f: Value,
    ) -> Result<Value, String> {
        let w = self
            .c
            .items
            .packed_width(ty)
            .ok_or("a packed field's width")?;
        let ir = &self.c.ir;
        let (t, ft) = (ir.type_of(x), ir.type_of(f));
        // Its bits alone, zero above them.
        let k = ir.const_int(ft, u64::from(ir.width(ft) - w));
        let f = ir.lshr(ir.shl(f, k), k);
        let f = ir.resize(f, t, false);
        let f = ir.shl(f, ir.const_int(t, u64::from(at)));
        let ones = if w >= 128 {
            u128::MAX
        } else {
            (1u128 << w) - 1
        };
        let mask = ir.const_bits(t, !(ones << at));
        Ok(ir.or(ir.and(x, mask), f))
    }

    /// The LLVM type a packed struct's field of type `ty` is read as.
    fn packed_field_type(&self, ty: &Ty) -> Result<Type, String> {
        if self.c.items.is_packed(ty) {
            return self.scalar_ty(&self.c.items.packed_bits(ty));
        }
        self.scalar_ty(ty)
    }

    // ----- operands --------------------------------------------------------------------------

    /// The type of `o` as arithmetic and comparisons see it: a refined type as its base.
    pub(super) fn number_ty(&mut self, o: &Operand) -> Result<Ty, String> {
        let mut t = self.operand_ty(o)?;
        while matches!(t, Ty::Refined(..)) {
            t = self.c.items.base(&t);
        }
        Ok(t)
    }

    pub(super) fn operand_ty(&mut self, o: &Operand) -> Result<Ty, String> {
        Ok(match o {
            Operand::Copy(p) | Operand::Move(p) => self.place(p)?.ty,
            Operand::Const(Const::Int(_)) => Ty::Int,
            Operand::Const(Const::Num(n, _)) => Ty::Num(*n),
            Operand::Const(Const::Bool(_) | Const::Target(_)) => Ty::Bool,
            Operand::Const(Const::Unit) => Ty::Unit,
            Operand::Const(Const::Char(_)) => Ty::Char,
            Operand::Const(Const::Str(_)) => Ty::reference(false, Ty::Str),
        })
    }

    pub(super) fn operand(&mut self, o: &Operand) -> Result<Val, String> {
        Ok(match o {
            Operand::Copy(p) | Operand::Move(p) => {
                let r = self.place(p)?;
                self.read(&r)?
            }
            Operand::Const(c) => match *c {
                Const::Int(v) => Val::Scalar(self.c.ir.i64(v)),
                Const::Bool(v) => Val::Scalar(self.c.ir.i8(u8::from(v))),
                Const::Char(c) => Val::Scalar(self.c.ir.i32(u32::from(c))),
                Const::Unit => Val::Unit,
                Const::Num(n, bits) => {
                    let ty = Ty::Num(n);
                    let v = self.c.ir.const_bits(self.scalar_ty(&ty)?, bits);
                    Val::Scalar(self.canonical(&ty, v))
                }
                Const::Str(i) => {
                    let text = self.body.strs[i as usize].clone();
                    Val::Mem(self.text_const(&text))
                }
                // An `if const` on the target `mir_for` left (none does): decided here too.
                Const::Target(i) => {
                    let holds = self.body.targets[i as usize].eval(&self.c.spec.target);
                    Val::Scalar(self.c.ir.i8(u8::from(holds)))
                }
            },
        })
    }

    /// A `&str` of `text`, in a new slot.
    pub(super) fn text_const(&mut self, text: &str) -> Value {
        let p = self.c.text_data(text);
        let n = self.c.ir.i64(text.len() as i64);
        self.wide(p, n)
    }

    /// `v`, of type `ty`, as its storage holds it: for an integer of an odd width
    /// (`num.types.3`), its bits past the width are copies of its sign (zero if unsigned).
    pub(super) fn canonical(&self, ty: &Ty, v: Value) -> Value {
        let Some(w) = odd_width(ty) else {
            return v;
        };
        let ir = &self.c.ir;
        let t = ir.type_of(v);
        let k = ir.const_int(t, u64::from(ir.width(t) - w));
        let up = ir.shl(v, k);
        if signed(ty) {
            ir.ashr(up, k)
        } else {
            ir.lshr(up, k)
        }
    }

    pub(super) fn value(&mut self, o: &Operand) -> Result<Value, String> {
        match self.operand(o)? {
            Val::Scalar(v) => Ok(v),
            _ => Err("an operator on a value that is not a scalar".to_string()),
        }
    }

    /// The address and the length (an `i64`) of the text `o`, a `&str`.
    pub(super) fn text(&mut self, o: &Operand) -> Result<(Value, Value), String> {
        let ty = self.operand_ty(o)?;
        let w = match (self.operand(o)?, &ty) {
            (Val::Mem(w), _) => w,
            // `&&str`: the borrow it points to.
            (Val::Scalar(p), Ty::Ref(_, inner)) if matches!(**inner, Ty::Ref(..)) => self.as_ptr(p),
            _ => return Err(format!("text from a `{ty}`")),
        };
        Ok((self.load_word(w, 0), self.load_len(w, 8)))
    }

    /// The const item a call of `callee` reads, and its instance's type arguments.
    pub(super) fn const_of(&self, callee: &Callee) -> Result<(u32, Vec<Ty>), String> {
        self.c
            .mono
            .constant(callee, &[])
            .ok_or_else(|| "a trait's const for a type without it".to_string())
    }

    /// The address of `const` item `f`'s value for `targs`, computed the first time it is
    /// asked for: its slot's first byte is 0 before the value is computed, 1 while a task
    /// computes it and 2 once it is; the runtime gives the computing to one task.
    pub(super) fn static_ref(&mut self, f: u32, targs: &[Ty]) -> Result<Value, String> {
        // Computed when compiling, and written as data (`comptime.static.1`): a generic
        // one for each instance.
        if let Some(data) = self.frozen_ref(f, targs)? {
            return Ok(data);
        }
        let func = self.c.declare_fn(f, targs)?;
        let ret = func.ret.clone();
        let base = self.c.static_slot(f, targs, &ret)?;
        let ir = &self.c.ir;
        let value = ir.offset(base, u64::from(statics::VALUE));
        let state = ir.load(ir.i8, base, 1);
        if self.c.threads == Threads::Many {
            ir.atomic(state);
        }
        let done = ir.icmp(ffi::int::EQ, state, ir.i8(2));
        let (claim, compute, join) = (ir.block(self.f), ir.block(self.f), ir.block(self.f));
        ir.cond_br(done, join, claim);
        ir.at(claim);
        let mine = self.rt_call(RtFn::StaticBegin, &[base]).expect("whether");
        let mine = self.truth(mine);
        self.c.ir.cond_br(mine, compute, join);
        self.c.ir.at(compute);
        let at = PlaceRef::at(value, ret);
        let span = self.span;
        self.emit_call(Run::Direct(func), Vec::new(), Some(&at), span)?;
        self.rt_call(RtFn::StaticEnd, &[base]);
        self.c.ir.br(join);
        self.c.ir.at(join);
        Ok(value)
    }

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
    pub(super) fn write_error(&mut self, to: Value, v: Val, ty: &Ty) -> Result<(), String> {
        if let Ty::Errors(ms) = ty {
            // Only as much as the member it holds: the caller's buffer may be for fewer of
            // them than this set has.
            if let Val::Mem(a) = v {
                let n = self.error_size(a, ms)?;
                self.c.ir.memmove(to, a, n);
            }
            return Ok(());
        }
        let id = ty.adt().ok_or_else(|| format!("an error of type `{ty}`"))?;
        let ir = &self.c.ir;
        ir.store(ir.i64(i64::from(id)), to, 1);
        let at = ir.offset(to, u64::from(ERROR_VALUE));
        self.write(&PlaceRef::at(at, ty.clone()), v)
    }

    /// Error `v` of type `from` as `dest`'s type, through the tagged form.
    pub(super) fn convert_error(
        &mut self,
        v: Val,
        from: &Ty,
        dest: &PlaceRef,
    ) -> Result<(), String> {
        let room = self.error_room(from)?.max(self.error_room(&dest.ty)?);
        let buf = self.scratch(room);
        self.write_error(buf, v, from)?;
        let l = self.layout(&dest.ty)?;
        if let Ty::Errors(_) = dest.ty {
            self.copy(dest.addr, buf, l.size);
            return Ok(());
        }
        let at = self.c.ir.offset(buf, u64::from(ERROR_VALUE));
        let v = self.take_at(at, &dest.ty)?;
        self.write(dest, v)
    }

    /// How many bytes the error in the set (of members `ms`) at `at` takes, tagged.
    fn error_size(&mut self, at: Value, ms: &[Ty]) -> Result<Value, String> {
        let id = self.c.ir.load(self.c.ir.i64, at, 1);
        let mut n = self.c.ir.i64(i64::from(ERROR_VALUE));
        for m in ms {
            let Some(a) = m.adt() else { continue };
            let size = self.layout(m)?.size;
            let ir = &self.c.ir;
            let is = ir.icmp(ffi::int::EQ, id, ir.i64(i64::from(a)));
            n = ir.select(is, ir.i64(i64::from(ERROR_VALUE + size)), n);
        }
        Ok(n)
    }

    /// The tagged error at `from` into error place `p`: all of it for a set, its value for
    /// one type.
    pub(super) fn read_error(&mut self, from: Value, p: &Place) -> Result<(), String> {
        let r = self.place(p)?;
        let l = self.layout(&r.ty)?;
        if let Ty::Errors(_) = r.ty {
            self.copy(r.addr, from, l.size);
            return Ok(());
        }
        let at = self.c.ir.offset(from, u64::from(ERROR_VALUE));
        self.copy(r.addr, at, l.size);
        Ok(())
    }

    // ----- drops -----------------------------------------------------------------------------

    pub(super) fn needs_drop(&self, ty: &Ty) -> bool {
        self.c.mono.needs_drop(ty)
    }

    /// A `Drop` of `place`, which holds a value: a call of its type's drop glue, or of the
    /// glue in its vtable for a `dyn` value.
    pub(super) fn drop_place(&mut self, place: &Place) -> Result<(), String> {
        let r = self.place(place)?;
        if !self.needs_drop(&r.ty) {
            return Ok(());
        }
        if let Ty::Dyn(..) = r.ty {
            let vt = r.meta.ok_or("a `dyn` place without its vtable")?;
            let at = self.addr_of(&r)?;
            return self.drop_dyn(at, vt);
        }
        self.drop_value(r.addr, &r.ty)
    }

    /// Drops the value of type `ty` at `addr`: calls its drop glue.
    pub(super) fn drop_value(&mut self, addr: Value, ty: &Ty) -> Result<(), String> {
        if !self.needs_drop(ty) {
            return Ok(());
        }
        let f = self.c.glue(ty)?;
        let span = self.span;
        self.emit_call(Run::Direct(f), vec![addr], None, span)
    }

    /// Drops the `dyn` value at `addr` whose vtable is `vt`: calls the drop glue of the type
    /// it holds, the vtable's second word.
    pub(super) fn drop_dyn(&mut self, addr: Value, vt: Value) -> Result<(), String> {
        let glue = self.load_word(vt, self.vtable_at(vtable::DROP));
        let params = vec![Ty::reference(true, Ty::Unit)];
        let span = self.span;
        self.emit_call(
            Run::Indirect(glue, params, Ty::Unit, false),
            vec![addr],
            None,
            span,
        )
    }

    /// A C-ABI drop of `ty` for the runtime, or null if it needs no dropping.
    pub(super) fn drop_fn(&mut self, ty: &Ty) -> Result<Value, String> {
        if !self.needs_drop(ty) {
            return Ok(self.c.ir.null());
        }
        self.c.c_drop(ty)
    }
}
