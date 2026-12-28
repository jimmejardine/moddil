//! Const items' values, computed when compiling and written as static data
//! (`comptime.static.1`): the value the interpreter froze, laid out as the code reads it, with
//! each pointer in it an address of the data its pointee is written to. Nothing frees it.

use std::collections::HashMap;

use cranelift_codegen::ir;
use cranelift_module::DataId;
use moddil_interp::{Frozen, FrozenValue};
use moddil_mir::Builtin;
use moddil_sema::{Db, Item, Program, Ty};

use super::body::atomic_type;
use super::data::{self, Addr};
use super::{Compiler, Threads};
use crate::backend::Target;
use moddil_layout::{Data, Shape, Tag};

/// What the lowering does itself, for [`moddil_mir::collect_for`]: the atomics it lowers as
/// one instruction, and the consts whose values it writes as data.
pub(super) struct Does<'db> {
    pub(super) db: &'db dyn Db,
    pub(super) program: Program,
    pub(super) threads: Threads,
    pub(super) word: ir::Type,
}

impl Does<'_> {
    /// The functions the value of `item`, for `targs`, points to, if compiling computes it.
    fn pointed_to(&self, item: Item, targs: &[Ty]) -> Option<Vec<u32>> {
        let Ok(Ok(v)) = moddil_interp::frozen_instance(self.db, self.program, item, targs.to_vec())
        else {
            return None;
        };
        let mut fns = Vec::new();
        fns_of(&v.root, &mut fns);
        for p in &v.pointees {
            fns_of(p, &mut fns);
        }
        Some(fns)
    }
}

/// The functions `v` points to (`comptime.static.2`), added to `fns`.
fn fns_of(v: &Frozen, fns: &mut Vec<u32>) {
    match v {
        Frozen::Fn(f) => fns.push(*f),
        Frozen::Tuple(xs)
        | Frozen::Array(xs)
        | Frozen::Buf(xs)
        | Frozen::Adt { fields: xs, .. } => {
            for x in xs {
                fns_of(x, fns);
            }
        }
        _ => {}
    }
}

impl moddil_mir::Lowering for Does<'_> {
    fn inlines(&self, does: Builtin, targs: &[Ty]) -> bool {
        matches!(does, Builtin::Atomic(_))
            && self.threads == Threads::Many
            && atomic_type(targs, self.word).is_some()
    }

    fn frozen_const(&self, f: u32, targs: &[Ty]) -> Option<Vec<u32>> {
        let items = moddil_sema::item_tree(self.db, self.program);
        // A const that is not generic is frozen or it is not; a generic one is where its
        // value is one static data can hold.
        if targs.is_empty() && !items.is_frozen_const(f) {
            return None;
        }
        self.pointed_to(Item::Fn(f), targs)
    }

    fn frozen_block(&self, item: Item, targs: &[Ty]) -> Vec<u32> {
        self.pointed_to(item, targs).unwrap_or_default()
    }
}

/// The data being written for one const: its pointees' data, by index, made once each.
struct Writer<'v> {
    value: &'v FrozenValue,
    made: HashMap<usize, DataId>,
}

