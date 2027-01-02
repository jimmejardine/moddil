//! Assignments: an rvalue's value into a place, aggregates, and an enum's variant.

use moddil_cast::Fit;
use moddil_layout::{Scalar, Shape, Tag, vtable, wide};
use moddil_mir::CompileError;
use moddil_mir::{AggregateKind, Const, Operand, Place, Rvalue};
use moddil_sema::{ConstValue, LangType, TraitRef, Ty};

use crate::{Cmp, Emit, Errors, Numbers, Operands, PlaceRef, Places, Val};

/// Whether an error moved from a `from` to a `to` changes how it is held: between an error set
/// and another view of the errors (the MIR gives a `try` block's or a caller's as it is).
fn another_view(from: &Ty, to: &Ty) -> bool {
    from != to && (matches!(from, Ty::Errors(_)) || matches!(to, Ty::Errors(_)))
}

/// For `from` (an `Rc<T>`, `Weak<T>` or `Box<T>`) as `to`, the same of a `dyn Trait`: `T` and
/// the trait.
fn unsized_to(from: &Ty, to: &Ty) -> Result<(Ty, TraitRef), CompileError> {
    let (Ty::Adt(_, _, args), Ty::Adt(_, _, to_args)) = (from, to) else {
        return Err(CompileError::unsupported(format!("a `{from}` as a `{to}`")));
    };
    let inner = args.first().ok_or("a box without its type")?;
    let Some(Ty::Dyn(tr, _)) = to_args.first() else {
        return Err(CompileError::unsupported(format!("a `{from}` as a `{to}`")));
    };
    Ok((inner.clone(), tr.clone()))
}

