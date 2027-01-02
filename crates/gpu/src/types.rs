//! A kernel's types: what each Moddil type is in naga's IR, and how WGSL lays it out.
//!
//! [`Types`] owns the module's types while it is lowered, and makes each the first time it is
//! asked for: a scalar, a struct of its fields, an enum as a struct of its tag and every
//! variant's fields, an error of several types as which type it is and a value of each, an
//! array, a slice as its array, where it starts and its length, and a closure as what it
//! captures. A field with no value (a `()`, a closure that captures
//! nothing) is no member of its struct: [`Types::member`] says which member each field is.

use moddil_cast::Fit;
use moddil_mir::CompileError;
use std::collections::HashMap;
use std::num::NonZeroU32;

use moddil_sema::{AdtId, Def, ItemTree, LangType, Num, Ty};
use naga::{ArraySize, Handle, Scalar, StructMember, Type, TypeInner, UniqueArena};

use crate::U;

/// A slice's members: its array (or, of the CPU's memory, which buffer), where in it the slice
/// starts, and how long it is.
pub(crate) const SLICE_DATA: u32 = 0;
pub(crate) const SLICE_START: u32 = 1;
pub(crate) const SLICE_LEN: u32 = 2;

/// The member of an error set's value that says which type its error is of.
pub(crate) const ERROR_TYPE: u32 = 0;

pub(crate) struct Types<'a> {
    items: &'a ItemTree,
    arena: UniqueArena<Type>,
    /// Each Moddil type's naga type, or `None` for a type with no value (`()`).
    made: HashMap<Ty, Option<Handle<Type>>>,
    /// The type of a slice of each element type and capacity.
    slices: HashMap<(Ty, u32), Handle<Type>>,
    /// For each struct, tuple and enum made: which member of its naga struct each of its
    /// fields is, in order (an enum's: every variant's, in order), if it has a value. And for
    /// each error set, each of its member types.
    members: HashMap<Ty, Vec<Option<u32>>>,
}

impl<'a> Types<'a> {
    pub(crate) fn new(items: &'a ItemTree) -> Self {
        Types {
            items,
            arena: UniqueArena::new(),
            made: HashMap::new(),
            slices: HashMap::new(),
            members: HashMap::new(),
        }
    }

    /// The types made, for the module.
    pub(crate) fn finish(self) -> UniqueArena<Type> {
        self.arena
    }

    fn insert(&mut self, name: Option<String>, inner: TypeInner) -> Handle<Type> {
        self.arena.insert(Type { name, inner }, U)
    }

    pub(crate) fn scalar(&mut self, s: Scalar) -> Handle<Type> {
        self.insert(None, TypeInner::Scalar(s))
    }

    /// A vector of three `u32`s: a built-in's.
    pub(crate) fn u32_triple(&mut self) -> Handle<Type> {
        self.insert(
            None,
            TypeInner::Vector {
                size: naga::VectorSize::Tri,
                scalar: Scalar::U32,
            },
        )
    }

    /// A buffer of words, as long as the host makes it.
    pub(crate) fn words(&mut self) -> Handle<Type> {
        let base = self.scalar(Scalar::U32);
        self.insert(
            None,
            TypeInner::Array {
                base,
                size: ArraySize::Dynamic,
                stride: 4,
            },
        )
    }

    /// An array of `n` words.
    pub(crate) fn fixed_words(&mut self, n: NonZeroU32) -> Handle<Type> {
        let base = self.scalar(Scalar::U32);
        self.insert(
            None,
            TypeInner::Array {
                base,
                size: ArraySize::Constant(n),
                stride: 4,
            },
        )
    }

    /// A buffer of words written atomically.
    pub(crate) fn atomic_words(&mut self) -> Handle<Type> {
        let base = self.insert(None, TypeInner::Atomic(Scalar::U32));
        self.insert(
            None,
            TypeInner::Array {
                base,
                size: ArraySize::Dynamic,
                stride: 4,
            },
        )
    }

    /// A `Buf`, or a slice of one: memory of the CPU's (`gpu.memory.1`). Which buffer it is in,
    /// where in it the slice starts and how long it is, in elements: a slice's members
    /// ([`SLICE_START`], [`SLICE_LEN`]), with the buffer's number for its array.
    pub(crate) fn memory(&mut self) -> Handle<Type> {
        let u = self.scalar(Scalar::U32);
        let i = self.scalar(Scalar::I32);
        self.structure(
            "Memory",
            vec![("buffer".into(), u), ("start".into(), i), ("len".into(), i)],
        )
    }

