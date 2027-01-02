//! The items of a program and their signatures: the prelude's, the file's, and those its derives
//! expand to. [`item_tree`](crate::item_tree) builds them (`collect.rs`).

use moddil_cast::Fit;
use moddil_project::Capabilities;
use moddil_syntax::TextRange;

use crate::ids::{
    AdtId, DimensionId, FileId, FnId, IdVec, ImplId, ModId, ModuleId, ParamId, TestId, TraitId,
    TypeId, UnitId,
};
use crate::ty::TraitRef;
use crate::{Diagnostic, Ty};

mod consts;
mod questions;

pub(crate) use consts::ConstValues;
pub(crate) use questions::{COPY_CAP, names_self};
pub use questions::{Lang, LangIds, LangTrait, LangType};

/// Where an item's source is.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum Src {
    /// The prelude (`reference/2027/prelude/`).
    Prelude,
    /// A file of the program, by its index.
    File(FileId),
    /// The impls the derives of the prelude and the file expand to.
    Derived,
}

impl Src {
    /// The file, if the source is one.
    pub fn file(self) -> Option<FileId> {
        match self {
            Src::File(f) => Some(f),
            _ => None,
        }
    }

    /// Whether the source is one of the program's files.
    pub fn is_file(self) -> bool {
        matches!(self, Src::File(_))
    }
}

/// A program's items: of each kind the prelude's first, with the impls derived for them, then
/// the files', then those derived for the files'. Items refer to each other by index.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub struct ItemTree {
    /// What the program is checked for (`comptime.target.1`), which decides the types and
    /// items `if const` chooses; `None` in the base, which has none.
    pub target: Option<moddil_syntax::target::Target>,
    /// The functions, including methods of traits and impls, in source order.
    pub fns: IdVec<FnId, FnSig>,
    /// The values of its const items.
    pub(crate) consts: ConstValues,
    /// The structs and enums.
    pub adts: IdVec<AdtId, AdtDef>,
    /// The `type` items: aliases and refinements.
    pub types: IdVec<TypeId, TypeDef>,
    /// The `dimension` items (`unit.dim.1`).
    pub dimensions: IdVec<DimensionId, DimensionDef>,
    /// The `unit` items (`unit.decl.1`).
    pub units: IdVec<UnitId, UnitDef>,
    /// Whether a type the program's files write has a unit in it: if not, erasing units
    /// (`unit.erase.1`) changes nothing.
    pub has_quantities: bool,
    /// The traits.
    pub traits: IdVec<TraitId, TraitDef>,
    /// The impls.
    pub impls: Impls,
    /// The program's tests, in the order of its files.
    pub tests: IdVec<TestId, TestSig>,
    /// The modules: the prelude's first ([`ModuleId::PRELUDE`]), then each mod's.
    pub modules: IdVec<ModuleId, ModuleDef>,
    /// The mods, in the program's order: the first is the one being built.
    pub mods: IdVec<ModId, ModDef>,
    /// Problems found in the items' headers, in the program's files.
    pub diagnostics: Vec<Diagnostic>,
    /// Problems found in the prelude and its derived impls, which a correct prelude has none of.
    pub hidden: Vec<Diagnostic>,
    /// The index of each well-known item of the prelude, by its [`Lang`] key: there once the
    /// prelude is collected ([`ItemTree::index_lang`]).
    lang: Option<std::sync::Arc<LangIds>>,
    /// What was asked of its types ([`ItemTree::held`]).
    #[serde(skip)]
    pub(crate) held: crate::held::Memo,
}

/// How many items of each kind a tree holds: the items collected after it was so are those
/// from these indexes on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub(crate) fns: usize,
    pub(crate) adts: usize,
    pub(crate) types: usize,
    pub(crate) traits: usize,
    pub(crate) impls: usize,
}

impl ItemTree {
    /// The most types one walk of what a type holds looks into, each once: more than the
    /// types of a program, each of which is looked into once for every walk. Past it a walk
    /// gives its cautious answer.
    pub(crate) const WALKED: usize = 1 << 20;

    /// The largest type, in the types it is written with, that a walk of what a type holds
    /// looks into. A type that holds itself with ever larger arguments, the one way to hold
    /// types without end, is refused where it is declared (`item.struct.recursive.2`), and
    /// a walk of it ends here with its cautious answer.
    pub(crate) const SIZED: usize = 1024;

    /// `ty` as a message names it: a hidden struct by what code names it by, a wrapped
    /// function's arguments as `f::Args` (`attr.around.args.1`), which is that struct at the
    /// function's parameters' types.
    #[must_use]
    pub fn named(&self, ty: &Ty) -> Ty {
        match ty {
            Ty::Adt(a, _, _) if self.adts[*a].shown.is_some() => {
                let shown = self.adts[*a].shown.as_deref().unwrap_or_default();
                Ty::Adt(*a, shown.into(), std::sync::Arc::new([]))
            }
            t => t.map(&mut |x| self.named(x)),
        }
    }

    /// How many items of each kind the tree holds.
    pub(crate) fn counts(&self) -> Counts {
        Counts {
            fns: self.fns.len(),
            adts: self.adts.len(),
            types: self.types.len(),
            traits: self.traits.len(),
            impls: self.impls.len(),
        }
    }
}

/// Who can name an item (`modules.md`: Three visibility levels).
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum Vis {
    /// Its own module only: the default.
    Private,
    /// Every module of its mod: `pub(mod)`.
    Mod,
    /// Every mod: `pub`.
    Pub,
}

/// What a name in a module stands for.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum Def {
    /// A free function.
    Fn(FnId),
    /// A struct or enum.
    Adt(AdtId),
    /// A `type` item: an alias or a refinement.
    Type(TypeId),
    /// A trait.
    Trait(TraitId),
    /// A variant named on its own (`Some`): its enum and index.
    Variant(AdtId, u32),
    /// A module.
    Module(ModuleId),
    /// A `dimension` item (`unit.dim.1`).
    Dimension(DimensionId),
    /// A `unit` item (`unit.decl.1`).
    Unit(UnitId),
}

/// A name a module declares: its item, who can name it, and where it is declared.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    /// What it stands for.
    pub def: Def,
    /// Who can name it.
    pub vis: Vis,
    /// Where it is declared.
    pub range: TextRange,
}

/// A `use` of one name: `use mod::a::b as c;` imports `b` as `c`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Import {
    /// The name it brings in.
    pub name: String,
    /// The path it names, each segment with where it is.
    pub path: Vec<(String, TextRange)>,
    /// Who can name it through this module: a `pub use` re-exports it.
    pub vis: Vis,
    /// Where the imported name is written.
    pub range: TextRange,
    /// Whether it is a glob import of a prelude module (`use a::prelude::*`, `mod.use.glob.1`),
    /// which brings in each name the module has; its `name` is then `*`.
    pub glob: bool,
}

/// A module: a file of a mod, or a directory of them, or the prelude.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ModuleDef {
    /// The mod it belongs to ([`ModId::PRELUDE`] for the prelude).
    pub mod_: ModId,
    /// Its path in its mod (empty for the root module).
    pub path: Vec<String>,
    /// Its file, if it has one (a directory of modules may not).
    pub file: Option<FileId>,
    /// Whether it is an executable's main module.
    pub exe: bool,
    /// The items it declares, by name.
    pub items: std::collections::BTreeMap<String, Entry>,
    /// Its imports.
    pub imports: Vec<Import>,
    /// The modules inside it, by name.
    pub children: std::collections::BTreeMap<String, ModuleId>,
    /// Its placement, if it is a component (`#![component(server)]`, `dist.component.1`): the
    /// modules inside it are part of it.
    pub component: Option<Placement>,
}

