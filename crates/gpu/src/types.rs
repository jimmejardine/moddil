//! A kernel's types: what each Moddil type is in naga's IR, and how WGSL lays it out.
//!
//! [`Types`] owns the module's types while it is lowered, and makes each the first time it is
//! asked for: a scalar, a struct of its fields, an enum as a struct of its tag and every
//! variant's fields, an array, and a slice as its array, where it starts and its length.

use moddil_sema::Lang;
use std::collections::HashMap;
use std::num::NonZeroU32;

use moddil_sema::{Db, Def, ItemTree, Num, Program, Ty};
use naga::{ArraySize, Handle, Scalar, StructMember, Type, TypeInner, UniqueArena};

use crate::{U, body_of, closure_item};

/// A slice's members: its array (or, of the CPU's memory, which buffer), where in it the slice
/// starts, and how long it is.
pub(crate) const SLICE_DATA: u32 = 0;
pub(crate) const SLICE_START: u32 = 1;
pub(crate) const SLICE_LEN: u32 = 2;

pub(crate) struct Types<'a> {
    db: &'a dyn Db,
    program: Program,
    items: &'a ItemTree,
    arena: UniqueArena<Type>,
    /// Each Moddil type's naga type, or `None` for a type with no value (`()`).
    made: HashMap<Ty, Option<Handle<Type>>>,
    /// The type of a slice of each element type and capacity.
    slices: HashMap<(Ty, u32), Handle<Type>>,
}

