//! What is asked of the item tree: what a type is, what an item may do, and the prelude's items
//! the language itself refers to ([`ItemTree::lang`]). Each is an answer worked out from the
//! tree's data ([`super`]), and changes none of it.

use super::*;

macro_rules! lang {
    ($($key:ident = $name:literal,)*) => {
        /// A well-known item of the prelude: a trait, type, dimension or unit the language
        /// itself refers to ([`ItemTree::lang`]).
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Lang {
            $(
                #[doc = concat!("The prelude's `", $name, "`.")]
                $key,
            )*
        }

        impl Lang {
            /// Every key.
            pub const ALL: &[Lang] = &[$(Lang::$key,)*];

            /// The item's name in the prelude.
            pub fn name(self) -> &'static str {
                match self {
                    $(Lang::$key => $name,)*
                }
            }
        }
    };
}

lang! {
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
    Angle = "Angle",
    Rad = "rad",
    RadixText = "RadixText",
    Runtime = "Runtime",
    Option = "Option",
    Receiver = "Receiver",
    Result = "Result",
    Ordering = "Ordering",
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
    Range = "Range",
    RangeInclusive = "RangeInclusive",
    RangeFrom = "RangeFrom",
    Index = "Index",
    IndexMut = "IndexMut",
    Deref = "Deref",
    TagFields = "TagFields",
    DerefMut = "DerefMut",
    Box = "Box",
    Rc = "Rc",
    Weak = "Weak",
    StrPos = "StrPos",
    FromArrayLiteral = "FromArrayLiteral",
    FromDecimalLiteral = "FromDecimalLiteral",
    Debug = "Debug",
    Default = "Default",
    RefinementError = "RefinementError",
    Refined = "Refined",
    Number = "Number",
    ToRc = "ToRc",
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
                let name = &self.traits[tr.trait_ as usize].name;
                if let Some(why) = self.not_dyn(tr.trait_, true) {
                    return Some(format!("`{name}` cannot be an effect: {why}"));
                }
                let any = self
                    .supertraits_of(tr.trait_)
                    .iter()
                    .any(|&t| !self.traits[t as usize].methods.is_empty());
                (!any).then(|| format!("`{name}` has no methods, so it cannot be an effect"))
            }
            Ty::Adt(a, _, args) => {
                let def = &self.adts[*a as usize];
                // The prelude's `Runtime` is installed, as context data is (`task.runtime.1`).
                if def.src == Src::Prelude && Some(*a) != self.lang(Lang::Runtime) {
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
    pub fn not_dyn(&self, t: u32, shared: bool) -> Option<String> {
        // A stored closure's type fixes `FnOnce`'s associated types (`type.box.dyn.1`).
        if [Lang::Fn, Lang::FnMut, Lang::FnOnce]
            .iter()
            .any(|&n| self.lang(n) == Some(t))
        {
            return None;
        }
        for s in self.supertraits_of(t) {
            let def = &self.traits[s as usize];
            // A `#[selectable]` method's hidden members do not keep a trait from `dyn`
            // (`task.select.5`): their names are not ones a program writes, and a `select`
            // calls the receiver's through `dyn` only for the channel, whatever it carries.
            if let Some((a, _)) = def.assoc.iter().find(|(a, _)| !a.contains("::")) {
                return Some(format!("`{}` has an associated type, `{a}`", def.name));
            }
            for &m in &def.methods {
                let f = &self.fns[m as usize];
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
                let names_self = |t: &Ty| t.any(&|x| matches!(x, Ty::Param(0, _)));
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

    /// Trait `t` and its supertraits, transitively, each once.
    pub fn supertraits_of(&self, t: u32) -> Vec<u32> {
        let mut out = vec![t];
        let mut i = 0;
        while i < out.len() {
            for s in &self.traits[out[i] as usize].supertraits {
                if !out.contains(&s.trait_) {
                    out.push(s.trait_);
                }
            }
            i += 1;
        }
        out
    }

    /// The variant of struct or enum `adt`.
    pub fn variant(&self, adt: u32, variant: u32) -> &VariantDef {
        &self.adts[adt as usize].variants[variant as usize]
    }

    /// The value of the call at `range` of the file of module `module`, if it was evaluated
    /// before the program was collected (`generic.const.4`).
    pub(crate) fn call_value(
        &self,
        module: u32,
        range: TextRange,
    ) -> Option<Result<crate::Evaluated, String>> {
        let file = self.modules[module as usize].file?;
        self.length_calls
            .get(&(file, range.start, range.end))
            .cloned()
    }

    /// As [`ItemTree::call_value`], for a call in a length: its value is an `int`.
    pub(crate) fn call_length(&self, module: u32, range: TextRange) -> Option<Result<i64, String>> {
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
                let variants = self.adts[*a as usize].variants.len() as u32;
                (0..variants).any(|v| {
                    self.adts[*a as usize].variants[v as usize]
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
            Ty::Refined(t, _, args) => self.types[*t as usize].ty.subst(args),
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

    /// The default of function `f`'s parameter `k`, if it has one: its own, or, for a method of
    /// an impl of a trait, the trait's method's (`expr.call.default.1`).
    pub fn default_of(&self, f: u32, k: usize) -> Option<u32> {
        let sig = &self.fns[f as usize];
        if let Some(d) = sig.defaults.get(k).copied().flatten() {
            return Some(d);
        }
        let Container::Impl(i) = sig.container else {
            return None;
        };
        let t = self.impls[i as usize].trait_ref.as_ref()?.trait_;
        let m = self.traits[t as usize]
            .methods
            .iter()
            .copied()
            .find(|&m| self.fns[m as usize].name == sig.name)?;
        self.fns[m as usize].defaults.get(k).copied().flatten()
    }

    /// The type arguments of default `d` of a parameter of function `f`, called with type
    /// arguments `args` (`expr.call.default.1`): none where its type names no type parameter,
    /// those of `f`, or, where `d` is a trait's method's and `f` an impl's, the trait's: the
    /// impl's type, its trait's arguments and the method's own.
    pub fn default_args(&self, d: u32, f: u32, args: &[Ty]) -> Vec<Ty> {
        if self.fns[d as usize].generics.params.is_empty() {
            return Vec::new();
        }
        let sig = &self.fns[f as usize];
        if let Container::Impl(i) = sig.container
            && let imp = &self.impls[i as usize]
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

    /// The prelude item the language refers to by `key`: a trait's or a struct's or enum's
    /// index (a dimension's, a unit's). It is the prelude's own, so no item of a program is one,
    /// whatever its name: a type is the prelude's `Option` if it is `lang(Lang::Option)`.
    pub fn lang(&self, key: Lang) -> Option<u32> {
        match &self.lang {
            Some(ids) => Some(ids[key as usize]),
            None => self.lang_named(key),
        }
    }

    /// [`ItemTree::lang`] from the prelude's module's names: while the prelude itself is
    /// collected, when an item may not be there yet.
    fn lang_named(&self, key: Lang) -> Option<u32> {
        match self
            .modules
            .get(PRELUDE_MODULE as usize)?
            .items
            .get(key.name())?
            .def
        {
            Def::Trait(t) | Def::Adt(t) | Def::Dimension(t) | Def::Unit(t) => Some(t),
            _ => None,
        }
    }

    /// Finds each well-known item once, for [`ItemTree::lang`] to read: for the prelude's own
    /// tree, collected, which every program's starts as.
    pub(crate) fn index_lang(&mut self) {
        let ids = Lang::ALL.iter().map(|&key| {
            self.lang_named(key)
                .unwrap_or_else(|| panic!("the prelude has no `{}`", key.name()))
        });
        self.lang = Some(ids.collect());
    }

    /// Whether function `f` is a const item computed once, when compiling, and frozen into
    /// static data (`comptime.static.1`): one with no type parameters, its own or its impl's,
    /// and not a trait's, whose `Self` is not known.
    pub fn is_frozen_const(&self, f: u32) -> bool {
        let sig = &self.fns[f as usize];
        sig.is_const_item()
            && sig.generics.params.is_empty()
            && match sig.container {
                Container::Trait(_) => false,
                Container::Impl(k) => self.impls[k as usize].generics.params.is_empty(),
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
                let sig = &self.fns[f as usize];
                !sig.is_const_item()
                    && sig.generics.params.is_empty()
                    && match sig.container {
                        Container::Trait(_) => false,
                        Container::Impl(k) => self.impls[k as usize].generics.params.is_empty(),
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
        let plain = |f: u32| {
            let sig = &self.fns[f as usize];
            !sig.is_const_item() && !matches!(sig.container, Container::Trait(_))
        };
        // In a generic function, one value for each instance (`comptime.block.2`).
        self.freezes_blocks(item)
            || matches!(item, crate::Item::Fn(f) if plain(f))
            || (body.wrapper_args.contains(&e)
                && !ty.has_param()
                && matches!(item, crate::Item::Fn(f) if !self.fns[f as usize].is_const_item()))
    }

    /// Whether struct or enum `adt` is the prelude's `ExitCode` (`main.exit.1`).
    pub fn is_exit_code(&self, adt: u32) -> bool {
        self.lang(Lang::ExitCode) == Some(adt)
    }

    /// The built-in `core` mod: the last of the mods, whatever a program names its own.
    pub fn core_mod(&self) -> Option<u32> {
        (self.mods.len() as u32).checked_sub(1)
    }

    /// The name of module `m` if it is a module of the built-in `core` mod (`"os"` for
    /// `core::os`), whatever a program names its own mods and modules.
    pub fn core_module(&self, m: u32) -> Option<&str> {
        let module = &self.modules[m as usize];
        match module.path.as_slice() {
            [name] if Some(module.mod_) == self.core_mod() => Some(name),
            _ => None,
        }
    }

    /// What `name` is in module `module` of the built-in `core` mod
    /// (`core::cell::UnsafeCell`): the compiler's way to one of its items.
    pub fn core_item(&self, module: &str, name: &str) -> Option<Def> {
        let root = self.mods[self.core_mod()? as usize].root;
        let m = *self.modules[root as usize].children.get(module)?;
        Some(self.modules[m as usize].items.get(name)?.def)
    }

    /// The prelude's free function `name`, which the compiler calls for some forms
    /// (`debug_pretty` for `{x:#?}`).
    pub fn prelude_fn(&self, name: &str) -> Option<u32> {
        match self
            .modules
            .get(PRELUDE_MODULE as usize)?
            .items
            .get(name)?
            .def
        {
            Def::Fn(f) => Some(f),
            _ => None,
        }
    }

    /// The prelude trait `name`, as a trait with no arguments.
    pub fn lang_ref(&self, key: Lang) -> Option<TraitRef> {
        let t = self.lang(key)?;
        Some(TraitRef {
            trait_: t,
            name: key.name().into(),
            args: std::sync::Arc::from([]),
        })
    }

    /// Why a refinement does not have trait `t` from its base (`refine.base.1`), if it does
    /// not: the first function of the trait, or of one of its supertraits, whose values of
    /// the refinement could not all be asked its predicate (`refine.base.2`).
    pub fn not_inherited(&self, t: u32) -> Option<NotInherited> {
        let holds = |t: &Ty| t.any(&|t| matches!(t, Ty::Param(0, _)));
        let inside = |t: &Ty| t.any(&|t| matches!(t, Ty::Ref(true, to) if holds(to)));
        // What may borrow from a `&mut` argument, or hold what does: a `&mut` borrow, a
        // closure, or a type not known in the trait (an associated type, a type parameter
        // other than `Self`, a `dyn` value, an `impl Trait`).
        let view = |t: &Ty| match t {
            Ty::Param(i, _) => *i != 0,
            other => matches!(
                other,
                Ty::Ref(true, _)
                    | Ty::Closure(_)
                    | Ty::Anon(_)
                    | Ty::Dyn(..)
                    | Ty::Opaque(_)
                    | Ty::Assoc(_)
            ),
        };
        for tr in self.supertraits_of(t) {
            // The prelude's `ToRc` every type has by the prelude's one impl, whose `Rc` holds
            // the value it was given: an `Rc<X>` of an `X`.
            if self.lang(Lang::ToRc) == Some(tr) {
                continue;
            }
            for &m in &self.traits[tr as usize].methods {
                let sig = &self.fns[m as usize];
                let found = |why| {
                    Some(NotInherited {
                        trait_: tr,
                        func: m,
                        why,
                    })
                };
                // The borrows of what holds `Self` it is given to change.
                let lent: Vec<&Ty> = (sig.params.iter())
                    .filter_map(|p| match &p.ty {
                        Ty::Ref(true, to) if holds(to) => Some(&**to),
                        _ => None,
                    })
                    .collect();
                if sig.is_const_item() {
                    if holds(&sig.ret) {
                        return found(Unasked::Const);
                    }
                    continue;
                }
                // Its own bounds, after the trait's: one that names `Self` is checked for the
                // refinement, and the base's function runs with the base's.
                let of_trait = &self.traits[tr as usize].generics.preds;
                let named = sig.generics.preds.iter().any(|p| {
                    let own = !of_trait.contains(p)
                        && !(p.trait_ref.trait_ == tr && matches!(p.ty, Ty::Param(0, _)));
                    own && (names_self(&p.ty)
                        || p.trait_ref.args.iter().any(names_self)
                        || p.assoc.iter().any(|(_, t)| names_self(t)))
                });
                if named {
                    return found(Unasked::Bound);
                }
                if (sig.params.iter()).any(|p| !matches!(p.ty, Ty::Ref(..)) && inside(&p.ty)) {
                    return found(Unasked::Inside);
                }
                if !lent.is_empty() && self.holds_where(&sig.ret, &view) {
                    return found(Unasked::View);
                }
                let walked = (lent.into_iter().chain([&sig.ret, &sig.fails]))
                    .all(|t| self.selfs_reached(t, &mut Vec::new()));
                if !walked {
                    return found(Unasked::Unreached);
                }
                // What it is given, however it is: a `Self` there the walk could not reach
                // is one the function may put a base's value in, or be handed one through.
                if !(sig.params.iter()).all(|p| self.selfs_reached(&p.ty, &mut Vec::new())) {
                    return found(Unasked::Given);
                }
            }
        }
        None
    }

    /// Whether every `Self` a value of type `ty`, declared in a trait, holds is one the walk
    /// of `refine.base.2` reaches: in a tuple, an array, a slice, a `Buf`, a struct's or an
    /// enum's fields, behind a borrow, in a refinement's base or an error set's members. Not
    /// behind a raw pointer (an `Rc`), in a closure's, a `dyn` value's or a function
    /// pointer's types, an `impl Trait`, a packed struct, a type inside itself, a type
    /// argument no field holds (a channel's end, whose values the runtime keeps), or a cell
    /// changed through a shared borrow (a `Mutex<Self>`). (An associated type is its base's
    /// for a refinement, and holds none.)
    fn selfs_reached(&self, ty: &Ty, within: &mut Vec<Ty>) -> bool {
        if !ty.any(&|t| matches!(t, Ty::Param(0, _))) {
            return true;
        }
        match ty {
            Ty::Param(0, _) | Ty::Assoc(_) => true,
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
                let n = self.adts[*a as usize].variants.len() as u32;
                let held = (0..targs.len()).all(|i| {
                    if !targs[i].any(&|t| matches!(t, Ty::Param(0, _))) {
                        return true;
                    }
                    let probe: Vec<Ty> = (0..targs.len())
                        .map(|k| if k == i { targs[i].clone() } else { Ty::Unit })
                        .collect();
                    let probe = Ty::Adt(*a, name.clone(), probe.into());
                    (0..n).any(|v| {
                        (self.field_types(&probe, v).iter())
                            .any(|t| t.any(&|t| matches!(t, Ty::Param(0, _))))
                    })
                });
                if !held {
                    return false;
                }
                within.push(ty.clone());
                let variants = self.adts[*a as usize].variants.len() as u32;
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
    pub fn shares_state(&self, ty: &Ty) -> bool {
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
        let def = &self.types[*t as usize];
        let read: Vec<Ty> = (args.iter().enumerate())
            .map(|(i, a)| {
                let it = |t: &Ty| t.any(&|t| matches!(t, Ty::Param(j, _) if *j as usize == i));
                let asked = def.preds.iter().any(|p| {
                    it(&p.ty)
                        || p.trait_ref.args.iter().any(it)
                        || p.assoc.iter().any(|(_, t)| it(t))
                });
                if asked {
                    a.clone()
                } else {
                    Ty::Param(i as u32, "_".into())
                }
            })
            .collect();
        self.shares_state(&def.ty.subst(&read))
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
                    || [Lang::Sender, Lang::Receiver, Lang::Scope, Lang::Weak]
                        .into_iter()
                        .any(|key| self.lang(key) == Some(*a));
                if shared {
                    return true;
                }
                if self.lang(Lang::Rc) == Some(*a) {
                    return targs.iter().any(|t| self.shares_state_in(t, seen));
                }
                if seen.contains(ty) {
                    return false;
                }
                seen.push(ty.clone());
                let n = self.adts[*a as usize].variants.len() as u32;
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
    pub fn closure_bounds(&self, func: u32) -> Vec<(Ty, Vec<Seen>)> {
        let mut out = self.closure_bounds_written(func);
        let sig = &self.fns[func as usize];
        let Some(theirs) = self.declared_by(func) else {
            return out;
        };
        let declared = self.closure_bounds_written(theirs);
        let (ours, parent) = (
            sig.generics.parent,
            self.fns[theirs as usize].generics.parent,
        );
        for (ty, seen) in &mut out {
            let Ty::Param(i, _) = ty else { continue };
            let Some(own) = i.checked_sub(ours) else {
                continue;
            };
            let found =
                (declared.iter()).find(|(t, _)| matches!(t, Ty::Param(j, _) if *j == parent + own));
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
    fn closure_bounds_written(&self, func: u32) -> Vec<(Ty, Vec<Seen>)> {
        let mut out: Vec<(Ty, Vec<Seen>)> = Vec::new();
        for p in crate::traits::elaborate(self, &self.fns[func as usize].generics.preds) {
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
    fn declared_by(&self, func: u32) -> Option<u32> {
        let sig = &self.fns[func as usize];
        let Container::Impl(k) = sig.container else {
            return None;
        };
        let t = self.impls[k as usize].trait_ref.as_ref()?.trait_;
        (self.traits[t as usize].methods.iter().copied())
            .find(|&m| self.fns[m as usize].name == sig.name)
    }

    /// The types the bounds `preds` say hold no borrow: those bounded by `Owned`, or by a
    /// trait that has it as a supertrait.
    pub fn owned_by(&self, preds: &[Pred]) -> Vec<Ty> {
        let Some(owned) = self.lang(Lang::Owned) else {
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
    pub fn lent_item(&self, ty: &Ty) -> bool {
        matches!(ty, Ty::Assoc(a)
            if self.lang(Lang::Lender) == Some(a.trait_ref.trait_) && &*a.name == "Item")
    }

    /// Whether `ty` is a borrow of a scope's handle (`task.scope.2`).
    pub fn scope_handle(&self, ty: &Ty) -> bool {
        matches!(ty, Ty::Ref(_, to)
            if to.adt().is_some_and(|a| self.lang(Lang::Scope) == Some(a)))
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
    pub fn can_see(&self, vis: Vis, at: u32, from: u32) -> bool {
        self.visible(at, vis, from)
    }

    /// Whether module `m` is the prelude's or one of `core`'s: the two are one for what is
    /// private to them (`mod.vis.3`), since each is written with the other's parts.
    pub fn built_in(&self, m: u32) -> bool {
        let of = self.mod_of(m);
        of == PRELUDE_MOD || of as usize + 1 == self.mods.len()
    }

    /// The prelude's `String` (`text.string.1`), written in Moddil.
    pub fn string_ty(&self) -> Ty {
        match self.lang(Lang::String) {
            Some(a) => Ty::Adt(a, "String".into(), std::sync::Arc::from([])),
            None => Ty::Error,
        }
    }

    /// The method `name` of the prelude's inherent impl for a built-in type (`String::new`).
    pub fn builtin_method(&self, ty: &Ty, name: &str) -> Option<u32> {
        self.impls
            .iter()
            .filter(|i| i.trait_ref.is_none() && i.written_in() == Src::Prelude && i.self_ty == *ty)
            .flat_map(|i| i.methods.iter().copied())
            .find(|&m| self.fns[m as usize].name == name)
    }

    /// The lane count of `ty`, if it is the prelude's `Mask<N>` (`simd.mask.1`).
    pub fn mask_len(&self, ty: &Ty) -> Option<Ty> {
        let Ty::Adt(a, _, args) = ty else {
            return None;
        };
        (self.lang(Lang::Mask) == Some(*a))
            .then(|| args.first().cloned())
            .flatten()
    }

    /// The lane type of `ty`, if it is the prelude's `Simd<T, N>` (`simd.type.1`).
    pub fn simd_lane(&self, ty: &Ty) -> Option<Ty> {
        let Ty::Adt(a, _, args) = ty else {
            return None;
        };
        (self.lang(Lang::Simd) == Some(*a))
            .then(|| args.first().cloned())
            .flatten()
    }

    /// The prelude's inherent method `name` of the struct or enum `ty` is an instance of, with
    /// the type arguments it is called with: `Vec::as_slice` for a `Vec<int>`.
    pub fn inherent_method(&self, ty: &Ty, name: &str) -> Option<(u32, Vec<Ty>)> {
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
            .find(|&m| self.fns[m as usize].name == name)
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
        let def = &self.adts[*a as usize];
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
            Ty::Adt(a, _, args) if args.is_empty() && self.adts[*a as usize].packed => {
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
        matches!(ty, Ty::Adt(a, ..) if self.adts[*a as usize].packed)
    }

    /// The type a packed struct's bits are (`Packed::Bits`): the unsigned integer of their
    /// width, as wide as its fields together (`u1` for none).
    pub fn packed_bits(&self, ty: &Ty) -> Ty {
        let w = self.packed_width(ty).unwrap_or(0).max(1);
        match crate::ty::Num::odd(false, w as u8) {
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
            Ty::Refined(t, ..) => match self.types.get(*t as usize) {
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
                    Ty::Len(n) => (s.div_ceil(a) * a * n.max(0) as u64, a),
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
                let def = &self.adts[*a as usize];
                let shapes: Vec<(u64, u64)> = (0..def.variants.len() as u32)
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
fn names_self(ty: &Ty) -> bool {
    match ty {
        Ty::Param(0, _) => true,
        Ty::Assoc(a) if matches!(a.self_ty, Ty::Param(0, _)) => {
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