impl ModuleDef {
    /// A module of mod `mod_` at `path` in it, with nothing in it yet.
    pub(crate) fn new(mod_: ModId, path: Vec<String>) -> ModuleDef {
        ModuleDef {
            mod_,
            path,
            file: None,
            exe: false,
            items: std::collections::BTreeMap::new(),
            imports: Vec::new(),
            children: std::collections::BTreeMap::new(),
            component: None,
        }
    }
}

/// Where a component runs (`dist.component.1`).
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum Placement {
    /// A browser or app: a user's machine, which the other placements do not trust.
    Client,
    /// A service that answers requests.
    Server,
    /// A service that does work given it, answering no outside request.
    Worker,
    /// A service at the network's edge, near its users.
    Edge,
    /// A node of a network of equals, each both client and server.
    Peer,
}

impl Placement {
    /// Every placement, in order.
    pub const ALL: [Placement; 5] = [
        Placement::Client,
        Placement::Server,
        Placement::Worker,
        Placement::Edge,
        Placement::Peer,
    ];

    /// The placement written `name`.
    pub fn named(name: &str) -> Option<Placement> {
        Placement::ALL.into_iter().find(|p| p.name() == name)
    }

    /// Its name as written.
    pub fn name(self) -> &'static str {
        match self {
            Placement::Client => "client",
            Placement::Server => "server",
            Placement::Worker => "worker",
            Placement::Edge => "edge",
            Placement::Peer => "peer",
        }
    }
}

/// A mod: its name, root module and dependencies.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ModDef {
    /// Its name.
    pub name: String,
    /// Its root module (`mod`).
    pub root: ModuleId,
    /// The mods it depends on, by the name it calls them.
    pub deps: std::collections::BTreeMap<String, ModId>,
    /// Whether it is a stub, whose functions may be signatures only (`mod.stub.1`).
    pub stub: bool,
    /// The capabilities its manifest declares (`mod.caps.1`).
    pub capabilities: Capabilities,
    /// The values of its configuration (`comptime.config.1`).
    pub config: Vec<(String, moddil_syntax::target::ConfigValue)>,
}

/// A type parameter.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct GenericParam {
    /// Its name.
    pub name: String,
    /// Where it is declared.
    pub range: TextRange,
    /// Whether it is a const parameter (`const N: int`), whose arguments are lengths
    /// ([`Ty::Len`]) rather than types.
    pub konst: bool,
    /// For a const parameter, the type of its values (`generic.const.5`): `int`, `bool`,
    /// `char`, `&str` or an enum without type parameters; `None` while an enum's is not known.
    pub const_ty: Option<Ty>,
    /// Its default (`generic.default.1`), a type parameter of a trait, struct or enum only: the
    /// type an argument left out is, which may name the parameters before it and `Self`.
    pub default: Option<Ty>,
    /// Whether it is a unit parameter (`unit.param.1`): one written in a unit (`f64[U]`), whose
    /// arguments are units ([`Ty::Units`]) rather than types.
    pub unit: bool,
    /// The dimension a function's unit parameter is bounded by (`fn f<U: Length>`,
    /// `unit.param.3`): each unit given for it is of that dimension.
    pub dim: Option<crate::units::Dim>,
}

/// The type parameters an item can name, and the bounds on them.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub struct Generics {
    /// The parameters: the enclosing impl's or trait's first (a trait's start with `Self`),
    /// then the item's own.
    pub params: Vec<GenericParam>,
    /// How many of `params` belong to the enclosing impl or trait.
    pub parent: u32,
    /// The bounds: `<T: Clone>`, `where` clauses, and in a trait, `Self: Trait`.
    pub preds: Vec<Pred>,
}

impl Generics {
    /// The parameters as types: `[T, U]`.
    pub fn identity(&self) -> Vec<Ty> {
        self.params
            .iter()
            .enumerate()
            .map(|(i, p)| Ty::Param(ParamId::new(i), p.name.as_str().into()))
            .collect()
    }
}

/// A bound: `ty` implements `trait_ref`, with some of its associated types fixed
/// (`T: Add<Output = int>`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Pred {
    /// The type bounded.
    pub ty: Ty,
    /// The trait.
    pub trait_ref: TraitRef,
    /// Associated types fixed by the bound: their index in the trait, and the type.
    pub assoc: Vec<(u32, Ty)>,
    /// For a closure bound, the control effects it lists (`with suspend`): the bounded closure's
    /// are then its caller's, not where it is written (`expr.closure.control.1`).
    pub control: Control,
    /// For a closure bound of a function: of each argument with a `from`, its place among them
    /// and the function's parameters it borrows from, so that the closure may keep it
    /// (`view.borrow.6`).
    pub from: Vec<(u32, Vec<u32>)>,
    /// Where the bound is written.
    pub range: TextRange,
}

/// What a function belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Container {
    /// Nothing: a free function.
    Free,
    /// An impl, by index.
    Impl(ImplId),
    /// A trait, by index.
    Trait(TraitId),
}

/// What the callers of a function see of one of its parameters, by the type its signature
/// declares for it (`view.borrow.2`): the trait's, for an impl's method, and the bound's, for
/// a closure. A borrow the signature declares is **lent**: its callers may make it for the
/// call alone. A borrow in a value of a type the signature does not know (a type parameter,
/// `Self`) is the caller's to keep track of.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    /// It is declared a borrow (`&T`, `&mut T`): the borrow itself is lent.
    pub passed: bool,
    /// What it holds, or what the borrow it is points to holds, is declared to hold borrows
    /// (a view, a `Vec<&int>`): those are lent too.
    pub held: bool,
    /// It is declared a `&mut` borrow of a type that holds borrows: its callers take what it
    /// points to to keep what the other arguments borrow.
    pub keeps_passed: bool,
    /// What it holds is declared to hold such a `&mut` borrow.
    pub keeps_held: bool,
    /// For a closure's parameter: what of it the closure may keep in what it captured
    /// (`view.borrow.6`).
    pub keep: Keep,
    /// It is a borrow of a scope's handle, which a closure is lent for the call alone
    /// whatever its result's type: neither its result nor its error holds it
    /// (`task.scope.2`).
    pub alone: bool,
}

/// What a closure may keep of an argument, in what it captured (`view.borrow.6`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Keep {
    /// Nothing.
    #[default]
    No,
    /// What it holds: what the borrow passed points to holds.
    Held,
    /// That, and the borrow passed.
    Passed,
}

impl Seen {
    /// What those who rely on either of `self` and `other` see: a closure that does only what
    /// this permits does only what each of them does.
    #[must_use]
    pub fn meet(&self, other: &Seen) -> Seen {
        Seen {
            passed: self.passed || other.passed,
            held: self.held || other.held,
            keeps_passed: self.keeps_passed && other.keeps_passed,
            keeps_held: self.keeps_held && other.keeps_held,
            keep: self.keep.min(other.keep),
            alone: self.alone || other.alone,
        }
    }
}

