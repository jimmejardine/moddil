//! `moddil-layout`: how values of each type sit in memory (`specs/numerics.md`: Data layout)
//! and cross calls, in types of its own, so every runner and backend reads one answer and turns
//! a [`Scalar`] into its own type at its edge.
//!
//! - [`Layouts`] gives each type's [`Layout`] for a target whose pointers are a word of 8 bytes
//!   ([`NATIVE_WORD`]) or 4 ([`WASM32_WORD`]).
//! - [`Pass`] ([`pass_of`]) is how a value crosses a call between Moddil functions.
//! - [`c_abi`] is how C passes a struct by value, on each target there are rules for.
//! - [`TargetSpec`] ([`target`]) describes what a build is for: its triple, processor, word, C
//!   ABI, object format and linker.
//! - [`vtable`] is the order of a vtable's words, and [`wide`] of a wide pointer's.
//! - [`Data`] is a datum a backend writes out: bytes, and the addresses in them.
//!
//! The layouts:
//!
//! - **Scalars** have their own size and alignment; a borrow of a sized type is a pointer, a
//!   word: 8 bytes natively, 4 on wasm32, as `usize` and `isize` are (`num.types.2`).
//! - **Tuples and structs** put their fields in order of alignment, largest first (ties in the
//!   order declared), so there is as little padding as can be; the layout keeps each field's
//!   offset by its declared index, which is what code and printing use.
//! - **Arrays** repeat their element at its stride.
//! - **Enums** use a niche when they can: one variant has a payload, the others none, and the
//!   payload has a field with invalid values to spare (a `bool`'s 2 to 255, a `char` past
//!   U+10FFFF, a borrow's 0, an enum tag's unused values), so the other variants are stored as
//!   those values and no tag is needed (`Option<&T>` is a pointer). Otherwise a tag, the smallest
//!   integer that numbers the variants, comes first, then the largest payload.
//! - **`Buf<T>`** is its memory's address, length and capacity, words; a closure is its captures.

use std::collections::HashMap;
use std::sync::Arc;

use moddil_sema::{ItemTree, Ty};

pub mod c_abi;
mod data;
mod pass;
mod scalar;
pub mod target;
pub mod vtable;

pub use data::{Data, Init};
pub use pass::{Pass, pass_of};
pub use scalar::{Scalar, scalar_of, word_num};
pub use target::TargetSpec;

/// A word on the native targets: a pointer, `usize` and `isize` are 64 bits.
pub const NATIVE_WORD: Scalar = Scalar::I64;
/// A word on wasm32: 32 bits.
pub const WASM32_WORD: Scalar = Scalar::I32;

/// A wide pointer's words (a borrow of, or a raw pointer to, an unsized value), by their index:
/// at `index * word` bytes.
pub mod wide {
    /// The address of the value.
    pub const DATA: u32 = 0;
    /// What the address alone does not say: a `str`'s or a slice's length, or the vtable of a
    /// `dyn` value (or of a struct whose last field is one).
    pub const META: u32 = 1;
    /// For a `[dyn Trait]`: its elements' vtable, after its length.
    pub const VTABLE: u32 = 2;
}

/// Where an error's value is in the error channel and in an error set: after its id, a word.
pub const ERROR_VALUE: u32 = 8;

/// The slot of a static whose value is computed when it is first used (a const that static
/// data cannot hold as compiled, `comptime.static.1`).
pub mod statics {
    use crate::{Data, Layout};

    /// Where the slot's state is, a byte: 0 before the value is computed, 1 while a task
    /// computes it, 2 once it is.
    pub const STATE: u32 = 0;
    /// Where the value is: after the state, aligned as any value is.
    pub const VALUE: u32 = 16;

    /// The slot of a static whose value is laid out as `layout`: zeroes the program writes.
    pub fn slot<R>(layout: &Layout) -> Data<R> {
        Data::zeroed((VALUE + layout.size) as usize, VALUE.max(layout.align))
    }
}

