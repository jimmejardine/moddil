//! Building the item tree: the `parse` and `item_tree` queries.
//!
//! [`Collector`] builds the tree in passes, by topic: [`adts`], [`traits`] (and impls) and
//! [`sigs`] (function and test signatures). Types are resolved by [`crate::resolve`]. Once the
//! tree is built, the checks in [`crate::validate`] run on it, and the [`report::Reporter`]
//! decides which problems the user sees.
//!
//! The prelude cannot name a program's items, so its part of the tree is the same in every
//! program: it is collected once a process ([`Base`]), and a program's tree starts as a copy
//! of it, to which the program's own items are added. So the prelude's items come first among
//! each kind of item, with the same indexes in every program.

use crate::items::{LangTrait, LangType};
use moddil_cast::Fit;
use std::collections::HashMap;

use moddil_syntax::ast::{self, AstNode};
use moddil_syntax::{Parse, SyntaxKind as K, SyntaxNode, TextRange};

use crate::db::Program;
use crate::derive::{self, Expansion};
use crate::items::{
    Container, Counts, Def, Entry, FnKind, FnSig, GenericParam, Generics, Import, ItemTree, ModDef,
    ModuleDef, Origin, Src, Vis,
};
use crate::resolve::{Scope, resolve_type};
use crate::validate;
use crate::{
    AdtId, Code, Db, Diagnostic, FileId, FnId, IdVec, ModId, ModuleId, SourceFile, TraitId, Ty,
    TypeId,
};

mod adts;
mod attrs;
pub(crate) mod implied;
mod lengths;
pub(crate) mod parts;
mod report;
mod selectable;
mod sigs;
mod tags;
mod templates;

pub(crate) use tags::wrapper_names;

pub(crate) use sigs::{error_type, param_names, sources};
mod traits;
pub(crate) mod units;

use report::Reporter;

/// The prelude's source, followed by the built-in `core` mod's modules
/// (`reference/2027/core/`), in the order of [`CORE_MODULES`] (`moddil-sources`).
pub(crate) const PRELUDE: &str = moddil_sources::PRELUDE_AND_CORE;

/// The `core` mod's modules, in [`PRELUDE`]'s order: each one's name and source.
pub(crate) const CORE_MODULES: [(&str, &str); 9] = moddil_sources::CORE_MODULES;

/// Where the `core` mod's items start in [`PRELUDE`].
pub(crate) const CORE_START: usize = moddil_sources::PRELUDE.len();

/// The file parsed.
#[salsa::tracked(returns(ref))]
pub fn parse(db: &dyn Db, file: SourceFile) -> Parse {
    moddil_syntax::parse(file.text(db))
}

/// The prelude parsed: the same for every program, so parsed once a process.
pub(crate) fn prelude_parse() -> &'static Parse {
    static PARSED: std::sync::LazyLock<Parse> =
        std::sync::LazyLock::new(|| moddil_syntax::parse(PRELUDE));
    &PARSED
}

/// The prelude's items, which every program's tree starts with, and what collecting a program
/// on top of them needs: made once a process.
struct Base {
    /// The prelude's items and those its derives expand to, checked.
    tree: ItemTree,
    /// The parse of the prelude's derived source ([`derive::prelude`]).
    derived: Parse,
    /// [`Collector::core_modules`].
    core_modules: Vec<(usize, ModuleId)>,
    /// [`Collector::derivers`]: the prelude's.
    derivers: HashMap<FnId, Site>,
    /// [`Collector::derive_for`].
    derive_for: HashMap<(Src, TextRange), FnId>,
}

fn base() -> &'static Base {
    static BASE: std::sync::LazyLock<Base> = std::sync::LazyLock::new(|| {
        let expansion = derive::prelude();
        let derived = moddil_syntax::parse(&expansion.text);
        let mut c = Collector::new(ItemTree::default(), expansion);
        c.prelude_modules();
        c.run(&[
            Source::whole(Src::Prelude, prelude_parse().syntax()),
            Source::whole(Src::Derived, derived.syntax()),
        ]);
        let mut tree = c.tree;
        tree.index_lang();
        Base {
            tree,
            derived,
            core_modules: c.core_modules,
            derivers: c.derivers,
            derive_for: c.derive_for,
        }
    });
    &BASE
}

/// The prelude's items and its derived ones: what every program's tree starts with, each list
/// of its items the start of the program's.
pub(crate) fn prelude() -> &'static ItemTree {
    &base().tree
}

/// The program `program` is collected on top of, if it is: the mods its own depends on
/// ([`Program::under`]), whose items are the first of its tree, each list of them the start of
/// the program's, as the prelude's are of theirs. The files of the mod being built are then
/// all that is read to collect it.
///
/// Not a program whose own mod has what is found by reading every mod together: a tagged
/// literal (its fields' items come from a tree of the whole program), a `#[repr(packed)]`
/// struct (as wide as its fields, which may be another mod's packed structs), or a length
/// that is evaluated ([`lengths::layers`]). It is collected whole.
#[salsa::tracked(returns(copy))]
pub(crate) fn layer(db: &dyn Db, program: Program) -> Option<Program> {
    static OFF: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| moddil_env::LAYERS.is("off"));
    let under = program.under(db).filter(|_| !*OFF)?;
    let files = program.files(db);
    if under.files(db).len() != files.len() || under.mods(db).len() != program.mods(db).len() {
        return None;
    }
    for file in files.iter().filter(|f| f.mod_ == ModId::ROOT) {
        let root = parse(db, file.source).syntax();
        for tok in root.tokens() {
            if tok.kind() == K::TAGGED_STRING && !tok.text().starts_with("fmt\"") {
                return None;
            }
        }
        let structs = root.descendants_of(|k| k == K::STRUCT_ITEM);
        if structs.iter().any(derive::is_packed) {
            return None;
        }
    }
    lengths::layers(db, program, under).then_some(under)
}

/// The integers of odd widths `program`'s files name ([`derive::odd_of`]): what the derived
/// source of a program collected on top of it need not make the prelude's impls for.
#[salsa::tracked(returns(ref))]
fn odd_named(db: &dyn Db, program: Program) -> Vec<crate::ty::Num> {
    if let Some(beneath) = kept_beneath(db, program) {
        return beneath.odd.clone();
    }
    let mut items: Vec<(FileId, SyntaxNode)> = Vec::new();
    for (f, file) in program.files(db).iter().enumerate() {
        let root = parse(db, file.source).syntax();
        let config = program
            .mods(db)
            .get(file.mod_.index())
            .map_or(&[][..], |m| &m.config[..]);
        let chosen = crate::resolve::chosen_items(&root, &mut |c| {
            crate::resolve::decide(c, program.target(db), config).ok()
        });
        items.extend(chosen.into_iter().map(|n| (FileId::new(f), n)));
    }
    derive::odd_of(&items)
}

/// The derived source of the program's files, after the prelude's, and its parse. That of a
/// program collected on top of another ([`layer`]) is the other's, then its own mod's.
#[salsa::tracked(returns(ref))]
fn derived_base(db: &dyn Db, program: Program) -> (Expansion, Parse) {
    let under = layer(db, program);
    let mut items: Vec<(FileId, SyntaxNode)> = Vec::new();
    let mut paths = Vec::new();
    let mut files = Vec::new();
    for (f, file) in program.files(db).iter().enumerate() {
        paths.push(file.module.clone());
        if under.is_some() && file.mod_ != ModId::ROOT {
            continue;
        }
        let root = parse(db, file.source).syntax();
        // The items this build has (`comptime.config.item.1`); a condition that is not one is
        // reported where they are collected.
        let config = program
            .mods(db)
            .get(file.mod_.index())
            .map_or(&[][..], |m| &m.config[..]);
        let chosen = crate::resolve::chosen_items(&root, &mut |c| {
            crate::resolve::decide(c, program.target(db), config).ok()
        });
        items.extend(chosen.into_iter().map(|n| (FileId::new(f), n)));
        let remote = program
            .mods(db)
            .get(file.mod_.index())
            .is_some_and(crate::db::ModInfo::has_remote);
        files.push(crate::components::File {
            index: FileId::new(f),
            mod_: file.mod_,
            module: &file.module,
            root,
            remote,
        });
    }
    if let Some(under) = under {
        let (beneath, parsed) = derived(db, under);
        let mut expansion = beneath.clone();
        derive::expand_onto(&mut expansion, &items, &paths, odd_named(db, under));
        crate::components::expand(&files, &mut expansion);
        let own = moddil_syntax::parse(&expansion.text[beneath.text.len()..]);
        return (expansion, parsed.followed_by(&own));
    }
    let mut expansion = derive::expand(&items, &paths);
    // The components' clients and servers (`dist.remote.1`).
    crate::components::expand(&files, &mut expansion);
    let parse = parse_derived(&expansion);
    (expansion, parse)
}

/// The parse of derived source `expansion`: the prelude's part, parsed once a process, then
/// the program's.
fn parse_derived(expansion: &Expansion) -> Parse {
    let own = &expansion.text[derive::prelude().text.len()..];
    base().derived.followed_by(&moddil_syntax::parse(own))
}

/// The derived items: [`derived_base`]'s, then the hidden items of the tagged literals with
/// fields (`comptime.tag.fields.1`), which come from the tree of the first.
#[salsa::tracked(returns(ref))]
pub(crate) fn derived(db: &dyn Db, program: Program) -> (Expansion, Parse) {
    if let Some(beneath) = kept_beneath(db, program) {
        return (beneath.expansion.clone(), parse_derived(&beneath.expansion));
    }
    let (base, parse) = derived_base(db, program);
    // A program collected on another has no tagged literal of its own, and the other's are
    // in its derived source already.
    if layer(db, program).is_some() {
        return (base.clone(), parse.clone());
    }
    let tags = tags::tag_items(db, program);
    if tags.lines.is_empty() {
        return (base.clone(), parse.clone());
    }
    let mut expansion = base.clone();
    for (line, f, range) in &tags.lines {
        let start = expansion.text.len().fit::<u32>();
        expansion.text.push_str(line);
        let end = expansion.text.len().fit::<u32>();
        expansion.text.push('\n');
        expansion
            .origins
            .push((TextRange::new(start, end), Src::File(*f), *range));
    }
    let parse = parse_derived(&expansion);
    (expansion, parse)
}

/// File `f` of `program`.
pub(crate) fn file_source(db: &dyn Db, program: Program, f: FileId) -> SourceFile {
    program.files(db)[f.index()].source
}

/// The root and text of one of a program's sources.
pub(crate) fn source(db: &dyn Db, program: Program, src: Src) -> (SyntaxNode, &str) {
    match src {
        Src::Prelude => (prelude_parse().syntax(), PRELUDE),
        Src::File(f) => {
            let file = file_source(db, program, f);
            (parse(db, file).syntax(), file.text(db).as_str())
        }
        Src::Derived => {
            let (e, p) = derived(db, program);
            (p.syntax(), e.text.as_str())
        }
    }
}

