//! Assignments: an rvalue's value into a place, aggregates, and an enum's variant.

use moddil_layout::{Shape, Tag, vtable, wide};
use moddil_mir::{AggregateKind, Const, Operand, Place, Rvalue};
use moddil_sema::{ConstValue, Lang, Ty};

use super::body::{Lower, PlaceRef, Val};
use super::scalar_type;
use crate::ffi::{self, Value};

impl Lower<'_, '_> {
    /// Whether `l pred r`, a `bool` (an `i8`).
    pub(super) fn compare(&self, pred: i32, l: Value, r: Value) -> Value {
        self.boolean(self.c.ir.icmp(pred, l, r))
    }

    pub(super) fn assign(&mut self, place: &Place, r: &Rvalue) -> Result<(), String> {
        let dest = self.place(place)?;
        match r {
            Rvalue::Use(o) => {
                let v = self.operand(o)?;
                let from = self.operand_ty(o)?;
                // An error moved between an error set and a set or type of its members (the
                // MIR gives a `try` block's or a caller's view of the errors as it is).
                if from != dest.ty
                    && (matches!(from, Ty::Errors(_)) || matches!(dest.ty, Ty::Errors(_)))
                {
                    return self.convert_error(v, &from, &dest);
                }
                let v = self.fit(v, &from, &dest.ty);
                self.write(&dest, v)
            }
            Rvalue::Aggregate(kind, ops) => self.aggregate(&dest, kind, ops),
            Rvalue::Ref(_, p) => {
                let target = self.place(p)?;
                let a = self.addr_of(&target)?;
                if let Some(m) = target.meta {
                    let w = self.wide(a, m);
                    if let Some(vt) = target.vtable {
                        // A borrow of a `[dyn Trait]` has its elements' vtable too.
                        let w3 = self.scratch(24);
                        self.copy(w3, w, 16);
                        self.store_word(vt, w3, 8 * wide::VTABLE);
                        return self.write(&dest, Val::Mem(w3));
                    }
                    return self.write(&dest, Val::Mem(w));
                }
                let from = Ty::reference(false, target.ty.clone());
                let v = self.fit(Val::Scalar(a), &from, &dest.ty);
                self.write(&dest, v)
            }
            // Whether the error is of struct or enum `n`: its id, or its type.
            Rvalue::ErrorIs(p, n) => {
                let target = self.place(p)?;
                let v = match &target.ty {
                    Ty::Errors(_) => {
                        let a = self.addr_of(&target)?;
                        let id = self.c.ir.load(self.c.ir.i64, a, 1);
                        self.compare(ffi::int::EQ, id, self.c.ir.i64(i64::from(*n)))
                    }
                    t => self.c.ir.i8(u8::from(t.adt() == Some(*n))),
                };
                self.write(&dest, Val::Scalar(v))
            }
            Rvalue::FnPtr(f) => {
                let a = self.c.fn_pointer(*f)?;
                self.write(&dest, Val::Scalar(a))
            }
            Rvalue::StaticRef(callee) => {
                let (f, args) = self.const_of(callee)?;
                let a = self.static_ref(f, &args)?;
                self.write(&dest, Val::Scalar(a))
            }
            // A `const { }` block's value, computed when compiling (`comptime.block.2`): one
            // for each instance of a generic function.
            Rvalue::StaticBlock(item) => {
                let Ty::Ref(_, ty) = &dest.ty else {
                    return Err("a block's static data, not by a borrow".to_string());
                };
                let ty = (**ty).clone();
                let targs = self.targs.to_vec();
                let a = self.c.frozen_block(*item, &targs, &ty)?;
                self.write(&dest, Val::Scalar(a))
            }
            Rvalue::Discriminant(p) => {
                let target = self.place(p)?;
                let d = self.discriminant(&target)?;
                self.write(&dest, Val::Scalar(d))
            }
            Rvalue::Repeat(o, n) => {
                let l = self.layout(&dest.ty)?;
                let Shape::Array { elem, stride, len } = &l.shape else {
                    return Err(format!("`[x; {n}]` as a `{}`", dest.ty));
                };
                let (elem, stride, len) = (elem.clone(), *stride, *len);
                let v = self.operand(o)?;
                let base = self.addr_of(&dest)?;
                // A short array element by element; a long one in a loop.
                if len <= 16 {
                    for k in 0..len {
                        let addr = self.c.ir.offset(base, u64::from(k * stride));
                        self.write(&PlaceRef::at(addr, elem.clone()), v)?;
                    }
                    return Ok(());
                }
                let (head, body, done) = (self.new_block(), self.new_block(), self.new_block());
                let ir = &self.c.ir;
                let from = ir.current();
                ir.br(head);
                ir.at(head);
                let i = ir.phi(ir.i64, &[(ir.i64(0), from)]);
                let more = ir.icmp(ffi::int::SLT, i, ir.i64(i64::from(len)));
                ir.cond_br(more, body, done);
                ir.at(body);
                let off = ir.mul(i, ir.i64(i64::from(stride)));
                let addr = ir.index(base, off);
                self.write(&PlaceRef::at(addr, elem.clone()), v)?;
                let ir = &self.c.ir;
                let next = ir.add(i, ir.i64(1));
                ir.add_incoming(i, next, ir.current());
                ir.br(head);
                ir.at(done);
                Ok(())
            }
            Rvalue::Len(p) => {
                let target = self.place(p)?;
                let v = self.length(&target)?;
                self.write(&dest, Val::Scalar(v))
            }
            Rvalue::Holds(_) => Err("a `Holds` drop elaboration left".to_string()),
            Rvalue::InBounds(i, p) => {
                let target = self.place(p)?;
                let len = self.length(&target)?;
                let i = self.value(i)?;
                // One unsigned comparison: a negative index is a large one.
                let ok = self.compare(ffi::int::ULT, i, len);
                self.write(&dest, Val::Scalar(ok))
            }
            Rvalue::SpanOk(a, b, p) => {
                let target = self.place(p)?;
                let len = self.length(&target)?;
                let (a, b) = (self.value(a)?, self.value(b)?);
                // `0 <= a <= b <= len`, unsigned: a negative bound is a large one.
                let ir = &self.c.ir;
                let x = ir.icmp(ffi::int::ULE, a, b);
                let y = ir.icmp(ffi::int::ULE, b, len);
                let ok = self.boolean(ir.and(x, y));
                self.write(&dest, Val::Scalar(ok))
            }
            // A const parameter's value (`generic.const.1`, `generic.const.5`).
            Rvalue::ConstArg(n) => match n {
                Ty::Len(k) => {
                    let v = Val::Scalar(self.c.ir.i64(*k));
                    self.write(&dest, v)
                }
                Ty::Value(v) => self.const_value(&dest, v),
                _ => Err(format!("the const argument `{n}`")),
            },
            // `Rc<T>` or `Weak<T>` as one of a `dyn Trait`: its pointer, with `T`'s vtable
            // (`rc.dyn.1`).
            Rvalue::Unsize(o, from)
                if matches!(from,
                    Ty::Adt(b, ..) if [Lang::Rc, Lang::Weak].iter().any(|&n| Some(*b) == self.c.items.lang(n))) =>
            {
                let (inner, tr) = self.unsized_to(from, &dest.ty)?;
                let p = match self.operand(o)? {
                    Val::Scalar(p) => self.as_ptr(p),
                    Val::Mem(a) => self.load_word(a, 0),
                    Val::Unit => return Err("an `Rc` without its pointer".to_string()),
                };
                let vt = self.c.vtable(&inner, &tr)?;
                let a = self.addr_of(&dest)?;
                self.store_word(p, a, 0);
                self.store_word(vt, a, 8);
                Ok(())
            }
            Rvalue::Unsize(o, from)
                if matches!(from,
                    Ty::Adt(b, ..) if Some(*b) == self.c.items.lang(Lang::Box)) =>
            {
                // `Box<T>` as `Box<dyn Trait>`: its `Buf` takes the vtable of `T`.
                let (inner, tr) = self.unsized_to(from, &dest.ty)?;
                let Val::Mem(src) = self.operand(o)? else {
                    return Err("a box without its value".to_string());
                };
                let a = self.addr_of(&dest)?;
                self.copy(a, src, 24);
                let vt = self.c.vtable(&inner, &tr)?;
                self.store_word(vt, a, 24);
                Ok(())
            }
            Rvalue::Unsize(o, from) => {
                let v = self.operand(o)?;
                let thin = match (v, &from) {
                    // Already a `dyn` borrow (of a subtrait): the value, with the supertrait's
                    // vtable (`type.dyn.coerce.1`).
                    (Val::Mem(w), Ty::Dyn(sub, _)) => {
                        let Ty::Ref(_, to) = &dest.ty else {
                            return Err(format!("a `{from}` as a `{}`", dest.ty));
                        };
                        let Ty::Dyn(sup, _) = &**to else {
                            return Err(format!("a `{from}` as a `{}`", dest.ty));
                        };
                        if sub == sup {
                            return self.write(&dest, v);
                        }
                        // The supertrait's own vtable, from the word after the methods that
                        // holds it, with the same value.
                        let methods = self.c.dyn_methods(from, sub).len();
                        let supers = self.c.dyn_supertraits(from, sub);
                        let Some(k) = supers.iter().position(|t| t == sup) else {
                            return Err(format!("a `dyn {}` as a `dyn {}`", sub.name, sup.name));
                        };
                        let data = self.load_word(w, 8 * wide::DATA);
                        let old = self.load_word(w, 8 * wide::META);
                        let vt =
                            self.load_word(old, self.vtable_at(vtable::supertrait(methods, k)));
                        let wide = self.wide(data, vt);
                        return self.write(&dest, Val::Mem(wide));
                    }
                    (Val::Scalar(p), _) => p,
                    _ => return Err(format!("a `{from}` as a `{}`", dest.ty)),
                };
                let meta = match (&from, &dest.ty) {
                    (Ty::Array(_, n), _) => {
                        let Ty::Len(k) = **n else {
                            return Err(format!("an array of length `{n}`"));
                        };
                        self.c.ir.i64(k)
                    }
                    (_, Ty::Ref(_, to)) if matches!(**to, Ty::Dyn(..)) => {
                        let Ty::Dyn(tr, _) = &**to else {
                            unreachable!()
                        };
                        self.c.vtable(from, tr)?
                    }
                    _ => return Err(format!("a `{from}` as a `{}`", dest.ty)),
                };
                let w = self.wide(thin, meta);
                self.write(&dest, Val::Mem(w))
            }
            r => {
                let v = self.scalar_rvalue(r)?;
                self.write(&dest, Val::Scalar(v))
            }
        }
    }

