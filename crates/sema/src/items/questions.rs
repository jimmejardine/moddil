//! What is asked of the item tree: what a type is, what an item may do, and the prelude's items
//! the language itself refers to ([`ItemTree::lang`]). Each is an answer worked out from the
//! tree's data ([`super`]), and changes none of it.

use super::*;
use crate::{FnId, ModId, ModuleId, ParamId, TraitId};
use moddil_cast::Fit;

/// A well-known item of the prelude, one the language itself refers to: what is asked for with
/// [`ItemTree::lang`], which gives the id its kind has.
pub trait Lang: Copy + Sized + 'static {
    /// The id of what it names.
    type Id: Copy;

    /// Every key.
    const ALL: &'static [Self];

    /// The item's name in the prelude.
    fn name(self) -> &'static str;

    /// What `def`, the item of that name, is.
    fn of(def: Def) -> Option<Self::Id>;

    /// The items found, by key.
    fn found(ids: &LangIds) -> &[Self::Id];

    /// Its place among the keys.
    fn place(self) -> usize;
}

/// The id of each well-known item, by its key.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct LangIds {
    traits: Vec<TraitId>,
    types: Vec<AdtId>,
}

macro_rules! lang {
    ($(#[$doc:meta])* $keys:ident, $kind:ident, $id:ident, $found:ident:
     $($key:ident = $name:literal,)*) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $keys {
            $(
                #[doc = concat!("The prelude's `", $name, "`.")]
                $key,
            )*
        }

        impl $keys {
            /// Every key.
            pub const ALL: &'static [$keys] = &[$($keys::$key,)*];

            /// The item's name in the prelude.
            pub fn name(self) -> &'static str {
                match self {
                    $($keys::$key => $name,)*
                }
            }
        }

        impl Lang for $keys {
            type Id = $id;

            const ALL: &'static [$keys] = $keys::ALL;

            fn name(self) -> &'static str {
                $keys::name(self)
            }

            fn of(def: Def) -> Option<$id> {
                match def {
                    Def::$kind(id) => Some(id),
                    _ => None,
                }
            }

            fn found(ids: &LangIds) -> &[$id] {
                &ids.$found
            }

            fn place(self) -> usize {
                self as usize
            }
        }
    };
}

lang! {
    /// A trait of the prelude the language itself refers to ([`ItemTree::lang`]).
    LangTrait, Trait, TraitId, traits:
    Invariant = "__Invariant",
    KeepsNothing = "KeepsNothing",
    Owned = "Owned",
    Packed = "Packed",
    Abandon = "Abandon",
    Alloc = "Alloc",
    Logger = "Logger",
    Tracer = "Tracer",
    Meter = "Meter",
    Into = "Into",
    Error = "Error",
    RadixText = "RadixText",
    Clone = "Clone",
    Copy = "Copy",
    PartialEq = "PartialEq",
    Eq = "Eq",
    PartialOrd = "PartialOrd",
    Ord = "Ord",
    Hash = "Hash",
    Add = "Add",
    Sub = "Sub",
    Mul = "Mul",
    Div = "Div",
    Rem = "Rem",
    Neg = "Neg",
    Not = "Not",
    Drop = "Drop",
    FnOnce = "FnOnce",
    FnMut = "FnMut",
    Fn = "Fn",
    Display = "Display",
    TextWrite = "TextWrite",
    Iterator = "Iterator",
    IntoIterator = "IntoIterator",
    Lender = "Lender",
    Index = "Index",
    IndexMut = "IndexMut",
    Deref = "Deref",
    TagFields = "TagFields",
    DerefMut = "DerefMut",
    FromArrayLiteral = "FromArrayLiteral",
    FromDecimalLiteral = "FromDecimalLiteral",
    Debug = "Debug",
    Default = "Default",
    Refined = "Refined",
    Number = "Number",
    SimdLane = "SimdLane",
    ToRc = "ToRc",
}

impl LangTrait {
    /// The traits no program implements (`item.impl.closed.1`): what the compiler or the prelude
    /// says of a type, which is relied on.
    const CLOSED: [LangTrait; 9] = [
        LangTrait::Number,
        LangTrait::SimdLane,
        LangTrait::RadixText,
        LangTrait::Packed,
        LangTrait::Refined,
        LangTrait::Owned,
        LangTrait::Fn,
        LangTrait::FnMut,
        LangTrait::FnOnce,
    ];

    /// The trait `t` of `tree`, if it is one of those.
    pub(crate) fn closed(tree: &ItemTree, t: TraitId) -> Option<LangTrait> {
        (Self::CLOSED.into_iter()).find(|&l| tree.lang(l) == Some(t))
    }

    /// Why no program implements it, for one of those.
    pub(crate) fn why_closed(self) -> &'static str {
        match self {
            LangTrait::Packed => {
                "each `#[repr(packed)]` struct implements `Packed`, derived, and nothing else may"
            }
            LangTrait::Refined => {
                "every refinement implements `Refined`, built in, and nothing else may"
            }
            LangTrait::Number => {
                "the integers and the floats implement `Number`, and nothing else may: the \
                 compiler converts between them (`num.convert.1`)"
            }
            LangTrait::SimdLane => {
                "the prelude's numbers of at most 64 bits implement `SimdLane`, and nothing else \
                 may: a `Simd`'s lanes are numbers the compiler has instructions for"
            }
            LangTrait::RadixText => {
                "the integers implement `RadixText`, and nothing else may: `{n:x}` writes an \
                 integer's digits; implement `Display` for the text of another type"
            }
            LangTrait::Owned => {
                "every type that holds no borrow implements `Owned`, built in, and nothing else \
                 may: no impl of it is written"
            }
            _ => {
                "the closures implement `Fn`, `FnMut` and `FnOnce`, built in, and nothing else \
                 may: give the type a method, and pass `|x| value.method(x)`"
            }
        }
    }
}

impl ItemTree {
    /// Whether `func` is called only in an `unsafe` block (`attr.unsafe.1`): it is marked
    /// `#[unsafe]`, or implements a trait's method that is (`Alloc::free`, `alloc.trait.2`).
    pub(crate) fn unsafe_to_call(&self, func: FnId) -> bool {
        let sig = &self.fns[func];
        let of_trait = || {
            let Container::Impl(k) = sig.container else {
                return None;
            };
            let t = self.impls[k].trait_ref.as_ref()?.trait_;
            let methods = &self.traits[t].methods;
            let method = methods.iter().find(|&&m| self.fns[m].name == sig.name)?;
            Some(self.fns[*method].unsafe_call)
        };
        sig.unsafe_call || of_trait().unwrap_or(false)
    }

    /// Why code of `module` may not implement the trait `t`, if that is unsafe code and its mod
    /// has no `unsafe` capability: a handler's promise to keep nothing past a call is not checked
    /// (`alloc.handler.2`), and an allocator gives memory compiled code writes to
    /// (`alloc.trait.1`).
    pub(crate) fn needs_unsafe(&self, t: TraitId, module: ModuleId) -> Option<String> {
        let is = |l: LangTrait| self.lang(l) == Some(t);
        let why = if is(LangTrait::KeepsNothing) {
            "`KeepsNothing` promises, unchecked, that a handler keeps nothing it is given \
             or allocates past a call, so it is implemented only in a mod whose manifest \
             lists the `unsafe` capability"
        } else if is(LangTrait::Alloc) {
            "an allocator gives memory the program writes to, so `Alloc` is implemented \
             only in a mod whose manifest lists the `unsafe` capability"
        } else {
            return None;
        };
        let caps = self.capabilities(module);
        let needed = [moddil_project::Capability::Unsafe];
        (!caps.has(needed[0])).then(|| format!("{why}: {}", caps.declaring(&needed)))
    }
}