impl Pred {
    /// What a closure bound declares of its closure's parameters, of types `params`, as the
    /// bound writes them.
    pub fn seen(&self, items: &ItemTree, params: &[Ty]) -> Vec<Seen> {
        (params.iter().enumerate())
            .map(|(i, t)| {
                let seen = items.seen_as(t);
                if self.from.iter().any(|(a, _)| *a == i.fit::<u32>()) && !seen.alone {
                    return Seen {
                        keep: Keep::Passed,
                        ..seen
                    };
                }
                seen
            })
            .collect()
    }

    /// The types a closure bound calls its closure with. `None` for another trait's bound.
    fn called_with(&self, items: &ItemTree) -> Option<&[Ty]> {
        let closure = [LangTrait::Fn, LangTrait::FnMut, LangTrait::FnOnce]
            .into_iter()
            .any(|l| items.lang(l) == Some(self.trait_ref.trait_));
        match self.trait_ref.args.first() {
            Some(Ty::Tuple(ts)) if closure => Some(ts),
            Some(Ty::Unit) | None if closure => Some(&[]),
            _ => None,
        }
    }
}

/// Why a refinement does not have a trait from its base (`refine.base.1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NotInherited {
    /// The trait the function is of: the trait asked about, or a supertrait of it.
    pub trait_: TraitId,
    /// The function.
    pub func: FnId,
    /// What it does with a value of the refinement that could not be asked.
    pub why: Unasked,
}

/// What a function of a base's trait does with a value of a refinement that the predicate
/// could not be asked of (`refine.base.1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unasked {
    /// It takes a `&mut` borrow of one inside a value it is given whole
    /// (`x: Option<&mut Self>`), which is the function's own by the time it returns.
    Inside,
    /// It is lent one to change and gives back what may borrow it still, to change it (a `&mut`
    /// borrow, a view of one): a write through that comes after the check.
    View,
    /// It is lent one to change and given, beside it, what may keep such a borrow of it (an
    /// `&mut Vec<&mut int>`, an `s: &mut S` for an `S: Sink<&mut int>`).
    Kept,
    /// It makes or changes one where the check does not go: behind a raw pointer (an
    /// `Rc<Self>`), in a closure's or a `dyn` value's result, an `impl Trait`, or a type
    /// inside itself (a list's next node).
    Unreached,
    /// It is given what it can put one in, or hand one to, where the check does not go: a
    /// closure, a `dyn` value or a function pointer that takes one, a channel's end, a value
    /// changed through a shared borrow (a `Mutex<Self>`), an `Rc<Self>`.
    Given,
    /// A bound of its own names `Self` beside a type parameter of the function (`C:
    /// FromIterator<Self>`, `f: impl FnOnce(Self)`), which its caller gives a type for that
    /// meets it for the refinement and not for the base, whose function runs; or names `Self`
    /// alone (`where Self: Default`), and the base does not meet it.
    Bound,
    /// A type it is declared with is not the same for the refinement as for the base, whose
    /// function it is: an associated type of a supertrait the refinement has an impl of its
    /// own of, or of a type made of `Self` (`<Vec<Self> as Tr>::Out`).
    Apart,
    /// It is declared with a struct made of `Self` whose invariants may ask what traits `Self`
    /// has (`invariant v > T::LOW`): the base's function asks them of the base's.
    Invariant,
}

/// How a method takes `self`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum SelfKind {
    /// `self` (or `mut self`): by value.
    Value,
    /// `&self`.
    Ref,
    /// `&mut self`.
    RefMut,
}

/// What kind of function a [`FnSig`] is: one of these, and never two.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum FnKind {
    /// One written in Moddil, or derived: what a `fn` item is.
    Written,
    /// A const item (`const N: T = e;`), kept as a function with no parameters whose body is the
    /// initialiser: a use of `N` calls it, and its value is computed when compiling.
    Const,
    /// The hidden const that is a parameter's default (`expr.call.default.1`) or a field's, whose
    /// body is the default written at its `node`.
    Default,
    /// The prelude's and built in (`#[intrinsic]`): it has no body, and the implementations run
    /// it themselves.
    Intrinsic,
    /// Marked `#[kernel]`: a GPU kernel, one instance per tile (`gpu.kernel.1`).
    Kernel,
    /// A C function, declared in an `extern "C"` block (`ffi.extern.1`): its name is its symbol,
    /// and it has no body.
    C {
        /// Whether it takes more arguments than its parameters, its last parameter `...`
        /// (`ffi.variadic.1`).
        variadic: bool,
        /// Whether it is marked `#[blocking]`: its call may block its thread, so the parallel
        /// runtime makes it on a thread of its own (`ffi.blocking.1`).
        blocking: bool,
    },
    /// A hidden function of a refinement (`type X = T where p;`).
    Refine {
        /// The refinement's index among the `type` items.
        of: TypeId,
        /// Whether this is `X::new`, or else `X::holds`, the predicate.
        new: bool,
    },
    /// The hidden function of a struct with invariants, this one, that makes it of its fields'
    /// values, or says which invariant they break (`comptime.template.new.1`).
    Made(AdtId),
    /// A hidden function of a trait's method's contracts (`contract.trait.1`).
    Contract {
        /// The method.
        of: FnId,
        /// Which part of its contracts this is.
        part: ContractPart,
    },
    /// A hidden part of a `#[selectable]` trait method, or of an impl's (`task.select.5`).
    SelectPart {
        /// The method.
        of: FnId,
        /// Whether this is the rest of its body, or else the receiver it waits on.
        rest: bool,
    },
}

/// What an `#[export]` function gives C when it traps (`ffi.export.3`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum CTrap {
    /// Its result type's zero.
    Zero,
    /// This value: `#[export(on_trap = v)]`.
    Value(i128),
    /// 2, and not its result: `#[export(status)]`, for generated bindings (`ffi.export.2`).
    Status,
}