/// Assigning values.
pub trait Assigns<'a, 'db: 'a>: Emit<'a, 'db> {
    /// Assigns `r` to `place`.
    fn assign(&mut self, place: &Place, r: &Rvalue) -> Result<(), CompileError> {
        let dest = self.place(place)?;
        self.assign_to(&dest, r)?;
        self.written(place);
        Ok(())
    }

    /// Stores `r`'s value at `dest`.
    fn assign_to(&mut self, dest: &PlaceRef<Self>, r: &Rvalue) -> Result<(), CompileError> {
        let v = match r {
            Rvalue::Use(o) => {
                if let Operand::Copy(p) | Operand::Move(p) = o
                    && self.copy_kept(dest, p)
                {
                    return Ok(());
                }
                let v = self.operand(o)?;
                let from = self.operand_ty(o)?;
                if another_view(&from, &dest.ty) {
                    return self.convert_error(v, &from, dest);
                }
                self.fit(v, &from, &dest.ty)
            }
            Rvalue::Aggregate(kind, ops) => return self.aggregate(dest, kind, ops),
            Rvalue::Ref(_, p) => {
                let target = self.place(p)?;
                self.borrow(&target, &dest.ty)?
            }
            // Whether the error is of type `n`: its id, or its type.
            Rvalue::ErrorIs(p, n) => {
                let target = self.place(p)?;
                Val::Scalar(if let Ty::Errors(_) = target.ty {
                    let a = self.addr_of(&target)?;
                    let id = self.load(Scalar::I64, a, 0);
                    let is = self.cmp_int(
                        Cmp::Eq,
                        id,
                        i64::from(moddil_layout::error_id(self.items(), n)),
                    );
                    self.boolean(is)
                } else {
                    self.byte(u8::from(target.ty == *n))
                })
            }
            Rvalue::FnPtr(f) => Val::Scalar(self.fn_pointer(*f)?),
            Rvalue::StaticRef(callee) => {
                let (f, args) = self.const_of(callee)?;
                Val::Scalar(self.static_ref(f, &args)?)
            }
            // A `const { }` block's value, computed when compiling (`comptime.block.2`): one
            // for each instance of a generic function.
            Rvalue::StaticBlock(item) => {
                let Ty::Ref(_, ty) = &dest.ty else {
                    return Err(CompileError::unsupported(
                        "a block's static data, not by a borrow",
                    ));
                };
                let targs = self.cx().targs;
                Val::Scalar(self.frozen_block(*item, targs, ty)?)
            }
            Rvalue::Discriminant(p) => {
                let target = self.place(p)?;
                Val::Scalar(self.discriminant(&target)?)
            }
            Rvalue::Repeat(o, n) => return self.fill(dest, o, n),
            Rvalue::Len(p) => {
                let target = self.place(p)?;
                Val::Scalar(self.length(&target)?)
            }
            Rvalue::Holds(_) => {
                return Err(CompileError::internal("a `Holds` drop elaboration left"));
            }
            Rvalue::InBounds(i, p) => {
                let target = self.place(p)?;
                let len = self.length(&target)?;
                let i = self.value(i)?;
                // One unsigned comparison: a negative index is a large one.
                let ok = self.cmp(Cmp::Ult, i, len);
                Val::Scalar(self.boolean(ok))
            }
            Rvalue::SpanOk(a, b, p) => {
                let target = self.place(p)?;
                let len = self.length(&target)?;
                let (a, b) = (self.value(a)?, self.value(b)?);
                let ok = self.span_ok(a, b, len);
                Val::Scalar(self.boolean(ok))
            }
            // A const parameter's value (`generic.const.1`, `generic.const.5`).
            Rvalue::ConstArg(Ty::Len(k)) => Val::Scalar(self.int(*k)),
            Rvalue::ConstArg(Ty::Value(v)) => return self.const_value(dest, v),
            Rvalue::ConstArg(n) => {
                return Err(CompileError::unsupported(format!(
                    "the const argument `{n}`"
                )));
            }
            Rvalue::Unsize(o, from) => return self.unsize(dest, o, from),
            r => Val::Scalar(self.scalar_rvalue(r)?),
        };
        self.write(dest, v)
    }

    /// Whether `0 <= a <= b <= len`, unsigned: a negative bound is a large one.
    fn span_ok(&mut self, a: Self::V, b: Self::V, len: Self::V) -> Self::Cond {
        let x = self.cmp(Cmp::Ule, a, b);
        let y = self.cmp(Cmp::Ule, b, len);
        self.both(x, y)
    }

    /// A borrow of the place `target`, as one of type `to`.
    fn borrow(&mut self, target: &PlaceRef<Self>, to: &Ty) -> Result<Val<Self>, CompileError> {
        let a = self.addr_of(target)?;
        let Some(meta) = target.meta else {
            let from = Ty::reference(false, target.ty.clone());
            return Ok(self.fit(Val::Scalar(a), &from, to));
        };
        let Some(vt) = target.vtable else {
            return Ok(Val::Mem(self.wide(a, meta)));
        };
        // A borrow of a `[dyn Trait]` has its elements' vtable too.
        let w = self.wb();
        let at = self.scratch(3 * w);
        self.store_word(a, at, w * wide::DATA);
        self.store_word(meta, at, w * wide::META);
        self.store_word(vt, at, w * wide::VTABLE);
        Ok(Val::Mem(at))
    }

    /// `[o; n]` at `dest`.
    fn fill(&mut self, dest: &PlaceRef<Self>, o: &Operand, n: &Ty) -> Result<(), CompileError> {
        let l = self.layout(&dest.ty)?;
        let Shape::Array { elem, stride, len } = &l.shape else {
            return Err(CompileError::unsupported(format!(
                "`[x; {n}]` as a `{}`",
                dest.ty
            )));
        };
        let v = self.operand(o)?;
        let base = self.addr_of(dest)?;
        // A short array element by element; a long one in a loop, so its code stays small
        // (`[0; 65536]`).
        if *len <= 16 {
            for k in 0..*len {
                let at = self.offset(base, k * stride);
                self.write(&PlaceRef::at(at, elem.clone()), v)?;
            }
            return Ok(());
        }
        let count = self.int(i64::from(*len));
        self.each(count, |me, i| {
            let off = me.mul_int(i, i64::from(*stride));
            let at = me.index(base, off);
            me.write(&PlaceRef::at(at, elem.clone()), v)
        })
    }

    /// The borrow, `Box`, `Rc` or `Weak` `o`, of a `from`, as the one `dest` holds: of a slice,
    /// or of a `dyn Trait`.
    fn unsize(
        &mut self,
        dest: &PlaceRef<Self>,
        o: &Operand,
        from: &Ty,
    ) -> Result<(), CompileError> {
        let wrong = || CompileError::unsupported(format!("a `{from}` as a `{}`", dest.ty));
        let v = self.operand(o)?;
        let w = self.wb();
        if let Ty::Adt(b, ..) = from {
            let items = self.items();
            let is = |l: LangType| items.lang(l) == Some(*b);
            // `Rc<T>` or `Weak<T>` as one of a `dyn Trait`: its pointer, with `T`'s vtable
            // (`rc.dyn.1`).
            if is(LangType::Rc) || is(LangType::Weak) {
                let (inner, tr) = unsized_to(from, &dest.ty)?;
                let p = match v {
                    Val::Scalar(p) => self.as_ptr(p),
                    Val::Mem(a) => self.load_word(a, 0),
                    Val::Unit => return Err(CompileError::internal("an `Rc` without its pointer")),
                };
                let vt = self.vtable(&inner, &tr)?;
                let a = self.addr_of(dest)?;
                self.store_word(p, a, 0);
                self.store_word(vt, a, w);
                return Ok(());
            }
            // `Box<T>` as `Box<dyn Trait>`: its `Buf` takes the vtable of `T`.
            if is(LangType::Box) {
                let (inner, tr) = unsized_to(from, &dest.ty)?;
                let Val::Mem(src) = v else {
                    return Err(CompileError::internal("a box without its value"));
                };
                let a = self.addr_of(dest)?;
                self.copy(a, src, 3 * w);
                let vt = self.vtable(&inner, &tr)?;
                self.store_word(vt, a, 3 * w);
                return Ok(());
            }
        }
        let to = match &dest.ty {
            Ty::Ref(_, to) => &**to,
            _ => return Err(wrong()),
        };
        let (thin, meta) = match (v, from, to) {
            // Already a `dyn` borrow (of a subtrait): the value, with the supertrait's vtable
            // (`type.dyn.coerce.1`).
            (Val::Mem(at), Ty::Dyn(sub, _), Ty::Dyn(sup, _)) => {
                // The same trait: the borrow as it is, its vtable already the one wanted (a
                // `&dyn Remote` installed as the `Remote` handler).
                if sub == sup {
                    return self.write(dest, v);
                }
                // The supertrait's own vtable, from the word after the methods that holds it,
                // with the same value. (Even the first supertrait's: its methods are a prefix
                // of the subtrait's, but its own supertraits' words are not where they are in
                // the subtrait's vtable.)
                let methods = vtable::methods(self.items(), from, sub).len();
                let supers = vtable::supertraits(self.items(), from, sub);
                let Some(k) = supers.iter().position(|t| t == sup) else {
                    return Err(CompileError::unsupported(format!(
                        "a `dyn {}` as a `dyn {}`",
                        sub.name, sup.name
                    )));
                };
                let data = self.load_word(at, w * wide::DATA);
                let old = self.load_word(at, w * wide::META);
                let vt = self.load_word(old, w * vtable::supertrait(methods, k).fit::<u32>());
                (data, vt)
            }
            (Val::Scalar(p), Ty::Array(_, n), _) => {
                let Ty::Len(k) = **n else {
                    return Err(CompileError::limit(format!("an array of length `{n}`")));
                };
                (p, self.int(k))
            }
            (Val::Scalar(p), _, Ty::Dyn(tr, _)) => (p, self.vtable(from, tr)?),
            _ => return Err(wrong()),
        };
        let at = self.wide(thin, meta);
        self.write(dest, Val::Mem(at))
    }

    /// A tuple, array, struct or variant built at `dest` from its fields.
    fn aggregate(
        &mut self,
        dest: &PlaceRef<Self>,
        kind: &AggregateKind,
        ops: &[Operand],
    ) -> Result<(), CompileError> {
        let l = self.layout(&dest.ty)?;
        // A packed struct: its fields' bits, one integer (`num.packed.1`).
        if self.items().is_packed(&dest.ty) {
            let Shape::Scalar(s) = l.shape else {
                return Err(CompileError::unsupported(
                    "a packed struct that is not an integer",
                ));
            };
            let types = self.items().field_types(&dest.ty, 0);
            let at = self.items().packed_fields(&dest.ty);
            let mut x = self.bits(s, 0);
            for ((o, ty), (off, _)) in ops.iter().zip(&types).zip(at) {
                let Val::Scalar(f) = self.operand(o)? else {
                    return Err(CompileError::unsupported(
                        "a packed struct's field that is not a scalar",
                    ));
                };
                x = self.packed_set(x, off, ty, f)?;
            }
            return self.write(dest, Val::Scalar(x));
        }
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
            _ => {
                return Err(CompileError::unsupported(format!(
                    "building a `{}`",
                    dest.ty
                )));
            }
        };
        for ((off, ty), o) in fields.into_iter().zip(ops) {
            let from = self.operand_ty(o)?;
            let v = self.operand(o)?;
            let at = PlaceRef::at(self.offset(base, off), ty);
            // An error given as a field of another view of the errors (`Err(e)`).
            if another_view(&from, &at.ty) {
                self.convert_error(v, &from, &at)?;
            } else {
                self.write(&at, v)?;
            }
        }
        if let (Some(v), Shape::Enum { tag, .. }) = (variant, &l.shape) {
            self.set_variant(base, tag, v);
        }
        Ok(())
    }

    /// Writes const argument `v` to `dest` (`generic.const.5`): a struct's or a variant's
    /// field by field.
    fn const_value(&mut self, dest: &PlaceRef<Self>, v: &ConstValue) -> Result<(), CompileError> {
        let x = match v {
            ConstValue::Int(n) => Val::Scalar(self.int(*n)),
            ConstValue::Bool(b) => Val::Scalar(self.byte(u8::from(*b))),
            ConstValue::Char(c) => Val::Scalar(self.int32(u32::from(*c))),
            ConstValue::Str(text) => Val::Mem(self.text_const(text)?),
            // A packed struct's fields are bits of one integer: built as other values of it are.
            ConstValue::Adt(a) if a.fields.is_empty() || self.items().is_packed(&dest.ty) => {
                let ops = a
                    .fields
                    .iter()
                    .map(|(_, f)| match f {
                        ConstValue::Int(n) => Ok(Operand::Const(Const::Int(*n))),
                        ConstValue::Bool(b) => Ok(Operand::Const(Const::Bool(*b))),
                        ConstValue::Char(c) => Ok(Operand::Const(Const::Char(*c))),
                        _ => Err(CompileError::unsupported(format!(
                            "the const argument `{v}`"
                        ))),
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
                    Shape::Fields(fs) => fs,
                    Shape::Enum { variants, .. } => &variants[a.variant as usize],
                    _ => {
                        return Err(CompileError::unsupported(format!(
                            "building a `{}`",
                            dest.ty
                        )));
                    }
                };
                for ((off, ty), (_, f)) in fields.iter().zip(&a.fields) {
                    let at = self.offset(base, *off);
                    self.const_value(&PlaceRef::at(at, ty.clone()), f)?;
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
    fn set_variant(&mut self, base: Self::V, tag: &Tag, v: u32) {
        match tag {
            Tag::None => {}
            Tag::Direct { offset, ty } => {
                let t = self.bits(*ty, u128::from(v));
                self.store(t, base, *offset);
            }
            Tag::Niche { dataful, niche } => {
                if v != *dataful {
                    let rank = if v < *dataful { v } else { v - 1 };
                    let t = self.bits(niche.ty, niche.first + u128::from(rank));
                    self.store(t, base, niche.offset);
                }
            }
        }
    }

    /// Which variant the enum at the place holds, as an `int`.
    fn discriminant(&mut self, r: &PlaceRef<Self>) -> Result<Self::V, CompileError> {
        let l = self.layout(&r.ty)?;
        let Shape::Enum { tag, variants } = &l.shape else {
            return Ok(self.int(0));
        };
        let n = variants.len().fit::<i64>();
        Ok(match tag {
            Tag::None => self.int(0),
            Tag::Direct { offset, ty } => {
                let base = self.addr_of(r)?;
                let t = self.load(*ty, base, *offset);
                self.resize(t, Scalar::I64, false)
            }
            Tag::Niche { dataful, niche } => {
                let base = self.addr_of(r)?;
                let raw = self.load(niche.ty, base, niche.offset);
                let first = self.bits(niche.ty, niche.first);
                let rel = self.sub(raw, first);
                // One of the variants without a payload, or else the one with it. (Compared
                // at the niche's own width: what is past its 64 low bits counts.)
                let other = self.cmp_int(Cmp::Ult, rel, n - 1);
                let rel = self.resize(rel, Scalar::I64, false);
                let past = self.cmp_int(Cmp::Uge, rel, i64::from(*dataful));
                let past = self.boolean(past);
                let past = self.resize(past, Scalar::I64, false);
                let v = self.add(rel, past);
                let d = self.int(i64::from(*dataful));
                self.pick(other, v, d)
            }
        })
    }
}

impl<'a, 'db: 'a, E: Emit<'a, 'db>> Assigns<'a, 'db> for E {}