lang! {
    /// A struct or an enum of the prelude the language itself refers to ([`ItemTree::lang`]).
    LangType, Adt, AdtId, types:
    Runtime = "Runtime",
    Option = "Option",
    Receiver = "Receiver",
    Result = "Result",
    Ordering = "Ordering",
    Range = "Range",
    RangeInclusive = "RangeInclusive",
    RangeFrom = "RangeFrom",
    Box = "Box",
    Rc = "Rc",
    Weak = "Weak",
    StrPos = "StrPos",
    RefinementError = "RefinementError",
    Trapped = "Trapped",
    String = "String",
    StringRepr = "StringRepr",
    Vec = "Vec",
    ExitCode = "ExitCode",
    Log = "Log",
    Simd = "Simd",
    Mask = "Mask",
    Secret = "Secret",
    Wrapping = "Wrapping",
    Round = "Round",
    UnitParseError = "UnitParseError",
    Scope = "Scope",
    Task = "Task",
    Sender = "Sender",
    Closed = "Closed",
}

impl ItemTree {
    /// Why `ty` cannot be an effect, if it cannot: an effect is a trait whose methods, its
    /// supertraits' included, all take `&self` and which can be used as `dyn` (there is at least
    /// one such method), or a struct or enum of the program without type parameters (context
    /// data).
    pub fn not_an_effect(&self, ty: &Ty) -> Option<String> {
        match ty {
            Ty::Error => None,
            Ty::Dyn(tr, _) => {
                let name = &self.traits[tr.trait_].name;
                if let Some(why) = self.not_dyn(tr.trait_, true) {
                    return Some(format!("`{name}` cannot be an effect: {why}"));
                }
                let any = self
                    .supertraits_of(tr.trait_)
                    .iter()
                    .any(|&t| !self.traits[t].methods.is_empty());
                (!any).then(|| format!("`{name}` has no methods, so it cannot be an effect"))
            }
            Ty::Adt(a, _, args) => {
                let def = &self.adts[*a];
                // The prelude's `Runtime` is installed, as context data is (`task.runtime.1`).
                if def.src == Src::Prelude && Some(*a) != self.lang(LangType::Runtime) {
                    Some(format!(
                        "`{}` is the prelude's: context data is a type of this program, so wrap \
                         it in one",
                        def.name
                    ))
                } else if !args.is_empty() {
                    Some(format!(
                        "`{ty}` is generic: context data is a type without type parameters, so \
                         wrap it in one"
                    ))
                } else {
                    None
                }
            }
            t => Some(format!(
                "`{t}` is not an effect: effects are traits, or structs and enums as context data"
            )),
        }
    }

    /// Why trait `t` cannot be used as `dyn Trait`, if it cannot: an associated type, or a
    /// method (its own or a supertrait's) that does not take `self` by borrow (by `&self` only,
    /// if `shared`), has type parameters of its own, or names `Self` other than as `self`.
    pub fn not_dyn(&self, t: TraitId, shared: bool) -> Option<String> {
        // A stored closure's type fixes `FnOnce`'s associated types (`type.box.dyn.1`).
        if [LangTrait::Fn, LangTrait::FnMut, LangTrait::FnOnce]
            .iter()
            .any(|&n| self.lang(n) == Some(t))
        {
            return None;
        }
        // A supertrait that is of `Self` (`trait Sub: Same<Self>`) is another trait for each
        // type: its methods take and give that type's values (`other: &T`).
        let own = TraitRef {
            trait_: t,
            name: self.traits[t].name.as_str().into(),
            args: (self.traits[t].generics.identity().into_iter().skip(1)).collect(),
        };
        let self_ty = Ty::Param(ParamId::SELF, "Self".into());
        for s in crate::traits::with_supertraits(self, &self_ty, &own) {
            if s.args.iter().any(names_self) {
                return Some(format!("its supertrait `{s}` names `Self`"));
            }
        }
        for s in self.supertraits_of(t) {
            let def = &self.traits[s];
            // A `#[selectable]` method's hidden members do not keep a trait from `dyn`
            // (`task.select.5`): their names are not ones a program writes, and a `select`
            // calls the receiver's through `dyn` only for the channel, whatever it carries.
            if let Some((a, _)) = def.assoc.iter().find(|(a, _)| !a.contains("::")) {
                return Some(format!("`{}` has an associated type, `{a}`", def.name));
            }
            for &m in &def.methods {
                let f = &self.fns[m];
                if f.select_part().is_some() {
                    continue;
                }
                let why = match f.self_kind {
                    None => Some("takes no `self`"),
                    Some(SelfKind::Value) => Some("takes `self` by value"),
                    Some(SelfKind::RefMut) if shared => Some("takes `&mut self`"),
                    _ => None,
                };
                let why = why.or_else(|| {
                    (f.generics.params.len() > f.generics.parent as usize)
                        .then_some("has type parameters")
                });
                // Each impl's result is a type of its own (`type.impl.ret.3`).
                let why = why
                    .or_else(|| matches!(f.ret, Ty::Opaque(_)).then_some("returns `impl Trait`"));
                let why = why.or_else(|| {
                    (f.params.iter().skip(1).any(|p| names_self(&p.ty)) || names_self(&f.ret))
                        .then_some("names `Self`")
                });
                if let Some(why) = why {
                    return Some(format!("its method `{}` {why}", f.name));
                }
            }
        }
        None
    }

    /// Whether each function of trait `t` and of its supertraits is a method, called on a
    /// value: none is called as the type's (`T::make()`), and no const is read of it.
    pub(crate) fn called_by_value(&self, t: TraitId) -> bool {
        (self.supertraits_of(t).into_iter())
            .flat_map(|s| &self.traits[s].methods)
            .all(|&m| self.fns[m].self_kind.is_some())
    }

    /// Whether trait `t` may be had by an error set whose members have it
    /// (`expr.closure.fails.2`): each method of it and of its supertraits is the member's the
    /// value called on is, so it names `Self` nowhere but as `self` (another `Self` could be
    /// of another member), and no associated type is, which each member has its own of.
    /// `Clone` gives back the member it was called on.
    pub(crate) fn chosen_by_self(&self, t: TraitId) -> bool {
        if self.lang(LangTrait::Clone) == Some(t) {
            return true;
        }
        self.called_by_value(t)
            && (self.supertraits_of(t).into_iter()).all(|s| {
                let def = &self.traits[s];
                def.assoc.is_empty()
                    && def.methods.iter().all(|&m| {
                        let f = &self.fns[m];
                        let rest = f.params.iter().skip(1).map(|p| &p.ty);
                        !rest.chain([&f.ret, &f.fails]).any(names_self)
                    })
            })
    }

    /// Whether `ty` holds an error set: itself, in its type arguments, or in a field of a struct or
    /// enum it names (`Kept<E>`, whose `error` is an `E | B`).
    pub(crate) fn holds_set(&self, ty: &Ty) -> bool {
        let set = |t: &Ty| matches!(t, Ty::Errors(_));
        ty.any(&|t| match t {
            Ty::Adt(a, ..) => {
                (self.adts[*a].variants.iter()).any(|v| v.fields.iter().any(|f| f.ty.any(&set)))
            }
            t => set(t),
        })
    }