/// A function's signature.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct FnSig {
    /// The name.
    pub name: String,
    /// What kind of function it is.
    pub kind: FnKind,
    /// Where the name is.
    pub name_range: TextRange,
    /// Which source it is in.
    pub src: Src,
    /// The range of its `fn` item in that source.
    pub node: TextRange,
    /// What it belongs to.
    pub container: Container,
    /// Its type parameters and bounds, with those of its impl or trait.
    pub generics: Generics,
    /// How a method takes `self`, which is then its first parameter.
    pub self_kind: Option<SelfKind>,
    /// The parameters (`self` first, for a method).
    pub params: Vec<ParamSig>,
    /// The return type (`()` when none is written).
    pub ret: Ty,
    /// Where the return type is written, if it is.
    pub ret_range: Option<TextRange>,
    /// The parameters a returned borrow comes from: those named by `from`, or else every
    /// borrowed parameter.
    pub ret_from: Vec<u32>,
    /// Whether a `from` clause says the result borrows what those parameters point to, its
    /// type as declared holding no borrow (`item.fn.ret-borrow.2`): a lender's `next`.
    pub ret_lends: bool,
    /// Whether it has a body (a trait's required methods do not).
    pub has_body: bool,
    /// For a derived method: what it comes from.
    pub origin: Option<Origin>,
    /// The errors it can fail with (`with fail(A | B)`), as an error set: `!` if it cannot fail.
    pub fails: Ty,
    /// Where its `with fail(…)` is written, if it is.
    pub fails_range: Option<TextRange>,
    /// The effects its `with` clause lists, other than `fail`, in order.
    pub effects: Vec<EffectSig>,
    /// Whether it is `#[track_caller]`: a trap in it is reported where its caller called it.
    pub track_caller: bool,
    /// Whether it is `#[unsafe]`: called only in an `unsafe` block (`attr.unsafe.1`).
    pub unsafe_call: bool,
    /// Whether it is `#[no_alloc]`: it asks no allocator for storage, nor does what it calls
    /// (`alloc.none.1`).
    pub no_alloc: bool,
    /// Whether it is `#[bounded]`: its loops are not preempted (`attr.bounded.1`).
    pub bounded: bool,
    /// Whether it is `#[tag]`: a tagged literal `name"…"` calls it (`comptime.tag.1`).
    pub tag: bool,
    /// For a const holding a tagged literal with fields, the struct its `read` gives, which
    /// `NAME::Fields` names (`comptime.tag.fields.3`).
    pub tag_fields: Option<AdtId>,
    /// The control effects it lists (`with suspend, spawn`).
    pub control: Control,
    /// For each parameter with a default (`port: u16 = 443`): the hidden const that is its
    /// value (`expr.call.default.1`).
    pub defaults: Vec<Option<FnId>>,
    /// For a result type `impl Trait` (`type.impl.ret.1`): its bounds, on the opaque type with
    /// the function's own type parameters as its arguments.
    pub opaque: Vec<Pred>,
    /// For a result type `impl Fn(A) -> R with …` (`expr.closure.result.1`): the closure's type
    /// as a stored one's, `dyn Fn(A) -> R with …`, which says what a call of it needs.
    pub opaque_fn: Option<Ty>,
    /// Whether it is marked `#[selectable]`: a `select` arm may wait on it (`task.select.3`).
    pub selectable: bool,
    /// For a function marked `#[rest(p)]` (`expr.call.rest.1`): the index of its parameter
    /// `p`, a `Vec<(&str, T)>`, which takes the named arguments no parameter has the name of.
    pub rest: Option<u32>,
    /// For a `#[selectable]` trait method, and each impl's: its two hidden parts, by index among
    /// the functions, which a `select` reaching it through a bound calls (`task.select.5`): the
    /// receiver it waits on, and the rest of its body with what was received.
    pub select_fns: Option<(FnId, FnId)>,
    /// Whether it is marked `#[export]`, callable from C under its own name (`ffi.export.1`), and
    /// what it then gives C when it traps.
    pub export: Option<CTrap>,
    /// `#[export(python)]`: a function of the mod's Python module (`ffi.python.1`).
    pub py_export: bool,
    /// Whether it may run at compile time: a `const fn`, or a const item.
    pub is_const: bool,
    /// For a trait's method with contracts: its hidden functions, which each impl's method calls
    /// (`contract.trait.1`).
    pub contract_fns: Option<ContractFns>,
    /// Whether it is a component's generated code (`dist.remote.1`), whose private functions'
    /// effects are inferred as a file's are.
    pub component_code: bool,
    /// Who can name it.
    pub vis: Vis,
    /// The module it is declared in (for a derived method, its type's; for a template's
    /// method, the template's).
    pub module: ModuleId,
    /// For a derive function (`const fn f(t: type) -> Impl<Tr>`, `comptime.derive.1`): the name
    /// of its parameter, the type it is instantiated for. It is a template, never called, and
    /// its body is not lowered: each `#[derive(Tr)]` instantiates it.
    pub deriver: Option<String>,
    /// For a part of a template (`comptime.template.part.1`): what it takes and gives. Its
    /// body is not lowered on its own: a template that calls it has it in the call's place.
    pub part: Option<Part>,
    /// For a method instantiated from a derive function's template (`comptime.template.1`):
    /// what the template's parameter is here.
    pub template: Option<Template>,
}

/// What a part of a template takes and gives (`comptime.template.part.1`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Part {
    /// Each parameter's name, and what it stands for. The types of its values, and of its own,
    /// may name the template's type, so they are read where it is called.
    pub params: Vec<(String, PartParam)>,
}

/// What a parameter of a part of a template stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum PartParam {
    /// The template's type (`t: type`).
    Type,
    /// A reflected field (`f: field`).
    Field,
    /// A reflected variant (`v: variant`).
    Variant,
    /// A value, of the type it is written with.
    Value,
}

/// A derive function's template, instantiated for one struct: its parameter's name, and the
/// struct (as a type, and by its index among the structs and enums).
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Template {
    /// The parameter's name (`t`), which names the type in the template.
    pub var: String,
    /// The type it is instantiated for: a struct, or a built-in type (`comptime.derive.for.1`).
    pub ty: Ty,
    /// The struct's index among the structs and enums; `None` for a built-in type, which has no
    /// fields to reflect on.
    pub adt: Option<AdtId>,
    /// The attributes its derive function reads, each with its keys
    /// (`comptime.derive.reads.1`).
    pub reads: Reads,
}

/// The built-in control effects a function lists or needs (`eff.control.1`), as bits:
/// [`SUSPEND`] and [`SPAWN`].
pub type Control = u8;
/// `suspend`: it may pause its task.
pub const SUSPEND: Control = 1;
/// `spawn`: it may start tasks.
pub const SPAWN: Control = 2;

/// How control effects `c` are written: `suspend, spawn`.
pub(crate) fn show_control(c: Control) -> String {
    let mut out = Vec::new();
    if c & SUSPEND != 0 {
        out.push("suspend");
    }
    if c & SPAWN != 0 {
        out.push("spawn");
    }
    out.join(", ")
}

/// An effect a signature lists: `time: Time` (named, for a body that calls it), `Time` (only
/// passed on), `config: &AppConfig` (context data).
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct EffectSig {
    /// The effect, as a type: `dyn Time` for a trait, `AppConfig` for context data. The body sees
    /// it as a shared borrow of this type.
    pub ty: Ty,
    /// The name it is bound to, if any.
    pub name: Option<String>,
    /// Where it is written.
    pub range: TextRange,
}

impl FnSig {
    /// A free function's signature with nothing but its name, where, and who can name it: no
    /// parameters, giving `()`, with no body and every flag off. A function before it is
    /// collected starts as this, and a hidden one sets what it differs in.
    pub(crate) fn free(name: String, src: Src, module: ModuleId, vis: Vis) -> FnSig {
        let none = TextRange::new(0, 0);
        FnSig {
            name,
            kind: FnKind::Written,
            name_range: none,
            src,
            node: none,
            container: Container::Free,
            generics: Generics::default(),
            self_kind: None,
            params: Vec::new(),
            ret: Ty::Unit,
            ret_range: None,
            ret_from: Vec::new(),
            ret_lends: false,
            has_body: false,
            origin: None,
            fails: Ty::Never,
            fails_range: None,
            effects: Vec::new(),
            track_caller: false,
            unsafe_call: false,
            no_alloc: false,
            bounded: false,
            tag: false,
            tag_fields: None,
            control: 0,
            defaults: Vec::new(),
            opaque: Vec::new(),
            opaque_fn: None,
            selectable: false,
            rest: None,
            select_fns: None,
            export: None,
            py_export: false,
            is_const: false,
            contract_fns: None,
            component_code: false,
            vis,
            module,
            deriver: None,
            part: None,
            template: None,
        }
    }

    /// Whether it is a const item (`const N: T = e;`), or a default, which is a hidden one.
    pub fn is_const_item(&self) -> bool {
        matches!(self.kind, FnKind::Const | FnKind::Default)
    }