/// The node of `kind` at `range` in the tree under `root`. It goes down only through the nodes
/// that contain `range`, so it costs the depth of the tree, not its size: it runs for every
/// function of the program, the prelude's included.
pub(crate) fn node_at(root: &SyntaxNode, kind: K, range: TextRange) -> Option<SyntaxNode> {
    outermost_at(root, range, |k| k == kind)
}

/// The outermost expression at `range` in the tree under `root`, found as [`node_at`] finds a
/// node.
pub(crate) fn expr_at(root: &SyntaxNode, range: TextRange) -> Option<ast::Expr> {
    outermost_at(root, range, ast::Expr::can_cast).and_then(ast::Expr::cast)
}

/// The outermost node at `range` in the tree under `root` whose kind is one `wanted` says.
fn outermost_at(
    root: &SyntaxNode,
    range: TextRange,
    wanted: impl Fn(K) -> bool,
) -> Option<SyntaxNode> {
    let mut node = root.clone();
    loop {
        if node.text_range() == range && wanted(node.kind()) {
            return Some(node);
        }
        node = node.child_covering(range)?;
    }
}

fn name_of(node: &SyntaxNode) -> (String, TextRange) {
    match ast::name(node) {
        Some(n) => (n.text(), n.syntax().text_range()),
        None => (String::new(), node.text_range()),
    }
}

/// The range of the item's first keyword, or of the whole item.
fn keyword_range(node: &SyntaxNode) -> TextRange {
    node.child_tokens()
        .find(|t| t.kind().is_keyword())
        .map_or_else(|| node.text_range(), |t| t.text_range())
}

/// Who can name the item `node`, by its `pub` or `pub(mod)`.
fn vis_of(node: &SyntaxNode) -> Vis {
    match node.child(K::VIS) {
        Some(v) if v.token(K::MOD_KW).is_some() => Vis::Mod,
        Some(_) => Vis::Pub,
        None => Vis::Private,
    }
}