/// Where a value's invalid values are: a scalar at `offset` of type `ty`, whose values from
/// `first` (for `count` values) are never a valid value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Niche {
    /// Where the scalar is.
    pub offset: u32,
    /// Its type.
    pub ty: Scalar,
    /// The first invalid value.
    pub first: u128,
    /// How many there are.
    pub count: u128,
}

/// How an enum tells its variants apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tag {
    /// One variant, or none: nothing to tell apart.
    None,
    /// An integer of type `ty` at `offset`, the variant's index.
    Direct {
        /// Where the tag is.
        offset: u32,
        /// Its type.
        ty: Scalar,
    },
    /// Variant `dataful` holds a payload; each other one is stored as a value of the payload's
    /// niche: the `k`th other variant (in order) as `niche.first + k`.
    Niche {
        /// The variant with a payload.
        dataful: u32,
        /// Where the others are stored.
        niche: Niche,
    },
}

/// The shape of a layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shape {
    /// A scalar (a pointer included).
    Scalar(Scalar),
    /// A borrow of an unsized value: its address, then its length (`str`, `[T]`) or its
    /// vtable (`dyn Trait`), two words; a `&[dyn Trait]` has its length, then its vtable. A
    /// length is a word, read as an `int`.
    Wide,
    /// A `Buf<T>`: its memory's address, its length and its capacity, three words; a
    /// `Buf<dyn Trait>` (a `Box<dyn Trait>`'s) has its vtable last, a fourth.
    Buf(Ty),
    /// An error set: the member's id (its struct's or enum's index), a word, then its value,
    /// at [`ERROR_VALUE`] whatever its alignment.
    Errors(Vec<Ty>),
    /// No bytes: `()`, `!`, a struct without fields.
    Empty,
    /// A tuple's or a struct's fields: each one's offset and type, by declared index.
    Fields(Vec<(u32, Ty)>),
    /// A struct whose last field is unsized, a `dyn` (an `RcBox<dyn Trait>`'s, `rc.dyn.1`):
    /// its fields' offsets by declared index, the last one's where the others end, before it is
    /// aligned to the vtable's alignment. The layout's size and alignment are the others'.
    Tail(Vec<(u32, Ty)>),
    /// An array: its element, the stride and how many.
    Array {
        /// The element type.
        elem: Ty,
        /// Bytes from one element to the next.
        stride: u32,
        /// How many elements.
        len: u32,
    },
    /// An enum: how its variants are told apart, and each variant's fields (offset and type, by
    /// declared index).
    Enum {
        /// How its variants are told apart.
        tag: Tag,
        /// Each variant's fields: offset and type, by declared index.
        variants: Vec<Vec<(u32, Ty)>>,
    },
}

/// A type's layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    /// Its size in bytes.
    pub size: u32,
    /// Its alignment.
    pub align: u32,
    /// How it is made up.
    pub shape: Shape,
    /// Its invalid values, if it has any to spare.
    pub niche: Option<Niche>,
}

/// Whether `ty` is a struct whose last field is a `dyn` (or such a struct), so it has no size
/// of its own and a pointer to it is wide (`rc.dyn.1`).
pub fn unsized_adt(items: &ItemTree, ty: &Ty) -> bool {
    let Ty::Adt(a, ..) = ty else {
        return false;
    };
    let def = &items.adts[*a as usize];
    if def.is_enum {
        return false;
    }
    match items.field_types(ty, 0).last() {
        Some(Ty::Dyn(..)) => true,
        Some(t @ Ty::Adt(..)) => unsized_adt(items, t),
        _ => false,
    }
}

fn align_up(n: u32, a: u32) -> u32 {
    n.div_ceil(a) * a
}

/// What a size too large to count is refused with, before [`Layouts::of`] names its type.
const HUGE: &str = "more bytes than a `u32` counts";

