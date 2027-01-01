//! The items of a program and their signatures: the prelude's, the file's, and those its derives
//! expand to. [`item_tree`](crate::item_tree) builds them (`collect.rs`).

use moddil_syntax::TextRange;

use crate::ty::TraitRef;
use crate::{Diagnostic, Ty};

/// Where an item's source is.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum Src {
    /// The prelude (`reference/2027/prelude/`).
    Prelude,
    /// A file of the program, by its index.
    File(u32),
    /// The impls the derives of the prelude and the file expand to.
    Derived,
}

impl Src {
    /// The file, if the source is one.
    pub fn file(self) -> Option<u32> {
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
    pub fns: Vec<FnSig>,
    /// The value of each free `int` const item whose initialiser folds from its syntax, by its
    /// function's index, or why it does not (`generic.const.3`): what types may name.
    pub const_values: std::collections::BTreeMap<u32, Result<i64, String>>,
    /// The value of each free const item of another type a const parameter may have (`bool`,
    /// `char`, `&str`, a struct or an enum), folded from its syntax, by its function's index, or
    /// why it does not (`generic.const.5`): what a const argument may name.
    pub const_data: std::collections::BTreeMap<u32, Result<crate::ty::ConstValue, String>>,
    /// The value of each call in a length (`generic.const.4`), by its file and where it starts
    /// and ends there, evaluated before the program is collected, or why it has none.
    pub length_calls: std::collections::BTreeMap<(u32, u32, u32), Result<crate::Evaluated, String>>,
    /// The value of each free const item whose initialiser is code and which a const argument
    /// may name (`generic.const.5`), by its file and name, as running it gave it before the
    /// program is collected, or why it has none.
    pub const_evals: std::collections::BTreeMap<(u32, String), Result<crate::Evaluated, String>>,
    /// The structs and enums.
    pub adts: Vec<AdtDef>,
    /// The `type` items: aliases and refinements.
    pub types: Vec<TypeDef>,
    /// The `dimension` items (`unit.dim.1`).
    pub dimensions: Vec<DimensionDef>,
    /// The `unit` items (`unit.decl.1`).
    pub units: Vec<UnitDef>,
    /// Whether a type the program's files write has a unit in it: if not, erasing units
    /// (`unit.erase.1`) changes nothing.
    pub has_quantities: bool,
    /// The traits.
    pub traits: Vec<TraitDef>,
    /// The impls.
    pub impls: Impls,
    /// The program's tests, in the order of its files.
    pub tests: Vec<TestSig>,
    /// The modules: the prelude's first ([`PRELUDE_MODULE`]), then each mod's.
    pub modules: Vec<ModuleDef>,
    /// The mods, in the program's order: the first is the one being built.
    pub mods: Vec<ModDef>,
    /// Problems found in the items' headers, in the program's files.
    pub diagnostics: Vec<Diagnostic>,
    /// Problems found in the prelude and its derived impls, which a correct prelude has none of.
    pub hidden: Vec<Diagnostic>,
    /// The index of each well-known item of the prelude, by its [`Lang`] key: there once the
    /// prelude is collected ([`ItemTree::index_lang`]).
    lang: Option<std::sync::Arc<[u32]>>,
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
    /// The most structs and enums, each with its arguments, that a walk of what a type holds
    /// looks into: each once, so that a walk takes time in the number of them and not in
    /// the number of ways one holds another. Past it a walk gives its cautious answer. A
    /// type that holds itself with ever larger arguments, the one way to have more, is
    /// refused where it is declared (`item.struct.recursive.2`).
    pub(crate) const WALKED: usize = 4096;

    /// `ty` as a message names it: a hidden struct by what code names it by, a wrapped
    /// function's arguments as `f::Args` (`attr.around.args.1`), which is that struct at the
    /// function's parameters' types.
    #[must_use]
    pub fn named(&self, ty: &Ty) -> Ty {
        match ty {
            Ty::Adt(a, _, _) if self.adts[*a as usize].shown.is_some() => {
                let shown = self.adts[*a as usize].shown.as_deref().unwrap_or_default();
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

/// The prelude's module, the first.
pub const PRELUDE_MODULE: u32 = 0;

/// The mod the prelude's module belongs to: none of the program's.
pub const PRELUDE_MOD: u32 = u32::MAX;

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
    Fn(u32),
    /// A struct or enum.
    Adt(u32),
    /// A `type` item: an alias or a refinement.
    Type(u32),
    /// A trait.
    Trait(u32),
    /// A variant named on its own (`Some`): its enum and index.
    Variant(u32, u32),
    /// A module.
    Module(u32),
    /// A `dimension` item (`unit.dim.1`).
    Dimension(u32),
    /// A `unit` item (`unit.decl.1`).
    Unit(u32),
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
    /// The mod it belongs to ([`PRELUDE_MOD`] for the prelude).
    pub mod_: u32,
    /// Its path in its mod (empty for the root module).
    pub path: Vec<String>,
    /// Its file, if it has one (a directory of modules may not).
    pub file: Option<u32>,
    /// Whether it is an executable's main module.
    pub exe: bool,
    /// The items it declares, by name.
    pub items: std::collections::BTreeMap<String, Entry>,
    /// Its imports.
    pub imports: Vec<Import>,
    /// The modules inside it, by name.
    pub children: std::collections::BTreeMap<String, u32>,
    /// Its placement, if it is a component (`#![component(server)]`, `dist.component.1`): the
    /// modules inside it are part of it.
    pub component: Option<Placement>,
}

impl ModuleDef {
    /// A module of mod `mod_` at `path` in it, with nothing in it yet.
    pub(crate) fn new(mod_: u32, path: Vec<String>) -> ModuleDef {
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
    pub root: u32,
    /// The mods it depends on, by the name it calls them.
    pub deps: std::collections::BTreeMap<String, u32>,
    /// Whether it is a stub, whose functions may be signatures only (`mod.stub.1`).
    pub stub: bool,
    /// Whether it may use `unsafe` blocks (`mod.caps.1`).
    pub unsafe_ok: bool,
    /// Whether it may name the `core` mod's `os` module (`os.cap.1`).
    pub os_ok: bool,
    /// Whether it may use foreign code: declare C functions and name `core::ffi`
    /// (`mod.caps.2`).
    pub ffi_ok: bool,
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
            .map(|(i, p)| Ty::Param(i as u32, p.name.as_str().into()))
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
    /// Where the bound is written.
    pub range: TextRange,
}

/// What a function belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Container {
    /// Nothing: a free function.
    Free,
    /// An impl, by index.
    Impl(u32),
    /// A trait, by index.
    Trait(u32),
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
    /// It is a borrow of a scope's handle, which a closure is lent for the call alone
    /// whatever its result's type: neither its result nor its error holds it
    /// (`task.scope.2`).
    pub alone: bool,
}

/// Why a refinement does not have a trait from its base ([`ItemTree::not_inherited`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotInherited {
    /// The trait the function is of: the trait asked about, or a supertrait of it.
    pub trait_: u32,
    /// The function.
    pub func: u32,
    /// What it does with a value of the refinement that could not be asked.
    pub why: Unasked,
}

/// What a function of a base's trait does with a value of a refinement that the predicate
/// could not be asked of (`refine.base.1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unasked {
    /// It takes a `&mut` borrow of one inside a value it is given whole
    /// (`x: Option<&mut Self>`), which is the function's own by the time it returns.
    Inside,
    /// It is lent one to change and gives back what may borrow it still (a `&mut` borrow, a
    /// view, an associated type): a write through that comes after the check.
    View,
    /// It makes or changes one where the check does not go: behind a raw pointer (an
    /// `Rc<Self>`), in a closure's or a `dyn` value's result, an `impl Trait`, or a type
    /// inside itself (a list's next node).
    Unreached,
    /// It is given what it can put one in, or hand one to, where the check does not go: a
    /// closure, a `dyn` value or a function pointer that takes one, a channel's end, a value
    /// changed through a shared borrow (a `Mutex<Self>`), an `Rc<Self>`.
    Given,
    /// A bound of its own (on a type parameter of the function, an `impl Trait` parameter, a
    /// `where` clause) names `Self`: the base's function runs with what the base has there,
    /// which is not what the refinement was asked for.
    Bound,
    /// It is an associated const that holds one: the base's value, which nothing asks.
    Const,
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

/// A function's signature.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct FnSig {
    /// The name.
    pub name: String,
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
    pub tag_fields: Option<u32>,
    /// The control effects it lists (`with suspend, spawn`).
    pub control: Control,
    /// For each parameter with a default (`port: u16 = 443`): the hidden const that is its
    /// value (`expr.call.default.1`).
    pub defaults: Vec<Option<u32>>,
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
    pub select_fns: Option<(u32, u32)>,
    /// For one of those hidden parts: the method it is part of, and whether it is the rest.
    pub select_part: Option<(u32, bool)>,
    /// Whether it is marked `#[kernel]`: a GPU kernel, one instance per tile (`gpu.kernel.1`).
    pub kernel: bool,
    /// Whether it is a C function, declared in an `extern "C"` block (`ffi.extern.1`): its name
    /// is its symbol, and it has no body.
    pub foreign: bool,
    /// Whether it is such a C function that takes more arguments than its parameters, its last
    /// parameter `...` (`ffi.variadic.1`).
    pub variadic: bool,
    /// Whether it is such a C function marked `#[blocking]`: its call may block its thread, so
    /// the parallel runtime makes it on a thread of its own (`ffi.blocking.1`).
    pub blocking: bool,
    /// Whether it is marked `#[export]`: callable from C under its own name (`ffi.export.1`).
    pub export: bool,
    /// `#[export(status)]`: an export whose trap makes it give 2 rather than end the process
    /// (`ffi.export.2`), for generated bindings.
    pub export_status: bool,
    /// `#[export(on_trap = v)]`: the value an export gives C when it traps (`ffi.export.3`), not
    /// its result type's zero.
    pub export_on_trap: Option<i128>,
    /// `#[export(python)]`: a function of the mod's Python module (`ffi.python.1`).
    pub py_export: bool,
    /// Whether it is such a hidden const, whose body is the default written at `node`.
    pub default_arg: bool,
    /// Whether it is the prelude's and built in (`#[intrinsic]`): it has no body, and the
    /// implementations run it themselves.
    pub intrinsic: bool,
    /// Whether it may run at compile time: a `const fn`, or a const item.
    pub is_const: bool,
    /// For the hidden functions of a refinement (`type X = T where p;`): its index among the
    /// `type` items, and whether this is `X::new` (or else `X::holds`, the predicate).
    pub refine: Option<(u32, bool)>,
    /// For the hidden functions of a trait's method's contracts (`contract.trait.1`): the
    /// method, and which part this is.
    pub contract: Option<(u32, ContractPart)>,
    /// For a trait's method with contracts: its hidden functions, which each impl's method calls
    /// (`contract.trait.1`).
    pub contract_fns: Option<ContractFns>,
    /// Whether it is a component's generated code (`dist.remote.1`), whose private functions'
    /// effects are inferred as a file's are.
    pub component_code: bool,
    /// Whether it is a const item (`const N: T = e;`), kept as a function with no parameters
    /// whose body is the initialiser: a use of `N` calls it, and its value is computed when
    /// compiling.
    pub const_item: bool,
    /// Who can name it.
    pub vis: Vis,
    /// The module it is declared in (for a derived method, its type's; for a template's
    /// method, the template's).
    pub module: u32,
    /// For a derive function (`const fn f(t: type) -> Impl<Tr>`, `comptime.derive.1`): the name
    /// of its parameter, the type it is instantiated for. It is a template, never called, and
    /// its body is not lowered: each `#[derive(Tr)]` instantiates it.
    pub deriver: Option<String>,
    /// For a method instantiated from a derive function's template (`comptime.template.1`):
    /// what the template's parameter is here.
    pub template: Option<Template>,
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
    pub adt: Option<u32>,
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
    pub(crate) fn free(name: String, src: Src, module: u32, vis: Vis) -> FnSig {
        let none = TextRange::new(0, 0);
        FnSig {
            name,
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
            select_part: None,
            kernel: false,
            foreign: false,
            variadic: false,
            blocking: false,
            export: false,
            export_status: false,
            export_on_trap: None,
            py_export: false,
            default_arg: false,
            intrinsic: false,
            is_const: false,
            const_item: false,
            refine: None,
            contract: None,
            contract_fns: None,
            component_code: false,
            vis,
            module,
            deriver: None,
            template: None,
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
    pub requires: Option<u32>,
    /// Its `old(e)` values, if any `ensures` names one.
    pub olds: Option<u32>,
    /// Its `ensures`, if any.
    pub ensures: Option<u32>,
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
    pub module: u32,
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
    pub module: u32,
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
    pub module: u32,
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
    pub module: u32,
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
            .map(|(i, p)| Ty::Param(i as u32, p.name.as_str().into()))
            .collect()
    }
}

/// What makes a `type` item a refinement.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Refinement {
    /// The predicate as written, which `RefinementError` names.
    pub clause: String,
    /// `X::holds(self: T) -> (bool, T)`: whether the predicate holds, and the value back.
    pub holds: u32,
    /// `X::new(self: T) -> X with fail(RefinementError)`.
    pub new: u32,
    /// For a base that is not a scalar: whether `p` holds of what a `&T` points to, so a value
    /// matched through a borrow is tested where it is (`refine.pat.2`).
    pub holds_ref: Option<u32>,
    /// `X::check(self: &T) -> bool`: whether `p` holds of what the borrow points to, whatever
    /// the base is (`holds_ref`, where there is one), which is asked of a value a function of
    /// the base's trait made or changed (`refine.base.2`).
    pub check: u32,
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
    pub default_value: Option<(TextRange, Option<u32>)>,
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
        Ty::Param(u32::MAX, "Self".into())
    }

    /// The signature for a key written on something of type `subject`.
    #[must_use]
    pub(crate) fn of(&self, subject: &Ty) -> FnShape {
        fn put(t: &Ty, subject: &Ty) -> Ty {
            match t {
                Ty::Param(u32::MAX, _) => subject.clone(),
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
    Fn(u32, Option<Vec<Ty>>),
    /// A function of a type, `String::new`: the type as the path writes it, with holes for
    /// what it leaves out, the function's name, and the type arguments the path gives it
    /// (`comptime.derive.reads.6`).
    Assoc(Ty, String, Option<Vec<Ty>>),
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
    /// The supertraits, in terms of the trait's parameters (`Self` is parameter 0).
    pub supertraits: Vec<TraitRef>,
    /// The associated types' names and where they are declared.
    pub assoc: Vec<(String, TextRange)>,
    /// Each associated type's default, which an impl that does not define it takes
    /// (`item.trait.assoc.default.1`).
    pub assoc_defaults: Vec<Option<Ty>>,
    /// Each associated type's bounds (`type Bits: BitWord;`, `item.trait.assoc.bound.1`), on
    /// `Self::Name`: what a bound on the trait gives its associated type too.
    pub assoc_bounds: Vec<Vec<Pred>>,
    /// The methods, by index among the functions.
    pub methods: Vec<u32>,
    /// Who can name it.
    pub vis: Vis,
    /// The module it is declared in.
    pub module: u32,
    /// The derive function `#[derive_by(f)]` names (`attr.derive-by.1`), by index among the
    /// functions: `#[derive(Tr)]` instantiates its template.
    pub derive_by: Option<u32>,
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
    pub methods: Vec<u32>,
    /// For a derived impl: what it comes from.
    pub origin: Option<Origin>,
    /// The module it is declared in (for a derived impl, its type's).
    pub module: u32,
}

/// The impls of a tree, in the order they were collected (a slice of them, as it is read), and
/// which of them are of each trait. An impl is added with [`Impls::push`], and is of the same
/// trait ever after.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Impls {
    defs: Vec<ImplDef>,
    /// The impls of each trait, by the trait's index, in order.
    by_trait: Vec<Vec<u32>>,
    /// The inherent impls, in order.
    inherent: Vec<u32>,
}

impl Impls {
    /// Adds `def`, the last of the impls.
    pub(crate) fn push(&mut self, def: ImplDef) {
        let index = self.defs.len() as u32;
        match &def.trait_ref {
            Some(t) => {
                let t = t.trait_ as usize;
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
    pub fn of_trait(&self, t: u32) -> &[u32] {
        self.by_trait.get(t as usize).map_or(&[], Vec::as_slice)
    }

    /// The inherent impls, in order.
    pub fn inherent(&self) -> &[u32] {
        &self.inherent
    }
}

impl std::ops::Deref for Impls {
    type Target = [ImplDef];

    fn deref(&self) -> &[ImplDef] {
        &self.defs
    }
}

impl std::ops::DerefMut for Impls {
    fn deref_mut(&mut self) -> &mut [ImplDef] {
        &mut self.defs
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
    pub file: u32,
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
    pub file: u32,
    /// The range of its `test` item.
    pub node: TextRange,
    /// The module it is in.
    pub module: u32,
    /// The function it is for, if it names one (`test.for.1`).
    pub subject: Option<u32>,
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
}

impl VariantDef {
    /// The index of the field called `name`.
    pub fn field(&self, name: &str) -> Option<u32> {
        self.fields
            .iter()
            .position(|f| f.name == name)
            .map(|i| i as u32)
    }
}

impl AdtDef {
    /// The index of the variant called `name`.
    pub fn variant(&self, name: &str) -> Option<u32> {
        self.variants
            .iter()
            .position(|v| v.name == name)
            .map(|i| i as u32)
    }

    /// The type with these type arguments, given the struct's or enum's index.
    pub fn ty_with(&self, index: u32, args: Vec<Ty>) -> Ty {
        Ty::Adt(index, self.name.as_str().into(), args.into())
    }

    /// The type with its own parameters as arguments (`Option<T>`), given its index.
    pub fn ty(&self, index: u32) -> Ty {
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

/// The process's exit code for each variant of the prelude's `ExitCode` that names one
/// (`main.exit.1`), in the order they are declared: `Ok` is 0, then `sysexits.h`'s, `Usage` (64)
/// to `Config` (78). The variant after them, `Other(n)`, holds its own.
pub const EXIT_CODES: [u8; 16] = [
    0, 64, 65, 66, 67, 68, 69, 70, 71, 72, 73, 74, 75, 76, 77, 78,
];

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
                if f.select_part.is_some() {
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
        sig.const_item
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
                !sig.const_item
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
            !sig.const_item && !matches!(sig.container, Container::Trait(_))
        };
        // In a generic function, one value for each instance (`comptime.block.2`).
        self.freezes_blocks(item)
            || matches!(item, crate::Item::Fn(f) if plain(f))
            || (body.wrapper_args.contains(&e)
                && !ty.has_param()
                && matches!(item, crate::Item::Fn(f) if !self.fns[f as usize].const_item))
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

    /// Whether values of `ty` are second-class (`memory.md`: View types): it is or holds a borrow,
    /// a closure or a view, including in its type arguments.
    pub fn is_view(&self, ty: &Ty) -> bool {
        ty.any(&|t| match t {
            Ty::Ref(..) | Ty::Closure(_) | Ty::Anon(_) => true,
            Ty::Adt(a, ..) => self.adts.get(*a as usize).is_some_and(|d| d.is_view),
            // A refinement holds what its base holds (`refine.view.1`).
            Ty::Refined(r, ..) => self
                .types
                .get(*r as usize)
                .is_some_and(|d| self.is_view(&self.base(t)) && d.ty != Ty::Error),
            _ => false,
        })
    }

    /// Whether something may be changed through a value of type `ty`, or kept in one to be
    /// changed later: it is or holds, by value or in its type arguments, a `&mut` borrow, a
    /// closure, or a type not known here (a `dyn` value, a type parameter, an `impl Trait`,
    /// an associated type), which may be either. A shared borrow changes nothing.
    pub fn may_change(&self, ty: &Ty) -> bool {
        let hit = |t: &Ty| {
            matches!(
                t,
                Ty::Ref(true, _)
                    | Ty::Closure(_)
                    | Ty::Anon(_)
                    | Ty::Dyn(..)
                    | Ty::Param(..)
                    | Ty::Opaque(_)
                    | Ty::Assoc(_)
            )
        };
        ty.any(&hit) || self.type_has(ty, &mut Vec::new(), &hit)
    }

    /// Whether `ty` names a type `hit` says, or a value of it holds one by value: in a
    /// field of a struct, an enum or a view it is or holds.
    pub fn holds_where(&self, ty: &Ty, hit: &dyn Fn(&Ty) -> bool) -> bool {
        ty.any(&|t| hit(t)) || self.type_has(ty, &mut Vec::new(), hit)
    }

    /// Whether a value of type `ty` holds a `&mut` borrow, itself or in what it holds by
    /// value.
    pub fn holds_mut_borrow(&self, ty: &Ty) -> bool {
        let hit = |t: &Ty| matches!(t, Ty::Ref(true, _));
        ty.any(&hit) || self.type_has(ty, &mut Vec::new(), &hit)
    }

    /// Whether a function whose declared parameter or result type is `ty` can put no `&mut`
    /// borrow in a value of it: nothing in it is a `&mut` borrow, a closure or a type not
    /// known to the function, but its type parameters that `open` says nothing is asked of,
    /// whose values it can only move.
    pub fn holds_no_borrow(&self, ty: &Ty, open: &dyn Fn(u32) -> bool) -> bool {
        let hit = |t: &Ty| match t {
            Ty::Param(i, _) => !open(*i),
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
        !(ty.any(&hit) || self.type_has(ty, &mut Vec::new(), &hit))
    }

    /// Whether a `&mut` borrow given to a function along with a value of type `ty` may be
    /// kept in it, or in what it reaches: it holds a `&mut` borrow of something a borrow may
    /// be put in ([`ItemTree::may_change`]: a `&mut Vec<&mut int>`, a closure that captured
    /// one), or is of a type not known here; or it holds or borrows, shared or not, a cell
    /// one may be put in ([`ItemTree::may_keep_shared`]).
    pub fn may_keep(&self, ty: &Ty) -> bool {
        let hit = |t: &Ty| match t {
            Ty::Ref(true, to) => self.may_change(to),
            Ty::Dyn(..) | Ty::Param(..) | Ty::Opaque(_) | Ty::Assoc(_) | Ty::Anon(_) => true,
            _ => false,
        };
        ty.any(&hit) || self.type_has(ty, &mut Vec::new(), &hit) || self.may_keep_shared(ty)
    }

    /// Whether a `&mut` borrow may be kept through a shared borrow of a value of type `ty`:
    /// the value holds, itself or behind a borrow, a cell changed through a shared borrow (an
    /// `UnsafeCell`, as a `Mutex` has; a channel's end) of what a borrow may be put in
    /// ([`ItemTree::may_change`]: a `Mutex<Option<&mut int>>`).
    pub fn may_keep_shared(&self, ty: &Ty) -> bool {
        let cell = |t: &Ty| match t {
            Ty::Adt(a, ..) => {
                (self.core_item("cell", "UnsafeCell") == Some(Def::Adt(*a))
                    || [Lang::Sender, Lang::Receiver]
                        .into_iter()
                        .any(|key| self.lang(key) == Some(*a)))
                    && self.may_change(t)
            }
            _ => false,
        };
        ty.any(&|t| matches!(t, Ty::Adt(..)) && self.type_has(t, &mut Vec::new(), &cell))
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
                if sig.const_item {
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
                if !lent.is_empty()
                    && (sig.ret.any(&view) || self.type_has(&sig.ret, &mut Vec::new(), &view))
                {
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

    /// Whether a value of type `ty` may hold memory an allocator gave (`alloc.view.1`): a
    /// buffer, a borrow or a raw pointer (which may point into one: an `Rc`'s value is behind
    /// one), anywhere in it; or a type not known yet.
    pub fn may_own_heap(&self, ty: &Ty) -> bool {
        self.type_has(ty, &mut Vec::new(), &|t| {
            matches!(
                t,
                Ty::Buf(_)
                    | Ty::Ptr(..)
                    | Ty::Ref(..)
                    | Ty::Dyn(..)
                    | Ty::Param(..)
                    | Ty::Opaque(_)
                    | Ty::Assoc(_)
            )
        })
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

    /// Whether a value of type `ty` may be changed through a shared borrow of it
    /// (`alloc.view.1`): it holds an `UnsafeCell`, a handle the runtime changes (a channel's
    /// end, a scope), or a type not known yet, other than through a borrow or a buffer.
    pub fn has_interior(&self, ty: &Ty) -> bool {
        self.type_has(ty, &mut Vec::new(), &|t| match t {
            Ty::Dyn(..) | Ty::Param(..) | Ty::Opaque(_) | Ty::Assoc(_) => true,
            Ty::Adt(a, ..) => {
                self.core_item("cell", "UnsafeCell") == Some(Def::Adt(*a))
                    || [Lang::Sender, Lang::Receiver, Lang::Scope]
                        .into_iter()
                        .any(|key| self.lang(key) == Some(*a))
            }
            _ => false,
        })
    }

    /// Whether `ty`, or a type it holds (its fields, elements and captures, and its type
    /// arguments, which it may hold where no field shows: behind a raw pointer, as an `Rc`
    /// does, or in the runtime, as a channel's end does), is one `hit` says. Not what a
    /// borrow or a raw pointer written in it points to: `hit` says so of those itself.
    /// `seen` holds the structs and enums looked into, each with its arguments and each
    /// once: one that is there holds none that was not found already. A walk of more of
    /// them than [`ItemTree::WALKED`] takes the type to hold one.
    fn type_has(&self, ty: &Ty, seen: &mut Vec<Ty>, hit: &dyn Fn(&Ty) -> bool) -> bool {
        if hit(ty) {
            return true;
        }
        match ty {
            Ty::Tuple(ts) | Ty::Errors(ts) => ts.iter().any(|t| self.type_has(t, seen, hit)),
            Ty::Array(t, _) | Ty::Slice(t) | Ty::Buf(t) | Ty::Quantity(t, _) => {
                self.type_has(t, seen, hit)
            }
            Ty::Closure(c) => c.captures.iter().any(|t| self.type_has(t, seen, hit)),
            Ty::Anon(a) => a.captures().iter().any(|t| self.type_has(t, seen, hit)),
            Ty::Refined(..) => self.type_has(&self.base(ty), seen, hit),
            Ty::Adt(a, _, args) => {
                if seen.contains(ty) {
                    return false;
                }
                if seen.len() > Self::WALKED {
                    return true;
                }
                seen.push(ty.clone());
                let n = self.adts[*a as usize].variants.len() as u32;
                (0..n).any(|v| {
                    self.field_types(ty, v)
                        .iter()
                        .any(|t| self.type_has(t, seen, hit))
                }) || args.iter().any(|t| self.type_has(t, seen, hit))
            }
            _ => false,
        }
    }

    /// Whether a borrow can be put, through a value of type `ty`, in a place that outlives
    /// the value: it holds a `&mut` borrow of what holds borrows (`view.borrow.1`: a `&mut
    /// Vec<&int>`, a view with one in a field, a closure that captured one).
    pub fn may_take_borrow(&self, ty: &Ty) -> bool {
        let hit = |t: &Ty| matches!(t, Ty::Ref(true, to) if self.is_view(to) || self.owns_dyn(to));
        ty.any(&hit) || self.type_has(ty, &mut Vec::new(), &hit)
    }

    /// Whether `ty` is or holds a `dyn Trait` that may hold a borrow: one whose trait has
    /// not `Owned` as a supertrait (`view.borrow.4`).
    pub fn holds_dyn(&self, ty: &Ty) -> bool {
        ty.any(&|t| matches!(t, Ty::Dyn(..)) && self.may_be_view(t))
    }

    /// Whether a place of type `ty` holds such a `dyn` value in a place of its own, a
    /// `Box<dyn Trait>`, which a new value can be put in: not a `dyn Trait` itself, nor a
    /// borrow of one (`&mut dyn Trait`), which only the trait's methods change.
    pub fn owns_dyn(&self, ty: &Ty) -> bool {
        let mut found = false;
        // `map` gives each type directly inside this one.
        let _ = ty.map(&mut |t| {
            found = found
                || (matches!(t, Ty::Dyn(..)) && !matches!(ty, Ty::Ref(..)) && self.may_be_view(t))
                || self.owns_dyn(t);
            t.clone()
        });
        found
    }

    /// Whether a value of type `holder` can hold a borrow of a place of type `of`, or of a
    /// part of it: `holder` holds a borrow of a type `of` holds by value, behind a raw
    /// pointer or behind a `&mut` borrow (a slice's of what holds its elements, a `&str` of
    /// what holds bytes), or either holds a type not known here. An `Option<&int>` holds no
    /// borrow of another `Option<&int>`, whose `int` is not its own.
    pub fn may_borrow_of(&self, holder: &Ty, of: &Ty) -> bool {
        let mut borrowed = Vec::new();
        let mut unknown = false;
        self.borrowed_types(holder, &mut Vec::new(), &mut borrowed, &mut unknown);
        unknown || self.holds_one_of(of, &borrowed, &mut Vec::new())
    }

    /// The types a value of type `ty` holds borrows of, into `out`; `unknown` if it holds a
    /// type not known here.
    fn borrowed_types(&self, ty: &Ty, seen: &mut Vec<Ty>, out: &mut Vec<Ty>, unknown: &mut bool) {
        match ty {
            Ty::Ref(_, to) => {
                if matches!(**to, Ty::Dyn(..)) {
                    *unknown = true;
                }
                out.push(self.bare(to));
                self.borrowed_types(to, seen, out, unknown);
            }
            Ty::Param(..) | Ty::Assoc(_) | Ty::Dyn(..) | Ty::Opaque(_) | Ty::Infer(_) => {
                *unknown = true;
            }
            Ty::Closure(c) => {
                for t in c.captures.iter() {
                    self.borrowed_types(t, seen, out, unknown);
                }
            }
            Ty::Anon(a) => {
                for t in a.captures().iter() {
                    self.borrowed_types(t, seen, out, unknown);
                }
            }
            Ty::Tuple(ts) | Ty::Errors(ts) => {
                for t in ts.iter() {
                    self.borrowed_types(t, seen, out, unknown);
                }
            }
            Ty::Array(t, _) | Ty::Slice(t) | Ty::Buf(t) | Ty::Quantity(t, _) | Ty::Ptr(_, t) => {
                self.borrowed_types(t, seen, out, unknown);
            }
            Ty::Refined(..) => self.borrowed_types(&self.base(ty), seen, out, unknown),
            Ty::Adt(a, _, args) => {
                if seen.contains(ty) {
                    return;
                }
                if seen.len() > Self::WALKED {
                    *unknown = true;
                    return;
                }
                seen.push(ty.clone());
                let before = out.len();
                for v in 0..self.adts[*a as usize].variants.len() as u32 {
                    for t in self.field_types(ty, v) {
                        self.borrowed_types(&t, seen, out, unknown);
                    }
                }
                for t in args.iter() {
                    self.borrowed_types(t, seen, out, unknown);
                }
                // A view that shows no borrow holds them where its type does not say: a
                // scope's handle, which holds what its tasks borrow.
                if self.adts[*a as usize].is_view && out.len() == before {
                    *unknown = true;
                }
            }
            _ => {}
        }
    }

    /// `ty` with each refinement and quantity in it as its base.
    fn bare(&self, ty: &Ty) -> Ty {
        match ty {
            Ty::Refined(..) => self.bare(&self.base(ty)),
            Ty::Quantity(t, _) => self.bare(t),
            t => t.map(&mut |x| self.bare(x)),
        }
    }

    /// Whether a place of type `ty` holds a value of one of `types`, where a borrow of the
    /// place can reach: by value, behind a raw pointer or a `&mut` borrow. Or a type not
    /// known here.
    fn holds_one_of(&self, ty: &Ty, types: &[Ty], seen: &mut Vec<Ty>) -> bool {
        self.holds_as(ty, types, seen, false)
    }

    /// Whether a borrow of a place of type `place`, or of part of it, can be a borrow of one
    /// of the types `lent`: the place holds a value of one, where a borrow of the place can
    /// reach. A type not known here is itself alone: a place of type `T` is lent as a
    /// `&T`, and as no other type parameter's borrow.
    pub fn holds_lent(&self, place: &Ty, lent: &[Ty]) -> bool {
        let lent: Vec<Ty> = lent.iter().map(|t| self.bare(t)).collect();
        self.holds_as(place, &lent, &mut Vec::new(), true)
    }

    /// [`ItemTree::holds_one_of`]; with `nominal`, a type not known here holds only itself.
    fn holds_as(&self, ty: &Ty, types: &[Ty], seen: &mut Vec<Ty>, nominal: bool) -> bool {
        let plain = self.bare(ty);
        let is = types.iter().any(|t| match (t, &plain) {
            (Ty::Slice(e), Ty::Array(x, _) | Ty::Slice(x) | Ty::Buf(x)) => **e == **x,
            (Ty::Str, Ty::Str | Ty::Array(..) | Ty::Slice(_) | Ty::Buf(_)) => true,
            (t, p) => t == p,
        });
        if is {
            return true;
        }
        match ty {
            Ty::Param(..) | Ty::Assoc(_) | Ty::Dyn(..) | Ty::Opaque(_) | Ty::Infer(_) => !nominal,
            Ty::Closure(c) => (c.captures.iter()).any(|t| self.holds_as(t, types, seen, nominal)),
            Ty::Anon(a) => (a.captures().iter()).any(|t| self.holds_as(t, types, seen, nominal)),
            Ty::Tuple(ts) | Ty::Errors(ts) => {
                ts.iter().any(|t| self.holds_as(t, types, seen, nominal))
            }
            Ty::Array(t, _)
            | Ty::Slice(t)
            | Ty::Buf(t)
            | Ty::Quantity(t, _)
            | Ty::Ptr(_, t)
            | Ty::Ref(true, t) => self.holds_as(t, types, seen, nominal),
            Ty::Refined(..) => self.holds_as(&self.base(ty), types, seen, nominal),
            Ty::Adt(a, _, args) => {
                if seen.contains(ty) {
                    return false;
                }
                if seen.len() > Self::WALKED {
                    return true;
                }
                seen.push(ty.clone());
                let n = self.adts[*a as usize].variants.len() as u32;
                (0..n).any(|v| {
                    self.field_types(ty, v)
                        .iter()
                        .any(|t| self.holds_as(t, types, seen, nominal))
                }) || args.iter().any(|t| self.holds_as(t, types, seen, nominal))
            }
            _ => false,
        }
    }

    /// Whether `ty` is not known to hold a borrow, and may: it is or holds a type not known
    /// here (a type parameter, an associated type, a `dyn` value, an `impl Trait`).
    pub fn may_be_view(&self, ty: &Ty) -> bool {
        self.may_be_view_but(ty, &[])
    }

    /// [`ItemTree::may_be_view`], where the types `owned` are known to hold no borrow: a bound
    /// in scope says they are `Owned` (`alloc.owned.1`). So is a `dyn Trait` whose trait has
    /// `Owned` as a supertrait.
    pub fn may_be_view_but(&self, ty: &Ty, owned: &[Ty]) -> bool {
        match ty {
            Ty::Param(..) | Ty::Assoc(_) | Ty::Opaque(_) => !owned.contains(ty),
            Ty::Dyn(d, _) => !self.lang(Lang::Owned).is_some_and(|o| {
                crate::traits::with_supertraits(self, ty, d)
                    .iter()
                    .any(|t| t.trait_ == o)
            }),
            _ => {
                // `map` gives each type directly inside this one.
                let mut found = false;
                let _ = ty.map(&mut |t| {
                    found = found || self.may_be_view_but(t, owned);
                    t.clone()
                });
                found
            }
        }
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
        match declared {
            // A lender's item is lent, and kept nowhere.
            item if self.lent_item(item) => Seen {
                passed: true,
                held: true,
                keeps_passed: false,
                keeps_held: false,
                alone: false,
            },
            // A borrow of a lender's item: what it points to is lent as the item is.
            Ty::Ref(m, to) => Seen {
                passed: true,
                held: view(to) || self.lent_item(to),
                keeps_passed: *m && (view(to) || self.owns_dyn(to)),
                keeps_held: self.may_take_borrow(to),
                alone: self.scope_handle(declared),
            },
            other => Seen {
                passed: false,
                held: view(other),
                keeps_passed: false,
                keeps_held: self.may_take_borrow(other),
                alone: false,
            },
        }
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
            .filter(|i| i.trait_ref.is_none() && i.src == Src::Prelude && i.self_ty == *ty)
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
                i.trait_ref.is_none() && i.src == Src::Prelude && i.self_ty.adt() == Some(*a)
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
