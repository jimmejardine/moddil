//! A frozen value as the data a back end writes out ([`moddil_layout::Data`]): the value laid
//! out as compiled code reads it (`comptime.static.1`), each pointer in it the address of the
//! datum its pointee is written to. Nothing frees it.

use std::collections::HashMap;
use std::sync::Arc;

use moddil_layout::{Data, Layouts, Shape, Tag};
use moddil_sema::Ty;

use crate::frozen::{Frozen, FrozenValue};

/// What a word of a frozen value's datum is the address of.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum FrozenRef {
    /// Another datum of the value, by its index in what [`FrozenValue::data`] gives.
    Datum(usize),
    /// The bytes of a text, which the program may hold once however many point to it.
    Text(Arc<str>),
    /// A function, by its index, as a function pointer names it (`type.fnptr.1`): a Moddil
    /// function's C-ABI wrapper, or the C function itself.
    Fn(u32),
}

/// The data being written for one value.
struct Writer<'v, 'l, 'a> {
    value: &'v FrozenValue,
    layouts: &'l mut Layouts<'a>,
    /// The data, each `None` while it is being written.
    out: Vec<Option<Data<FrozenRef>>>,
    /// The datum of each pointee written, by the pointee's index.
    made: HashMap<usize, usize>,
}

impl FrozenValue {
    /// The value, of type `ty`, as data laid out by `layouts`: the first datum is the value,
    /// and the others what its pointers point to, each written once
    /// ([`FrozenRef::Datum`]). Each is at least 8-byte aligned, and writable (an `Rc` in it
    /// counts its owners there).
    ///
    /// # Errors
    ///
    /// What the value holds that static data cannot, or a type with no layout.
    pub fn data(&self, layouts: &mut Layouts<'_>, ty: &Ty) -> Result<Vec<Data<FrozenRef>>, String> {
        let mut w = Writer {
            value: self,
            layouts,
            out: Vec::new(),
            made: HashMap::new(),
        };
        w.datum(&self.root, ty)?;
        Ok(w.out.into_iter().map(|d| d.expect("written")).collect())
    }
}

/// The datum of a frozen value of `size` bytes aligned to `align`, all zero yet.
fn zeroes(size: usize, align: u32) -> Data<FrozenRef> {
    Data::new(vec![0; size], align.max(8)).writable()
}

impl Writer<'_, '_, '_> {
    /// Writes `v`, of type `ty`, as a datum of its own: its index.
    fn datum(&mut self, v: &Frozen, ty: &Ty) -> Result<usize, String> {
        let id = self.out.len();
        self.out.push(None);
        self.fill(id, v, ty)?;
        Ok(id)
    }

    /// Writes `v`, of type `ty`, as datum `id`.
    fn fill(&mut self, id: usize, v: &Frozen, ty: &Ty) -> Result<(), String> {
        let l = self.layouts.of(ty)?;
        let mut data = zeroes((l.size as usize).max(1), l.align);
        self.write(&mut data, 0, v, ty)?;
        self.out[id] = Some(data);
        Ok(())
    }

    /// The datum of pointee `i`, of type `ty`, written once.
    fn pointee(&mut self, i: usize, ty: &Ty) -> Result<usize, String> {
        if let Some(d) = self.made.get(&i) {
            return Ok(*d);
        }
        let id = self.out.len();
        self.out.push(None);
        self.made.insert(i, id);
        let v = self.value.pointees[i].clone();
        self.fill(id, &v, ty)?;
        Ok(id)
    }

    /// Writes `v`, of type `ty`, into `out` at `at`.
    fn write(
        &mut self,
        out: &mut Data<FrozenRef>,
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
                let d = self.pointee(*i, &inner)?;
                out.point(at, FrozenRef::Datum(d));
            }
            (Shape::Scalar(_), Frozen::Fn(f)) => out.point(at, FrozenRef::Fn(*f)),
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
                let n = match &self.value.pointees[*i] {
                    Frozen::Array(xs) | Frozen::Buf(xs) => xs.len(),
                    _ => return Err(unsupported()),
                };
                let array = Ty::array((**elem).clone(), Ty::Len(n as i64));
                let d = self.pointee(*i, &array)?;
                out.point(at, FrozenRef::Datum(d));
                out.put(at + wb, n as u128, wb as usize);
            }
            (Shape::Wide, Frozen::Str(s)) => {
                out.point(at, FrozenRef::Text(s.clone()));
                out.put(at + wb, s.len() as u128, wb as usize);
            }
            (Shape::Buf(elem), Frozen::Buf(xs)) => {
                let el = self.layouts.of(elem)?;
                let stride = el.size.div_ceil(el.align.max(1)) * el.align.max(1);
                if !xs.is_empty() && stride > 0 {
                    let id = self.out.len();
                    self.out.push(None);
                    let mut elems = zeroes((stride as usize) * xs.len(), el.align);
                    for (k, x) in xs.iter().enumerate() {
                        self.write(&mut elems, stride * k as u32, x, elem)?;
                    }
                    self.out[id] = Some(elems);
                    out.point(at, FrozenRef::Datum(id));
                }
                out.put(at + wb, xs.len() as u128, wb as usize);
                out.put(at + 2 * wb, xs.len() as u128, wb as usize);
            }
            (Shape::Fields(fields), Frozen::Tuple(xs) | Frozen::Adt { fields: xs, .. }) => {
                for ((off, t), x) in fields.iter().zip(xs) {
                    self.write(out, at + off, x, t)?;
                }
            }
            (Shape::Array { elem, stride, .. }, Frozen::Array(xs)) => {
                for (k, x) in xs.iter().enumerate() {
                    self.write(out, at + stride * k as u32, x, elem)?;
                }
            }
            (
                Shape::Enum { tag, variants },
                Frozen::Adt {
                    variant, fields, ..
                },
            ) => {
                for ((off, t), x) in variants[*variant as usize].iter().zip(fields) {
                    self.write(out, at + off, x, t)?;
                }
                match tag {
                    Tag::None => {}
                    Tag::Direct { offset, ty } => {
                        out.put(at + offset, u128::from(*variant), ty.bytes() as usize);
                    }
                    Tag::Niche { dataful, niche } => {
                        if variant != dataful {
                            let rank = if variant < dataful {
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