    /// The naga type of `int`: `core::gpu::WideInt`, its two words.
    pub(crate) fn wide(&mut self) -> Result<Handle<Type>, CompileError> {
        let Some(Def::Adt(a)) = self.items.core_item("gpu", "WideInt") else {
            return Err(CompileError::unsupported(
                "`core::gpu::WideInt`, for `int` in a kernel",
            ));
        };
        let t = Ty::Adt(a, "WideInt".into(), std::sync::Arc::from([]));
        self.ty(&t)?
            .ok_or_else(|| CompileError::unsupported("a `WideInt` with no value"))
    }

    /// What says in a kernel that an error is of type `ty`.
    pub(crate) fn error_id(&self, ty: &Ty) -> u32 {
        moddil_layout::error_id(self.items, ty)
    }

    /// `t` with refinements as their bases and borrows as what they borrow: how a kernel holds a
    /// value of it.
    pub(crate) fn plain(&self, t: &Ty) -> Ty {
        match t {
            Ty::Ref(_, inner) => self.plain(inner),
            Ty::Refined(..) => self.plain(&self.items.base(t)),
            t => t.clone(),
        }
    }

    /// Whether `t` is `core::gpu::Tile` (`gpu.tile.1`): by its struct, not its name.
    pub(crate) fn is_tile(&self, t: &Ty) -> bool {
        matches!(self.plain(t), Ty::Adt(a, ..)
            if self.items.core_item("gpu", "Tile") == Some(Def::Adt(a)))
    }

    /// Tile type `t`'s pixel type, width and height.
    pub(crate) fn tile_shape(&self, t: &Ty) -> Result<(Ty, u32, u32), CompileError> {
        let Ty::Adt(_, _, args) = self.plain(t) else {
            return Err(CompileError::unsupported(format!("`{t}` is not a tile")));
        };
        let len = |a: Option<&Ty>| match a {
            Some(Ty::Len(n)) => u32::try_from(*n).ok().filter(|n| *n > 0),
            _ => None,
        };
        match (args.first(), len(args.get(1)), len(args.get(2))) {
            (Some(p), Some(w), Some(h)) => Ok((p.clone(), w, h)),
            _ => Err(CompileError::unsupported(format!(
                "a tile, `{t}`, whose size is not known"
            ))),
        }
    }

    /// The fields of struct (or tuple) `t`, by type.
    pub(crate) fn fields(&self, t: &Ty) -> Option<Vec<Ty>> {
        match self.plain(t) {
            Ty::Tuple(ts) => Some(ts.to_vec()),
            Ty::Adt(a, _, args) if self.items.adts[a].variants.len() == 1 => Some(
                self.items.adts[a].variants[0]
                    .fields
                    .iter()
                    .map(|f| f.ty.subst(&args))
                    .collect(),
            ),
            _ => None,
        }
    }

    /// Enum `t`'s variants' fields, by type.
    pub(crate) fn variants(&self, t: &Ty) -> Option<Vec<Vec<Ty>>> {
        match self.plain(t) {
            Ty::Adt(a, _, args) if self.items.adts[a].is_enum => Some(
                self.items.adts[a]
                    .variants
                    .iter()
                    .map(|v| v.fields.iter().map(|f| f.ty.subst(&args)).collect())
                    .collect(),
            ),
            _ => None,
        }
    }

    /// Which member of the naga struct field `k` of a value of type `t` is (of its variant
    /// `variant`, if a place has said which): an enum's members are its tag, then every
    /// variant's fields. `None` for a field with no value.
    pub(crate) fn member(
        &mut self,
        t: &Ty,
        variant: Option<u32>,
        k: u32,
    ) -> Result<Option<u32>, CompileError> {
        let plain = match self.plain(t) {
            Ty::Closure(c) => Ty::tuple(c.captures.to_vec()),
            plain => plain,
        };
        if self.ty(&plain)?.is_none() {
            return Ok(None);
        }
        // The tile is where it is: its `x` and `y`.
        if self.is_tile(&plain) && k < 2 {
            return Ok(Some(k));
        }
        let before = match (variant, self.variants(&plain)) {
            (Some(v), Some(vs)) => vs[..v as usize].iter().map(Vec::len).sum(),
            _ => 0,
        };
        let members = self.members.get(&plain);
        let member = members.and_then(|ms| ms.get(before + k as usize));
        member
            .copied()
            .ok_or_else(|| CompileError::unsupported(format!("a field of `{plain}`")))
    }

    /// The element type of `t` if it is a slice (behind borrows).
    pub(crate) fn slice_elem(&self, t: &Ty) -> Option<Ty> {
        match self.plain(t) {
            Ty::Slice(e) => Some((*e).clone()),
            _ => None,
        }
    }