impl<M: Target> Compiler<'_, M> {
    /// The data holding const item `f`'s value, of type `ty`, frozen when compiling; `None` if
    /// it is not frozen (a generic const), and the error if its value is not one static data
    /// can hold.
    pub(super) fn frozen_static(
        &mut self,
        f: u32,
        targs: &[Ty],
        ty: &Ty,
    ) -> Result<Option<DataId>, String> {
        let name = self.items.fns[f as usize].name.clone();
        if !targs.is_empty() {
            // A generic or trait's const, for this instance (`comptime.static.1`): one whose
            // value static data cannot hold is computed when it is first used.
            let key = (Item::Fn(f), targs.to_vec());
            if let Some(d) = self.blocks.get(&key) {
                return Ok(Some(*d));
            }
            return Ok(match self.freeze(Item::Fn(f), &name, targs, ty) {
                Ok(id) => {
                    self.blocks.insert(key, id);
                    Some(id)
                }
                Err(_) => None,
            });
        }
        if !self.items.is_frozen_const(f) {
            return Ok(None);
        }
        if let Some(d) = self.statics.get(&(f, Vec::new())) {
            return Ok(Some(*d));
        }
        let id = self.freeze(Item::Fn(f), &name, &[], ty)?;
        self.statics.insert((f, Vec::new()), id);
        Ok(Some(id))
    }

    /// The data holding the value of the `const { }` block whose item is `item`, of type `ty`,
    /// computed when compiling for the instance of type arguments `targs` (`comptime.block.2`).
    pub(super) fn frozen_block(
        &mut self,
        item: Item,
        targs: &[Ty],
        ty: &Ty,
    ) -> Result<DataId, String> {
        let key = (item, targs.to_vec());
        if let Some(d) = self.blocks.get(&key) {
            return Ok(*d);
        }
        let id = self.freeze(item, "a `const { }` block", targs, ty)?;
        self.blocks.insert(key, id);
        Ok(id)
    }

    /// `item`'s value (named `name` in errors) for the instance of type arguments `targs`,
    /// evaluated when compiling and written as data.
    fn freeze(&mut self, item: Item, name: &str, targs: &[Ty], ty: &Ty) -> Result<DataId, String> {
        let value =
            match moddil_interp::frozen_instance(self.db, self.program, item, targs.to_vec()) {
                Ok(Ok(v)) => v,
                Ok(Err(what)) => return Err(format!("`{name}` holds {what}")),
                Err(_) => return Err(format!("evaluating `{name}` when compiling fails")),
            };
        let mut w = Writer {
            value: &value,
            made: HashMap::new(),
        };
        let id = self.declare_frozen()?;
        self.define_frozen(&mut w, id, &value.root, ty)?;
        Ok(id)
    }

    fn declare_frozen(&mut self) -> Result<DataId, String> {
        // Writable: an `Rc` in it counts its owners there.
        data::declare(&mut self.module, None, true)
    }

    /// Writes `v`, of type `ty`, as data `id`.
    fn define_frozen(
        &mut self,
        w: &mut Writer<'_>,
        id: DataId,
        v: &Frozen,
        ty: &Ty,
    ) -> Result<(), String> {
        let l = self.layouts.of(ty)?;
        let mut out = frozen_bytes((l.size as usize).max(1), l.align);
        self.write_frozen(w, &mut out, 0, v, ty)?;
        data::define(&mut self.module, id, &out)
    }

    /// The data of pointee `i`, of type `ty`, written once.
    fn pointee(&mut self, w: &mut Writer<'_>, i: usize, ty: &Ty) -> Result<DataId, String> {
        if let Some(d) = w.made.get(&i) {
            return Ok(*d);
        }
        let id = self.declare_frozen()?;
        w.made.insert(i, id);
        let v = w.value.pointees[i].clone();
        self.define_frozen(w, id, &v, ty)?;
        Ok(id)
    }

    /// Writes `v`, of type `ty`, into `out` at `at`.
    fn write_frozen(
        &mut self,
        w: &mut Writer<'_>,
        out: &mut Data<Addr>,
        at: u32,
        v: &Frozen,
        ty: &Ty,
    ) -> Result<(), String> {
        let l = self.layouts.of(ty)?;
        let wb = self.layouts.word_bytes();
        let unsupported = || format!("a `{ty}` in a const's value");
        match (&l.shape, v) {
            (Shape::Empty, _) => {}
            (Shape::Scalar(_), Frozen::Ptr(i)) => {
                let inner = match ty {
                    Ty::Ref(_, inner) | Ty::Ptr(_, inner) => (**inner).clone(),
                    _ => return Err(unsupported()),
                };
                let d = self.pointee(w, *i, &inner)?;
                out.point(at, Addr::Data(d));
            }
            // A function pointer: the address of the function's C-ABI wrapper, or of the C
            // function itself (`type.fnptr.1`), as `Rvalue::FnPtr` gives it.
            (Shape::Scalar(_), Frozen::Fn(f)) => {
                let id = if self.mono.kind(*f) == moddil_mir::FnKind::Foreign {
                    self.foreign_fn(*f)?
                } else {
                    self.callback_fn(*f)?
                };
                out.point(at, Addr::Func(id));
            }
            (Shape::Scalar(t), v) => {
                let bits = match v {
                    Frozen::Int(i) => *i as u64 as u128,
                    // A `usize` or `isize` computed past what this target's word holds.
                    Frozen::Num(n, bits) if n.is_pointer_sized() && t.bits() < 64 => {
                        let v = *bits as u64;
                        let fits = if n.is_signed() {
                            i32::try_from(v as i64).is_ok()
                        } else {
                            u32::try_from(v).is_ok()
                        };
                        if !fits {
                            return Err(format!("a `{}` constant, {v}, past 32 bits", n.name()));
                        }
                        *bits
                    }
                    // A negative one of an odd signed width, its sign copied up through its
                    // storage (`num.types.3`).
                    Frozen::Num(n, bits) if n.is_odd() && n.is_signed() => {
                        let k = 128 - n.bits();
                        (((*bits << k) as i128) >> k) as u128
                    }
                    Frozen::Num(_, bits) => *bits,
                    Frozen::Bool(b) => u128::from(*b),
                    Frozen::Char(c) => u128::from(u32::from(*c)),
                    _ => return Err(unsupported()),
                };
                out.put(at, bits, t.bytes() as usize);
            }
            // A slice borrow, `&[T]`: its elements' data, and how many.
            (Shape::Wide, Frozen::Ptr(i)) => {
                let Ty::Ref(_, inner) = ty else {
                    return Err(unsupported());
                };
                let Ty::Slice(elem) = &**inner else {
                    return Err(unsupported());
                };
                let n = match &w.value.pointees[*i] {
                    Frozen::Array(xs) | Frozen::Buf(xs) => xs.len(),
                    _ => return Err(unsupported()),
                };
                let array = Ty::array((**elem).clone(), Ty::Len(n as i64));
                let d = self.pointee(w, *i, &array)?;
                out.point(at, Addr::Data(d));
                out.put(at + wb, n as u128, wb as usize);
            }
            (Shape::Wide, Frozen::Str(s)) => {
                let d = self.text_data(s)?;
                out.point(at, Addr::Data(d));
                out.put(at + wb, s.len() as u128, wb as usize);
            }
            (Shape::Buf(elem), Frozen::Buf(xs)) => {
                let el = self.layouts.of(elem)?;
                let stride = el.size.div_ceil(el.align.max(1)) * el.align.max(1);
                if !xs.is_empty() && stride > 0 {
                    let id = self.declare_frozen()?;
                    let mut elems = frozen_bytes((stride as usize) * xs.len(), el.align);
                    for (k, x) in xs.iter().enumerate() {
                        self.write_frozen(w, &mut elems, stride * k as u32, x, elem)?;
                    }
                    data::define(&mut self.module, id, &elems)?;
                    out.point(at, Addr::Data(id));
                }
                out.put(at + wb, xs.len() as u128, wb as usize);
                out.put(at + 2 * wb, xs.len() as u128, wb as usize);
            }
            (Shape::Fields(fields), Frozen::Tuple(xs) | Frozen::Adt { fields: xs, .. }) => {
                for ((off, t), x) in fields.clone().iter().zip(xs) {
                    self.write_frozen(w, out, at + off, x, t)?;
                }
            }
            (Shape::Array { elem, stride, .. }, Frozen::Array(xs)) => {
                let (elem, stride) = (elem.clone(), *stride);
                for (k, x) in xs.iter().enumerate() {
                    self.write_frozen(w, out, at + stride * k as u32, x, &elem)?;
                }
            }
            (
                Shape::Enum { tag, variants },
                Frozen::Adt {
                    variant, fields, ..
                },
            ) => {
                let (tag, layout) = (tag.clone(), variants[*variant as usize].clone());
                for ((off, t), x) in layout.iter().zip(fields) {
                    self.write_frozen(w, out, at + off, x, t)?;
                }
                match tag {
                    Tag::None => {}
                    Tag::Direct { offset, ty } => {
                        out.put(at + offset, u128::from(*variant), ty.bytes() as usize);
                    }
                    Tag::Niche { dataful, niche } => {
                        if *variant != dataful {
                            let rank = if *variant < dataful {
                                *variant
                            } else {
                                *variant - 1
                            };
                            out.put(
                                at + niche.offset,
                                niche.first + u128::from(rank),
                                niche.ty.bytes() as usize,
                            );
                        }
                    }
                }
            }
            _ => return Err(unsupported()),
        }
        Ok(())
    }
}

/// The datum of a frozen value of `size` bytes aligned to `align`, all zero yet: at least
/// 8-byte aligned, and writable (an `Rc` in it counts its owners there).
fn frozen_bytes(size: usize, align: u32) -> Data<Addr> {
    Data::new(vec![0; size], align.max(8)).writable()
}