    /// For `from` (an `Rc<T>`, `Weak<T>` or `Box<T>`) as `to`, the same of a `dyn Trait`:
    /// `T` and the trait.
    fn unsized_to(&self, from: &Ty, to: &Ty) -> Result<(Ty, moddil_sema::TraitRef), String> {
        let (Ty::Adt(_, _, args), Ty::Adt(_, _, to_args)) = (from, to) else {
            return Err(format!("a `{from}` as a `{to}`"));
        };
        let inner = args.first().cloned().ok_or("a box without its type")?;
        let Some(Ty::Dyn(tr, _)) = to_args.first() else {
            return Err(format!("a `{from}` as a `{to}`"));
        };
        Ok((inner, tr.clone()))
    }

    /// A tuple, array, struct or variant built at `dest` from its fields.
    pub(super) fn aggregate(
        &mut self,
        dest: &PlaceRef,
        kind: &AggregateKind,
        ops: &[Operand],
    ) -> Result<(), String> {
        // A packed struct: its fields' bits, one integer (`num.packed.1`).
        if self.c.items.is_packed(&dest.ty) {
            let Shape::Scalar(t) = self.layout(&dest.ty)?.shape else {
                return Err("a packed struct that is not an integer".to_string());
            };
            let types = self.c.items.field_types(&dest.ty, 0);
            let at = self.c.items.packed_fields(&dest.ty);
            let mut x = self.c.ir.zero(scalar_type(&self.c.ir, t));
            for ((o, ty), (off, _)) in ops.iter().zip(&types).zip(at) {
                let Val::Scalar(f) = self.operand(o)? else {
                    return Err("a packed struct's field that is not a scalar".to_string());
                };
                x = self.packed_set(x, off, ty, f)?;
            }
            return self.write(dest, Val::Scalar(x));
        }
        let l = self.layout(&dest.ty)?;
        if l.size == 0 {
            for o in ops {
                self.operand(o)?;
            }
            return Ok(());
        }
        let base = self.addr_of(dest)?;
        let (fields, variant): (Vec<(u32, Ty)>, Option<u32>) = match (&l.shape, kind) {
            // A tuple, a struct, or a closure's captures.
            (Shape::Fields(fs), _) => (fs.clone(), None),
            (Shape::Array { elem, stride, len }, AggregateKind::Array) => (
                (0..*len).map(|k| (k * stride, elem.clone())).collect(),
                None,
            ),
            (Shape::Enum { variants, .. }, AggregateKind::Adt { variant, .. }) => {
                (variants[*variant as usize].clone(), Some(*variant))
            }
            _ => return Err(format!("building a `{}`", dest.ty)),
        };
        for ((off, ty), o) in fields.iter().zip(ops) {
            let from = self.operand_ty(o)?;
            let v = self.operand(o)?;
            let addr = self.c.ir.offset(base, u64::from(*off));
            let at = PlaceRef::at(addr, ty.clone());
            // An error given as a field of another view of the errors (`Err(e)`).
            if from != *ty && (matches!(from, Ty::Errors(_)) || matches!(ty, Ty::Errors(_))) {
                self.convert_error(v, &from, &at)?;
                continue;
            }
            let v = match v {
                Val::Scalar(x) => {
                    let want = self.scalar_ty(ty).unwrap_or(self.c.ir.type_of(x));
                    Val::Scalar(self.as_type(x, want))
                }
                v => v,
            };
            self.write(&at, v)?;
        }
        if let (Some(v), Shape::Enum { tag, .. }) = (variant, &l.shape) {
            self.set_variant(base, tag, v);
        }
        Ok(())
    }