    /// Whether it is the hidden const that is a parameter's or a field's default.
    pub fn is_default(&self) -> bool {
        self.kind == FnKind::Default
    }

    /// Whether it is the prelude's and built in.
    pub fn is_intrinsic(&self) -> bool {
        self.kind == FnKind::Intrinsic
    }

    /// Whether it is a GPU kernel.
    pub fn is_kernel(&self) -> bool {
        self.kind == FnKind::Kernel
    }

    /// Whether it is a C function.
    pub fn is_c(&self) -> bool {
        matches!(self.kind, FnKind::C { .. })
    }

    /// Whether it is a C function that takes more arguments than its parameters.
    pub fn is_variadic(&self) -> bool {
        matches!(self.kind, FnKind::C { variadic: true, .. })
    }

    /// Whether it is a C function whose call may block its thread.
    pub fn is_blocking(&self) -> bool {
        matches!(self.kind, FnKind::C { blocking: true, .. })
    }

    /// For a hidden function of a refinement: the refinement, and whether this is its `new`.
    pub fn refine(&self) -> Option<(TypeId, bool)> {
        match self.kind {
            FnKind::Refine { of, new } => Some((of, new)),
            _ => None,
        }
    }

    /// For the hidden function that makes a struct with invariants of its fields' values: the
    /// struct.
    pub fn made(&self) -> Option<AdtId> {
        match self.kind {
            FnKind::Made(of) => Some(of),
            _ => None,
        }
    }

    /// For a hidden function of a trait's method's contracts: the method, and which part.
    pub fn contract(&self) -> Option<(FnId, ContractPart)> {
        match self.kind {
            FnKind::Contract { of, part } => Some((of, part)),
            _ => None,
        }
    }

    /// For a hidden part of a selectable method: the method, and whether this is the rest.
    pub fn select_part(&self) -> Option<(FnId, bool)> {
        match self.kind {
            FnKind::SelectPart { of, rest } => Some((of, rest)),
            _ => None,
        }
    }
}

/// A part of a trait's method's contracts, a hidden function of the trait (`contract.trait.1`):
/// each takes the method's parameters, each as a borrow.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ContractPart {
    /// Whether every `requires` holds.
    Requires,
    /// The values the `ensures` name with `old(e)`, as a tuple, kept on entry.
    Olds,
    /// Each `ensures`, checked: given the result, and the olds if any.
    Ensures,
}

/// The hidden functions of a trait's method's contracts (`contract.trait.1`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ContractFns {
    /// Its `requires`, if any.
    pub requires: Option<FnId>,
    /// Its `old(e)` values, if any `ensures` names one.
    pub olds: Option<FnId>,
    /// Its `ensures`, if any.
    pub ensures: Option<FnId>,
    /// The method's parameters the `ensures` name, other than in `old(e)`, by position: only
    /// these are passed to it, the method having perhaps moved the others.
    pub ensures_params: Vec<usize>,
}

/// A parameter.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ParamSig {
    /// The name bound (`None` for `_` or a destructuring pattern).
    pub name: Option<String>,
    /// Whether it is declared `mut`.
    pub mutable: bool,
    /// Where the pattern is.
    pub range: TextRange,
    /// The declared type.
    pub ty: Ty,
    /// Whether the pattern is more than a name or `_`, so the body destructures it.
    pub destructures: bool,
    /// The parameters its `from` clause names, whose borrows it may keep (`view.borrow.3`).
    pub from: Vec<u32>,
}

/// What each of the named arguments a `#[rest]` parameter of type `ty` takes is
/// (`expr.call.rest.1`): `T`, if `ty` is `Vec<(&str, T)>`.
#[must_use]
pub(crate) fn rest_elem(ty: &Ty) -> Option<Ty> {
    let Ty::Adt(_, name, args) = ty else {
        return None;
    };
    let [Ty::Tuple(pair)] = &args[..] else {
        return None;
    };
    match &pair[..] {
        [Ty::Ref(false, s), t] if &**name == "Vec" && matches!(**s, Ty::Str) => Some(t.clone()),
        _ => None,
    }
}

/// A struct or an enum. A struct has exactly one variant, named like the struct.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct AdtDef {
    /// The name.
    pub name: String,
    /// Where the name is.
    pub name_range: TextRange,
    /// Which source it is in.
    pub src: Src,
    /// Whether it is an enum.
    pub is_enum: bool,
    /// Whether it is a view (`view Name { … }`): a struct whose fields may hold borrows, and
    /// whose values are second-class like a borrow.
    pub is_view: bool,
    /// Whether it is declared `#[derive(Copy, Clone)]`.
    pub copy: bool,
    /// Its type parameters.
    pub generics: Generics,
    /// The variants, in order (one for a struct).
    pub variants: Vec<VariantDef>,
    /// Whether its variants are named without the enum's name (`Some`, `None`).
    pub bare_variants: bool,
    /// Who can name it.
    pub vis: Vis,
    /// The module it is declared in.
    pub module: ModuleId,
    /// Whether it is a root capability, marked `#[root_capability]` (`main.root.1`).
    pub root: bool,
    /// Whether it is marked `#[repr(C)]`: laid out as C lays out its struct (`ffi.repr.1`).
    pub repr_c: bool,
    /// Whether it is marked `#[repr(packed)]`: its fields packed to their bits, in order from
    /// the lowest, in one unsigned integer (`num.packed.1`).
    pub packed: bool,
    /// `#[export(python)]`: a class of the mod's Python module (`ffi.python.2`).
    pub py_export: bool,
    /// How a hidden struct is shown, where its name is not what code names it by: a wrapped
    /// function's arguments, `f::Args` (`attr.around.args.1`).
    pub shown: Option<String>,
    /// The placements whose code may use it as an effect (`dist.placement.1`); empty for every
    /// placement.
    pub placements: Vec<Placement>,
    /// Whether it is declared `linear` (`lin.1`): its values must be consumed, never dropped.
    pub linear: bool,
    /// The attributes written on it for its derives to read (`comptime.derive.reads.2`).
    pub attrs: Vec<AttrUse>,
    /// Its doc comment, as a template reads it (`comptime.template.doc.1`).
    pub doc: String,
    /// For a struct with invariants: the hidden function that makes it of its fields' values, in
    /// order, each a parameter, where its invariants hold of them (`comptime.template.new.1`):
    /// `fn(A, B) -> Result<S, &str>`, the error the first they break, as written.
    pub made: Option<FnId>,
}

/// A `dimension` item (`unit.dim.1`): a base dimension (`dimension Length;`), or a name for a
/// product of others (`dimension Velocity = Length / Time;`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct DimensionDef {
    /// The name.
    pub name: String,
    /// Where the name is.
    pub name_range: TextRange,
    /// Which source it is in.
    pub src: Src,
    /// The module it is declared in.
    pub module: ModuleId,
    /// Who can name it.
    pub vis: Vis,
    /// What it is a product of, the base dimensions to their powers: itself, for a base one.
    pub dim: crate::units::Dim,
}