/// `n` rounded up to the alignment `a`, as a size: sizes are added up as `u64`s, which those of
/// a type's parts do not overflow, and one a `u32` does not count is refused.
fn sized(n: u64, a: u32) -> Result<u32, String> {
    u32::try_from(n.div_ceil(u64::from(a)) * u64::from(a)).map_err(|_| HUGE.to_string())
}

/// Every type's layout for a target whose pointers are `word`s ([`NATIVE_WORD`] natively,
/// [`WASM32_WORD`] on wasm32), computed once.
pub struct Layouts<'a> {
    items: &'a ItemTree,
    word: Scalar,
    cache: HashMap<Ty, Arc<Layout>>,
}

impl<'a> Layouts<'a> {
    /// The layouts for pointers of type `word`, none computed yet.
    pub fn new(items: &'a ItemTree, word: Scalar) -> Self {
        Layouts {
            items,
            word,
            cache: HashMap::new(),
        }
    }

    /// The type of a pointer, and of `usize` and `isize`.
    pub fn word(&self) -> Scalar {
        self.word
    }

    /// How many bytes a word is.
    pub fn word_bytes(&self) -> u32 {
        self.word.bytes()
    }

    /// The type, `ty` or one inside it, of more bytes than a type may have (`type.size.1`), as
    /// a message names it.
    pub fn too_large(&mut self, ty: &Ty) -> Option<String> {
        let e = self.of(ty).err()?;
        e.strip_suffix(HUGE)?
            .strip_suffix(", of ")?
            .strip_prefix("a ")
            .map(str::to_string)
    }

    /// The byte offsets of `ty`'s parts, as a GPU kernel reads its parameters' bytes
    /// (`moddil-gpu`'s `Offsets`): a struct's or tuple's fields, by declared index; an array's
    /// elements, one stride apart; and of a `Buf<T>`, or a borrow of a slice or of text (`[T]`,
    /// `str`, as what is borrowed), its address', its length's, and then how many bytes its
    /// memory has from one element to the next. `None` for another type.
    pub fn parts(&mut self, ty: &Ty) -> Option<Vec<u64>> {
        let word = u64::from(self.word_bytes());
        // Its address is its first word, its length the next.
        let memory = |layouts: &mut Self, elem: &Ty| {
            let l = layouts.of(elem).ok()?;
            let align = l.align.max(1);
            Some(vec![0, word, u64::from(l.size.div_ceil(align) * align)])
        };
        if let Ty::Slice(elem) = ty {
            return memory(self, elem);
        }
        // Text is its bytes.
        if *ty == Ty::Str {
            return Some(vec![0, word, 1]);
        }
        match &self.of(ty).ok()?.shape {
            Shape::Fields(fs) => Some(fs.iter().map(|(o, _)| u64::from(*o)).collect()),
            Shape::Array { stride, len, .. } => Some(
                (0..u64::from(*len))
                    .map(|i| i * u64::from(*stride))
                    .collect(),
            ),
            Shape::Buf(elem) => memory(self, &elem.clone()),
            _ => None,
        }
    }

    /// `ty`'s layout, or what about it is not compiled yet.
    pub fn of(&mut self, ty: &Ty) -> Result<Arc<Layout>, String> {
        if let Some(l) = self.cache.get(ty) {
            return Ok(l.clone());
        }
        let l = self.compute(ty).map_err(|e| match e.as_str() {
            HUGE => format!("a `{ty}`, of {HUGE}"),
            _ => e,
        })?;
        let l = Arc::new(l);
        self.cache.insert(ty.clone(), l.clone());
        Ok(l)
    }