impl<'a> Types<'a> {
    pub(crate) fn new(db: &'a dyn Db, program: Program, items: &'a ItemTree) -> Self {
        Types {
            db,
            program,
            items,
            arena: UniqueArena::new(),
            made: HashMap::new(),
            slices: HashMap::new(),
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
    pub(crate) fn wide(&mut self) -> Result<Handle<Type>, String> {
        let Some(Def::Adt(a)) = self.items.core_item("gpu", "WideInt") else {
            return Err("`core::gpu::WideInt`, for `int` in a kernel".to_string());
        };
        let t = Ty::Adt(a, "WideInt".into(), std::sync::Arc::from([]));
        self.ty(&t)?
            .ok_or_else(|| "a `WideInt` with no value".to_string())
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
    pub(crate) fn tile_shape(&self, t: &Ty) -> Result<(Ty, u32, u32), String> {
        let Ty::Adt(_, _, args) = self.plain(t) else {
            return Err(format!("`{t}` is not a tile"));
        };
        let len = |a: Option<&Ty>| match a {
            Some(Ty::Len(n)) => u32::try_from(*n).ok().filter(|n| *n > 0),
            _ => None,
        };
        match (args.first(), len(args.get(1)), len(args.get(2))) {
            (Some(p), Some(w), Some(h)) => Ok((p.clone(), w, h)),
            _ => Err(format!("a tile, `{t}`, whose size is not known")),
        }
    }

    /// The fields of struct (or tuple) `t`, by type.
    pub(crate) fn fields(&self, t: &Ty) -> Option<Vec<Ty>> {
        match self.plain(t) {
            Ty::Tuple(ts) => Some(ts.to_vec()),
            Ty::Adt(a, _, args) if self.items.adts[a as usize].variants.len() == 1 => Some(
                self.items.adts[a as usize].variants[0]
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
            Ty::Adt(a, _, args) if self.items.adts[a as usize].is_enum => Some(
                self.items.adts[a as usize]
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
    /// variant's fields.
    pub(crate) fn member(&self, t: &Ty, variant: Option<u32>, k: u32) -> Option<u32> {
        let plain = self.plain(t);
        match (variant, self.variants(&plain)) {
            (Some(v), Some(vs)) => {
                let before: usize = vs[..v as usize].iter().map(Vec::len).sum();
                Some(1 + before as u32 + k)
            }
            _ => self.fields(&plain).map(|_| k),
        }
    }

    /// The element type of `t` if it is a slice (behind borrows).
    pub(crate) fn slice_elem(&self, t: &Ty) -> Option<Ty> {
        match self.plain(t) {
            Ty::Slice(e) => Some((*e).clone()),
            _ => None,
        }
    }

    /// The naga type of a value of `t`, or `None` for `()`.
    pub(crate) fn ty(&mut self, t: &Ty) -> Result<Option<Handle<Type>>, String> {
        let t = self.plain(t);
        if let Some(h) = self.made.get(&t) {
            return Ok(*h);
        }
        let h = match &t {
            // No value; an error set's values are never made, as error edges are not taken.
            Ty::Unit | Ty::Never | Ty::Errors(_) => None,
            Ty::Int => Some(self.wide()?),
            Ty::Bool => Some(self.scalar(Scalar::BOOL)),
            Ty::Char => Some(self.scalar(Scalar::U32)),
            Ty::Num(n) => Some(self.scalar(match n {
                Num::F32 => Scalar::F32,
                Num::I8 | Num::I16 | Num::I32 => Scalar::I32,
                Num::U8 | Num::U16 | Num::U32 => Scalar::U32,
                _ => return Err(format!("a `{t}` in a kernel: no GPU has it")),
            })),
            // The tile: where it is.
            t if self.is_tile(t) => {
                let i = self.wide()?;
                Some(self.structure("Tile", vec![("x".into(), i), ("y".into(), i)]))
            }
            // `Simd` is the CPU's; a kernel's own lanes are its threads (`simd.type.1`).
            Ty::Adt(a, ..)
                if [self.items.lang(Lang::Simd), self.items.lang(Lang::Mask)]
                    .contains(&Some(*a)) =>
            {
                return Err(format!("a `{t}` in a kernel: `Simd` is for the CPU"));
            }
            Ty::Adt(a, ..) if self.items.adts[*a as usize].is_enum => Some(self.enum_ty(*a, &t)?),
            Ty::Adt(..) | Ty::Tuple(_) => self.struct_ty(&t)?,
            Ty::Array(elem, n) => Some(self.array_ty(&t, elem, n)?),
            // A `Vec`'s memory, the CPU's: a kernel has it from its parameters. A slice kept in
            // a value (an iterator's) is of it: one of an array is a local's (`slice`).
            Ty::Buf(_) | Ty::Slice(_) => Some(self.memory()),
            // A closure (`Tile::each`'s): its captures, the first parameter of its body.
            Ty::Closure(c) => {
                let item = closure_item(c).ok_or("a closure in a closure, in a kernel")?;
                let body = body_of(self.db, self.program, item)?;
                let env = body.locals.get(1).ok_or("a closure's captures")?.ty.clone();
                self.ty(&env)?
            }
            t => return Err(format!("a `{t}` in a kernel")),
        };
        self.made.insert(t, h);
        Ok(h)
    }

    /// Enum `t` (ADT `a`): a struct of its tag and every variant's fields.
    fn enum_ty(&mut self, a: u32, t: &Ty) -> Result<Handle<Type>, String> {
        let variants = self.variants(t).expect("an enum");
        let tag = self.scalar(Scalar::I32);
        let mut members = vec![("tag".to_string(), tag)];
        for (v, fs) in variants.iter().enumerate() {
            for (k, f) in fs.iter().enumerate() {
                members.push((format!("v{v}_{k}"), self.member_ty(f)?));
            }
        }
        let name = self.items.adts[a as usize].name.clone();
        Ok(self.structure(&name, members))
    }

    /// Struct or tuple `t`: a struct of its fields; one without fields has no value, as `()`.
    fn struct_ty(&mut self, t: &Ty) -> Result<Option<Handle<Type>>, String> {
        let fields = self
            .fields(t)
            .ok_or_else(|| format!("a `{t}` in a kernel"))?;
        let mut members = Vec::new();
        for (k, f) in fields.iter().enumerate() {
            members.push((format!("f{k}"), self.member_ty(f)?));
        }
        let name = match t {
            Ty::Adt(a, ..) => self.items.adts[*a as usize].name.clone(),
            _ => "Tuple".to_string(),
        };
        Ok((!members.is_empty()).then(|| self.structure(&name, members)))
    }

    /// The naga type of a field of type `f`, which must have a value.
    fn member_ty(&mut self, f: &Ty) -> Result<Handle<Type>, String> {
        self.ty(f)?
            .ok_or_else(|| format!("a field of type `{f}` in a kernel"))
    }

    /// Array type `t`, of `n` elements of type `elem`.
    fn array_ty(&mut self, t: &Ty, elem: &Ty, n: &Ty) -> Result<Handle<Type>, String> {
        let Ty::Len(n) = *n else {
            return Err(format!("an array of `{t}` in a kernel"));
        };
        let base = self
            .ty(elem)?
            .ok_or_else(|| format!("an array of `{elem}` in a kernel"))?;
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
    pub(crate) fn slice(&mut self, elem: &Ty, cap: u32) -> Result<Handle<Type>, String> {
        let key = (self.plain(elem), cap);
        if let Some(h) = self.slices.get(&key) {
            return Ok(*h);
        }
        let array = self
            .ty(&Ty::array(elem.clone(), Ty::Len(i64::from(cap))))?
            .ok_or_else(|| format!("a slice of `{elem}` in a kernel"))?;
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