/// A `unit` item (`unit.decl.1`): a dimension's base unit (`unit m: Length;`), or one defined by
/// others (`unit cm = m / 100;`, affine `unit degC = K + 273.15;`).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct UnitDef {
    /// The name.
    pub name: String,
    /// Where the name is.
    pub name_range: TextRange,
    /// Which source it is in.
    pub src: Src,
    /// The module it is declared in.
    pub module: ModuleId,
    /// Who can name it.
    pub vis: Vis,
    /// Its dimension.
    pub dim: crate::units::Dim,
    /// How many of its dimension's base unit it is.
    pub scale: crate::units::Scale,
    /// For an affine unit (`unit.decl.3`): its zero, in the dimension's base unit (`degC`'s is
    /// 273.15 K). A value `v` of it is `v · scale + offset` in the base unit.
    pub offset: Option<crate::units::Scale>,
}

impl Eq for UnitDef {}

impl std::hash::Hash for UnitDef {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.name.hash(h);
        self.module.hash(h);
        self.dim.hash(h);
    }
}

/// A `type` item (`refine.1`): `type X = T;`, an alias, or `type X = T where p;`, a refinement.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct TypeDef {
    /// The name.
    pub name: String,
    /// Where the name is.
    pub name_range: TextRange,
    /// Which source it is in.
    pub src: Src,
    /// The module it is declared in.
    pub module: ModuleId,
    /// Who can name it.
    pub vis: Vis,
    /// The `type` item's range.
    pub node: TextRange,
    /// The type it names (an alias), or its base (a refinement).
    pub ty: Ty,
    /// An alias's type parameters (`type Pairs<T> = Vec<(T, T)>`, `type.alias.generic.1`): `ty`
    /// names them, and a use gives each an argument.
    pub params: Vec<GenericParam>,
    /// The bounds on its type parameters (`type.alias.bound.1`), which a use's arguments meet,
    /// and a refinement's predicate and own impls may rely on.
    pub preds: Vec<Pred>,
    /// For a refinement: the predicate's text, and the functions `X::holds` and `X::new`.
    pub refinement: Option<Refinement>,
}

impl TypeDef {
    /// Its parameters as types: `[T, U]`.
    pub fn identity(&self) -> Vec<Ty> {
        self.params
            .iter()
            .enumerate()
            .map(|(i, p)| Ty::Param(ParamId::new(i), p.name.as_str().into()))
            .collect()
    }
}

/// What makes a `type` item a refinement.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Refinement {
    /// The predicate as written, which `RefinementError` names.
    pub clause: String,
    /// `X::holds(self: T) -> (bool, T)`: whether the predicate holds, and the value back.
    pub holds: FnId,
    /// `X::new(self: T) -> X with fail(RefinementError)`.
    pub new: FnId,
    /// For a base that is not a scalar: whether `p` holds of what a `&T` points to, so a value
    /// matched through a borrow is tested where it is (`refine.pat.2`).
    pub holds_ref: Option<FnId>,
    /// `X::check(self: &T) -> bool`: whether `p` holds of what the borrow points to, whatever
    /// the base is (`holds_ref`, where there is one), which is asked of a value a function of
    /// the base's trait made or changed (`refine.base.2`).
    pub check: FnId,
    /// What the predicate reads of `self`, where it names it only to read fields: the names of
    /// each such path (`self.at.0` is `at`, `0`). `None` if it uses `self` whole anywhere
    /// (`refine.shared.1`).
    pub reads: Option<Vec<Vec<String>>>,
}

/// One variant of an enum, or a struct's shape.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct VariantDef {
    /// The name.
    pub name: String,
    /// Where the name is.
    pub name_range: TextRange,
    /// Named fields `{ x: int }`, positional fields `(int, int)`, or none.
    pub shape: Shape,
    /// The fields, in order; positional fields are named `0`, `1`, ….
    pub fields: Vec<FieldDef>,
    /// Whether it is an enum's variant marked `#[default]` (`attr.derive.default.1`).
    pub default: bool,
    /// The attributes written on it, an enum's variant, for the type's derives to read
    /// (`comptime.derive.reads.1`).
    pub attrs: Vec<AttrUse>,
    /// Its doc comment, as a template reads it (`comptime.template.doc.1`): a struct's shape
    /// has its struct's.
    pub doc: String,
}

/// How a struct or variant writes its fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Shape {
    /// `{ x: int, y: int }`.
    Named,
    /// `(int, int)`.
    Tuple,
    /// No fields: `struct Unit;`, `Colour::Red`.
    Unit,
}

/// A field.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct FieldDef {
    /// The name (`0`, `1`, … for positional fields).
    pub name: String,
    /// Where it is declared.
    pub range: TextRange,
    /// Its type, in terms of the struct's or enum's type parameters.
    pub ty: Ty,
    /// Who can name it (`mod.vis.2`): a struct's fields are its module's unless marked.
    pub vis: Vis,
    /// Whether it is marked `#[default]`: where a value is decoded without it, it is its type's
    /// default (`dist.contract.2`).
    pub default: bool,
    /// Whether it is marked `#[deprecated]`: still sent, and removable from a component's
    /// contract (`dist.contract.2`).
    pub deprecated: bool,
    /// The attributes written on it for the type's derives to read (`comptime.derive.reads.1`).
    pub attrs: Vec<AttrUse>,
    /// Its doc comment, as a template reads it (`comptime.template.doc.1`).
    pub doc: String,
    /// Where its default value is written, if it has one (`item.struct.default.1`), and the
    /// hidden const that is the value, by its index among the functions.
    pub default_value: Option<(TextRange, Option<FnId>)>,
}

/// An attribute written on a field or a variant for a derive to read, `#[serde(rename = "id",
/// omit_none)]` (`comptime.derive.reads.1`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct AttrUse {
    /// Its name (`serde`).
    pub name: String,
    /// Where it is written.
    pub range: TextRange,
    /// Its keys in order, each with its value if it has one.
    pub args: Vec<(String, Option<AttrValue>)>,
}

/// What a derive function reads (`comptime.derive.reads.1`): each attribute's name, and its
/// keys.
pub(crate) type Reads = Vec<(String, Vec<ReadKey>)>;

/// A key a derive function declares for an attribute it reads, `rename: str`
/// (`comptime.derive.reads.3`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ReadKey {
    /// Its name.
    pub name: String,
    /// The type of its value, if the function declares one: else any literal, or none.
    pub ty: Option<KeyTy>,
    /// The signature of the function a `fn` key names, if the function declares one
    /// (`comptime.derive.reads.4`).
    pub sig: Option<FnShape>,
    /// What the key is written on, if the function says (`comptime.derive.reads.5`): else a
    /// type, a field or a variant.
    pub places: Option<Vec<Place>>,
}

/// The signature a derive function declares for a `fn` key, `fn(&Self) -> int with fail(E)`
/// (`comptime.derive.reads.4`): `Self` in it is [`FnShape::subject`].
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct FnShape {
    /// The parameters' types.
    pub params: Vec<Ty>,
    /// The result's type.
    pub ret: Ty,
    /// What it fails with (`with fail(E)`): `!` if it does not fail.
    pub fails: Ty,
    /// The other effects it may have (`with Log, suspend`): each one's type, and the control
    /// effects.
    pub effects: Vec<Ty>,
    /// The control effects among them.
    pub control: Control,
}

impl FnShape {
    /// What `Self` is in a declared signature until it is known what the key is written on:
    /// the field's type on a field, the type itself on a type or a variant.
    pub(crate) fn subject() -> Ty {
        Ty::Param(ParamId::SUBJECT, "Self".into())
    }