    fn compute(&mut self, ty: &Ty) -> Result<Layout, String> {
        let (word, w) = (self.word, self.word.bytes());
        match ty {
            Ty::Unit | Ty::Never => Ok(empty()),
            Ty::Ref(_, inner) => {
                if matches!(**inner, Ty::Str | Ty::Slice(_) | Ty::Dyn(..))
                    || self.unsized_adt(inner)
                {
                    let dyn_slice = matches!(&**inner, Ty::Slice(e) if matches!(**e, Ty::Dyn(..)));
                    return Ok(Layout {
                        size: if dyn_slice { 3 * w } else { 2 * w },
                        align: w,
                        shape: Shape::Wide,
                        // The address is never null.
                        niche: Some(Niche {
                            offset: 0,
                            ty: word,
                            first: 0,
                            count: 1,
                        }),
                    });
                }
                Ok(scalar(word, Some((0, 1))))
            }
            // A C function pointer (`type.fnptr.1`): an address.
            Ty::FnPtr(..) => Ok(scalar(word, None)),
            // A raw pointer to a sized value: an address, which may be anything.
            Ty::Ptr(_, inner) if !matches!(**inner, Ty::Str | Ty::Slice(_) | Ty::Dyn(..)) => {
                if self.unsized_adt(inner) {
                    // A pointer to a struct with a `dyn` last field: its address and the
                    // vtable, as a `dyn` borrow is.
                    return Ok(Layout {
                        size: 2 * w,
                        align: w,
                        shape: Shape::Wide,
                        niche: None,
                    });
                }
                Ok(scalar(word, None))
            }
            Ty::Bool => Ok(scalar(Scalar::I8, Some((2, 254)))),
            Ty::Char => Ok(scalar(
                Scalar::I32,
                Some((0x11_0000, 0xFFFF_FFFF - 0x11_0000 + 1)),
            )),
            Ty::Tuple(ts) => self.fields(ts),
            // An error set: its member's id, a word, then the member (`A | B`), as an error
            // is in the error channel. A member aligned past the id (one holding a `u128`) is
            // at `ERROR_VALUE` all the same, there and here.
            Ty::Errors(ms) => {
                let mut size = 0;
                for m in ms.iter() {
                    size = size.max(self.of(m)?.size);
                }
                Ok(Layout {
                    size: sized(u64::from(ERROR_VALUE) + u64::from(size), 8)?,
                    align: 8,
                    shape: Shape::Errors(ms.to_vec()),
                    niche: None,
                })
            }
            // A closure is its captures; an anonymous impl, what its methods capture, once.
            Ty::Closure(c) => self.fields(&c.captures),
            Ty::Anon(a) => self.fields(&a.captures()),
            // A refined type is its base.
            Ty::Refined(..) => {
                let base = self.items.base(ty);
                self.compute(&base)
            }
            Ty::Buf(elem) => Ok(Layout {
                size: if matches!(**elem, Ty::Dyn(..)) {
                    4 * w
                } else {
                    3 * w
                },
                align: w,
                shape: Shape::Buf((**elem).clone()),
                // The address is never null.
                niche: Some(Niche {
                    offset: 0,
                    ty: word,
                    first: 0,
                    count: 1,
                }),
            }),
            Ty::Array(elem, n) => {
                let Ty::Len(n) = **n else {
                    return Err(format!("an array of length `{n}`"));
                };
                let e = self.of(elem)?;
                let stride = sized(u64::from(e.size), e.align)?;
                let huge = || HUGE.to_string();
                let len = u32::try_from(n).map_err(|_| huge())?;
                Ok(Layout {
                    size: stride.checked_mul(len).ok_or_else(huge)?,
                    align: e.align,
                    niche: if len > 0 { e.niche } else { None },
                    shape: Shape::Array {
                        elem: (**elem).clone(),
                        stride,
                        len,
                    },
                })
            }
            // A packed struct is the integer of its bits (`num.packed.1`).
            Ty::Adt(..) if self.items.is_packed(ty) => {
                let t = scalar_of(&self.items.packed_bits(ty), word)?.expect("an integer");
                Ok(scalar(t, None))
            }
            Ty::Adt(a, ..) => {
                let def = &self.items.adts[*a as usize];
                if def.is_enum {
                    self.enumeration(ty, def.variants.len() as u32)
                } else {
                    let ts = self.items.field_types(ty, 0);
                    if self.unsized_adt(ty) {
                        return self.tail(&ts);
                    }
                    // A last field of a type parameter stays last, so the others are where
                    // they are whatever its type (`rc.dyn.1`).
                    let pin = def.variants[0]
                        .fields
                        .last()
                        .is_some_and(|f| matches!(f.ty, Ty::Param(..)));
                    if pin && !def.repr_c {
                        let n = ts.len();
                        let head = self.fields(&ts[..n - 1])?;
                        return self.pinned(head, &ts[n - 1]);
                    }
                    let c = def.repr_c;
                    self.fields_in(&ts, c)
                }
            }
            t => match scalar_of(t, word)? {
                Some(c) => Ok(scalar(c, None)),
                None => Ok(empty()),
            },
        }
    }