/// The name a pattern binds and whether it is `mut`, if it is just a name (`x`, `mut x`) or `_`
/// (`None`). A name that is a unit struct or a variant named on its own (in module `module`) is
/// a pattern, not a binding.
fn simple_binding(
    pat: &ast::Pat,
    tree: &ItemTree,
    module: ModuleId,
) -> Option<(Option<String>, bool)> {
    let node = pat.syntax();
    match pat {
        ast::Pat::Wildcard(_) => Some((None, false)),
        ast::Pat::Ident(n) if node.token(K::AT).is_none() && n.child(K::AT_PAT).is_none() => {
            let name = n.child(K::NAME).and_then(ast::Name::cast).map(|n| n.text());
            Some((name, n.token(K::MUT_KW).is_some()))
        }
        ast::Pat::Path(n) => {
            let segments = n
                .child(K::PATH)
                .and_then(ast::Path::cast)
                .map(|p| p.segments())
                .unwrap_or_default();
            match segments.as_slice() {
                [one]
                    if !matches!(
                        tree.lookup(module, one),
                        Some(Def::Adt(_) | Def::Variant(..))
                    ) =>
                {
                    Some((Some(one.clone()), false))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// The program's items, the prelude's, and the derived impls, with their signatures resolved,
/// and their units (`unit.type.1`): what checking sees.
#[salsa::tracked(returns(ref))]
pub fn typed_item_tree(db: &dyn Db, program: Program) -> ItemTree {
    if let Some(kept) = program.kept_read(db) {
        let mut tree = kept.items.clone();
        tree.seal();
        return tree;
    }
    let mut tree = collected(db, program).tree.clone();
    tree.has_quantities = tree.any_units();
    tree.seal();
    tree
}

/// A program's items as they are collected, and what collecting one on top of it starts
/// from.
struct Collected {
    /// The items, with the tagged literals' and all the diagnostics of collecting them.
    tree: ItemTree,
    left: Left,
}

/// What a collector knows beside its tree when it is done, which one collecting more on top
/// of that tree starts with.
#[derive(Clone, Default)]
struct Left {
    /// [`Collector::file_modules`].
    file_modules: IdVec<FileId, ModuleId>,
    /// [`Collector::core_modules`].
    core_modules: Vec<(usize, ModuleId)>,
    /// [`Collector::derivers`].
    derivers: HashMap<FnId, Site>,
    /// [`Collector::derive_for`].
    derive_for: HashMap<(Src, TextRange), FnId>,
    /// [`Collector::derive_by_names`].
    derive_by_names: HashMap<TraitId, (String, TextRange)>,
    /// [`Collector::extern_fns`].
    extern_fns: std::collections::HashSet<(Src, TextRange)>,
}

/// What is kept of a program that another is collected on top of ([`layer`]), beside its
/// items and effects ([`crate::Kept`]): what collecting the other reads of it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Beneath {
    /// Its derived source ([`derived`]).
    expansion: Expansion,
    /// [`Left::file_modules`].
    file_modules: IdVec<FileId, ModuleId>,
    /// [`Left::derivers`], those of its files: each one's function, file, module and where
    /// its node is.
    derivers: Vec<(FnId, FileId, ModuleId, TextRange)>,
    /// [`Left::derive_by_names`].
    derive_by_names: Vec<(TraitId, (String, TextRange))>,
    /// [`Left::extern_fns`].
    extern_fns: Vec<(Src, TextRange)>,
    /// [`odd_named`].
    odd: Vec<crate::ty::Num>,
    /// [`tags::tag_items`].
    pub(crate) tags: tags::TagItems,
    /// [`lengths::length_calls`].
    pub(crate) evaluated: lengths::Evaluations,
    /// `lengths::valued_consts`.
    pub(crate) valued_consts: std::collections::BTreeSet<String>,
}

impl Beneath {
    /// What is kept of `program`, which is collected: `None` if it has a derive function that
    /// is not in a file.
    pub(crate) fn of(db: &dyn Db, program: Program) -> Option<Beneath> {
        let left = &collected(db, program).left;
        let base = base();
        let mut derivers = Vec::new();
        for (f, (src, module, node)) in &left.derivers {
            match src {
                Src::File(file) => derivers.push((*f, *file, *module, node.text_range())),
                Src::Prelude if base.derivers.contains_key(f) => {}
                _ => return None,
            }
        }
        derivers.sort_unstable_by_key(|d| d.0);
        let mut derive_by_names: Vec<_> = left.derive_by_names.clone().into_iter().collect();
        derive_by_names.sort_unstable_by_key(|d| d.0);
        let mut extern_fns: Vec<_> = left.extern_fns.iter().copied().collect();
        extern_fns.sort_unstable_by_key(|(s, r)| (*s, r.start, r.end));
        Some(Beneath {
            expansion: derived(db, program).0.clone(),
            file_modules: left.file_modules.clone(),
            derivers,
            derive_by_names,
            extern_fns,
            odd: odd_named(db, program).clone(),
            tags: tags::tag_items(db, program).clone(),
            evaluated: lengths::length_calls(db, program).clone(),
            valued_consts: lengths::valued_consts(db, program).clone(),
        })
    }
}

/// What is kept of `program` for one collected on top of it, if a check before kept it
/// ([`crate::Program::keep`]).
fn kept_beneath(db: &dyn Db, program: Program) -> Option<&Beneath> {
    program.kept_read(db)?.beneath.as_ref()
}

/// `program`'s items, collected ([`typed_item_tree`] before its units are looked for).
#[salsa::tracked(returns(ref), no_eq)]
fn collected(db: &dyn Db, program: Program) -> Collected {
    // Kept by a check before: its derive functions' nodes are found in their files, which
    // are the only ones read.
    if let (Some(kept), Some(beneath)) = (program.kept_read(db), kept_beneath(db, program)) {
        let base = base();
        let mut derivers = base.derivers.clone();
        for (f, file, module, range) in &beneath.derivers {
            let root = parse(db, file_source(db, program, *file)).syntax();
            if let Some(node) = node_at(&root, K::FN_ITEM, *range) {
                derivers.insert(*f, (Src::File(*file), *module, node));
            }
        }
        return Collected {
            tree: kept.items.clone(),
            left: Left {
                file_modules: beneath.file_modules.clone(),
                core_modules: base.core_modules.clone(),
                derivers,
                derive_for: base.derive_for.clone(),
                derive_by_names: beneath.derive_by_names.iter().cloned().collect(),
                extern_fns: beneath.extern_fns.iter().copied().collect(),
            },
        };
    }
    let (expansion, dparse) = derived(db, program);
    let (mut tree, left) = collect(db, program, expansion, dparse);
    // Those of a program collected on another are the other's, which its tree has.
    if layer(db, program).is_none() {
        tree.diagnostics
            .extend(tags::tag_items(db, program).diagnostics.iter().cloned());
    }
    Collected { tree, left }
}

/// The program's items with their units erased (`unit.erase.1`).
#[salsa::tracked(returns(ref))]
fn erased_item_tree(db: &dyn Db, program: Program) -> ItemTree {
    let mut tree = typed_item_tree(db, program).erase_units();
    tree.seal();
    tree
}

/// The program's items, the prelude's, and the derived impls, with their signatures resolved
/// and their units erased (`unit.erase.1`): what MIR and the implementations see. The same as
/// [`typed_item_tree`] for a program whose items have no units.
pub fn item_tree(db: &dyn Db, program: Program) -> &ItemTree {
    let typed = typed_item_tree(db, program);
    if typed.has_quantities {
        erased_item_tree(db, program)
    } else {
        typed
    }
}

/// The tree without the tagged literals' hidden items, which come from it
/// (`comptime.tag.fields.2`): built only for a program with tagged literals.
#[salsa::tracked(returns(ref))]
fn item_tree_base(db: &dyn Db, program: Program) -> ItemTree {
    let (expansion, dparse) = derived_base(db, program);
    collect(db, program, expansion, dparse).0
}

/// The tree of `program`'s items, with the derived items `expansion` (parsed as `dparse`):
/// the base's, and the program's own collected on top.
fn collect(
    db: &dyn Db,
    program: Program,
    expansion: &Expansion,
    dparse: &Parse,
) -> (ItemTree, Left) {
    let under = layer(db, program);
    let mut c = match under {
        // On the items of the mods its own depends on: the modules are theirs (the program's
        // files and mods are the same), and so is what was evaluated, the program's own mod
        // having none.
        Some(under) => {
            let beneath = collected(db, under);
            let mut c = Collector::new(beneath.tree.clone(), expansion);
            let left = beneath.left.clone();
            c.file_modules = left.file_modules;
            c.core_modules = left.core_modules;
            c.derivers = left.derivers;
            c.derive_for = left.derive_for;
            c.derive_by_names = left.derive_by_names;
            c.extern_fns = left.extern_fns;
            // What was found in the mod's files while they were empty is of no program.
            let files = program.files(db);
            let own = |d: &Diagnostic| {
                files
                    .get(d.file.index())
                    .is_some_and(|f| f.mod_ == ModId::ROOT)
            };
            c.tree.diagnostics.retain(|d| !own(d));
            if let (Some(def), Some(m)) = (c.tree.mods.first_mut(), program.mods(db).first()) {
                def.config.clone_from(&m.config);
            }
            c
        }
        None => {
            let base = base();
            let mut c = Collector::new(base.tree.clone(), expansion);
            c.core_modules.clone_from(&base.core_modules);
            c.derivers.clone_from(&base.derivers);
            c.derive_for.clone_from(&base.derive_for);
            let evaluated = lengths::length_calls(db, program);
            c.tree.length_calls.clone_from(&evaluated.calls);
            c.tree.const_evals.clone_from(&evaluated.items);
            c.program_modules(program.files(db), program.mods(db));
            c
        }
    };
    c.tree.target = Some(*program.target(db));
    let before = c.tree.diagnostics.clone();
    let mut sources = Vec::new();
    for (f, file) in program.files(db).iter().enumerate() {
        if under.is_some() && file.mod_ != ModId::ROOT {
            continue;
        }
        let root = parse(db, file.source).syntax();
        // The items this build has: an `if const` among them is its branch taken
        // (`comptime.config.item.1`).
        let config = program
            .mods(db)
            .get(file.mod_.index())
            .map_or(&[][..], |m| &m.config[..]);
        let mut wrong = Vec::new();
        let items = crate::resolve::chosen_items(&root, &mut |c| match crate::resolve::decide(
            c,
            program.target(db),
            config,
        ) {
            Ok(b) => Some(b),
            Err((at, why)) => {
                wrong.push(Diagnostic::error(Code::E1007, at, why));
                None
            }
        });
        c.reporter.report(Src::File(FileId::new(f)), None, wrong);
        sources.push(Source {
            src: Src::File(FileId::new(f)),
            root,
            from: 0,
            items: Some(items),
        });
    }
    sources.push(Source {
        src: Src::Derived,
        root: dparse.syntax(),
        from: match under {
            Some(under) => derived(db, under).0.text.len().fit::<u32>(),
            None => derive::prelude().text.len().fit::<u32>(),
        },
        items: None,
    });
    c.run(&sources);
    // The properties its manifest asks for of its functions' contracts (`test.property.8`).
    if program.mods(db).first().is_some_and(|m| m.contracts_tested) {
        let own = |f: FileId| {
            let source = sources.iter().find(|s| s.src == Src::File(f));
            source.map(|s| s.root.clone())
        };
        let more = implied::properties(&c.tree, &own);
        c.tree.tests.extend(more);
    }
    // A check of the whole tree finds again what it found in the tree beneath.
    if under.is_some() {
        let mut seen = before;
        let from = seen.len();
        let more = c.tree.diagnostics.split_off(from);
        for d in more {
            if !seen.contains(&d) {
                seen.push(d.clone());
                c.tree.diagnostics.push(d);
            }
        }
    }
    let left = Left {
        file_modules: c.file_modules,
        core_modules: c.core_modules,
        derivers: c.derivers,
        derive_for: c.derive_for,
        derive_by_names: c.derive_by_names,
        extern_fns: c.extern_fns,
    };
    (c.tree, left)
}

/// An item to collect: its source, its module and its node.
type Site = (Src, ModuleId, SyntaxNode);

/// A source to collect items from: its root, and where the items to collect start in it.
struct Source {
    src: Src,
    root: SyntaxNode,
    /// The derived source of a program starts with the prelude's, which the base holds.
    from: u32,
    /// Its items to collect, if not every top-level node from `from`: a file's, the branches
    /// `if const` takes among them in their place (`comptime.config.item.1`).
    items: Option<Vec<SyntaxNode>>,
}

impl Source {
    /// A source all of whose items are collected.
    fn whole(src: Src, root: SyntaxNode) -> Source {
        Source {
            src,
            root,
            from: 0,
            items: None,
        }
    }

    /// Its nodes to collect.
    fn items(&self) -> Vec<SyntaxNode> {
        match &self.items {
            Some(items) => items.clone(),
            None => self
                .root
                .children()
                .filter(|n| n.text_range().start >= self.from)
                .collect(),
        }
    }
}

/// The parts of an item to collect, by source.
#[derive(Default)]
struct Nodes {
    adts: Vec<Site>,
    types: Vec<Site>,
    traits: Vec<Site>,
    impls: Vec<Site>,
    fns: Vec<Site>,
    /// The `dimension` and `unit` items (`unit.dim.1`, `unit.decl.1`).
    dims: Vec<Site>,
    units: Vec<Site>,
    /// Each test: its file, its module, its node, and for an example in a doc comment
    /// (`test.doc.1`), the test's name.
    tests: Vec<(FileId, ModuleId, SyntaxNode, Option<String>)>,
}

struct Collector<'a> {
    tree: ItemTree,
    reporter: Reporter<'a>,
    /// The module of the item being collected.
    module: ModuleId,
    /// Whether the item being collected is derived code.
    derived: bool,
    /// The module of each file of the program.
    file_modules: IdVec<FileId, ModuleId>,
    /// The built-in `core` mod's modules: where each one's source starts in the prelude's, and
    /// the module.
    core_modules: Vec<(usize, ModuleId)>,
    /// Each derive function (`comptime.derive.1`), by index among the functions: its source,
    /// its module and its node.
    derivers: HashMap<FnId, (Src, ModuleId, SyntaxNode)>,
    /// Each derive function's `#[derive_for(…)]` (`comptime.derive.for.1`), by the
    /// attribute's source and range: the function, whose template each impl it makes is.
    derive_for: HashMap<(Src, TextRange), FnId>,
    /// The template of each derive function asked for it ([`Collector::template_methods`]).
    templates: HashMap<FnId, Option<SyntaxNode>>,
    /// While a template's methods are collected: what its parameter is.
    template: Option<crate::items::Template>,
    /// Each trait's `#[derive_by(f)]`, by the trait's index: the name it gives, before it is
    /// resolved.
    derive_by_names: HashMap<TraitId, (String, TextRange)>,
    /// The functions declared in `extern "C"` blocks (`ffi.extern.1`), by source and node.
    extern_fns: std::collections::HashSet<(Src, TextRange)>,
    /// The first struct or enum this collector adds.
    first_adt: usize,
}

impl<'a> Collector<'a> {
    /// A collector that adds to `tree`, the derived source being `expansion`.
    fn new(tree: ItemTree, expansion: &'a Expansion) -> Collector<'a> {
        Collector {
            tree,
            reporter: Reporter::new(expansion),
            module: ModuleId::PRELUDE,
            derived: false,
            file_modules: IdVec::default(),
            core_modules: Vec::new(),
            derivers: HashMap::new(),
            derive_for: HashMap::new(),
            templates: HashMap::new(),
            template: None,
            derive_by_names: HashMap::new(),
            extern_fns: std::collections::HashSet::new(),
            first_adt: usize::MAX,
        }
    }
}

impl Collector<'_> {
    /// What names in types mean in the item being collected.
    fn scope(&self) -> Scope<'_> {
        Scope {
            module: self.module,
            derived: self.derived,
            template: self.template.as_ref().map(|t| (t.var.as_str(), &t.ty)),
            collecting: self.first_adt,
            ..Scope::new(&self.tree)
        }
    }

    /// Enters the item at `site`: its module, and whether it is derived.
    fn enter(&mut self, src: Src, module: ModuleId) {
        self.module = module;
        self.derived = src == Src::Derived;
    }

    /// The modules every tree starts with (`modules.md`: Mods and modules): the prelude's, and
    /// those of the built-in `core` mod, each starting where its source does. `core` is the
    /// last of a tree's mods: here, the only one.
    fn prelude_modules(&mut self) {
        let core = ModId::ROOT;
        self.tree
            .modules
            .push(ModuleDef::new(ModId::PRELUDE, Vec::new()));
        let root = self.tree.modules.next_id();
        self.tree.modules.push(ModuleDef::new(core, Vec::new()));
        let mut start = CORE_START;
        for (name, src) in CORE_MODULES {
            let m = self.tree.modules.next_id();
            self.tree
                .modules
                .push(ModuleDef::new(core, vec![name.to_string()]));
            self.tree.modules[root].children.insert(name.to_string(), m);
            self.core_modules.push((start, m));
            start += src.len();
        }
        self.tree.mods.push(ModDef {
            name: "core".to_string(),
            root,
            deps: std::collections::BTreeMap::new(),
            stub: false,
            capabilities: moddil_project::Capabilities::ALL,
            config: Vec::new(),
        });
    }

    /// A program's mods and modules, added to the base's: each mod's root module, and a module
    /// for each file and each directory of files, nested by their paths. The mods come before
    /// `core`, which every one depends on (as `core`, unless it names a dependency so itself).
    fn program_modules(&mut self, files: &[crate::db::ProgramFile], mods: &[crate::db::ModInfo]) {
        let core = ModId::new(mods.len());
        for m in &mut self.tree.modules {
            if m.mod_ != ModId::PRELUDE {
                m.mod_ = core;
            }
        }
        for (i, m) in mods.iter().enumerate() {
            let root = self.tree.modules.next_id();
            self.tree
                .modules
                .push(ModuleDef::new(ModId::new(i), Vec::new()));
            let mut deps: std::collections::BTreeMap<String, ModId> =
                m.deps.iter().cloned().collect();
            deps.entry("core".to_string()).or_insert(core);
            self.tree.mods.insert(
                ModId::new(i),
                ModDef {
                    name: m.name.clone(),
                    root,
                    deps,
                    stub: m.stub,
                    capabilities: m.capabilities,
                    config: m.config.clone(),
                },
            );
        }
        for (f, file) in files.iter().enumerate() {
            let mut at = self.tree.mods[file.mod_].root;
            for (k, name) in file.module.iter().enumerate() {
                at = match self.tree.modules[at].children.get(name) {
                    Some(&c) => c,
                    None => {
                        let c = self.tree.modules.next_id();
                        self.tree
                            .modules
                            .push(ModuleDef::new(file.mod_, file.module[..=k].to_vec()));
                        self.tree.modules[at].children.insert(name.clone(), c);
                        c
                    }
                };
            }
            let m = &mut self.tree.modules[at];
            m.file = Some(FileId::new(f));
            m.exe = file.exe;
            self.file_modules.push(at);
        }
    }

    /// The module of the prelude's source at offset `at`: the prelude's, or a `core` module's.
    fn prelude_module_at(&self, at: usize) -> ModuleId {
        if at < CORE_START {
            return ModuleId::PRELUDE;
        }
        self.core_modules
            .iter()
            .rev()
            .find(|(s, _)| at >= *s)
            .map_or(ModuleId::PRELUDE, |(_, m)| *m)
    }

    /// For a derived impl at `range`: the derive function whose `#[derive_for(…)]` made it
    /// (`comptime.derive.for.1`), if one did.
    fn derive_for_of(&self, range: TextRange) -> Option<FnId> {
        match self.reporter.origin_src(range) {
            Some(made_by) => self.derive_for.get(&made_by).copied(),
            None => None,
        }
    }

    /// The module the derived item `node` belongs to: its type's.
    fn derived_module(&self, node: &SyntaxNode) -> ModuleId {
        match self.reporter.origin_src(node.text_range()) {
            Some((Src::File(f), _)) => self.file_modules[f],
            // A `core` module's type, whose derive is in that module.
            Some((Src::Prelude, attr)) => self.prelude_module_at(attr.start as usize),
            _ => ModuleId::PRELUDE,
        }
    }

    /// Declares `name` in module `module` (E0103 if the module already has the name).
    fn declare(&mut self, src: Src, name: &str, def: Def, vis: Vis, range: TextRange) {
        // Of derived code, only the items a wrapped function's expansion names have names.
        if name.is_empty()
            || (src == Src::Derived && !name.starts_with("__") && !self.reporter.named(range))
        {
            return;
        }
        let m = &mut self.tree.modules[self.module];
        if let Some(first) = m.items.get(name) {
            let first = first.range;
            self.reporter.report(
                src,
                None,
                vec![
                    Diagnostic::error(
                        Code::E0103,
                        range,
                        format!("`{name}` is defined more than once"),
                    )
                    .with_label(first, "first defined here"),
                ],
            );
            return;
        }
        if let Some(i) = m.imports.iter().find(|i| i.name == name) {
            let first = i.range;
            self.reporter.report(
                src,
                None,
                vec![
                    Diagnostic::error(
                        Code::E0103,
                        range,
                        format!("`{name}` is imported here, so it cannot be defined too"),
                    )
                    .with_label(first, "imported here"),
                ],
            );
            return;
        }
        m.items.insert(name.to_string(), Entry { def, vis, range });
    }

    /// The imports of a `use` item (`modules.md`: Imports).
    fn use_item(&mut self, src: Src, node: &SyntaxNode) {
        let vis = vis_of(node);
        let mut out = Vec::new();
        let mut ds = Vec::new();
        if let Some(tree) = node.child(K::USE_TREE) {
            use_tree(&tree, &[], vis, &mut out, &mut ds);
        }
        self.reporter.report(src, None, ds);
        for i in out {
            let m = &self.tree.modules[self.module];
            let first = m
                .imports
                .iter()
                .find(|x| x.name == i.name && !i.glob)
                .map(|x| x.range);
            if let Some(first) = first {
                self.reporter.report(
                    src,
                    None,
                    vec![
                        Diagnostic::error(
                            Code::E0103,
                            i.range,
                            format!("`{}` is imported more than once", i.name),
                        )
                        .with_label(first, "first imported here"),
                    ],
                );
                continue;
            }
            self.tree.modules[self.module].imports.push(i);
        }
    }

    /// The module the top-level `node` of source `src` is in.
    fn module_of(&self, src: Src, node: &SyntaxNode) -> ModuleId {
        match src {
            Src::Prelude => self.prelude_module_at(node.text_range().start as usize),
            Src::File(f) => self.file_modules[f],
            Src::Derived => self.derived_module(node),
        }
    }

    /// Collects the items of `sources`, adding them to the tree's, and checks them.
    fn run(&mut self, sources: &[Source]) {
        // Where the items collected here start, among the tree's.
        let from = self.tree.counts();
        let mut nodes = Nodes::default();
        for source in sources {
            self.gather(source, &mut nodes);
        }
        self.first_adt = self.tree.adts.len();
        let first_free = self.declare_items(&nodes);
        self.define_items(&nodes, &from, first_free);
        // The attributes on fields and variants are ones their types' derives read.
        let attr_fns = self.check_attr_uses(from.adts, &nodes.adts);
        self.signatures(first_free, &nodes.fns);
        // The functions the attributes name, now that their signatures are known.
        self.check_attr_fns(attr_fns);
        self.defaults(sources, from.fns);
        self.field_defaults(from.adts);
        self.number_opaques(from.fns);
        for (file, module, node, doc) in &nodes.tests {
            self.enter(Src::File(*file), *module);
            let sigs = self.test_sigs(node, *file, doc.clone());
            self.tree.tests.extend(sigs);
        }
        self.validate(&from);
        for source in sources {
            self.check_doc_links(source);
        }
        let (shown, hidden) = self.reporter.finish();
        self.tree.diagnostics.extend(shown);
        self.tree.hidden.extend(hidden);
    }

    /// Sorts what `source` holds into `nodes`, by kind, reporting what is no item; the files'
    /// imports and attributes are read here.
    fn gather(&mut self, source: &Source, nodes: &mut Nodes) {
        let (src, root) = (source.src, &source.root);
        if let Src::File(f) = src {
            self.gather_examples(f, root, nodes);
        }
        for attr in ast::inner_attrs(root) {
            let module = self.module_of(src, attr.syntax());
            // `#![component(server)]`: the module is a component (`dist.component.1`).
            if attr.is("component") {
                self.component_attr(src, module, &attr);
            } else {
                self.reporter.report(
                    src,
                    None,
                    vec![Diagnostic::unsupported(
                        attr.syntax().text_range(),
                        "an attribute",
                    )],
                );
            }
        }
        for node in source.items() {
            let module = self.module_of(src, &node);
            self.gather_item(src, module, &node, nodes);
        }
    }

    /// The examples in the doc comments of `file`, each a test of its module (`test.doc.1`), its
    /// code where the example is.
    fn gather_examples(&mut self, file: FileId, root: &SyntaxNode, nodes: &mut Nodes) {
        let text = root.text().to_string();
        let mut seen: Vec<String> = Vec::new();
        for ex in moddil_syntax::doc_examples(root, &text) {
            let parse = moddil_syntax::parse(&ex.source);
            let ds: Vec<Diagnostic> = parse
                .errors()
                .iter()
                .map(|e| Diagnostic::error(Code::E0001, e.range, e.message.clone()))
                .collect();
            if !ds.is_empty() {
                self.reporter.report(Src::File(file), None, ds);
                continue;
            }
            let Some(t) = node_at(&parse.syntax(), K::TEST_ITEM, ex.range) else {
                continue;
            };
            let mut name = if ex.item.is_empty() {
                "example".to_string()
            } else {
                format!("example of {}", ex.item)
            };
            let n = seen.iter().filter(|x| **x == name).count();
            seen.push(name.clone());
            if n > 0 {
                name = format!("{name} {}", n + 1);
            }
            nodes
                .tests
                .push((file, self.file_modules[file], t, Some(name)));
        }
    }

    /// Puts the item `node`, in `module`, among those of its kind.
    fn gather_item(&mut self, src: Src, module: ModuleId, node: &SyntaxNode, nodes: &mut Nodes) {
        match node.kind() {
            K::STRUCT_ITEM | K::ENUM_ITEM | K::VIEW_ITEM => {
                nodes.adts.push((src, module, node.clone()));
            }
            K::TRAIT_ITEM => nodes.traits.push((src, module, node.clone())),
            K::IMPL_ITEM => nodes.impls.push((src, module, node.clone())),
            K::FN_ITEM | K::CONST_ITEM => nodes.fns.push((src, module, node.clone())),
            // C functions (`ffi.extern.1`): free functions without bodies, by symbol.
            K::EXTERN_BLOCK => {
                let abi = node
                    .token(K::STRING)
                    .map(|t| t.text().trim_matches('"').to_string());
                if abi.as_deref() != Some("C") {
                    self.reporter.report(
                        src,
                        None,
                        vec![Diagnostic::error(
                            Code::E0222,
                            keyword_range(node),
                            "an `extern` block declares C functions: `extern \"C\" { … }`",
                        )],
                    );
                }
                for f in node.children().filter(|c| c.kind() == K::FN_ITEM) {
                    self.extern_fns.insert((src, f.text_range()));
                    nodes.fns.push((src, module, f));
                }
            }
            K::TYPE_ITEM => nodes.types.push((src, module, node.clone())),
            K::DIMENSION_ITEM => nodes.dims.push((src, module, node.clone())),
            K::UNIT_ITEM => nodes.units.push((src, module, node.clone())),
            K::TEST_ITEM | K::PROPERTY_ITEM if src.is_file() => {
                nodes.tests.push((
                    src.file().unwrap_or(FileId::new(0)),
                    module,
                    node.clone(),
                    None,
                ));
            }
            K::USE_ITEM if src.is_file() => {
                self.enter(src, module);
                self.use_item(src, node);
            }
            K::MOD_ITEM => self.reporter.report(
                src,
                None,
                vec![Diagnostic::error(
                    Code::E0702,
                    keyword_range(node),
                    "a file is a module, and modules are not declared: \
                     `src/a/b.moddil` is the module `a::b`",
                )],
            ),
            // The file's own attributes are read above; a doc comment has none.
            K::INNER_ATTR | K::ERROR => {}
            _ => self.reporter.report(
                src,
                None,
                vec![Diagnostic::unsupported(
                    keyword_range(node),
                    "this kind of item",
                )],
            ),
        }
    }

    /// Names each item, before any type or signature is resolved, so that they can name each
    /// other in any order. Returns the first of the free functions, which `nodes.fns` lists.
    fn declare_items(&mut self, nodes: &Nodes) -> usize {
        for (src, module, node) in &nodes.adts {
            self.enter(*src, *module);
            self.adt_skeleton(*src, node);
        }
        for (src, module, node) in &nodes.traits {
            self.enter(*src, *module);
            self.trait_skeleton(*src, node);
        }
        for (src, module, node) in &nodes.types {
            self.enter(*src, *module);
            self.type_skeleton(*src, node);
        }
        // The dimensions and units, which types name, before any type is resolved.
        let mut unit_items = self.unit_skeletons(&nodes.dims, &nodes.units);
        self.unit_defs(&mut unit_items);
        let first_free = self.free_fns(&nodes.fns);
        self.const_values(first_free, &nodes.fns);
        for (k, (src, module, node)) in nodes.fns.iter().enumerate() {
            if templates::is_deriver(node) {
                self.derivers
                    .insert(FnId::new(first_free + k), (*src, *module, node.clone()));
                if let Some((range, _)) = derive::derive_for_attr(node) {
                    let made_by = (*src, range);
                    self.derive_for.insert(made_by, FnId::new(first_free + k));
                }
            }
        }
        first_free
    }

    /// Resolves what the types, traits and impls are made of; `from` is where the tree's items
    /// declared from `nodes` start, and `first_free` the first of its functions.
    fn define_items(&mut self, nodes: &Nodes, from: &Counts, first_free: usize) {
        self.type_items(from.types, &nodes.types);
        // The traits' headers before the fields, which may name an associated type through a
        // bound (`bits: T::Bits`).
        for (i, (src, module, node)) in nodes.traits.iter().enumerate() {
            self.enter(*src, *module);
            self.trait_header(TraitId::new(from.traits + i), *src, node);
        }
        for (i, (src, module, node)) in nodes.adts.iter().enumerate() {
            self.enter(*src, *module);
            self.adt_fields(AdtId::new(from.adts + i), *src, node);
        }
        // The values const items give const arguments of other types than `int`, once the
        // fields they set are known.
        self.const_data(first_free, &nodes.fns);
        for (i, (src, module, node)) in nodes.traits.iter().enumerate() {
            self.enter(*src, *module);
            self.trait_methods(TraitId::new(from.traits + i), *src, node);
        }
        for (src, module, node) in &nodes.impls {
            self.enter(*src, *module);
            // A derive of a trait that is neither derivable nor a stub mod's was reported at
            // its attribute (`mod.stub.1`).
            if *src == Src::Derived
                && !tags::is_wrapper_impl(node)
                && let Some(tr) = derived_trait(node)
                && !self.stub_trait(&tr)
                && self.derive_fn(&tr).is_none()
                && self.derive_for_of(node.text_range()).is_none()
                && !self.reporter.component_code(node.text_range())
            {
                continue;
            }
            self.impl_item(*src, node);
        }
    }

    /// The `type` items `types`, the tree's from `first` on: each after the ones its type names,
    /// so an alias may name one written after it.
    fn type_items(&mut self, first: usize, types: &[Site]) {
        let (order, cyclic) = type_order(types);
        for k in order {
            let (src, module, node) = &types[k];
            self.enter(*src, *module);
            // A `type` item that stands for itself names no type (`type.alias.cycle.1`).
            if cyclic[k] {
                let def = &self.tree.types[TypeId::new(first + k)];
                let d = Diagnostic::error(
                    Code::E0211,
                    def.name_range,
                    format!(
                        "`{}` is defined in terms of itself, so it names no type: a type that \
                         holds itself is a `struct` or an `enum`, behind a `Box`",
                        def.name
                    ),
                );
                let origin = self.reporter.origin(*src, node.text_range());
                self.reporter.report(*src, origin, vec![d]);
            }
            self.type_item(TypeId::new(first + k), *src, node);
        }
    }

    /// The signatures of the free functions and constants `fns`, the tree's from `first_free` on.
    fn signatures(&mut self, first_free: usize, fns: &[Site]) {
        // A const holding a tagged literal with fields names the struct its `read` gives
        // (`DATE::Fields`, `comptime.tag.fields.3`): known before a signature names it.
        for (k, (src, module, node)) in fns.iter().enumerate() {
            if let Some(range) = tags::const_literal(node)
                && let Some(Def::Adt(a)) = self.tree.lookup(*module, &tags::fields_name(range))
            {
                let _ = src;
                self.tree.fns[FnId::new(first_free + k)].tag_fields = Some(a);
            }
        }
        for (k, (src, module, node)) in fns.iter().enumerate() {
            self.enter(*src, *module);
            if node.kind() == K::CONST_ITEM {
                let sig = self.const_sig(node, *src);
                self.tree.fns[FnId::new(first_free + k)] = sig;
            } else if self.derivers.contains_key(&FnId::new(first_free + k)) {
                let sig = self.deriver_sig(node, *src);
                self.tree.fns[FnId::new(first_free + k)] = sig;
            } else if parts::is_part(node) {
                self.tree.fns[FnId::new(first_free + k)] = self.part_sig(node, *src);
            } else if let Some(f) = ast::FnItem::cast(node.clone()) {
                let sig = self.fn_sig(
                    &f,
                    *src,
                    sigs::Declared {
                        container: Container::Free,
                        parent: &Generics::default(),
                        self_ty: None,
                        impl_assoc: None,
                    },
                );
                self.tree.fns[FnId::new(first_free + k)] = sig;
            }
        }
    }

    /// The checks on the finished tree, of the items from `from` on.
    fn validate(&mut self, from: &Counts) {
        // The checks on the finished tree. Recursive types come first: they make the fields of
        // a type that contains itself errors, so the later checks need not care.
        let found = validate::recursive_types(&mut self.tree, from);
        self.report_found(found);
        let found = validate::copy_types(&self.tree, from);
        self.report_found(found);
        for d in validate::derived_fields(&self.tree, from) {
            self.reporter.push_in(d.file, d);
        }
        let found = self.refinement_bases(from);
        self.report_found(found);
        let found = validate::check_impls(&self.tree, from);
        self.report_found(found);
        let found = validate::bounded_types(&self.tree, from);
        self.report_found(found);
        let found = validate::const_params(&self.tree);
        self.report_found(found);
        let found = validate::odd_width_fields(&self.tree, from);
        self.report_found(found);
        let found = validate::packed_structs(&self.tree, from);
        self.report_found(found);
        let found = validate::c_pointers(&self.tree, from);
        self.report_found(found);
        let found = validate::overlap(&self.tree, from);
        self.report_found(found);
        let found = validate::entry_points(&self.tree, from);
        self.report_found(found);
        let found = validate::signature_effects(&mut self.tree, from);
        self.report_found(found);
        let found = validate::imports(&self.tree);
        self.report_found(found);
        let found = validate::exposed(&self.tree, from);
        self.report_found(found);
    }

    /// The errors of the bases of the refinements from `from` on.
    fn refinement_bases(&self, from: &Counts) -> Vec<validate::Found> {
        let mut found = Vec::new();
        // A refinement's base is `Debug`, for `RefinementError` (`refine.new.1`).
        if let Some(debug) = self.tree.lang_ref(LangTrait::Debug) {
            for t in self.tree.types.since(from.types) {
                // A generic one's is checked where `new` is called (`refine.generic.1`).
                if t.refinement.is_none() || t.ty == Ty::Error || t.ty.has_param() {
                    continue;
                }
                let mut solver = crate::traits::Solver::new(&self.tree, &[]);
                if solver.implements(&t.ty, &debug) == crate::traits::Answer::No {
                    found.push((
                        t.src,
                        None,
                        Diagnostic::error(
                            Code::E0402,
                            t.name_range,
                            format!(
                                "`{}` refines `{}`, which must implement `Debug` for `RefinementError`",
                                t.name, t.ty
                            ),
                        ),
                    ));
                }
            }
        }
        // A refinement's base holds nothing that changes with no `&mut` borrow of the value
        // (`refine.shared.1`): a generic one's is asked again where `new` is called.
        for t in self.tree.types.since(from.types) {
            if t.refinement.is_some() && t.ty != Ty::Error && self.tree.shares_state(&t.ty) {
                found.push((
                    t.src,
                    None,
                    Diagnostic::error(
                        Code::E1105,
                        t.name_range,
                        format!(
                            "`{}` refines `{}`, which holds what can change with no `&mut` \
                             borrow of the value (a cell, a `Weak`, a channel's end, a raw \
                             pointer, a `dyn` value or a closure): its predicate could turn \
                             false with nothing to check it",
                            t.name, t.ty
                        ),
                    ),
                ));
            }
        }
        found
    }

    /// Checks that the links to code in the doc comments of `source`, a file, name it
    /// (`test.doc.link.1`).
    fn check_doc_links(&mut self, source: &Source) {
        let (src, root) = (source.src, &source.root);
        let Src::File(f) = src else { return };
        let Some(module) = self.tree.modules.iter().position(|m| m.file == Some(f)) else {
            return;
        };
        let ds: Vec<Diagnostic> = moddil_syntax::doc_links(root)
            .into_iter()
            .filter(|(link, _)| !self.doc_link_resolves(ModuleId::new(module), link))
            .map(|(link, range)| {
                Diagnostic::error(
                    Code::E0113,
                    range,
                    format!(
                        "`[[{link}]]` names nothing: no item, member or module is called that here"
                    ),
                )
            })
            .collect();
        self.reporter.report(src, None, ds);
    }

    /// Whether doc link `link` (`Account::open`) names something from `module`: an item or
    /// module, or a method, field or variant of a type, or a trait's method.
    fn doc_link_resolves(&self, module: ModuleId, link: &str) -> bool {
        let segs: Vec<&str> = link.split("::").collect();
        let Some(last) = segs.last() else {
            return false;
        };
        match self.tree.path(module, &segs) {
            Ok((_, n)) if n == segs.len() => true,
            Ok((Def::Adt(a), n)) if n + 1 == segs.len() => {
                let def = &self.tree.adts[a];
                def.variants
                    .iter()
                    .any(|v| v.name == *last || v.fields.iter().any(|f| f.name == *last))
                    || self.tree.impls.iter().any(|i| {
                        i.self_ty.adt() == Some(a)
                            && i.methods.iter().any(|&m| self.tree.fns[m].name == *last)
                    })
            }
            Ok((Def::Trait(t), n)) if n + 1 == segs.len() => self.tree.traits[t]
                .methods
                .iter()
                .any(|&m| self.tree.fns[m].name == *last),
            _ => false,
        }
    }

    /// Declares the free functions `fns` in their modules, with placeholder signatures that are
    /// filled in later, and returns the index of the first.
    fn free_fns(&mut self, fns: &[Site]) -> usize {
        let first = self.tree.fns.len();
        for (k, (src, module, node)) in fns.iter().enumerate() {
            self.enter(*src, *module);
            let (name, range) = name_of(node);
            let vis = match src {
                Src::File(_) => vis_of(node),
                Src::Prelude if vis_of(node) == Vis::Mod => Vis::Mod,
                _ => Vis::Pub,
            };
            // A prelude derive function with `#[derive_for]` is never named: its impls are
            // made where it is (`comptime.derive.for.1`), and its name is not the prelude's.
            let unnamed = *src == Src::Prelude && derive::derive_for_attr(node).is_some();
            if !unnamed {
                self.declare(*src, &name, Def::Fn(FnId::new(first + k)), vis, range);
            }
            self.tree.fns.push(FnSig::free(name, *src, *module, vis));
        }
        first
    }

    /// The value of each free `int` const item whose initialiser folds from its syntax
    /// (`generic.const.3`), the first of `fns` being function `first`.
    fn const_values(&mut self, first: usize, fns: &[Site]) {
        let consts: HashMap<FnId, (ModuleId, SyntaxNode)> = fns
            .iter()
            .enumerate()
            .filter(|(_, (src, _, node))| {
                node.kind() == K::CONST_ITEM
                    && src.is_file()
                    && node
                        .children()
                        .find_map(ast::Type::cast)
                        .is_some_and(|t| t.syntax().text() == "int")
            })
            .map(|(k, (_, module, node))| (FnId::new(first + k), (*module, node.clone())))
            .collect();
        // With those of the tree this is collected on, which an initialiser may name.
        let mut done = std::mem::take(&mut self.tree.const_values);
        for &f in consts.keys() {
            let _ = fold_const(&self.tree, &consts, &mut done, f, &mut Vec::new());
        }
        self.tree.const_values = done;
    }

    /// The value of each free const item of a type a const parameter may have other than `int`
    /// (`bool`, `char`, `&str`, a struct or an enum), folded from its initialiser
    /// (`generic.const.5`), the first of `fns` being function `first`.
    fn const_data(&mut self, first: usize, fns: &[Site]) {
        let mut consts = HashMap::new();
        for (k, (src, module, node)) in fns.iter().enumerate() {
            if node.kind() != K::CONST_ITEM || !src.is_file() {
                continue;
            }
            self.enter(*src, *module);
            if let Some(ty) = node
                .children()
                .find_map(ast::Type::cast)
                .and_then(|t| self.const_param_ty(&t))
                .filter(|t| *t != Ty::Int)
            {
                consts.insert(FnId::new(first + k), (*module, node.clone(), ty));
            }
        }
        let mut items = ItemConsts {
            tree: &self.tree,
            consts: &consts,
            // With those of the tree this is collected on.
            done: self.tree.const_data.clone(),
            seen: Vec::new(),
            module: ModuleId::new(0),
        };
        let mut keys: Vec<FnId> = consts.keys().copied().collect();
        keys.sort_unstable();
        for f in keys {
            let _ = items.fold(f);
        }
        self.tree.const_data = items.done;
    }

    fn report_found(&mut self, found: Vec<validate::Found>) {
        for (src, origin, d) in found {
            self.reporter.report(src, origin, vec![d]);
        }
    }

    /// The type parameters a `GENERIC_PARAMS` node declares, after `parent`'s, and the nodes of
    /// their bounds.
    fn params(
        &mut self,
        src: Src,
        origin: Option<Origin>,
        node: Option<SyntaxNode>,
        parent: &[GenericParam],
    ) -> (Vec<GenericParam>, Vec<(usize, SyntaxNode)>) {
        let mut params = parent.to_vec();
        let mut bounded = Vec::new();
        let mut ds = Vec::new();
        let mut defaulted = false;
        if let Some(g) = node {
            // The names the item writes in units, read when its first type parameter is.
            let mut in_units: Option<Vec<String>> = None;
            for p in g.children() {
                match p.kind() {
                    K::TYPE_PARAM => {
                        let (name, range) = name_of(&p);
                        if let Some(first) = params.iter().find(|q| q.name == name) {
                            ds.push(
                                Diagnostic::error(
                                    Code::E0104,
                                    range,
                                    format!("the type parameter `{name}` is declared twice"),
                                )
                                .with_label(first.range, "first declared here"),
                            );
                        }
                        // A default (`generic.default.1`) is resolved with the item's other
                        // types; only a trait's, a struct's or an enum's parameter has one.
                        let owner = g.parent().map(|o| o.kind());
                        if p.token(K::EQ).is_some() {
                            if !matches!(
                                owner,
                                Some(K::TRAIT_ITEM | K::STRUCT_ITEM | K::ENUM_ITEM | K::VIEW_ITEM)
                            ) {
                                ds.push(Diagnostic::error(
                                    Code::E0404,
                                    p.text_range(),
                                    "only a trait's, a struct's or an enum's type parameter has a \
                                     default",
                                ));
                            }
                            defaulted = true;
                        } else if defaulted {
                            ds.push(Diagnostic::error(
                                Code::E0404,
                                p.text_range(),
                                "type parameters with defaults come after those without",
                            ));
                        }
                        bounded.push((params.len(), p.clone()));
                        // One the item writes in a unit is a unit parameter (`unit.param.1`).
                        let unit = in_units
                            .get_or_insert_with(|| {
                                g.parent()
                                    .map(|o| units::names_in_units(&o))
                                    .unwrap_or_default()
                            })
                            .contains(&name);
                        params.push(GenericParam {
                            name,
                            range,
                            konst: false,
                            const_ty: None,
                            default: None,
                            unit,
                            dim: None,
                        });
                    }
                    // `const N: int` (`generic.const.1`): its arguments are lengths.
                    K::CONST_PARAM => {
                        let (name, range) = name_of(&p);
                        if let Some(first) = params.iter().find(|q| q.name == name) {
                            ds.push(
                                Diagnostic::error(
                                    Code::E0104,
                                    range,
                                    format!("the parameter `{name}` is declared twice"),
                                )
                                .with_label(first.range, "first declared here"),
                            );
                        }
                        let ty = p.children().find_map(ast::Type::cast);
                        let const_ty = ty.as_ref().and_then(|t| self.const_param_ty(t));
                        // A struct's or enum's may name an enum declared after it: found with
                        // its fields.
                        let adt = matches!(
                            g.parent().map(|o| o.kind()),
                            Some(K::STRUCT_ITEM | K::ENUM_ITEM | K::VIEW_ITEM)
                        );
                        if const_ty.is_none() && !adt {
                            ds.push(Diagnostic::unsupported(
                                p.text_range(),
                                "a const parameter of a type other than `int`, `bool`, `char`, \
                                 `&str`, or a struct or enum without type parameters",
                            ));
                        } else if p.token(K::EQ).is_some() {
                            ds.push(Diagnostic::unsupported(
                                p.text_range(),
                                "a default const parameter",
                            ));
                        }
                        params.push(GenericParam {
                            name,
                            range,
                            konst: true,
                            const_ty,
                            default: None,
                            unit: false,
                            dim: None,
                        });
                    }
                    _ => {}
                }
            }
        }
        self.reporter.report(src, origin, ds);
        (params, bounded)
    }

    /// The type of a const parameter's values written `t` (`generic.const.5`): `int`, `bool`,
    /// `char`, `&str`, or a struct or enum without type parameters declared so far (its fields
    /// are checked once they are known, [`validate::const_params`]).
    fn const_param_ty(&self, t: &ast::Type) -> Option<Ty> {
        let text = t.syntax().text().to_string();
        let name = text.trim();
        if name == "&str" {
            return Some(Ty::reference(false, Ty::Str));
        }
        if let Some(ty @ (Ty::Int | Ty::Bool | Ty::Char)) = Ty::primitive(name) {
            return Some(ty);
        }
        let segs = crate::resolve::plain_path(t)?;
        let names: Vec<&str> = segs.iter().map(String::as_str).collect();
        match self.tree.path(self.module, &names) {
            Ok((Def::Adt(a), n)) if n == segs.len() => {
                let def = &self.tree.adts[a];
                def.generics
                    .params
                    .is_empty()
                    .then(|| Ty::Adt(a, def.name.as_str().into(), std::sync::Arc::new([])))
            }
            _ => None,
        }
    }

    /// The defaults of the type parameters `node`'s `GENERIC_PARAMS` declare
    /// (`generic.default.1`), resolved in `scope`, set on `params` from index `first` on (a
    /// trait's start after `Self`).
    fn param_defaults(
        node: &SyntaxNode,
        first: usize,
        params: &mut [GenericParam],
        scope: &Scope,
        ds: &mut Vec<Diagnostic>,
    ) {
        let declared = node
            .child(K::GENERIC_PARAMS)
            .into_iter()
            .flat_map(|g| g.children().collect::<Vec<_>>())
            .filter(|c| matches!(c.kind(), K::TYPE_PARAM | K::CONST_PARAM));
        for (k, p) in declared.enumerate() {
            if p.kind() != K::TYPE_PARAM || p.token(K::EQ).is_none() {
                continue;
            }
            let Some(t) = p.children().find_map(ast::Type::cast) else {
                continue;
            };
            let ty = resolve_type(&t, scope, ds);
            if let Some(slot) = params.get_mut(first + k) {
                slot.default = Some(ty);
            }
        }
    }

    /// Reports the parts of an item this slice does not support. `attrs_handled` says the caller
    /// reads the item's attributes itself.
    fn unsupported_parts(&mut self, src: Src, node: &SyntaxNode, attrs_handled: bool) {
        let mut ds = Vec::new();
        let parts = |k| {
            matches!(
                k,
                K::OUTER_ATTR | K::EFFECT_CLAUSE | K::CONTRACT | K::RESUME_CLAUSE
            )
        };
        for c in node.children_of(parts) {
            let what = match c.kind() {
                K::OUTER_ATTR if attrs_handled || crate::is_doc(&c) => continue,
                K::OUTER_ATTR => "an attribute",
                // A function's effects are read with its signature, its contracts with its body.
                K::EFFECT_CLAUSE | K::CONTRACT if node.kind() == K::FN_ITEM => continue,
                K::EFFECT_CLAUSE => "an effect clause",
                K::CONTRACT => "a contract",
                K::RESUME_CLAUSE => "a `resume` clause",
                _ => continue,
            };
            ds.push(Diagnostic::unsupported(c.text_range(), what));
        }
        self.reporter.report(src, None, ds);
    }
}

/// The names the input of `attr` lists: `server, worker` for `placement(server, worker)`, each
/// with where it is.
fn attr_names(attr: &ast::Attr) -> Vec<(String, TextRange)> {
    attr.input()
        .map(|i| {
            i.descendants()
                .into_iter()
                .flat_map(|n| n.child_tokens().collect::<Vec<_>>())
                .filter(|t| t.kind() == K::IDENT)
                .map(|t| (t.text().to_string(), t.text_range()))
                .collect()
        })
        .unwrap_or_default()
}

impl Collector<'_> {
    /// `#![component(placement)]` on module `module`'s file (`dist.component.1`).
    fn component_attr(&mut self, src: Src, module: ModuleId, attr: &ast::Attr) {
        let names = attr_names(attr);
        let at = attr.syntax().text_range();
        let mut ds = Vec::new();
        match names.as_slice() {
            [(name, range)] => match crate::items::Placement::named(name) {
                Some(p) if self.tree.modules[module].component.is_none() => {
                    self.tree.modules[module].component = Some(p);
                }
                Some(_) => ds.push(Diagnostic::error(
                    Code::E0706,
                    at,
                    "a module is one component: `#![component(…)]` is written once",
                )),
                None => ds.push(Diagnostic::error(
                    Code::E0706,
                    *range,
                    format!(
                        "`{name}` is not a placement: `client`, `server`, `worker`, `edge` or \
                         `peer`"
                    ),
                )),
            },
            _ => ds.push(Diagnostic::error(
                Code::E0706,
                at,
                "a component has one placement: `#![component(server)]`",
            )),
        }
        self.reporter.report(src, None, ds);
    }

    /// The placements `#[placement(…)]` on item `node` allows (`dist.placement.1`), reporting
    /// a name that is not one.
    fn placement_attr(&mut self, src: Src, node: &SyntaxNode) -> Vec<crate::items::Placement> {
        let mut out = Vec::new();
        let mut ds = Vec::new();
        for attr in ast::attrs(node).iter().filter(|a| a.is("placement")) {
            for (name, range) in attr_names(attr) {
                match crate::items::Placement::named(&name) {
                    Some(p) if !out.contains(&p) => out.push(p),
                    Some(_) => {}
                    None => ds.push(Diagnostic::error(
                        Code::E0706,
                        range,
                        format!(
                            "`{name}` is not a placement: `client`, `server`, `worker`, `edge` \
                             or `peer`"
                        ),
                    )),
                }
            }
        }
        self.reporter.report(src, None, ds);
        out.sort();
        out
    }
}

/// The imports a `USE_TREE` makes, after the path `prefix`: `a::b`, `a::b as c`, `a::{b, c}`.
fn use_tree(
    tree: &SyntaxNode,
    prefix: &[(String, TextRange)],
    vis: Vis,
    out: &mut Vec<Import>,
    ds: &mut Vec<Diagnostic>,
) {
    let mut path = prefix.to_vec();
    if let Some(p) = tree.child(K::PATH) {
        for seg in p.children().filter(|c| c.kind() == K::PATH_SEGMENT) {
            if let Some(t) = seg.child_tokens().find(|t| !t.kind().is_trivia()) {
                path.push((t.text().to_string(), t.text_range()));
            }
        }
    }
    if let Some(list) = tree.child(K::USE_LIST) {
        let mut selfs = 0;
        for sub in list.children().filter(|c| c.kind() == K::USE_TREE) {
            // `self` in a group imports the module the path names (`mod.use.self.1`):
            // `use a::b::{self, C}`, `{self as h}`.
            let segs: Vec<moddil_syntax::SyntaxToken> = sub
                .child(K::PATH)
                .into_iter()
                .flat_map(|p| {
                    p.children()
                        .filter(|c| c.kind() == K::PATH_SEGMENT)
                        .collect::<Vec<_>>()
                })
                .filter_map(|seg| seg.child_tokens().find(|t| !t.kind().is_trivia()))
                .collect();
            if let [only] = segs.as_slice()
                && only.text() == "self"
                && sub.child(K::USE_LIST).is_none()
                && let Some((last, last_range)) = path.last().cloned()
            {
                selfs += 1;
                if selfs > 1 {
                    ds.push(Diagnostic::error(
                        Code::E0702,
                        only.text_range(),
                        "`self` is named once in an import group",
                    ));
                    continue;
                }
                let (name, range) = match sub.child(K::NAME).and_then(ast::Name::cast) {
                    Some(n) => (n.text(), n.syntax().text_range()),
                    None => (last, last_range),
                };
                out.push(Import {
                    name,
                    path: path.clone(),
                    vis,
                    range,
                    glob: false,
                });
                continue;
            }
            use_tree(&sub, &path, vis, out, ds);
        }
        return;
    }
    if let Some(star) = tree.token(K::STAR) {
        // Only a prelude module is imported whole (`mod.use.glob.1`).
        if path.last().is_some_and(|(n, _)| n == "prelude") {
            out.push(Import {
                name: "*".to_string(),
                path,
                vis,
                range: star.text_range(),
                glob: true,
            });
        } else {
            ds.push(Diagnostic::error(
                Code::E0702,
                star.text_range(),
                "imports name what they bring in: `use x::*` is only for a module named `prelude`",
            ));
        }
        return;
    }
    let (name, range) = match tree.child(K::NAME).and_then(ast::Name::cast) {
        Some(n) => (n.text(), n.syntax().text_range()),
        None => match path.last() {
            Some((n, r)) => (n.clone(), *r),
            None => return,
        },
    };
    if matches!(name.as_str(), "mod" | "self" | "super") {
        ds.push(Diagnostic::error(
            Code::E0702,
            range,
            format!("`use` imports an item or a module, and `{name}` alone is neither"),
        ));
        return;
    }
    out.push(Import {
        name,
        path,
        vis,
        range,
        glob: false,
    });
}

impl Collector<'_> {
    /// Declares a `type` item's name (`refine.1`); its type is resolved with
    /// [`Collector::type_item`].
    fn type_skeleton(&mut self, src: Src, node: &SyntaxNode) {
        let (name, name_range) = name_of(node);
        let vis = match src {
            Src::File(_) => vis_of(node),
            _ => Vis::Pub,
        };
        let index = self.tree.types.next_id();
        self.declare(src, &name, Def::Type(index), vis, name_range);
        // A refinement written in a type is shown as written: `(u32 where self >= 1)`.
        let name = if name.starts_with("__Refined_") {
            let base = node.children().find_map(ast::Type::cast);
            let pred = node.children().find_map(ast::Expr::cast);
            match (base, pred) {
                (Some(b), Some(p)) => {
                    format!("({} where {})", b.syntax().text(), p.syntax().text())
                }
                _ => name,
            }
        } else {
            name
        };
        let (params, _) = self.params(src, None, node.child(K::GENERIC_PARAMS), &[]);
        self.tree.types.push(crate::items::TypeDef {
            name,
            name_range,
            src,
            module: self.module,
            vis,
            node: node.text_range(),
            ty: Ty::Error,
            params,
            preds: Vec::new(),
            refinement: None,
        });
    }

    /// A `type` item's type: an alias's, or a refinement's base, with the refinement's functions
    /// `X::holds` and `X::new`.
    fn type_item(&mut self, k: TypeId, src: Src, node: &SyntaxNode) {
        let mut ds = Vec::new();
        let pred = node.children().find_map(ast::Expr::cast);
        let params = self.tree.types[k].params.clone();
        // The bounds on its parameters (`type.alias.bound.1`): each type parameter's, by its
        // place among the parameters.
        let bounded: Vec<(usize, SyntaxNode)> = node
            .child(K::GENERIC_PARAMS)
            .map(|g| {
                g.children()
                    .filter(|p| matches!(p.kind(), K::TYPE_PARAM | K::CONST_PARAM))
                    .enumerate()
                    .filter(|(_, p)| p.kind() == K::TYPE_PARAM)
                    .collect()
            })
            .unwrap_or_default();
        let preds = crate::resolve::preds_of(
            node,
            &bounded,
            &Scope {
                params: &params,
                ..self.scope()
            },
            &mut ds,
        );
        let ty = match node.children().find_map(ast::Type::cast) {
            Some(t) => resolve_type(
                &t,
                &Scope {
                    params: &params,
                    preds: &preds,
                    ..self.scope()
                },
                &mut ds,
            ),
            None => Ty::Error,
        };
        self.tree.types[k].preds = preds.clone();
        let name_range = self.tree.types[k].name_range;
        // A base that holds a borrow: `holds` and `new` give back a borrow from their argument
        // (`refine.view.1`).
        let ret_from = if self.tree.is_view(&ty) {
            vec![0]
        } else {
            Vec::new()
        };
        let origin = self.reporter.origin(src, node.text_range());
        self.reporter.report(src, origin, ds);
        self.tree.types[k].ty = ty.clone();
        let Some(pred) = pred else {
            return;
        };
        let def = &self.tree.types[k];
        let refined = Ty::Refined(k, def.name.as_str().into(), def.identity().into());
        // Its functions are generic as it is (`refine.generic.1`); `new` shows a value its
        // predicate does not hold for, so the base must be `Debug` for its arguments.
        let generics = Generics {
            params: params.clone(),
            parent: 0,
            preds,
        };
        let mut new_generics = generics.clone();
        if ty.has_param()
            && let Some(debug) = self.tree.lang_ref(LangTrait::Debug)
        {
            new_generics.preds.push(crate::items::Pred {
                ty: ty.clone(),
                trait_ref: debug,
                assoc: Vec::new(),
                control: 0,
                from: Vec::new(),
                range: name_range,
            });
        }
        let param = crate::items::ParamSig {
            name: Some("self".to_string()),
            mutable: false,
            range: name_range,
            ty: ty.clone(),
            destructures: false,
            from: Vec::new(),
        };
        let error = self
            .tree
            .lang(LangType::RefinementError)
            .map_or(Ty::Error, |a| self.tree.adts[a].ty_with(a, Vec::new()));
        let sig = |name: &str, ret: Ty, fails: Ty, is_new: bool| FnSig {
            name_range,
            node: node.text_range(),
            params: vec![param.clone()],
            ret,
            has_body: true,
            origin,
            fails,
            track_caller: true,
            no_alloc: false,
            is_const: !is_new,
            kind: FnKind::Refine { of: k, new: is_new },
            generics: generics.clone(),
            ret_from: ret_from.clone(),
            ..FnSig::free(name.to_string(), src, def.module, def.vis)
        };
        let holds = self.tree.fns.next_id();
        // `holds` gives the value back, so a base that is not `Copy` is not used up.
        let holds_sig = sig(
            "holds",
            Ty::tuple(vec![Ty::Bool, ty.clone()]),
            Ty::Never,
            false,
        );
        let mut new_sig = sig("new", refined, error, true);
        new_sig.generics = new_generics;
        // For a value matched through a borrow, the test of what it points to (`refine.pat.2`).
        // The predicate's `self` is that value in it too (`Lowerer::pointed`).
        let scalar = matches!(ty, Ty::Int | Ty::Num(_) | Ty::Bool | Ty::Char | Ty::Error);
        let by_ref = (!scalar).then(|| {
            let mut s = sig("holds_ref", Ty::Bool, Ty::Never, false);
            s.params[0].ty = Ty::reference(false, ty.clone());
            s
        });
        self.tree.fns.push(holds_sig);
        self.tree.fns.push(new_sig);
        let holds_ref = by_ref.map(|s| {
            self.tree.fns.push(s);
            holds.after(2)
        });
        // A scalar is copied out of the borrow for `p`, which is written of a value.
        let check = holds_ref.unwrap_or_else(|| {
            let mut s = sig("check", Ty::Bool, Ty::Never, false);
            s.params[0].ty = Ty::reference(false, ty.clone());
            s.params[0].name = Some("{at}".to_string());
            self.tree.fns.push(s);
            holds.after(2)
        });
        self.tree.types[k].refinement = Some(crate::items::Refinement {
            clause: pred.syntax().text().to_string().trim().to_string(),
            holds,
            new: holds.after(1),
            holds_ref,
            check,
        });
    }
}