    /// The naga type of a value of `t`, or `None` for `()`.
    pub(crate) fn ty(&mut self, t: &Ty) -> Result<Option<Handle<Type>>, CompileError> {
        let t = self.plain(t);
        if let Some(h) = self.made.get(&t) {
            return Ok(*h);
        }
        let h = match &t {
            Ty::Unit | Ty::Never => None,
            Ty::Errors(members) => Some(self.errors_ty(&t, members)?),
            Ty::Int => Some(self.wide()?),
            Ty::Bool => Some(self.scalar(Scalar::BOOL)),
            Ty::Char => Some(self.scalar(Scalar::U32)),
            Ty::Num(n) => Some(self.scalar(match n {
                Num::F32 => Scalar::F32,
                Num::I8 | Num::I16 | Num::I32 => Scalar::I32,
                Num::U8 | Num::U16 | Num::U32 => Scalar::U32,
                _ => {
                    return Err(CompileError::unsupported(format!(
                        "a `{t}` in a kernel: no GPU has it"
                    )));
                }
            })),
            // The tile: where it is.
            t if self.is_tile(t) => {
                let i = self.wide()?;
                Some(self.structure("Tile", vec![("x".into(), i), ("y".into(), i)]))
            }
            // A `String` is made and changed where there is memory to give it.
            Ty::Adt(a, ..) if self.items.lang(LangType::String) == Some(*a) => {
                return Err(CompileError::unsupported(
                    "a `String` in a kernel: a kernel only reads text, a `&str` of its \
                     parameters or a literal",
                ));
            }
            // `Simd` is the CPU's; a kernel's own lanes are its threads (`simd.type.1`).
            Ty::Adt(a, ..)
                if [
                    self.items.lang(LangType::Simd),
                    self.items.lang(LangType::Mask),
                ]
                .contains(&Some(*a)) =>
            {
                return Err(CompileError::unsupported(format!(
                    "a `{t}` in a kernel: `Simd` is for the CPU"
                )));
            }
            Ty::Adt(a, ..) if self.items.adts[*a].is_enum => Some(self.enum_ty(*a, &t)?),
            Ty::Adt(..) | Ty::Tuple(_) => self.struct_ty(&t)?,
            Ty::Array(elem, n) => Some(self.array_ty(&t, elem, n)?),
            // A `Vec`'s memory, the CPU's: a kernel has it from its parameters. A slice kept in
            // a value (an iterator's) is of it: one of an array is a local's (`slice`). Text
            // is its bytes, the parameters' or a literal's (`gpu.text.1`).
            Ty::Buf(_) | Ty::Slice(_) | Ty::Str => Some(self.memory()),
            // A closure: what it captures, the first parameter of its body, a tuple.
            Ty::Closure(c) => self.ty(&Ty::tuple(c.captures.to_vec()))?,
            // A kernel's code is specialised to concrete types (`gpu.kernel.2`): a GPU calls no
            // function by a value, so nothing there says which type a `dyn` holds.
            Ty::Dyn(..) => {
                return Err(CompileError::unsupported(format!(
                    "a `{t}` in a kernel: a kernel's code is for the types it names, and a \
                     `dyn` holds a value of a type known only when it runs; an enum holds \
                     values of several kinds"
                )));
            }
            t => return Err(CompileError::unsupported(format!("a `{t}` in a kernel"))),
        };
        self.made.insert(t, h);
        Ok(h)
    }

    /// An error of several types, `t`, one of `members` (`err.set.1`): which it is, the number
    /// of its struct or enum, and a value of each member that has one.
    fn errors_ty(&mut self, t: &Ty, members: &[Ty]) -> Result<Handle<Type>, CompileError> {
        let tag = self.scalar(Scalar::U32);
        let mut parts = vec![("type".to_string(), tag)];
        let mut which = Vec::new();
        for (k, m) in members.iter().enumerate() {
            let ty = self.ty(m)?;
            which.push(ty.map(|_| parts.len().fit::<u32>()));
            parts.extend(ty.map(|ty| (format!("e{k}"), ty)));
        }
        self.members.insert(t.clone(), which);
        Ok(self.structure("Errors", parts))
    }

    /// Which member of its naga struct member `k` of error set `t` is: `None` for one with no
    /// value.
    pub(crate) fn error_member(&mut self, t: &Ty, k: usize) -> Result<Option<u32>, CompileError> {
        let plain = self.plain(t);
        self.ty(&plain)?;
        let members = self.members.get(&plain);
        (members.and_then(|ms| ms.get(k)).copied())
            .ok_or_else(|| CompileError::unsupported(format!("a member of `{plain}`")))
    }