    /// Gives `f` the members of each error set in `ty`, and in the types of the fields of what it
    /// names with type arguments (`Kept<E>`, whose `error` is an `E | B`), but those within `seen`.
    pub(crate) fn error_sets(&self, ty: &Ty, seen: &mut Vec<Ty>, f: &mut dyn FnMut(&[Ty])) {
        // A type that holds itself with ever more arguments goes no further than this.
        const TYPES: usize = 1000;
        let set = |t: &Ty| matches!(t, Ty::Errors(_)) && t.has_param();
        let in_fields = (self.adts.iter().flat_map(|a| &a.variants))
            .any(|v| v.fields.iter().any(|f| f.ty.any(&set)));
        let mut todo = vec![ty.clone()];
        while let Some(t) = todo.pop() {
            if seen.contains(&t) || seen.len() >= TYPES {
                continue;
            }
            match &t {
                Ty::Errors(ms) => f(ms),
                Ty::Adt(a, _, args) if in_fields && !args.is_empty() => {
                    for v in 0..self.adts[*a].variants.len() {
                        todo.extend(self.field_types(&t, v.fit::<u32>()));
                    }
                }
                _ => {}
            }
            let _ = t.map(&mut |x| {
                todo.push(x.clone());
                x.clone()
            });
            seen.push(t);
        }
    }

    /// Trait `t` and its supertraits, transitively, each once.
    pub fn supertraits_of(&self, t: TraitId) -> Vec<TraitId> {
        let mut out = vec![t];
        let mut i = 0;
        while i < out.len() {
            for s in &self.traits[out[i]].supertraits {
                if !out.contains(&s.trait_ref.trait_) {
                    out.push(s.trait_ref.trait_);
                }
            }
            i += 1;
        }
        out
    }

    /// The variant of struct or enum `adt`.
    pub fn variant(&self, adt: AdtId, variant: u32) -> &VariantDef {
        &self.adts[adt].variants[variant as usize]
    }

    /// The value of the call at `range` of the file of module `module`, if it was evaluated
    /// before the program was collected (`generic.const.4`).
    pub(crate) fn call_value(
        &self,
        module: ModuleId,
        range: TextRange,
    ) -> Option<Result<crate::Evaluated, String>> {
        let file = self.modules[module].file?;
        self.consts.call(file, range)
    }

    /// As [`ItemTree::call_value`], for a call in a length: its value is an `int`.
    pub(crate) fn call_length(
        &self,
        module: ModuleId,
        range: TextRange,
    ) -> Option<Result<i64, String>> {
        Some(self.call_value(module, range)?.and_then(|v| match v {
            crate::Evaluated::Int(n) => Ok(n),
            _ => Err("it is not an `int`".to_string()),
        }))
    }

    /// Whether `ty`, with its parameters given, has an array without a length
    /// (`generic.const.3`): an error where a length is, or a negative one, in it or in a field
    /// of a struct or enum in it.
    pub fn no_length(&self, ty: &Ty) -> bool {
        self.no_length_in(ty, true, &mut Vec::new())
    }

    /// As [`ItemTree::no_length`], for a type whose own errors were reported: only a negative
    /// length, or a struct's or enum's field without one.
    pub fn no_length_within(&self, ty: &Ty) -> bool {
        self.no_length_in(ty, false, &mut Vec::new())
    }

    fn no_length_in(&self, ty: &Ty, errors: bool, seen: &mut Vec<Ty>) -> bool {
        match ty {
            Ty::Error => errors,
            Ty::Array(_, n) if matches!(**n, Ty::Len(n) if n < 0) => true,
            Ty::Adt(a, _, args) => {
                if args.iter().any(|a| self.no_length_in(a, errors, seen)) {
                    return true;
                }
                if args.is_empty() || args.iter().any(|a| a.has_error()) || seen.contains(ty) {
                    return false;
                }
                seen.push(ty.clone());
                let variants = self.adts[*a].variants.len().fit::<u32>();
                (0..variants).any(|v| {
                    self.adts[*a].variants[v as usize]
                        .fields
                        .iter()
                        .zip(self.field_types(ty, v))
                        .any(|(f, t)| !f.ty.has_error() && self.no_length_in(&t, true, seen))
                })
            }
            t => {
                let mut found = false;
                let _ = t.map(&mut |x| {
                    found |= self.no_length_in(x, errors, seen);
                    x.clone()
                });
                found
            }
        }
    }