impl Collector<'_> {
    /// The trait `path` (`Encode`, `mod::codec::Encode`) names in the current module, as a
    /// `#[derive(…)]` there names one.
    fn trait_named(&self, path: &str) -> Option<TraitId> {
        let segs: Vec<&str> = path.split("::").collect();
        match self.tree.path(self.module, &segs) {
            Ok((Def::Trait(t), n)) if n == segs.len() => Some(t),
            _ => None,
        }
    }

    /// Whether `path`, named in the current module, is a trait of a stub mod, whose derive
    /// declares an impl of it (`mod.stub.1`).
    fn stub_trait(&self, path: &str) -> bool {
        self.trait_named(path).is_some_and(|t| {
            let m = self.tree.traits[t].module;
            self.tree
                .mods
                .get(self.tree.mod_of(m))
                .is_some_and(|d| d.stub)
        })
    }

    /// Each opaque result type (`type.impl.ret.1`) of the functions from `first` on names its
    /// function.
    fn number_opaques(&mut self, first: usize) {
        let number = |t: &Ty, f: FnId| match t {
            Ty::Opaque(o) => Ty::Opaque(std::sync::Arc::new(crate::ty::OpaqueTy {
                func: f,
                ..(**o).clone()
            })),
            t => t.clone(),
        };
        for (f, sig) in self.tree.fns.iter_mut().enumerate().skip(first) {
            if !matches!(sig.ret, Ty::Opaque(_)) {
                continue;
            }
            sig.ret = number(&sig.ret, FnId::new(f));
            for p in &mut sig.opaque {
                p.ty = number(&p.ty, FnId::new(f));
            }
        }
    }

    /// The default values of the fields of the structs and enums from `first` on
    /// (`item.struct.default.1`): each a hidden const of the field's type, in the type's
    /// module, as a parameter's default is.
    fn field_defaults(&mut self, first: usize) {
        for a in self.tree.adts.ids_from(first) {
            let (src, module, name) = {
                let adt = &self.tree.adts[a];
                (adt.src, adt.module, adt.name.clone())
            };
            for v in 0..self.tree.adts[a].variants.len() {
                for k in 0..self.tree.adts[a].variants[v].fields.len() {
                    let field = &self.tree.adts[a].variants[v].fields[k];
                    let Some((range, _)) = field.default_value else {
                        continue;
                    };
                    let hidden = format!("{name}::{}", field.name);
                    let ty = field.ty.clone();
                    let generics = default_generics(&ty, &self.tree.adts[a].generics);
                    let func = self.tree.fns.next_id();
                    self.tree.fns.push(FnSig {
                        name_range: range,
                        node: range,
                        ret: ty,
                        has_body: true,
                        kind: FnKind::Default,
                        is_const: true,
                        generics,
                        ..FnSig::free(hidden, src, module, Vis::Pub)
                    });
                    self.tree.adts[a].variants[v].fields[k].default_value =
                        Some((range, Some(func)));
                }
            }
        }
    }

    /// The defaults of the parameters of the functions from `first` on
    /// (`expr.call.default.1`): each a hidden const of the parameter's type, in the function's
    /// module, whose value is the default.
    fn defaults(&mut self, sources: &[Source], first: usize) {
        // A template's method is the prelude's, whatever is collected.
        let prelude = prelude_parse().syntax();
        for f in self.tree.fns.ids_from(first) {
            let sig = &self.tree.fns[f];
            let skip = usize::from(sig.self_kind.is_some());
            // A contract's hidden function is given every argument: its method's defaults are
            // the method's alone.
            if sig.is_const_item()
                || sig.is_default()
                || sig.contract().is_some()
                || sig.params.len() <= skip
            {
                continue;
            }
            let root = match sig.src {
                Src::Prelude => Some(&prelude),
                src => sources.iter().find(|s| s.src == src).map(|s| &s.root),
            };
            let Some(node) = root
                .and_then(|root| node_at(root, K::FN_ITEM, sig.node))
                .and_then(ast::FnItem::cast)
            else {
                continue;
            };
            let (src, module, container) = (sig.src, sig.module, sig.container);
            let params: Vec<ast::Param> = node
                .params()
                .map(|l| l.params().collect())
                .unwrap_or_default();
            let mut defaults = vec![None; sig.params.len()];
            for (k, p) in params.iter().enumerate() {
                let default = p.syntax().children_of(ast::Expr::can_cast).next();
                let Some(e) = default.and_then(ast::Expr::cast) else {
                    continue;
                };
                let Some(param) = self.tree.fns[f].params.get(k + skip).cloned() else {
                    continue;
                };
                let range = e.syntax().text_range();
                let what = if matches!(container, Container::Impl(i)
                    if self.tree.impls[i].trait_ref.is_some())
                {
                    Some(Diagnostic::error(
                        Code::E0216,
                        range,
                        "a default is written on the trait's method, which this one inherits",
                    ))
                } else {
                    None
                };
                if let Some(d) = what {
                    let origin = self.reporter.origin(src, node.syntax().text_range());
                    self.reporter.report(src, origin, vec![d]);
                    continue;
                }
                let name = self.tree.fns[f].name.clone();
                // As visible as the function: its type is one the function's signature names.
                let vis = self.tree.fns[f].vis;
                defaults[k + skip] = Some(self.tree.fns.next_id());
                let hidden = format!("{name}::{}", param.name.clone().unwrap_or_default());
                let generics = default_generics(&param.ty, &self.tree.fns[f].generics);
                self.tree.fns.push(FnSig {
                    name_range: range,
                    node: range,
                    ret: param.ty.clone(),
                    has_body: true,
                    kind: FnKind::Default,
                    is_const: true,
                    generics,
                    ..FnSig::free(hidden, src, module, vis)
                });
            }
            if defaults.iter().any(Option::is_some) {
                self.tree.fns[f].defaults = defaults;
            }
        }
    }
}