    /// Enum `t` (ADT `a`): a struct of its tag and every variant's fields.
    fn enum_ty(&mut self, a: AdtId, t: &Ty) -> Result<Handle<Type>, CompileError> {
        let variants = self.variants(t).expect("an enum");
        let tag = self.scalar(Scalar::I32);
        let mut members = vec![("tag".to_string(), tag)];
        let mut which = Vec::new();
        for (v, fs) in variants.iter().enumerate() {
            for (k, f) in fs.iter().enumerate() {
                let ty = self.ty(f)?;
                which.push(ty.map(|_| members.len().fit::<u32>()));
                members.extend(ty.map(|ty| (format!("v{v}_{k}"), ty)));
            }
        }
        self.members.insert(t.clone(), which);
        let name = self.items.adts[a].name.clone();
        Ok(self.structure(&name, members))
    }

    /// Struct or tuple `t`: a struct of its fields; one without fields has no value, as `()`.
    fn struct_ty(&mut self, t: &Ty) -> Result<Option<Handle<Type>>, CompileError> {
        let fields = self
            .fields(t)
            .ok_or_else(|| CompileError::unsupported(format!("a `{t}` in a kernel")))?;
        let mut members = Vec::new();
        let mut which = Vec::new();
        for (k, f) in fields.iter().enumerate() {
            let ty = self.ty(f)?;
            which.push(ty.map(|_| members.len().fit::<u32>()));
            members.extend(ty.map(|ty| (format!("f{k}"), ty)));
        }
        self.members.insert(t.clone(), which);
        let name = match t {
            Ty::Adt(a, ..) => self.items.adts[*a].name.clone(),
            _ => "Tuple".to_string(),
        };
        Ok((!members.is_empty()).then(|| self.structure(&name, members)))
    }

    /// Array type `t`, of `n` elements of type `elem`.
    fn array_ty(&mut self, t: &Ty, elem: &Ty, n: &Ty) -> Result<Handle<Type>, CompileError> {
        let Ty::Len(n) = *n else {
            return Err(CompileError::unsupported(format!(
                "an array of `{t}` in a kernel"
            )));
        };
        let base = self.ty(elem)?.ok_or_else(|| {
            CompileError::unsupported(format!("an array of `{elem}` in a kernel"))
        })?;
        let (size, align) = self.size_align(base);
        let len = u32::try_from(n)
            .ok()
            .and_then(NonZeroU32::new)
            .ok_or("an empty array in a kernel")?;
        Ok(self.insert(
            None,
            TypeInner::Array {
                base,
                size: ArraySize::Constant(len),
                stride: size.div_ceil(align) * align,
            },
        ))
    }

    /// A slice of `elem` whose array has `cap` elements: the array, where the slice starts in
    /// it, and its length ([`SLICE_DATA`], [`SLICE_START`], [`SLICE_LEN`]).
    pub(crate) fn slice(&mut self, elem: &Ty, cap: u32) -> Result<Handle<Type>, CompileError> {
        let key = (self.plain(elem), cap);
        if let Some(h) = self.slices.get(&key) {
            return Ok(*h);
        }
        let array = self
            .ty(&Ty::array(elem.clone(), Ty::Len(i64::from(cap))))?
            .ok_or_else(|| CompileError::unsupported(format!("a slice of `{elem}` in a kernel")))?;
        let i = self.scalar(Scalar::I32);
        let h = self.structure(
            "Slice",
            vec![
                ("data".into(), array),
                ("start".into(), i),
                ("len".into(), i),
            ],
        );
        self.slices.insert(key, h);
        Ok(h)
    }

    /// A struct of `members` (each a scalar or a struct of them), laid out as WGSL lays it out.
    fn structure(&mut self, name: &str, members: Vec<(String, Handle<Type>)>) -> Handle<Type> {
        let mut offset: u32 = 0;
        let mut align = 4;
        let mut ms = Vec::new();
        for (n, ty) in members {
            let (size, a) = self.size_align(ty);
            offset = offset.div_ceil(a) * a;
            ms.push(StructMember {
                name: Some(n),
                ty,
                binding: None,
                offset,
            });
            offset += size;
            align = align.max(a);
        }
        let span = offset.div_ceil(align) * align;
        self.insert(
            Some(name.to_string()),
            TypeInner::Struct { members: ms, span },
        )
    }

    fn size_align(&self, ty: Handle<Type>) -> (u32, u32) {
        match &self.arena[ty].inner {
            TypeInner::Struct { members, span } => {
                let a = members
                    .iter()
                    .map(|m| self.size_align(m.ty).1)
                    .max()
                    .unwrap_or(4);
                (*span, a)
            }
            TypeInner::Array {
                base,
                size: ArraySize::Constant(n),
                stride,
            } => (stride * n.get(), self.size_align(*base).1),
            _ => (4, 4),
        }
    }
}