    /// Writes const argument `v` to `dest` (`generic.const.5`): a struct's or a variant's
    /// field by field.
    fn const_value(&mut self, dest: &PlaceRef, v: &ConstValue) -> Result<(), String> {
        let x = match v {
            ConstValue::Int(n) => Val::Scalar(self.c.ir.i64(*n)),
            ConstValue::Bool(b) => Val::Scalar(self.c.ir.i8(u8::from(*b))),
            ConstValue::Char(c) => Val::Scalar(self.c.ir.i32(u32::from(*c))),
            ConstValue::Str(text) => Val::Mem(self.text_const(text)),
            // A packed struct's fields are bits of one integer: built as other values of it
            // are.
            ConstValue::Adt(a) if a.fields.is_empty() || self.c.items.is_packed(&dest.ty) => {
                let ops = a
                    .fields
                    .iter()
                    .map(|(_, f)| match f {
                        ConstValue::Int(n) => Ok(Operand::Const(Const::Int(*n))),
                        ConstValue::Bool(b) => Ok(Operand::Const(Const::Bool(*b))),
                        ConstValue::Char(c) => Ok(Operand::Const(Const::Char(*c))),
                        _ => Err(format!("the const argument `{v}`")),
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let path = match &a.variant_name {
                    Some(name) => format!("{}::{name}", a.name),
                    None => a.name.to_string(),
                };
                let kind = AggregateKind::Adt {
                    adt: a.adt,
                    variant: a.variant,
                    path,
                };
                return self.aggregate(dest, &kind, &ops);
            }
            ConstValue::Adt(a) => {
                let l = self.layout(&dest.ty)?;
                if l.size == 0 {
                    return Ok(());
                }
                let base = self.addr_of(dest)?;
                let fields = match &l.shape {
                    Shape::Fields(fs) => fs.clone(),
                    Shape::Enum { variants, .. } => variants[a.variant as usize].clone(),
                    _ => return Err(format!("building a `{}`", dest.ty)),
                };
                for ((off, ty), (_, f)) in fields.iter().zip(&a.fields) {
                    let addr = self.c.ir.offset(base, u64::from(*off));
                    self.const_value(&PlaceRef::at(addr, ty.clone()), f)?;
                }
                if let Shape::Enum { tag, .. } = &l.shape {
                    self.set_variant(base, tag, a.variant);
                }
                return Ok(());
            }
        };
        self.write(dest, x)
    }

    /// Marks the enum at `base` as holding variant `v`.
    pub(super) fn set_variant(&mut self, base: Value, tag: &Tag, v: u32) {
        let ir = &self.c.ir;
        match tag {
            Tag::None => {}
            Tag::Direct { offset, ty } => {
                let t = ir.const_bits(scalar_type(ir, *ty), u128::from(v));
                ir.store(t, ir.offset(base, u64::from(*offset)), 1);
            }
            Tag::Niche { dataful, niche } => {
                if v != *dataful {
                    let rank = if v < *dataful { v } else { v - 1 };
                    let t =
                        ir.const_bits(scalar_type(ir, niche.ty), niche.first + u128::from(rank));
                    ir.store(t, ir.offset(base, u64::from(niche.offset)), 1);
                }
            }
        }
    }

    /// Which variant the enum at the place holds, as an `int`.
    pub(super) fn discriminant(&mut self, r: &PlaceRef) -> Result<Value, String> {
        let l = self.layout(&r.ty)?;
        let Shape::Enum { tag, variants } = &l.shape else {
            return Ok(self.c.ir.i64(0));
        };
        let n = variants.len() as i64;
        Ok(match tag {
            Tag::None => self.c.ir.i64(0),
            Tag::Direct { offset, ty } => {
                let base = self.addr_of(r)?;
                let ir = &self.c.ir;
                let t = ir.load(scalar_type(ir, *ty), ir.offset(base, u64::from(*offset)), 1);
                ir.resize(t, ir.i64, false)
            }
            Tag::Niche { dataful, niche } => {
                let base = self.addr_of(r)?;
                let ir = &self.c.ir;
                let t = scalar_type(ir, niche.ty);
                let raw = ir.load(t, ir.offset(base, u64::from(niche.offset)), 1);
                let rel = ir.sub(raw, ir.const_bits(t, niche.first));
                // One of the variants without a payload, or else the one with it. (Compared
                // at the niche's own width: what is past its 64 low bits counts.)
                let other = ir.icmp(ffi::int::ULT, rel, ir.const_bits(t, (n - 1) as u128));
                let rel = ir.resize(rel, ir.i64, false);
                let past = ir.icmp(ffi::int::UGE, rel, ir.i64(i64::from(*dataful)));
                let v = ir.add(rel, ir.zext(past, ir.i64));
                ir.select(other, v, ir.i64(i64::from(*dataful)))
            }
        })
    }
}