/// The type parameters of the hidden const that is a default of type `ty`, of a field or a
/// parameter of an item with parameters `of`: the item's, with their bounds, where the type
/// names one (the const then has a value for each instance, `comptime.static.1`), and else none.
fn default_generics(ty: &Ty, of: &Generics) -> Generics {
    if !ty.has_param() {
        return Generics::default();
    }
    Generics {
        parent: 0,
        ..of.clone()
    }
}

/// The trait a derived impl, `impl Trait for T { … }`, is of, if a `derive` attribute named it:
/// not one of the prelude's the compiler names itself, from the prelude's module.
fn derived_trait(node: &SyntaxNode) -> Option<String> {
    let t = node.children().find_map(ast::Type::cast)?;
    let text = t.syntax().text().to_string().trim().to_string();
    (!text.starts_with(moddil_syntax::PRELUDE_ROOT)).then_some(text)
}

/// The order to resolve `type` items in: each after the `type` items of its module that its type
/// names by a one-segment path (depth first, a cycle stopping where it closes), so an item may
/// name one written after it; and the items that name themselves so.
fn type_order(types: &[(Src, ModuleId, SyntaxNode)]) -> (Vec<usize>, Vec<bool>) {
    let name = |n: &SyntaxNode| {
        n.child(K::NAME)
            .and_then(ast::Name::cast)
            .map(|x| x.text())
            .unwrap_or_default()
    };
    let names: Vec<String> = types.iter().map(|(_, _, n)| name(n)).collect();
    // The other `type` items each one's type names.
    let deps: Vec<Vec<usize>> = types
        .iter()
        .map(|(src, module, node)| {
            let Some(t) = node.children().find_map(ast::Type::cast) else {
                return Vec::new();
            };
            t.syntax()
                .descendants_of(|k| k == K::PATH)
                .into_iter()
                .filter_map(|p| {
                    let segs: Vec<SyntaxNode> = p
                        .children()
                        .filter(|c| c.kind() == K::PATH_SEGMENT)
                        .collect();
                    let [one] = segs.as_slice() else { return None };
                    let id = one.child_tokens().find(|t| t.kind() == K::IDENT)?;
                    (0..types.len()).find(|&j| {
                        names[j] == id.text() && types[j].0 == *src && types[j].1 == *module
                    })
                })
                .collect()
        })
        .collect();
    let mut order = Vec::new();
    // 1 while an item's own names are being visited, 2 after.
    let mut seen = vec![0u8; types.len()];
    let mut cyclic = vec![false; types.len()];
    fn visit(
        k: usize,
        deps: &[Vec<usize>],
        seen: &mut [u8],
        cyclic: &mut [bool],
        order: &mut Vec<usize>,
    ) {
        match seen[k] {
            // It names itself, through the ones being visited.
            1 => cyclic[k] = true,
            2 => {}
            _ => {
                seen[k] = 1;
                for &d in &deps[k] {
                    visit(d, deps, seen, cyclic, order);
                }
                seen[k] = 2;
                order.push(k);
            }
        }
    }
    for k in 0..types.len() {
        visit(k, &deps, &mut seen, &mut cyclic, &mut order);
    }
    (order, cyclic)
}

