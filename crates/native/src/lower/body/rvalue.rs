//! Assignments: an rvalue's value into a place, aggregates, and an enum's variant.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{self, InstBuilder, types};
use moddil_mir::{AggregateKind, Const, FnKind, Operand, Place, Rvalue};
use moddil_sema::Lang;
use moddil_sema::{ConstValue, Ty};

use super::{Loc, Lower, PlaceRef, Val};
use crate::backend::Target;
use crate::lower::VTABLE_HEADER;
use crate::lower::clif;
use moddil_layout::{Scalar, Shape, Tag};

impl<M: Target> Lower<'_, '_, '_, M> {
    pub(super) fn assign(&mut self, place: &Place, r: &Rvalue) -> Result<(), String> {
        self.assign_value(place, r)?;
        self.set_init(place);
        Ok(())
    }

    fn assign_value(&mut self, place: &Place, r: &Rvalue) -> Result<(), String> {
        let dest = self.place(place)?;
        // One `Simd` in vector variables copied to another of the same vectors: the variables
        // (`simd.*`). (`Mask`s kept for lanes of different widths go through memory.)
        if let (Some(i), Rvalue::Use(Operand::Copy(p) | Operand::Move(p))) = (dest.vecs, r)
            && p.projection.is_empty()
            && let (Loc::Vecs { vars: to, .. }, Loc::Vecs { vars: from, .. }) =
                (&self.locs[i], &self.locs[p.local.index()])
            && let (to, from) = (to.clone(), from.clone())
            && self.var_type(to[0]) == self.var_type(from[0])
        {
            for (t, f) in to.into_iter().zip(from) {
                let x = self.b.use_var(f);
                self.b.def_var(t, x);
            }
            return Ok(());
        }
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
                if let (Some(a), Some(m)) = (target.addr, target.meta) {
                    let w = self.wide(a, m);
                    return self.write(&dest, Val::Mem(w));
                }
                let a = match target.addr {
                    Some(a) => a,
                    // A borrow of something without bytes points nowhere in particular.
                    None if target.var.is_none() => {
                        let ptr = self.ptr();
                        self.b.ins().iconst(ptr, 8)
                    }
                    None => return Err("a borrow of a value kept in a register".to_string()),
                };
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
                        let id = self
                            .b
                            .ins()
                            .load(types::I64, ir::MemFlagsData::trusted(), a, 0);
                        self.b.ins().icmp_imm_s(IntCC::Equal, id, i64::from(*n))
                    }
                    t => {
                        let is = t.adt() == Some(*n);
                        self.b.ins().iconst(types::I8, i64::from(is))
                    }
                };
                self.write(&dest, Val::Scalar(v))
            }
            // A function's address as a C function pointer (`type.fnptr.1`): a C function's
            // own, or a Moddil function's C-ABI wrapper's.
            Rvalue::FnPtr(f) => {
                let id = if self.c.mono.kind(*f) == FnKind::Foreign {
                    self.c.foreign_fn(*f)?
                } else {
                    self.c.callback_fn(*f)?
                };
                let fref = self.c.module.declare_func_in_func(id, self.b.func);
                let ptr = self.ptr();
                let a = self.b.ins().func_addr(ptr, fref);
                self.write(&dest, Val::Scalar(a))
            }
            Rvalue::StaticRef(callee) => {
                let (f, args) = self.const_of(callee)?;
                let a = self.static_ref(f, &args)?;
                self.write(&dest, Val::Scalar(a))
            }
            // A `const { }` block's value, computed when compiling (`comptime.block.2`).
            Rvalue::StaticBlock(item) => {
                let Ty::Ref(_, ty) = &dest.ty else {
                    return Err("a block's static data, not by a borrow".to_string());
                };
                let ty = (**ty).clone();
                // One for each instance of a generic function.
                let targs = self.targs.to_vec();
                let data = self.c.frozen_block(*item, &targs, &ty)?;
                let gv = self.c.module.declare_data_in_func(data, self.b.func);
                let ptr = self.ptr();
                let a = self.b.ins().symbol_value(ptr, gv);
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
                // A short array element by element; a long one in a loop, so its code stays
                // small (`[0; 65536]`).
                if len <= 16 {
                    for k in 0..len {
                        let addr = self.offset(base, k * stride);
                        let at = PlaceRef::at(addr, elem.clone());
                        self.write(&at, v)?;
                    }
                    return Ok(());
                }
                let head = self.b.create_block();
                let body = self.b.create_block();
                let done = self.b.create_block();
                let ptr = self.ptr();
                self.b.append_block_param(head, ptr);
                let zero = self.b.ins().iconst(ptr, 0);
                self.b.ins().jump(head, &[ir::BlockArg::Value(zero)]);
                self.b.switch_to_block(head);
                let i = self.b.block_params(head)[0];
                let more = self
                    .b
                    .ins()
                    .icmp_imm_s(IntCC::SignedLessThan, i, i64::from(len));
                self.b.ins().brif(more, body, &[], done, &[]);
                self.b.switch_to_block(body);
                let off = self.b.ins().imul_imm_s(i, i64::from(stride));
                let addr = self.b.ins().iadd(base, off);
                self.write(&PlaceRef::at(addr, elem.clone()), v)?;
                let next = self.b.ins().iadd_imm_s(i, 1);
                self.b.ins().jump(head, &[ir::BlockArg::Value(next)]);
                self.b.switch_to_block(done);
                Ok(())
            }
            Rvalue::Len(p) => {
                let target = self.place(p)?;
                let v = self.length(&target)?;
                self.write(&dest, Val::Scalar(v))
            }
            // The place's drop flag, or its local's (`lin.errdefer.1`): set while it holds its
            // value.
            Rvalue::Holds(p) => {
                let flag = self
                    .flags
                    .get(p)
                    .or_else(|| self.flags.get(&Place::local(p.local)))
                    .copied();
                let v = match flag {
                    Some(f) => self.b.use_var(f),
                    None => self.b.ins().iconst(types::I8, 1),
                };
                self.write(&dest, Val::Scalar(v))
            }
            Rvalue::InBounds(i, p) => {
                let target = self.place(p)?;
                let len = self.length(&target)?;
                let i = self.value(i)?;
                // One unsigned comparison: a negative index is a large one.
                let ok = self.b.ins().icmp(IntCC::UnsignedLessThan, i, len);
                self.write(&dest, Val::Scalar(ok))
            }
            Rvalue::SpanOk(a, b, p) => {
                let target = self.place(p)?;
                let len = self.length(&target)?;
                let (a, b) = (self.value(a)?, self.value(b)?);
                // `0 <= a <= b <= len`, unsigned: a negative bound is a large one.
                let x = self.b.ins().icmp(IntCC::UnsignedLessThanOrEqual, a, b);
                let y = self.b.ins().icmp(IntCC::UnsignedLessThanOrEqual, b, len);
                let ok = self.b.ins().band(x, y);
                self.write(&dest, Val::Scalar(ok))
            }
            // A const parameter's value (`generic.const.1`, `generic.const.5`).
            Rvalue::ConstArg(n) => match self.c.mono.concrete(n, self.targs) {
                Ty::Len(k) => {
                    let v = Val::Scalar(self.b.ins().iconst(types::I64, k));
                    self.write(&dest, v)
                }
                Ty::Value(v) => self.const_value(&dest, &v),
                _ => Err(format!("the const argument `{n}`")),
            },
            // `Rc<T>` or `Weak<T>` as one of a `dyn Trait`: its pointer, with `T`'s vtable
            // (`rc.dyn.1`).
            Rvalue::Unsize(o, from)
                if matches!(self.c.mono.concrete(from, self.targs),
                    Ty::Adt(b, ..) if [Lang::Rc, Lang::Weak].iter().any(|&n| Some(b) == self.c.items.lang(n))) =>
            {
                let from = self.c.mono.concrete(from, self.targs);
                let Ty::Adt(_, _, args) = &from else {
                    unreachable!()
                };
                let inner = args.first().cloned().ok_or("an `Rc` without its type")?;
                let Ty::Adt(_, _, to) = &dest.ty else {
                    return Err(format!("a `{from}` as a `{}`", dest.ty));
                };
                let Some(Ty::Dyn(tr, _)) = to.first() else {
                    return Err(format!("a `{from}` as a `{}`", dest.ty));
                };
                let tr = tr.clone();
                let p = match self.operand(o)? {
                    Val::Scalar(p) => p,
                    Val::Mem(a) => self.load_word(a, 0),
                    Val::Unit => return Err("an `Rc` without its pointer".to_string()),
                };
                let vt = self.c.vtable(&inner, &tr)?;
                let gv = self.c.module.declare_data_in_func(vt, self.b.func);
                let ptr = self.ptr();
                let v = self.b.ins().symbol_value(ptr, gv);
                let a = self.addr_of(&dest)?;
                let flags = ir::MemFlagsData::trusted();
                let w = self.wb() as i32;
                self.b.ins().store(flags, p, a, 0);
                self.b.ins().store(flags, v, a, w);
                Ok(())
            }
            Rvalue::Unsize(o, from)
                if matches!(self.c.mono.concrete(from, self.targs),
                    Ty::Adt(b, ..) if Some(b) == self.c.items.lang(Lang::Box)) =>
            {
                // `Box<T>` as `Box<dyn Trait>`: its `Buf` takes the vtable of `T`.
                let from = self.c.mono.concrete(from, self.targs);
                let Ty::Adt(_, _, args) = &from else {
                    unreachable!()
                };
                let inner = args.first().cloned().ok_or("a box without its type")?;
                let Ty::Adt(_, _, to) = &dest.ty else {
                    return Err(format!("a `{from}` as a `{}`", dest.ty));
                };
                let Some(Ty::Dyn(tr, _)) = to.first() else {
                    return Err(format!("a `{from}` as a `{}`", dest.ty));
                };
                let tr = tr.clone();
                let Val::Mem(src) = self.operand(o)? else {
                    return Err("a box without its value".to_string());
                };
                let a = self.addr_of(&dest)?;
                let w = self.wb();
                self.copy(a, src, 3 * w);
                let vt = self.c.vtable(&inner, &tr)?;
                let gv = self.c.module.declare_data_in_func(vt, self.b.func);
                let ptr = self.ptr();
                let v = self.b.ins().symbol_value(ptr, gv);
                self.b
                    .ins()
                    .store(ir::MemFlagsData::trusted(), v, a, 3 * w as i32);
                Ok(())
            }
            Rvalue::Unsize(o, from) => {
                let from = self.c.mono.concrete(from, self.targs);
                let v = self.operand(o)?;
                let thin = match (v, &from) {
                    // Already a `dyn` borrow (of a subtrait): the value, with the supertrait's
                    // vtable (`type.dyn.coerce.1`).
                    (Val::Mem(_), Ty::Dyn(sub, _)) => {
                        let Ty::Ref(_, to) = &dest.ty else {
                            return Err(format!("a `{from}` as a `{}`", dest.ty));
                        };
                        let Ty::Dyn(sup, _) = &**to else {
                            return Err(format!("a `{from}` as a `{}`", dest.ty));
                        };
                        // The same trait: the borrow as it is, its vtable already the one
                        // wanted (a `&dyn Remote` installed as the `Remote` handler).
                        if sub == sup {
                            return self.write(&dest, v);
                        }
                        // The supertrait's own vtable, from the word after the methods that
                        // holds it, with the same value. (Even the first supertrait's: its
                        // methods are a prefix of the subtrait's, but its own supertraits'
                        // words are not where they are in the subtrait's vtable.)
                        let methods = self.c.dyn_methods(&from, sub).len();
                        let supers = self.c.dyn_supertraits(&from, sub);
                        let Some(k) = supers.iter().position(|t| t == sup) else {
                            return Err(format!("a `dyn {}` as a `dyn {}`", sub.name, sup.name));
                        };
                        let Val::Mem(w) = v else {
                            unreachable!("matched above")
                        };
                        let wb = self.wb();
                        let data = self.load_word(w, 0);
                        let old = self.load_word(w, wb);
                        let vt = self.load_word(old, wb * (VTABLE_HEADER + methods + k) as u32);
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
                        self.b.ins().iconst(types::I64, k)
                    }
                    (_, Ty::Ref(_, to)) if matches!(**to, Ty::Dyn(..)) => {
                        let Ty::Dyn(tr, _) = &**to else {
                            unreachable!()
                        };
                        let vt = self.c.vtable(&from, tr)?;
                        let gv = self.c.module.declare_data_in_func(vt, self.b.func);
                        let ptr = self.ptr();
                        self.b.ins().symbol_value(ptr, gv)
                    }
                    _ => return Err(format!("a `{from}` as a `{}`", dest.ty)),
                };
                let w = self.wide(thin, meta);
                self.write(&dest, Val::Mem(w))
            }
            r => {
                let v = self.scalar_rvalue(r)?;
                self.write(&dest, v.map_or(Val::Unit, Val::Scalar))
            }
        }
    }

    /// A tuple, array, struct or variant built at `dest` from its fields.
    fn aggregate(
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
            let t = clif(t);
            let mut x = self.bits_const(t, 0);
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
            let addr = self.offset(base, *off);
            let at = PlaceRef::at(addr, ty.clone());
            // An error given as a field of another view of the errors (`Err(e)`).
            if from != *ty && (matches!(from, Ty::Errors(_)) || matches!(ty, Ty::Errors(_))) {
                self.convert_error(v, &from, &at)?;
                continue;
            }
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
            ConstValue::Int(n) => Val::Scalar(self.b.ins().iconst(types::I64, *n)),
            ConstValue::Bool(b) => Val::Scalar(self.b.ins().iconst(types::I8, i64::from(*b))),
            ConstValue::Char(c) => {
                Val::Scalar(self.b.ins().iconst(types::I32, i64::from(u32::from(*c))))
            }
            ConstValue::Str(text) => {
                let data = self.c.text_data(text)?;
                let gv = self.c.module.declare_data_in_func(data, self.b.func);
                let ptr = self.ptr();
                let p = self.b.ins().symbol_value(ptr, gv);
                let n = self.b.ins().iconst(types::I64, text.len() as i64);
                Val::Mem(self.wide(p, n))
            }
            // A packed struct's fields are bits of one integer: built as other values of it are.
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
                    let addr = self.offset(base, *off);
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
    pub(super) fn set_variant(&mut self, base: ir::Value, tag: &Tag, v: u32) {
        let flags = ir::MemFlagsData::trusted();
        match tag {
            Tag::None => {}
            Tag::Direct { offset, ty } => {
                let t = self.bits_const(clif(*ty), u128::from(v));
                self.b.ins().store(flags, t, base, *offset as i32);
            }
            Tag::Niche { dataful, niche } => {
                if v != *dataful {
                    let rank = if v < *dataful { v } else { v - 1 };
                    let t = self.bits_const(clif(niche.ty), niche.first + u128::from(rank));
                    self.b.ins().store(flags, t, base, niche.offset as i32);
                }
            }
        }
    }

    /// Which variant the enum at the place holds, as an `int`.
    pub(super) fn discriminant(&mut self, r: &PlaceRef) -> Result<ir::Value, String> {
        let l = self.layout(&r.ty)?;
        let Shape::Enum { tag, variants } = &l.shape else {
            return Ok(self.b.ins().iconst(types::I64, 0));
        };
        let n = variants.len() as i64;
        let flags = ir::MemFlagsData::trusted();
        Ok(match tag {
            Tag::None => self.b.ins().iconst(types::I64, 0),
            Tag::Direct { offset, ty } => {
                let base = self.addr_of(r)?;
                let t = self.b.ins().load(clif(*ty), flags, base, *offset as i32);
                self.b.ins().uextend(types::I64, t)
            }
            Tag::Niche { dataful, niche } => {
                let base = self.addr_of(r)?;
                let raw = self
                    .b
                    .ins()
                    .load(clif(niche.ty), flags, base, niche.offset as i32);
                let first = self.bits_const(clif(niche.ty), niche.first);
                let rel = self.b.ins().isub(raw, first);
                let rel = if niche.ty == Scalar::I64 {
                    rel
                } else {
                    self.b.ins().uextend(types::I64, rel)
                };
                // One of the variants without a payload, or else the one with it.
                let other = self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, rel, n - 1);
                let past = self.b.ins().icmp_imm_s(
                    IntCC::UnsignedGreaterThanOrEqual,
                    rel,
                    i64::from(*dataful),
                );
                let past = self.b.ins().uextend(types::I64, past);
                let v = self.b.ins().iadd(rel, past);
                let d = self.b.ins().iconst(types::I64, i64::from(*dataful));
                self.b.ins().select(other, v, d)
            }
        })
    }
}