    /// The types of the fields of a variant of `ty` (a struct or enum with its arguments).
    pub fn field_types(&self, ty: &Ty, variant: u32) -> Vec<Ty> {
        match ty {
            // An associated type (`bits: T::Bits`) is the impl's, once `T` is known.
            Ty::Adt(a, _, args) => self
                .variant(*a, variant)
                .fields
                .iter()
                .map(|f| {
                    let t = f.ty.subst(args);
                    if t.any(&|x| matches!(x, Ty::Assoc(_))) {
                        crate::traits::Solver::new(self, &[]).deep(&t)
                    } else {
                        t
                    }
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The base of a refined type, or the type itself (`refine.base.1`).
    pub fn base(&self, ty: &Ty) -> Ty {
        match ty {
            Ty::Refined(t, _, args) => self.types[*t].ty.subst(args),
            t => t.clone(),
        }
    }

    /// A refined type as what its values are made of: its base, or for a refinement of a
    /// refinement its base's, down to a type that is none. Another type is itself.
    pub fn plain(&self, ty: &Ty) -> Ty {
        let mut t = self.base(ty);
        while matches!(t, Ty::Refined(..)) {
            t = self.base(&t);
        }
        t
    }

    /// The const that stands for const item `f` on a target whose pointers are 32 bits wide, if
    /// that is another (`num.limits.1`): `usize`'s and `isize`'s `MIN` and `MAX` in the prelude,
    /// each with its `__MIN_32` or `__MAX_32` beside it. MIR names `f`, whatever the target, and
    /// names the other once it is made for one.
    pub fn on_32_bits(&self, f: FnId) -> Option<FnId> {
        let sig = &self.fns[f];
        let Container::Impl(k) = sig.container else {
            return None;
        };
        let twin = match sig.name.as_str() {
            "MIN" => "__MIN_32",
            "MAX" => "__MAX_32",
            _ => return None,
        };
        let of = &self.impls[k];
        if !matches!(of.self_ty, Ty::Num(n) if n.is_pointer_sized()) {
            return None;
        }
        let mut beside = of.methods.iter().copied();
        beside.find(|&m| self.fns[m].name == twin)
    }

    /// The default of function `f`'s parameter `k`, if it has one: its own, or, for a method of
    /// an impl of a trait, the trait's method's (`expr.call.default.1`).
    pub fn default_of(&self, f: FnId, k: usize) -> Option<FnId> {
        let sig = &self.fns[f];
        if let Some(d) = sig.defaults.get(k).copied().flatten() {
            return Some(d);
        }
        let Container::Impl(i) = sig.container else {
            return None;
        };
        let t = self.impls[i].trait_ref.as_ref()?.trait_;
        let m = self.traits[t]
            .methods
            .iter()
            .copied()
            .find(|&m| self.fns[m].name == sig.name)?;
        self.fns[m].defaults.get(k).copied().flatten()
    }

    /// The type arguments of default `d` of a parameter of function `f`, called with type
    /// arguments `args` (`expr.call.default.1`): none where its type names no type parameter,
    /// those of `f`, or, where `d` is a trait's method's and `f` an impl's, the trait's: the
    /// impl's type, its trait's arguments and the method's own.
    pub fn default_args(&self, d: FnId, f: FnId, args: &[Ty]) -> Vec<Ty> {
        if self.fns[d].generics.params.is_empty() {
            return Vec::new();
        }
        let sig = &self.fns[f];
        if let Container::Impl(i) = sig.container
            && let imp = &self.impls[i]
            && let Some(t) = &imp.trait_ref
        {
            let own = args[sig.generics.parent as usize..].iter().cloned();
            return std::iter::once(imp.self_ty.subst(args))
                .chain(t.args.iter().map(|a| a.subst(args)))
                .chain(own)
                .collect();
        }
        args.to_vec()
    }

    /// The prelude's item `key`. `None` only while the prelude itself is collected, when an item
    /// may not be there yet.
    pub fn lang<K: Lang>(&self, key: K) -> Option<K::Id> {
        match &self.lang {
            Some(ids) => Some(K::found(ids)[key.place()]),
            None => self.lang_named(key),
        }
    }

    /// [`ItemTree::lang`] from the prelude's module's names: while the prelude itself is
    /// collected, when an item may not be there yet.
    fn lang_named<K: Lang>(&self, key: K) -> Option<K::Id> {
        K::of(self.prelude_def(key.name())?)
    }

    /// What `name` stands for in the prelude's module.
    fn prelude_def(&self, name: &str) -> Option<Def> {
        let module = self.modules.get(ModuleId::PRELUDE)?;
        module.items.get(name).map(|e| e.def)
    }

    /// The prelude's dimension `Angle`.
    pub(crate) fn angle(&self) -> Option<DimensionId> {
        match self.prelude_def("Angle")? {
            Def::Dimension(d) => Some(d),
            _ => None,
        }
    }

    /// The prelude's unit `rad`.
    pub(crate) fn radian(&self) -> Option<UnitId> {
        match self.prelude_def("rad")? {
            Def::Unit(u) => Some(u),
            _ => None,
        }
    }

    /// Finds each well-known item once, for [`ItemTree::lang`] to read: for the prelude's own
    /// tree, collected, which every program's starts as.
    pub(crate) fn index_lang(&mut self) {
        fn ids<K: Lang>(tree: &ItemTree) -> Vec<K::Id> {
            (K::ALL.iter())
                .map(|&key| {
                    tree.lang_named(key)
                        .unwrap_or_else(|| panic!("the prelude has no `{}`", key.name()))
                })
                .collect()
        }
        self.lang = Some(std::sync::Arc::new(LangIds {
            traits: ids::<LangTrait>(self),
            types: ids::<LangType>(self),
        }));
    }

    /// Whether function `f` is a const item computed once, when compiling, and frozen into
    /// static data (`comptime.static.1`): one with no type parameters, its own or its impl's,
    /// and not a trait's, whose `Self` is not known.
    pub fn is_frozen_const(&self, f: FnId) -> bool {
        let sig = &self.fns[f];
        sig.is_const_item()
            && sig.generics.params.is_empty()
            && match sig.container {
                Container::Trait(_) => false,
                Container::Impl(k) => self.impls[k].generics.params.is_empty(),
                _ => true,
            }
    }

    /// Whether the `const { }` blocks in the body of `item` (a function or test, or a closure
    /// in one) are computed once, when compiling (`comptime.block.2`): those of a test, or of a
    /// function without type parameters (its own or its impl's, and not a trait's) that is not a
    /// const item, whose initialiser is computed when compiling as a whole.
    pub fn freezes_blocks(&self, item: crate::Item) -> bool {
        match item.owner() {
            crate::Item::Test(_) => true,
            crate::Item::Fn(f) => {
                let sig = &self.fns[f];
                !sig.is_const_item()
                    && sig.generics.params.is_empty()
                    && match sig.container {
                        Container::Trait(_) => false,
                        Container::Impl(k) => self.impls[k].generics.params.is_empty(),
                        _ => true,
                    }
            }
            crate::Item::Closure(..) => false,
        }
    }

    /// Whether `const { }` block `e` of `body`, the body of `item`, of type `ty`, is computed
    /// once, when compiling: one of a body whose blocks are (`freezes_blocks`); in a generic
    /// function that is not a const item, nor a trait's, once for each instance
    /// (`comptime.block.2`); or a wrapper's argument
    /// (`attr.around.args.1`) of a function that is not a const item, whose type names none.
    pub fn freezes_block(
        &self,
        item: crate::Item,
        body: &crate::hir::Body,
        e: crate::hir::ExprId,
        ty: &Ty,
    ) -> bool {
        let plain = |f: FnId| {
            let sig = &self.fns[f];
            !sig.is_const_item() && !matches!(sig.container, Container::Trait(_))
        };
        // In a generic function, one value for each instance (`comptime.block.2`).
        self.freezes_blocks(item)
            || matches!(item, crate::Item::Fn(f) if plain(f))
            || (body.wrapper_args.contains(&e)
                && !ty.has_param()
                && matches!(item, crate::Item::Fn(f) if !self.fns[f].is_const_item()))
    }

    /// Whether struct or enum `adt` is the prelude's `ExitCode` (`main.exit.1`).
    pub fn is_exit_code(&self, adt: AdtId) -> bool {
        self.lang(LangType::ExitCode) == Some(adt)
    }

    /// The built-in `core` mod: the last of the mods, whatever a program names its own.
    pub fn core_mod(&self) -> Option<ModId> {
        self.mods.ids().next_back()
    }

    /// The name of module `m` if it is a module of the built-in `core` mod (`"os"` for
    /// `core::os`), whatever a program names its own mods and modules.
    pub fn core_module(&self, m: ModuleId) -> Option<&str> {
        let module = &self.modules[m];
        match module.path.as_slice() {
            [name] if Some(module.mod_) == self.core_mod() => Some(name),
            _ => None,
        }
    }

    /// What `name` is in module `module` of the built-in `core` mod
    /// (`core::cell::UnsafeCell`): the compiler's way to one of its items.
    pub fn core_item(&self, module: &str, name: &str) -> Option<Def> {
        let root = self.mods[self.core_mod()?].root;
        let m = *self.modules[root].children.get(module)?;
        Some(self.modules[m].items.get(name)?.def)
    }

    /// The prelude's free function `name`, which the compiler calls for some forms
    /// (`debug_pretty` for `{x:#?}`).
    pub fn prelude_fn(&self, name: &str) -> Option<FnId> {
        match self.modules.get(ModuleId::PRELUDE)?.items.get(name)?.def {
            Def::Fn(f) => Some(f),
            _ => None,
        }
    }

    /// The prelude trait `name`, as a trait with no arguments.
    pub fn lang_ref(&self, key: LangTrait) -> Option<TraitRef> {
        let t = self.lang(key)?;
        Some(TraitRef {
            trait_: t,
            name: key.name().into(),
            args: std::sync::Arc::from([]),
        })
    }

    /// What function `m` of trait `t`, as it is declared, does with a value of `Self` that a
    /// refinement's predicate could not be asked of where the function is its base's
    /// (`refine.base.1`), whatever the refinement is. What may still borrow such a value once
    /// the function returns is asked of the refinement ([`crate::Solver`]).
    pub(crate) fn unasked(&self, t: TraitId, m: FnId) -> Option<Unasked> {
        let holds = |t: &Ty| t.any(&|t| matches!(t, Ty::Param(ParamId::SELF, _)));
        let inside = |t: &Ty| t.any(&|t| matches!(t, Ty::Ref(true, to) if holds(to)));
        let sig = &self.fns[m];
        // Its own bounds, after the trait's: one that names `Self` beside a type parameter of
        // the function is met by what its caller gives for that, which the base's function is
        // not run with. (One that names `Self` alone is asked of the base: [`crate::Solver`].)
        let own = self.traits[t].generics.params.len();
        let named = self.own_bounds(t, m).any(|p| {
            let types = || {
                let args = p.trait_ref.args.iter();
                [&p.ty]
                    .into_iter()
                    .chain(args)
                    .chain(p.assoc.iter().map(|(_, t)| t))
            };
            let given = |t: &Ty| t.any(&|t| matches!(t, Ty::Param(i, _) if i.index() >= own));
            types().any(names_self) && types().any(given)
        });
        if named {
            return Some(Unasked::Bound);
        }
        if (sig.params.iter()).any(|p| !matches!(p.ty, Ty::Ref(..)) && inside(&p.ty)) {
            return Some(Unasked::Inside);
        }
        // What it makes, and what it is lent to change.
        let lent = sig.params.iter().filter_map(|p| match &p.ty {
            Ty::Ref(true, to) => Some(&**to),
            _ => None,
        });
        if !(lent.chain([&sig.ret, &sig.fails])).all(|t| self.selfs_reached(t, &mut Vec::new())) {
            return Some(Unasked::Unreached);
        }
        // What it is given, however it is: a `Self` there the walk could not reach is one the
        // function may put a base's value in, or be handed one through.
        (!(sig.params.iter()).all(|p| self.selfs_reached(&p.ty, &mut Vec::new())))
            .then_some(Unasked::Given)
    }

    /// The bounds function `m` of trait `t` has of its own, after the trait's.
    pub(crate) fn own_bounds(&self, t: TraitId, m: FnId) -> impl Iterator<Item = &Pred> {
        let of_trait = &self.traits[t].generics.preds;
        (self.fns[m].generics.preds.iter()).filter(move |p| {
            !of_trait.contains(p)
                && !(p.trait_ref.trait_ == t && matches!(p.ty, Ty::Param(ParamId::SELF, _)))
        })
    }

    /// Whether every `Self` a value of type `ty`, declared in a trait, holds is one the walk
    /// of `refine.base.2` reaches: in a tuple, an array, a slice, a `Buf`, a struct's or an
    /// enum's fields, behind a borrow, in a refinement's base or an error set's members. Not
    /// behind a raw pointer (an `Rc`), in a closure's, a `dyn` value's or a function
    /// pointer's types, an `impl Trait`, a packed struct, a type inside itself, a type
    /// argument no field holds (a channel's end, whose values the runtime keeps), or a cell
    /// changed through a shared borrow (a `Mutex<Self>`). (An associated type is its base's
    /// for a refinement, or the trait is not inherited, and holds none.)
    fn selfs_reached(&self, ty: &Ty, within: &mut Vec<Ty>) -> bool {
        if !ty.any(&|t| matches!(t, Ty::Param(ParamId::SELF, _))) {
            return true;
        }
        match ty {
            Ty::Param(ParamId::SELF, _) | Ty::Assoc(_) => true,
            Ty::Tuple(ts) => ts.iter().all(|t| self.selfs_reached(t, within)),
            Ty::Ref(_, t) | Ty::Array(t, _) | Ty::Slice(t) | Ty::Buf(t) => {
                self.selfs_reached(t, within)
            }
            Ty::Refined(..) => self.selfs_reached(&self.base(ty), within),
            Ty::Errors(members) => {
                (members.iter()).all(|m| m.adt().is_some() && self.selfs_reached(m, within))
            }
            Ty::Adt(a, name, targs) if !within.contains(ty) && !self.is_packed(ty) => {
                if self.core_item("cell", "UnsafeCell") == Some(Def::Adt(*a)) {
                    return false;
                }
                // Each argument that holds `Self` is one a field holds.
                let n = self.adts[*a].variants.len().fit::<u32>();
                let held = (0..targs.len()).all(|i| {
                    if !targs[i].any(&|t| matches!(t, Ty::Param(ParamId::SELF, _))) {
                        return true;
                    }
                    let probe: Vec<Ty> = (0..targs.len())
                        .map(|k| if k == i { targs[i].clone() } else { Ty::Unit })
                        .collect();
                    let probe = Ty::Adt(*a, name.clone(), probe.into());
                    (0..n).any(|v| {
                        (self.field_types(&probe, v).iter())
                            .any(|t| t.any(&|t| matches!(t, Ty::Param(ParamId::SELF, _))))
                    })
                });
                if !held {
                    return false;
                }
                within.push(ty.clone());
                let variants = self.adts[*a].variants.len().fit::<u32>();
                let all = (0..variants).all(|v| {
                    (self.field_types(ty, v).iter()).all(|t| self.selfs_reached(t, within))
                });
                within.pop();
                all
            }
            _ => false,
        }
    }

    /// Whether what a value of type `ty` reads as can change with no `&mut` borrow of the value
    /// (`refine.shared.1`): it holds, or borrows, a cell changed through a shared borrow (an
    /// `UnsafeCell`), a handle to what the runtime or another owner changes (a channel's end,
    /// a scope, a `Weak`), a raw pointer, or a value whose type is not known (a `dyn` value, a
    /// closure, an `impl Trait`). An `Rc` of what holds none of them does not: its value is
    /// changed only through a `&mut` borrow of the one `Rc` there is of it. A type parameter
    /// is not asked here.
    fn shares_state(&self, ty: &Ty) -> bool {
        self.shares_state_in(ty, &mut Vec::new())
    }

    /// Whether the generic refinement `ty` is, with its arguments, one of shared state
    /// ([`ItemTree::shares_state`]) that its predicate can read: in its base as written, or
    /// in an argument for a parameter with a bound. What nothing is asked of, the predicate
    /// only counts and moves (`NonEmpty<Box<dyn Handler>>`).
    pub fn refines_shared_state(&self, ty: &Ty) -> bool {
        let Ty::Refined(t, _, args) = ty else {
            return false;
        };
        let def = &self.types[*t];
        let read: Vec<Ty> = (args.iter().enumerate())
            .map(|(i, a)| {
                let it = |t: &Ty| t.any(&|t| matches!(t, Ty::Param(j, _) if j.index() == i));
                let asked = def.preds.iter().any(|p| {
                    it(&p.ty)
                        || p.trait_ref.args.iter().any(it)
                        || p.assoc.iter().any(|(_, t)| it(t))
                });
                if asked {
                    a.clone()
                } else {
                    Ty::Param(ParamId::new(i), "_".into())
                }
            })
            .collect();
        self.predicate_shares_state(def, &def.ty.subst(&read))
    }

    /// Whether what the predicate of the refinement `def` reads of its base, `base`, is shared
    /// state ([`ItemTree::shares_state`]): the base, or, where the predicate only reads fields
    /// of `self`, those fields. `false` if `def` is no refinement.
    pub(crate) fn predicate_shares_state(&self, def: &TypeDef, base: &Ty) -> bool {
        match def.refinement.as_ref().map(|r| &r.reads) {
            None => false,
            Some(None) => self.shares_state(base),
            Some(Some(paths)) => {
                (paths.iter()).any(|path| self.shares_state(&self.part_read(base, path)))
            }
        }
    }

    /// The type of the part of a `ty` that the fields `path` name: as far as each is a field the
    /// struct or tuple there holds by value. What a field of is not that (an `Rc`, whose field
    /// is its value's; a borrow) is read whole.
    fn part_read(&self, ty: &Ty, path: &[String]) -> Ty {
        let mut at = ty.clone();
        for name in path {
            let of = self.plain(&at);
            let next = match &of {
                Ty::Tuple(ts) => name.parse::<usize>().ok().and_then(|i| ts.get(i).cloned()),
                Ty::Adt(a, ..)
                    if !self.adts[*a].is_enum
                        && self.core_item("cell", "UnsafeCell") != Some(Def::Adt(*a)) =>
                {
                    let fields = self.adts[*a].variants.first().map(|v| &v.fields);
                    fields
                        .and_then(|fs| fs.iter().position(|f| f.name == *name))
                        .and_then(|i| self.field_types(&of, 0).get(i).cloned())
                }
                _ => None,
            };
            let Some(next) = next else { break };
            at = next;
        }
        at
    }

    fn shares_state_in(&self, ty: &Ty, seen: &mut Vec<Ty>) -> bool {
        match ty {
            Ty::Ptr(..) | Ty::Dyn(..) | Ty::Closure(_) | Ty::Anon(_) | Ty::Opaque(_) => true,
            Ty::Ref(_, t) | Ty::Array(t, _) | Ty::Slice(t) | Ty::Buf(t) | Ty::Quantity(t, _) => {
                self.shares_state_in(t, seen)
            }
            Ty::Tuple(ts) | Ty::Errors(ts) => ts.iter().any(|t| self.shares_state_in(t, seen)),
            Ty::Refined(..) => self.shares_state_in(&self.base(ty), seen),
            Ty::Adt(a, _, targs) => {
                let shared = self.core_item("cell", "UnsafeCell") == Some(Def::Adt(*a))
                    || [
                        LangType::Sender,
                        LangType::Receiver,
                        LangType::Scope,
                        LangType::Weak,
                    ]
                    .into_iter()
                    .any(|key| self.lang(key) == Some(*a));
                if shared {
                    return true;
                }
                if self.lang(LangType::Rc) == Some(*a) {
                    return targs.iter().any(|t| self.shares_state_in(t, seen));
                }
                if seen.contains(ty) {
                    return false;
                }
                seen.push(ty.clone());
                let n = self.adts[*a].variants.len().fit::<u32>();
                (0..n).any(|v| {
                    (self.field_types(ty, v).iter()).any(|t| self.shares_state_in(t, seen))
                })
            }
            _ => false,
        }
    }

    /// What function `func`, in its body, sees of the closures given for its type parameters:
    /// each type with a closure bound in scope, and what its bounds let a closure keep of each
    /// argument. Its callers give an impl's method what its trait's declaration asks, so there
    /// it is the trait's bounds that say it (`view.borrow.5`).
    pub fn closure_bounds(&self, func: FnId) -> Vec<(Ty, Vec<Seen>)> {
        let mut out = self.closure_bounds_written(func);
        let sig = &self.fns[func];
        let Some(theirs) = self.declared_by(func) else {
            return out;
        };
        let declared = self.closure_bounds_written(theirs);
        let (ours, parent) = (sig.generics.parent, self.fns[theirs].generics.parent);
        for (ty, seen) in &mut out {
            let Ty::Param(i, _) = ty else { continue };
            let Some(own) = i.index().checked_sub(ours as usize) else {
                continue;
            };
            let found = (declared.iter())
                .find(|(t, _)| matches!(t, Ty::Param(j, _) if j.index() == parent as usize + own));
            if let Some((_, theirs)) = found
                && theirs.len() == seen.len()
            {
                for (s, t) in seen.iter_mut().zip(theirs) {
                    s.keep = s.keep.max(t.keep);
                }
            }
        }
        out
    }

    /// [`ItemTree::closure_bounds`], by the bounds written on `func` alone.
    fn closure_bounds_written(&self, func: FnId) -> Vec<(Ty, Vec<Seen>)> {
        let mut out: Vec<(Ty, Vec<Seen>)> = Vec::new();
        for p in crate::traits::elaborate(self, &self.fns[func].generics.preds) {
            let Some(ts) = p.called_with(self) else {
                continue;
            };
            let seen = p.seen(self, ts);
            match out.iter_mut().find(|(t, _)| *t == p.ty) {
                Some((_, now)) if now.len() == seen.len() => {
                    *now = now.iter().zip(&seen).map(|(a, b)| a.meet(b)).collect();
                }
                Some(_) => {}
                None => out.push((p.ty.clone(), seen)),
            }
        }
        out
    }

    /// For a method of an impl of a trait, the trait's declaration of it.
    pub fn declared_by(&self, func: FnId) -> Option<FnId> {
        let sig = &self.fns[func];
        let Container::Impl(k) = sig.container else {
            return None;
        };
        let t = self.impls[k].trait_ref.as_ref()?.trait_;
        (self.traits[t].methods.iter().copied()).find(|&m| self.fns[m].name == sig.name)
    }

    /// The types the bounds `preds` say hold no borrow: those bounded by `Owned`, or by a
    /// trait that has it as a supertrait.
    pub fn owned_by(&self, preds: &[Pred]) -> Vec<Ty> {
        let Some(owned) = self.lang(LangTrait::Owned) else {
            return Vec::new();
        };
        crate::traits::elaborate(self, preds)
            .into_iter()
            .filter(|p| p.trait_ref.trait_ == owned)
            .map(|p| p.ty)
            .collect()
    }

    /// Whether `ty` is the item of a lender, `L::Item` for an `L: Lender` (`iter.lend.1`): a
    /// value that borrows the lender, lent to whatever is given it.
    fn lent_item(&self, ty: &Ty) -> bool {
        matches!(ty, Ty::Assoc(a)
            if self.lang(LangTrait::Lender) == Some(a.trait_ref.trait_) && &*a.name == "Item")
    }

    /// Whether `ty` is a borrow of a scope's handle (`task.scope.2`).
    pub fn scope_handle(&self, ty: &Ty) -> bool {
        matches!(ty, Ty::Ref(_, to)
            if to.adt().is_some_and(|a| self.lang(LangType::Scope) == Some(a)))
    }

    /// What the callers of a function see of a parameter it declares as `declared`
    /// ([`Seen`]).
    pub fn seen_as(&self, declared: &Ty) -> Seen {
        let view = |t: &Ty| self.is_view(t) || matches!(t, Ty::Opaque(_));
        let seen = match declared {
            // A lender's item is lent, and kept nowhere.
            item if self.lent_item(item) => Seen {
                passed: true,
                held: true,
                ..Seen::default()
            },
            // A borrow of a lender's item: what it points to is lent as the item is.
            Ty::Ref(m, to) => Seen {
                passed: true,
                held: view(to) || self.lent_item(to),
                keeps_passed: *m && (view(to) || self.owns_dyn(to)),
                keeps_held: self.may_take_borrow(to),
                alone: self.scope_handle(declared),
                ..Seen::default()
            },
            other => Seen {
                held: view(other),
                keeps_held: self.may_take_borrow(other),
                ..Seen::default()
            },
        };
        // What a closure may keep: what a type parameter's value holds, not what the bound
        // declares a borrow, or a holder of borrows.
        let keep = match (seen.passed, seen.held) {
            _ if seen.alone => Keep::No,
            (false, false) => Keep::Passed,
            (true, false) => Keep::Held,
            _ => Keep::No,
        };
        Seen { keep, ..seen }
    }

    /// Whether something with visibility `vis`, declared in module `at`, can be named in module
    /// `from` (`mod.vis.1`).
    pub fn can_see(&self, vis: Vis, at: ModuleId, from: ModuleId) -> bool {
        self.visible(at, vis, from)
    }

    /// Whether module `m` is the prelude's or one of `core`'s: the two are one for what is
    /// private to them (`mod.vis.3`), since each is written with the other's parts.
    pub fn built_in(&self, m: ModuleId) -> bool {
        let of = self.mod_of(m);
        of == ModId::PRELUDE || Some(of) == self.core_mod()
    }

    /// The prelude's `String` (`text.string.1`), written in Moddil.
    pub fn string_ty(&self) -> Ty {
        match self.lang(LangType::String) {
            Some(a) => Ty::Adt(a, "String".into(), std::sync::Arc::from([])),
            None => Ty::Error,
        }
    }

    /// The method `name` of the prelude's inherent impl for a built-in type (`String::new`).
    pub fn builtin_method(&self, ty: &Ty, name: &str) -> Option<FnId> {
        self.impls
            .iter()
            .filter(|i| i.trait_ref.is_none() && i.written_in() == Src::Prelude && i.self_ty == *ty)
            .flat_map(|i| i.methods.iter().copied())
            .find(|&m| self.fns[m].name == name)
    }

    /// The lane count of `ty`, if it is the prelude's `Mask<N>` (`simd.mask.1`).
    pub fn mask_len(&self, ty: &Ty) -> Option<Ty> {
        let Ty::Adt(a, _, args) = ty else {
            return None;
        };
        (self.lang(LangType::Mask) == Some(*a))
            .then(|| args.first().cloned())
            .flatten()
    }

    /// The lane type of `ty`, if it is the prelude's `Simd<T, N>` (`simd.type.1`).
    pub fn simd_lane(&self, ty: &Ty) -> Option<Ty> {
        let Ty::Adt(a, _, args) = ty else {
            return None;
        };
        (self.lang(LangType::Simd) == Some(*a))
            .then(|| args.first().cloned())
            .flatten()
    }

    /// Why the `Simd`s and `Mask`s in `ty` are none there can be, if one is not (`simd.type.1`):
    /// what is asked of them as written, of the types an instance has.
    pub fn lanes_unfit(&self, ty: &Ty) -> Option<String> {
        let why = std::cell::RefCell::new(None);
        ty.any(&|t| {
            if let Ty::Adt(a, _, args) = t
                && [LangType::Simd, LangType::Mask]
                    .into_iter()
                    .any(|l| self.lang(l) == Some(*a))
            {
                *why.borrow_mut() = args.iter().find_map(crate::resolve::lanes_unfit);
            }
            why.borrow().is_some()
        });
        why.into_inner()
    }

    /// The prelude's inherent method `name` of the struct or enum `ty` is an instance of, with
    /// the type arguments it is called with: `Vec::as_slice` for a `Vec<int>`.
    pub fn inherent_method(&self, ty: &Ty, name: &str) -> Option<(FnId, Vec<Ty>)> {
        let Ty::Adt(a, _, args) = ty else {
            return None;
        };
        self.impls
            .iter()
            .filter(|i| {
                i.trait_ref.is_none()
                    && i.written_in() == Src::Prelude
                    && i.self_ty.adt() == Some(*a)
            })
            .flat_map(|i| i.methods.iter().copied())
            .find(|&m| self.fns[m].name == name)
            .map(|m| (m, args.to_vec()))
    }

    /// Whether `ty` is one of C's types, as C functions and `#[export]` functions take and give
    /// them (`ffi.types.1`, `ffi.types.2`): a C scalar ([`ItemTree::is_c_scalar`]), or a
    /// `#[repr(C)]` struct, not generic, of C's types, by value.
    pub fn is_c_type(&self, ty: &Ty) -> bool {
        self.is_c_scalar(ty) || self.c_struct(ty, 0)
    }

    /// Whether `ty` is a C scalar: a sized number but the 128-bit ones and the 16-bit floats (whose
    /// C types not every compiler and target has), `int` (C's `int64_t`),
    /// `bool`, a raw pointer (to anything), or a C function pointer (`type.fnptr.1`), whose
    /// parameters and result are C's types.
    pub fn is_c_scalar(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Int | Ty::Bool | Ty::Ptr(..) => true,
            Ty::FnPtr(ps, r) => {
                ps.iter().all(|p| self.is_c_type(p)) && (**r == Ty::Unit || self.is_c_type(r))
            }
            Ty::Num(n) => !matches!(
                n,
                crate::Num::I128
                    | crate::Num::U128
                    | crate::Num::F16
                    | crate::Num::Bf16
                    | crate::Num::Odd { .. }
            ),
            Ty::Refined(..) => self.is_c_scalar(&self.base(ty)),
            _ => false,
        }
    }

    /// Whether `ty` is a `#[repr(C)]` struct, not generic, whose fields are C's types.
    fn c_struct(&self, ty: &Ty, depth: u32) -> bool {
        let Ty::Adt(a, _, args) = ty else {
            return false;
        };
        let def = &self.adts[*a];
        depth < 16
            && def.repr_c
            && args.is_empty()
            && def.variants.len() == 1
            && !def.variants[0].fields.is_empty()
            && def.variants[0]
                .fields
                .iter()
                .all(|f| self.is_c_scalar(&f.ty) || self.c_struct(&f.ty, depth + 1))
    }

    /// Whether struct `a` has invariants (`contract.invariant.1`).
    pub fn has_invariants(&self, a: AdtId) -> bool {
        let Some(tr) = self.lang(LangTrait::Invariant) else {
            return false;
        };
        (self.impls.iter()).any(|i| {
            i.self_ty.adt() == Some(a) && i.trait_ref.as_ref().is_some_and(|t| t.trait_ == tr)
        })
    }

    /// Whether a value of `ty`, one of C's types, that C gives by value is asked something
    /// where it is taken (`ffi.refine.1`): it is of a refinement, or a struct that has
    /// invariants or holds such a value.
    pub fn asked_of_c(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Refined(..) => true,
            Ty::Adt(a, ..) => {
                self.has_invariants(*a)
                    || (self.field_types(ty, 0).iter()).any(|f| self.asked_of_c(f))
            }
            _ => false,
        }
    }

    /// The type of a value that C, given or giving a `ty`, could leave breaking a predicate or
    /// an invariant with nothing asked (`ffi.refine.2`): one of a refinement, or a struct with
    /// invariants, behind a pointer C can write through (a `*mut`), or any pointer if C
    /// `gives` it. Only what C can see into counts: a number, an array or a `#[repr(C)]`
    /// struct. What else a pointer points to C holds and does not write.
    pub fn unasked_of_c(&self, ty: &Ty, gives: bool) -> Option<Ty> {
        self.unasked_by_value(ty, gives, &mut Vec::new())
    }

    fn unasked_by_value(&self, ty: &Ty, gives: bool, seen: &mut Vec<(Ty, bool)>) -> Option<Ty> {
        match ty {
            Ty::Ptr(m, to) => self.unasked_behind(to, gives || *m, seen),
            // C may call it, or be what it calls.
            Ty::FnPtr(ps, r) => {
                (ps.iter().chain([&**r])).find_map(|t| self.unasked_by_value(t, true, seen))
            }
            Ty::Adt(a, ..) if self.adts[*a].repr_c => {
                (self.field_types(ty, 0).iter()).find_map(|f| self.unasked_by_value(f, gives, seen))
            }
            _ => None,
        }
    }

    fn unasked_behind(&self, ty: &Ty, written: bool, seen: &mut Vec<(Ty, bool)>) -> Option<Ty> {
        match ty {
            Ty::Refined(..) if written => Some(ty.clone()),
            Ty::Ptr(..) | Ty::FnPtr(..) => self.unasked_by_value(ty, written, seen),
            Ty::Array(t, _) | Ty::Slice(t) => self.unasked_behind(t, written, seen),
            Ty::Adt(a, ..) if self.adts[*a].repr_c => {
                if written && self.has_invariants(*a) {
                    return Some(ty.clone());
                }
                let at = (ty.clone(), written);
                if seen.contains(&at) {
                    return None;
                }
                seen.push(at);
                (self.field_types(ty, 0).iter()).find_map(|f| self.unasked_behind(f, written, seen))
            }
            _ => None,
        }
    }

    /// Whether values of `ty` are copied rather than moved, with no bounds in scope.
    pub fn is_copy(&self, ty: &Ty) -> bool {
        crate::traits::Solver::new(self, &[]).is_copy(ty)
    }

    /// The width in bits of `ty` as a field of a `#[repr(packed)]` struct (`num.packed.1`): an
    /// integer's width, a `bool`'s 1, a packed struct's fields' together; `None` for a type a
    /// packed struct cannot hold.
    pub fn packed_width(&self, ty: &Ty) -> Option<u32> {
        self.packed_width_depth(ty, 0)
    }

    fn packed_width_depth(&self, ty: &Ty, depth: u32) -> Option<u32> {
        if depth > 32 {
            return None;
        }
        match ty {
            Ty::Int => Some(64),
            Ty::Bool => Some(1),
            Ty::Num(n) if !n.is_float() && !n.is_pointer_sized() => Some(n.bits()),
            Ty::Adt(a, _, args) if args.is_empty() && self.adts[*a].packed => {
                let mut w = 0;
                for f in self.field_types(ty, 0) {
                    w += self.packed_width_depth(&f, depth + 1)?;
                }
                Some(w)
            }
            _ => None,
        }
    }

    /// Where each field of packed struct `ty` is (`num.packed.1`): its lowest bit and its
    /// width, in order from the lowest bits.
    pub fn packed_fields(&self, ty: &Ty) -> Vec<(u32, u32)> {
        let mut at = 0;
        self.field_types(ty, 0)
            .iter()
            .map(|f| {
                let w = self.packed_width(f).unwrap_or(0);
                at += w;
                (at - w, w)
            })
            .collect()
    }

    /// Whether `ty` is a `#[repr(packed)]` struct.
    pub fn is_packed(&self, ty: &Ty) -> bool {
        matches!(ty, Ty::Adt(a, ..) if self.adts[*a].packed)
    }

    /// The type a packed struct's bits are (`Packed::Bits`): the unsigned integer of their
    /// width, as wide as its fields together (`u1` for none).
    pub fn packed_bits(&self, ty: &Ty) -> Ty {
        let w = self.packed_width(ty).unwrap_or(0).max(1);
        // One too wide for any has been reported.
        match u8::try_from(w)
            .ok()
            .and_then(|w| crate::ty::Num::odd(false, w))
        {
            Some(n) => Ty::Num(n),
            None => match w {
                8 => Ty::Num(crate::ty::Num::U8),
                16 => Ty::Num(crate::ty::Num::U16),
                32 => Ty::Num(crate::ty::Num::U32),
                64 => Ty::Num(crate::ty::Num::U64),
                _ => Ty::Num(crate::ty::Num::U128),
            },
        }
    }

    /// The size and alignment of `ty` in bytes, as the `Copy` cap counts them: `int` and borrows
    /// are 8, `bool` 1, `()` 0; tuples and structs lay their fields out in order, each at a
    /// multiple of its alignment, rounded up to the largest alignment; an enum is an 8-byte tag
    /// followed by its largest variant. A type parameter counts as nothing. This is the count
    /// the language gives the cap (`own.copy.derive.1`), the same on every target; how a value
    /// sits in memory is `moddil-layout`'s to say.
    pub fn size_of(&self, ty: &Ty) -> (u64, u64) {
        self.size_of_depth(ty, 0)
    }

    /// The size and alignment of fields laid out in order, each at a multiple of its alignment,
    /// rounded up to the largest.
    fn fields_layout(&self, fields: &[Ty], depth: u32) -> (u64, u64) {
        let mut size: u64 = 0;
        let mut align: u64 = 1;
        for f in fields {
            let (s, a) = self.size_of_depth(f, depth + 1);
            size = size.div_ceil(a) * a;
            size += s;
            align = align.max(a);
        }
        (size.div_ceil(align) * align, align)
    }

    fn size_of_depth(&self, ty: &Ty, depth: u32) -> (u64, u64) {
        let layout = |fields: &[Ty]| -> (u64, u64) { self.fields_layout(fields, depth) };
        if depth > 32 {
            return (0, 1);
        }
        // A packed struct is the integer of its bits (`num.packed.1`).
        if self.is_packed(ty) {
            return self.size_of_depth(&self.packed_bits(ty), depth + 1);
        }
        match ty {
            Ty::Refined(t, ..) => match self.types.get(*t) {
                Some(_) => self.size_of_depth(&self.base(ty), depth + 1),
                None => (0, 1),
            },
            Ty::Int | Ty::Ref(..) | Ty::Ptr(..) | Ty::FnPtr(..) => (8, 8),
            // An odd width takes its storage's room (`num.types.3`).
            Ty::Num(n) => match n.storage() {
                Some(s) => {
                    let b = u64::from(s.bits() / 8);
                    (b, b)
                }
                None => (8, 8),
            },
            Ty::Bool => (1, 1),
            Ty::Char => (4, 4),
            // A `Buf` is a pointer, a length and a capacity.
            Ty::Buf(_) => (24, 8),
            Ty::Array(t, n) => {
                let (s, a) = self.size_of_depth(t, depth + 1);
                match **n {
                    Ty::Len(n) => (s.div_ceil(a) * a * n.max(0).cast_unsigned(), a),
                    _ => (0, a),
                }
            }
            Ty::Quantity(b, _) => self.size_of_depth(b, depth + 1),
            Ty::Str
            | Ty::Slice(_)
            | Ty::Len(_)
            | Ty::LenSum(_)
            | Ty::LenOp(_)
            | Ty::Value(_)
            | Ty::Units(_)
            | Ty::Unit
            | Ty::Never
            | Ty::Error
            | Ty::Param(..)
            | Ty::Opaque(_)
            | Ty::Assoc(_)
            | Ty::Infer(_)
            | Ty::Dyn(..)
            | Ty::Errors(_) => (0, 1),
            Ty::Closure(c) => layout(&c.captures),
            Ty::Anon(a) => layout(&a.captures()),
            Ty::Tuple(ts) => layout(ts),
            Ty::Adt(a, _, _) => {
                let def = &self.adts[*a];
                let shapes: Vec<(u64, u64)> = (0..def.variants.len().fit::<u32>())
                    .map(|v| layout(&self.field_types(ty, v)))
                    .collect();
                if def.is_enum {
                    let payload = shapes.iter().map(|s| s.0).max().unwrap_or(0);
                    (8 + payload.div_ceil(8) * 8, 8)
                } else {
                    shapes.first().copied().unwrap_or((0, 1))
                }
            }
        }
    }
}

/// The largest a `Copy` type may be, in bytes: one cache line.
pub(crate) const COPY_CAP: u64 = 64;

/// Whether `ty`, written in a trait, names `Self` other than as the type an associated type
/// is of (`Self::Item`, which is the base's for a refinement).
pub(crate) fn names_self(ty: &Ty) -> bool {
    match ty {
        Ty::Param(ParamId::SELF, _) => true,
        Ty::Assoc(a) if matches!(a.self_ty, Ty::Param(ParamId::SELF, _)) => {
            a.trait_ref.args.iter().any(names_self)
        }
        Ty::Param(..) => false,
        other => {
            let mut found = false;
            let _ = other.map(&mut |t| {
                found |= names_self(t);
                t.clone()
            });
            found
        }
    }
}