    /// The signature for a key written on something of type `subject`.
    #[must_use]
    pub(crate) fn of(&self, subject: &Ty) -> FnShape {
        fn put(t: &Ty, subject: &Ty) -> Ty {
            match t {
                Ty::Param(ParamId::SUBJECT, _) => subject.clone(),
                t => t.map(&mut |x| put(x, subject)),
            }
        }
        FnShape {
            params: self.params.iter().map(|p| put(p, subject)).collect(),
            ret: put(&self.ret, subject),
            fails: put(&self.fails, subject),
            effects: self.effects.iter().map(|e| put(e, subject)).collect(),
            control: self.control,
        }
    }
}

impl std::fmt::Display for FnShape {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<String> = self.params.iter().map(Ty::to_string).collect();
        write!(f, "fn({})", params.join(", "))?;
        if self.ret != Ty::Unit {
            write!(f, " -> {}", self.ret)?;
        }
        let mut with: Vec<String> = Vec::new();
        if self.fails != Ty::Never {
            with.push(format!("fail({})", self.fails));
        }
        for e in &self.effects {
            let shown = e.to_string();
            with.push(shown.strip_prefix("dyn ").unwrap_or(&shown).to_string());
        }
        if self.control != 0 {
            with.push(show_control(self.control));
        }
        if !with.is_empty() {
            write!(f, " with {}", with.join(", "))?;
        }
        Ok(())
    }
}

/// What an attribute's key is written on (`comptime.derive.reads.5`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Place {
    /// A struct or an enum.
    Type,
    /// A struct.
    Struct,
    /// An enum.
    Enum,
    /// A field, of a struct or of a variant.
    Field,
    /// An enum's variant.
    Variant,
}

impl Place {
    /// The place `text` names in a `#[reads]`.
    pub(crate) fn named(text: &str) -> Option<Place> {
        Some(match text {
            "type" => Place::Type,
            "struct" => Place::Struct,
            "enum" => Place::Enum,
            "field" => Place::Field,
            "variant" => Place::Variant,
            _ => return None,
        })
    }

    /// How it is said in a message.
    pub(crate) fn what(self) -> &'static str {
        match self {
            Place::Type => "a type",
            Place::Struct => "a struct",
            Place::Enum => "an enum",
            Place::Field => "a field",
            Place::Variant => "a variant",
        }
    }

    /// Whether a key declared for this place is written on `at`, a struct, an enum, a field
    /// or a variant: `type` is a struct or an enum.
    pub(crate) fn allows(self, at: Place) -> bool {
        self == at || (self == Place::Type && matches!(at, Place::Struct | Place::Enum))
    }

    /// How `places` are said in a message: "a field or a variant".
    pub(crate) fn any_of(places: &[Place]) -> String {
        match places {
            [] => String::new(),
            [one] => one.what().to_string(),
            [first @ .., last] => {
                let first: Vec<&str> = first.iter().map(|p| p.what()).collect();
                format!("{} or {}", first.join(", "), last.what())
            }
        }
    }
}

/// The type a derive function declares for a key's value (`comptime.derive.reads.3`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum KeyTy {
    /// `str`: a string literal.
    Str,
    /// `int`: an integer literal.
    Int,
    /// `bool`: `true` or `false`.
    Bool,
    /// `char`: a character literal.
    Char,
    /// `fn`: the path of a function.
    Fn,
    /// `const`: the path of a const.
    Const,
    /// `type`: a type (`comptime.derive.reads.7`).
    Type,
    /// `()`: no value, the key written alone.
    Flag,
}

impl KeyTy {
    /// The type `text` names in a `#[reads]`.
    pub(crate) fn named(text: &str) -> Option<KeyTy> {
        Some(match text {
            "str" => KeyTy::Str,
            "int" => KeyTy::Int,
            "bool" => KeyTy::Bool,
            "char" => KeyTy::Char,
            "fn" => KeyTy::Fn,
            "const" => KeyTy::Const,
            "type" => KeyTy::Type,
            "()" => KeyTy::Flag,
            _ => return None,
        })
    }

    /// What a value of it is, for a message.
    pub(crate) fn what(self) -> &'static str {
        match self {
            KeyTy::Str => "a string",
            KeyTy::Int => "an integer",
            KeyTy::Bool => "`true` or `false`",
            KeyTy::Char => "a character",
            KeyTy::Fn => "the path of a function",
            KeyTy::Const => "the path of a const",
            KeyTy::Type => "a type",
            KeyTy::Flag => "nothing: the key is written alone",
        }
    }
}

/// The value of an attribute's key: a literal, or a function.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum AttrValue {
    /// A path as written, `mod::codec::date`: the function it names once the type's derives
    /// are known to read one ([`AttrValue::Fn`]), and nothing a template reads otherwise.
    Path(String),
    /// A function or a const, by its index in the item tree: what the path of a key declared
    /// `fn` or `const` names where the attribute is written (`comptime.derive.reads.3`), with
    /// the type arguments the path gives it, if it gives any.
    Fn(FnId, Option<Vec<Ty>>),
    /// A function of a type, `String::new`: the type as the path writes it, with holes for
    /// what it leaves out, the function's name, and the type arguments the path gives it
    /// (`comptime.derive.reads.6`).
    Assoc(Ty, String, Option<Vec<Ty>>),
    /// A function a trait declares, named by the trait, `Default::default`: the trait, the
    /// function's declaration in it, and the type arguments the path gives the function. The
    /// type it is a function of is what its use infers (`comptime.derive.reads.6`).
    TraitFn(TraitId, FnId, Option<Vec<Ty>>),
    /// A type, as the attribute's module names it, with holes for the arguments it leaves out
    /// (`comptime.derive.reads.7`).
    Type(Ty),
    /// A string.
    Str(String),
    /// An integer.
    Int(i64),
    /// `true` or `false`.
    Bool(bool),
    /// A character.
    Char(char),
}

/// What looking for key `key` among `attrs` found: the attributes `reads` names are looked in.
pub(crate) fn attr_key<'a>(
    attrs: &'a [AttrUse],
    reads: &[(String, Vec<ReadKey>)],
    key: &str,
) -> Option<&'a Option<AttrValue>> {
    attrs
        .iter()
        .filter(|a| reads.iter().any(|(n, _)| *n == a.name))
        .flat_map(|a| a.args.iter())
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
}

/// A trait.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct TraitDef {
    /// The name.
    pub name: String,
    /// Where the name is.
    pub name_range: TextRange,
    /// Which source it is in.
    pub src: Src,
    /// `Self` (parameter 0) and the trait's own parameters, with its bounds.
    pub generics: Generics,
    /// The supertraits, as bounds of `Self`, in terms of the trait's parameters (`Self` is
    /// parameter 0): with what each fixes of its associated types (`trait Name: Source<Out = T>`).
    pub supertraits: Vec<Pred>,
    /// The associated types' names and where they are declared.
    pub assoc: Vec<(String, TextRange)>,
    /// Each associated type's default, which an impl that does not define it takes
    /// (`item.trait.assoc.default.1`).
    pub assoc_defaults: Vec<Option<Ty>>,
    /// Each associated type's bounds (`type Bits: BitWord;`, `item.trait.assoc.bound.1`), on
    /// `Self::Name`: what a bound on the trait gives its associated type too.
    pub assoc_bounds: Vec<Vec<Pred>>,
    /// The methods, by index among the functions.
    pub methods: Vec<FnId>,
    /// Who can name it.
    pub vis: Vis,
    /// The module it is declared in.
    pub module: ModuleId,
    /// The derive function `#[derive_by(f)]` names (`attr.derive-by.1`), by index among the
    /// functions: `#[derive(Tr)]` instantiates its template.
    pub derive_by: Option<FnId>,
    /// The placements whose code may use it as an effect (`#[placement(server, worker)]`,
    /// `dist.placement.1`); empty for every placement.
    pub placements: Vec<Placement>,
}