    /// Whether `ty` is a struct whose last field is a `dyn` (or such a struct), so it has no
    /// size of its own and a pointer to it is wide (`rc.dyn.1`).
    pub fn unsized_adt(&self, ty: &Ty) -> bool {
        unsized_adt(self.items, ty)
    }

    /// Fields `head` laid out, then `last` after them, at the next offset its alignment allows.
    fn pinned(&mut self, head: Layout, last: &Ty) -> Result<Layout, String> {
        let Shape::Fields(mut fs) = head.shape else {
            return Err("a struct's fields".to_string());
        };
        let l = self.of(last)?;
        let at = sized(u64::from(head.size), l.align)?;
        fs.push((at, last.clone()));
        let align = head.align.max(l.align);
        let niche = match (head.niche, l.niche) {
            (Some(a), Some(b)) if b.count > a.count => Some(Niche {
                offset: b.offset + at,
                ..b
            }),
            (Some(a), _) => Some(a),
            (None, Some(b)) => Some(Niche {
                offset: b.offset + at,
                ..b
            }),
            (None, None) => None,
        };
        Ok(Layout {
            size: sized(u64::from(at) + u64::from(l.size), align)?,
            align,
            niche,
            shape: Shape::Fields(fs),
        })
    }

    /// A struct of fields `ts` whose last one is unsized: the others laid out, the last where
    /// they end (aligned when the vtable gives its alignment).
    fn tail(&mut self, ts: &[Ty]) -> Result<Layout, String> {
        let n = ts.len();
        let head = self.fields(&ts[..n - 1])?;
        let Shape::Fields(mut fs) = head.shape else {
            return Err("a struct's fields".to_string());
        };
        fs.push((head.size, ts[n - 1].clone()));
        Ok(Layout {
            size: head.size,
            align: head.align,
            niche: None,
            shape: Shape::Tail(fs),
        })
    }

    /// The fields `ts` of a tuple or struct, reordered by alignment.
    fn fields(&mut self, ts: &[Ty]) -> Result<Layout, String> {
        self.fields_in(ts, false)
    }

    /// As [`Layouts::fields`]; `in_order` keeps the fields in the order written, as C does for a
    /// `#[repr(C)]` struct (`ffi.repr.1`), each at the next offset its alignment allows.
    fn fields_in(&mut self, ts: &[Ty], in_order: bool) -> Result<Layout, String> {
        let layouts = ts
            .iter()
            .map(|t| self.of(t))
            .collect::<Result<Vec<_>, _>>()?;
        let mut order: Vec<usize> = (0..ts.len()).collect();
        if !in_order {
            order.sort_by_key(|&i| std::cmp::Reverse(layouts[i].align));
        }
        let mut offsets = vec![0u32; ts.len()];
        let mut at = 0;
        let mut align = 1;
        for &i in &order {
            let l = &layouts[i];
            offsets[i] = sized(at, l.align)?;
            at = u64::from(offsets[i]) + u64::from(l.size);
            align = align.max(l.align);
        }
        // The roomiest niche among the fields.
        let niche = layouts
            .iter()
            .zip(&offsets)
            .filter_map(|(l, &off)| {
                l.niche.map(|n| Niche {
                    offset: n.offset + off,
                    ..n
                })
            })
            .max_by_key(|n| n.count);
        Ok(Layout {
            size: sized(at, align)?,
            align,
            niche,
            shape: Shape::Fields(offsets.into_iter().zip(ts.iter().cloned()).collect()),
        })
    }