/// Const item `f`'s value, folded from its initialiser (`generic.const.3`), with the others it
/// names first; `seen` are those being folded, so one naming itself is not followed forever.
fn fold_const(
    tree: &ItemTree,
    consts: &HashMap<FnId, (ModuleId, SyntaxNode)>,
    done: &mut std::collections::BTreeMap<FnId, Result<i64, String>>,
    f: FnId,
    seen: &mut Vec<FnId>,
) -> Result<i64, String> {
    if let Some(v) = done.get(&f) {
        return v.clone();
    }
    if seen.contains(&f) {
        return Err("it is defined by itself".to_string());
    }
    let Some((module, node)) = consts.get(&f) else {
        return Err("it is not an `int` const".to_string());
    };
    let Some(init) = node.children().find_map(ast::Expr::cast) else {
        return Err("it has no value".to_string());
    };
    seen.push(f);
    let v = crate::constfold::fold(&init, &mut |name| match name {
        crate::constfold::Name::Path(segs) => {
            let names: Vec<&str> = segs.iter().map(String::as_str).collect();
            match tree.path(*module, &names) {
                Ok((Def::Fn(g), n))
                    if n == segs.len() && (consts.contains_key(&g) || done.contains_key(&g)) =>
                {
                    Some(fold_const(tree, consts, done, g, seen))
                }
                _ => None,
            }
        }
        crate::constfold::Name::Call(range) => tree.call_length(*module, range),
    });
    seen.pop();
    done.insert(f, v.clone());
    v
}