/// An impl: inherent (`impl Point { … }`) or of a trait (`impl Clone for Point { … }`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ImplDef {
    /// Which source it is in.
    pub src: Src,
    /// The range of its header, from `impl` to the self type.
    pub range: TextRange,
    /// Its type parameters and bounds.
    pub generics: Generics,
    /// The trait implemented, if any.
    pub trait_ref: Option<TraitRef>,
    /// The type it is for.
    pub self_ty: Ty,
    /// Its associated types, by their index in the trait (`None` if missing).
    pub assoc: Vec<Option<Ty>>,
    /// The methods, by index among the functions.
    pub methods: Vec<FnId>,
    /// For a derived impl: what it comes from.
    pub origin: Option<Origin>,
    /// The module it is declared in (for a derived impl, its type's).
    pub module: ModuleId,
}

impl ImplDef {
    /// The source it is written in: of a derived impl, the one that has the attribute it comes
    /// from, which is the prelude's if it has no origin in a file (`comptime.derive.for.1`).
    pub fn written_in(&self) -> Src {
        match (self.src, self.origin) {
            (Src::Derived, Some(o)) => Src::File(o.file),
            (Src::Derived, None) => Src::Prelude,
            (src, _) => src,
        }
    }
}

/// The impls of a tree, in the order they were collected (a table of them, as it is read), and
/// which of them are of each trait. An impl is added with `Impls::push`, and is of the same
/// trait ever after.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Impls {
    defs: IdVec<ImplId, ImplDef>,
    /// The impls of each trait, by the trait's index, in order.
    by_trait: Vec<Vec<ImplId>>,
    /// The inherent impls, in order.
    inherent: Vec<ImplId>,
}

impl Impls {
    /// Adds `def`, the last of the impls.
    pub(crate) fn push(&mut self, def: ImplDef) {
        let index = self.defs.next_id();
        match &def.trait_ref {
            Some(t) => {
                let t = t.trait_.index();
                if self.by_trait.len() <= t {
                    self.by_trait.resize_with(t + 1, Vec::new);
                }
                self.by_trait[t].push(index);
            }
            None => self.inherent.push(index),
        }
        self.defs.push(def);
    }

    /// The impls of trait `t`, in order.
    pub fn of_trait(&self, t: TraitId) -> &[ImplId] {
        self.by_trait.get(t.index()).map_or(&[], Vec::as_slice)
    }

    /// The inherent impls, in order.
    pub fn inherent(&self) -> &[ImplId] {
        &self.inherent
    }
}

impl std::ops::Deref for Impls {
    type Target = IdVec<ImplId, ImplDef>;

    fn deref(&self) -> &IdVec<ImplId, ImplDef> {
        &self.defs
    }
}

impl std::ops::Index<ImplId> for Impls {
    type Output = ImplDef;

    fn index(&self, i: ImplId) -> &ImplDef {
        &self.defs[i]
    }
}

/// An impl may be changed in place: only `Impls::push` adds one.
impl std::ops::IndexMut<ImplId> for Impls {
    fn index_mut(&mut self, i: ImplId) -> &mut ImplDef {
        &mut self.defs[i]
    }
}

impl<'a> IntoIterator for &'a Impls {
    type Item = &'a ImplDef;
    type IntoIter = std::slice::Iter<'a, ImplDef>;

    fn into_iter(self) -> Self::IntoIter {
        self.defs.iter()
    }
}

impl<'a> IntoIterator for &'a mut Impls {
    type Item = &'a mut ImplDef;
    type IntoIter = std::slice::IterMut<'a, ImplDef>;

    fn into_iter(self) -> Self::IntoIter {
        self.defs.iter_mut()
    }
}

/// What in a program's files derived code comes from: a `derive` attribute, a wrapped function,
/// a tagged literal. Its problems are reported there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Origin {
    /// The file it is in.
    pub file: FileId,
    /// Where it is.
    pub range: TextRange,
}

/// A test.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct TestSig {
    /// The test's name, without quotes.
    pub name: String,
    /// Where the name is.
    pub name_range: TextRange,
    /// The file it is in.
    pub file: FileId,
    /// The range of its `test` item.
    pub node: TextRange,
    /// The module it is in.
    pub module: ModuleId,
    /// The function it is for, if it names one (`test.for.1`).
    pub subject: Option<FnId>,
    /// Whether it is an example in a doc comment (`test.doc.1`), whose code is in the example's
    /// source (`moddil_syntax::doc_examples`), not in the file's parse.
    pub doc: bool,
    /// For a test run for listed types (`test.for.2`): the type parameter's name, and the type
    /// this instance of the test is for.
    pub instance: Option<(String, Ty)>,
    /// The root capabilities it takes (`test.cap.1`): each one's name, type and where it is.
    pub caps: Vec<(String, Ty, TextRange)>,
    /// Whether it is a `property` (`test.property.1`), whose body is run for values made for
    /// its parameters.
    pub property: bool,
    /// Whether it is a property whose block is empty, or one that is not written: its
    /// function's contracts are what it tests (`test.property.4`).
    pub bare: bool,
    /// Whether it is not written: its function has contracts, and its mod has them tested
    /// (`test.property.8`).
    pub implied: bool,
}

impl VariantDef {
    /// The index of the field called `name`.
    pub fn field(&self, name: &str) -> Option<u32> {
        self.fields
            .iter()
            .position(|f| f.name == name)
            .map(|i| i.fit::<u32>())
    }
}

impl AdtDef {
    /// The index of the variant called `name`.
    pub fn variant(&self, name: &str) -> Option<u32> {
        self.variants
            .iter()
            .position(|v| v.name == name)
            .map(|i| i.fit::<u32>())
    }

    /// The type with these type arguments, given the struct's or enum's index.
    pub fn ty_with(&self, index: AdtId, args: Vec<Ty>) -> Ty {
        Ty::Adt(index, self.name.as_str().into(), args.into())
    }

    /// The type with its own parameters as arguments (`Option<T>`), given its index.
    pub fn ty(&self, index: AdtId) -> Ty {
        self.ty_with(index, self.generics.identity())
    }

    /// How variant `v` is written: `Point` for a struct, `Shape::Circle` for an enum's variant,
    /// `Some` for a variant named on its own.
    pub fn path(&self, v: u32) -> String {
        if let Some(s) = &self.shown {
            s.clone()
        } else if self.bare_variants {
            self.variants[v as usize].name.clone()
        } else if self.is_enum {
            format!("{}::{}", self.name, self.variants[v as usize].name)
        } else {
            self.name.clone()
        }
    }
}

/// The process's exit code for each variant of the prelude's `ExitCode` that names one
/// (`main.exit.1`), in the order they are declared: `Ok` is 0, then `sysexits.h`'s, `Usage` (64)
/// to `Config` (78). The variant after them, `Other(n)`, holds its own.
pub const EXIT_CODES: [u8; 16] = [
    0, 64, 65, 66, 67, 68, 69, 70, 71, 72, 73, 74, 75, 76, 77, 78,
];