    fn enumeration(&mut self, ty: &Ty, n: u32) -> Result<Layout, String> {
        let payloads: Vec<Layout> = (0..n)
            .map(|v| {
                let ts = self.items.field_types(ty, v);
                self.fields(&ts)
            })
            .collect::<Result<_, _>>()?;
        let fields_of = |l: &Layout, shift: u32| match &l.shape {
            Shape::Fields(fs) => fs.iter().map(|(o, t)| (o + shift, t.clone())).collect(),
            _ => Vec::new(),
        };
        if n <= 1 {
            let (size, align, niche) = payloads
                .first()
                .map_or((0, 1, None), |p| (p.size, p.align, p.niche));
            return Ok(Layout {
                size,
                align,
                niche,
                shape: Shape::Enum {
                    tag: Tag::None,
                    variants: payloads.iter().map(|p| fields_of(p, 0)).collect(),
                },
            });
        }
        // A niche: one variant with a payload, the others without, and room for them.
        let dataful: Vec<u32> = (0..n).filter(|&v| payloads[v as usize].size > 0).collect();
        if let [d] = dataful.as_slice()
            && let Some(niche) = payloads[*d as usize].niche
            && niche.count >= u128::from(n - 1)
        {
            let p = &payloads[*d as usize];
            let rest = Niche {
                first: niche.first + u128::from(n - 1),
                count: niche.count - u128::from(n - 1),
                ..niche
            };
            return Ok(Layout {
                size: p.size,
                align: p.align,
                niche: (rest.count > 0).then_some(rest),
                shape: Shape::Enum {
                    tag: Tag::Niche { dataful: *d, niche },
                    variants: payloads.iter().map(|p| fields_of(p, 0)).collect(),
                },
            });
        }
        // A tag, then the payload.
        let (tag_ty, tag_size, capacity) = if n <= 256 {
            (Scalar::I8, 1, 256u128)
        } else if n <= 65_536 {
            (Scalar::I16, 2, 65_536)
        } else {
            (Scalar::I32, 4, 1 << 32)
        };
        let payload_align = payloads.iter().map(|p| p.align).max().unwrap_or(1);
        let payload_size = payloads.iter().map(|p| p.size).max().unwrap_or(0);
        let start = align_up(tag_size, payload_align);
        let align = payload_align.max(tag_size);
        Ok(Layout {
            size: sized(u64::from(start) + u64::from(payload_size), align)?,
            align,
            niche: Some(Niche {
                offset: 0,
                ty: tag_ty,
                first: u128::from(n),
                count: capacity - u128::from(n),
            }),
            shape: Shape::Enum {
                tag: Tag::Direct {
                    offset: 0,
                    ty: tag_ty,
                },
                variants: payloads.iter().map(|p| fields_of(p, start)).collect(),
            },
        })
    }
}

fn empty() -> Layout {
    Layout {
        size: 0,
        align: 1,
        shape: Shape::Empty,
        niche: None,
    }
}

fn scalar(t: Scalar, niche: Option<(u128, u128)>) -> Layout {
    let size = t.bytes();
    Layout {
        size,
        align: size,
        shape: Shape::Scalar(t),
        niche: niche.map(|(first, count)| Niche {
            offset: 0,
            ty: t,
            first,
            count,
        }),
    }
}