/// The const items whose values const arguments of types other than `int` may name, folded as
/// they are needed (`generic.const.5`).
struct ItemConsts<'a> {
    tree: &'a ItemTree,
    /// Each such item's module, node and type, by its function's index.
    consts: &'a HashMap<FnId, (ModuleId, SyntaxNode, Ty)>,
    done: std::collections::BTreeMap<FnId, Result<crate::ty::ConstValue, String>>,
    /// Those being folded, so one naming itself is not followed forever.
    seen: Vec<FnId>,
    /// The module of the item being folded.
    module: ModuleId,
}

impl ItemConsts<'_> {
    fn fold(&mut self, f: FnId) -> Result<crate::ty::ConstValue, String> {
        if let Some(v) = self.done.get(&f) {
            return v.clone();
        }
        if self.seen.contains(&f) {
            return Err("it is defined by itself".to_string());
        }
        let Some((module, node, ty)) = self.consts.get(&f).cloned() else {
            return Err("it holds no value a const parameter may have".to_string());
        };
        let Some(init) = node.children().find_map(ast::Expr::cast) else {
            return Err("it has no value".to_string());
        };
        if let Err(why) = crate::constvalue::valued(self.tree, &ty, &mut Vec::new()) {
            self.done.insert(f, Err(why.clone()));
            return Err(why);
        }
        self.seen.push(f);
        let outer = std::mem::replace(&mut self.module, module);
        let at = crate::constvalue::At {
            tree: self.tree,
            module,
        };
        let mut v = crate::constvalue::value(&init, Some(&ty), at, self);
        // One whose initialiser is code was run before the program was collected.
        if v.is_err()
            && let Some(file) = self.tree.modules[module].file
            && let Some(ran) = self
                .tree
                .const_evals
                .get(&(file, self.tree.fns[f].name.clone()))
        {
            v = ran
                .clone()
                .and_then(|ran| crate::constvalue::ran(self.tree, &ty, &ran));
        }
        self.module = outer;
        self.seen.pop();
        self.done.insert(f, v.clone());
        v
    }
}

impl crate::constvalue::Consts for ItemConsts<'_> {
    fn int(&mut self, name: crate::constfold::Name<'_>) -> Option<Result<i64, String>> {
        match name {
            crate::constfold::Name::Path(segs) => {
                let names: Vec<&str> = segs.iter().map(String::as_str).collect();
                match self.tree.path(self.module, &names) {
                    Ok((Def::Fn(g), n)) if n == segs.len() => {
                        self.tree.const_values.get(&g).cloned()
                    }
                    _ => None,
                }
            }
            crate::constfold::Name::Call(range) => self.tree.call_length(self.module, range),
        }
    }

    fn call(&mut self, range: TextRange) -> Option<Result<crate::Evaluated, String>> {
        self.tree.call_value(self.module, range)
    }

    fn item(&mut self, f: FnId) -> Option<Result<crate::ty::ConstValue, String>> {
        (self.consts.contains_key(&f) || self.done.contains_key(&f)).then(|| self.fold(f))
    }
}
