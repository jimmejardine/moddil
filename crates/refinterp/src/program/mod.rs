//! A program's items, the prelude's and the files', as tables: functions, structs and enums,
//! traits and impls. Built once, then read-only.
//!
//! Items are kept by a **key**: a prelude item's is its name (`Option`), and a file's item's is
//! its module and name (`3:Point`), so two modules may each have a `Point`. [`Program::resolve`]
//! says what a path names in a module (`modules.md`), and [`dispatch`] which method a value's
//! kind gets.

use std::collections::{BTreeMap, HashMap};

use moddil_syntax::ast::{self, AstNode};
use moddil_syntax::{SyntaxKind as K, SyntaxNode};

use crate::value::{Head, Value};
use crate::{CORE_MODULES, PRELUDE};

mod dispatch;

/// How a struct or variant is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shape {
    Named,
    Tuple,
    Unit,
}

#[derive(Clone, Debug)]
pub(crate) struct VariantInfo {
    pub(crate) name: String,
    pub(crate) shape: Shape,
    /// Field names in declaration order (`0`, `1`, … for positional fields).
    pub(crate) fields: Vec<String>,
    /// The fields' types as written.
    pub(crate) types: Vec<Option<ast::Type>>,
    /// Whether it is marked `#[default]`.
    pub(crate) default: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct AdtInfo {
    /// Its name, as written.
    pub(crate) name: String,
    pub(crate) is_enum: bool,
    pub(crate) variants: Vec<VariantInfo>,
    /// The type parameters' names.
    pub(crate) params: Vec<String>,
    /// The traits it derives.
    pub(crate) derives: Vec<String>,
    /// Whether its variants are named on their own (`Some`, `None`).
    pub(crate) bare: bool,
    /// The module it is declared in, whose names its fields' types use.
    pub(crate) module: usize,
    /// A struct's `invariant`s (`contract.invariant.1`), and the file they are in.
    pub(crate) invariants: Vec<ast::Expr>,
    /// Whether it is `#[repr(packed)]` (`num.packed.1`).
    pub(crate) packed: bool,
    /// Whether it is `#[repr(C)]`: its fields in the order written (`ffi.repr.1`).
    pub(crate) repr_c: bool,
    pub(crate) file: Option<u32>,
}

/// How a method takes `self`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelfKind {
    Value,
    Ref,
    RefMut,
}

/// A function: free, or a method of an impl or a trait.
#[derive(Clone, Debug)]
pub(crate) struct FnDef {
    pub(crate) node: ast::FnItem,
    /// Whether it is the files' code (not the prelude's).
    pub(crate) user: bool,
    /// The file it is in (for the prelude's code, none of the program's).
    pub(crate) file: u32,
    /// The module whose names it uses.
    pub(crate) module: u32,
    /// Its own type parameters' names.
    pub(crate) params: Vec<String>,
    pub(crate) self_kind: Option<SelfKind>,
    /// Whether it is a destructor, whose `self` is not dropped again.
    pub(crate) destructor: bool,
    /// Whether it is `#[track_caller]` (`attr.track-caller.1`).
    pub(crate) tracked: bool,
    /// Its wrappers, if it has any (`attr.around.1`).
    pub(crate) wrapping: Option<std::sync::Arc<Wrapping>>,
    /// For a method of a derive's template (`comptime.template.1`): the template's parameter,
    /// and the type it is instantiated for: a struct, or a built-in type
    /// (`comptime.derive.for.1`).
    pub(crate) template: Option<(String, Head)>,
}

/// What a wrapped function's expansion needs (`attr.around.1`).
#[derive(Debug)]
pub(crate) struct Wrapping {
    /// The function's key.
    pub(crate) key: String,
    /// Each `#[around(…)]`'s input, outermost first: a function's path, or a call of one.
    pub(crate) wrappers: Vec<ast::Expr>,
    /// The key of its `f::Args` struct.
    pub(crate) args: String,
    /// Its path, as `FnInfo` gives it.
    pub(crate) path: String,
    /// Its parameters: each one's name and type as written.
    pub(crate) params: Vec<(String, String)>,
    /// Its attributes, each as written inside `#[…]`, and the effects its `with` lists.
    pub(crate) attrs: Vec<String>,
    pub(crate) effects: Vec<String>,
}

pub(crate) struct ImplInfo {
    /// The trait's key.
    pub(crate) trait_: Option<String>,
    pub(crate) head: Head,
    /// The module it is in.
    pub(crate) module: u32,
    /// The trait as written, until it is resolved.
    trait_path: Option<Vec<String>>,
    pub(crate) self_ty: ast::Type,
    /// The trait's first type argument as written (`impl Add<Duration> for Instant`), if any:
    /// which of two impls of one trait for one type an operator calls (`generic.default.1`).
    pub(crate) trait_arg: Option<ast::Type>,
    pub(crate) params: Vec<String>,
    pub(crate) methods: HashMap<String, FnDef>,
    /// Its consts' initialisers, by name (`item.const.assoc.1`).
    pub(crate) consts: HashMap<String, ast::Expr>,
    /// Its associated types, by name: what `T::Name` is for a `T` of its type
    /// (`generic.assoc.1`).
    pub(crate) types: HashMap<String, ast::Type>,
    /// Whether it is for every type: its self type is a type parameter of its own with no
    /// bounds (`impl<T> ToRc for T`).
    pub(crate) blanket: bool,
}

pub(crate) struct TraitInfo {
    pub(crate) methods: HashMap<String, FnDef>,
    /// The values its consts have by default, by name (`item.const.assoc.1`).
    pub(crate) consts: HashMap<String, ast::Expr>,
    /// The derive function `#[derive_by(f)]` names (`attr.derive-by.1`), and the module to find
    /// it in.
    pub(crate) derive_by: Option<(String, usize)>,
}

/// Where a method comes from.
#[derive(Clone)]
pub(crate) enum Method {
    /// Code: a function, with the impl it is in (`None` for a trait's default).
    Code(FnDef, Option<usize>),
    /// A derived trait's method, built in: `Clone`, `PartialEq`, `PartialOrd` or `Ord`.
    Derived(String),
    /// The built-in `Clone` of a borrow, a tuple or `()`: a copy.
    Copy,
}

impl Method {
    pub(crate) fn self_kind(&self) -> Option<SelfKind> {
        match self {
            Method::Code(f, _) => f.self_kind,
            Method::Derived(_) | Method::Copy => Some(SelfKind::Ref),
        }
    }
}

/// What a name in a module names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Def {
    /// A function, a struct or enum, or a trait, by its key.
    Item(String),
    /// A variant named on its own (`Some`): its enum's key and its name.
    Variant(String, String),
    /// A module.
    Module(usize),
}

/// A module: the names it declares and imports, and the modules inside it.
#[derive(Default)]
pub(crate) struct Module {
    pub(crate) mod_: usize,
    names: HashMap<String, Def>,
    imports: Vec<(String, Vec<String>)>,
    children: HashMap<String, usize>,
}

/// A mod: its root module and the mods it depends on, by the names it calls them.
pub(crate) struct ModEntry {
    root: usize,
    deps: HashMap<String, usize>,
}

/// A test: its name, body, file and module.
pub(crate) struct TestDef {
    pub(crate) name: String,
    pub(crate) body: ast::Block,
    pub(crate) file: u32,
    pub(crate) module: u32,
    /// For a test run for listed types (`test.for.2`): its type parameter's name, and the type
    /// this instance is for.
    pub(crate) instance: Option<(String, ast::Type)>,
}

/// The prelude's module.
pub(crate) const PRELUDE_MODULE: usize = 0;

/// A program's items: the prelude's and the files'.
pub(crate) struct Program {
    /// The files' texts.
    pub(crate) texts: Vec<String>,
    /// The files' paths, as messages show them.
    pub(crate) paths: Vec<String>,
    pub(crate) fns: HashMap<String, FnDef>,
    pub(crate) adts: HashMap<String, AdtInfo>,
    pub(crate) traits: HashMap<String, TraitInfo>,
    pub(crate) impls: Vec<ImplInfo>,
    pub(crate) tests: Vec<TestDef>,
    pub(crate) modules: Vec<Module>,
    mods: Vec<ModEntry>,
    /// The `core` mod's `os` module (`os.1`).
    pub(crate) core_os: usize,
    /// The `core` mod's `gpu` module (`gpu.1`).
    pub(crate) core_gpu: usize,
    /// The const items, by key: their initialiser and the module whose names it uses.
    pub(crate) consts: HashMap<String, (ast::Expr, usize)>,
    /// The `type` items, by key (`refine.1`).
    pub(crate) types: HashMap<String, TypeInfo>,
    /// The refinements with methods or impls of their own (`refine.own.1`): their values are
    /// told from their base's.
    pub(crate) own: std::collections::HashSet<String>,
    /// The `unit` and `dimension` items, by key (`unit.decl.1`), with their modules; the units
    /// in the order they are declared.
    pub(crate) unit_items: HashMap<String, (SyntaxNode, usize)>,
    pub(crate) dim_items: HashMap<String, (SyntaxNode, usize)>,
    pub(crate) unit_order: Vec<String>,
    /// What each unit is, worked out the first time it is asked.
    unit_infos: std::sync::Mutex<HashMap<String, crate::units::UnitInfo>>,
    /// Each file's module path.
    file_paths: Vec<Vec<String>>,
    /// The syntax trees: the prelude's, `core`'s, then each file's.
    roots: Vec<SyntaxNode>,
    /// The sources, which each task parses again (`task.sched.1`).
    sources: crate::machine::tasks::Sources,
}

/// A `type` item: an alias, or a refinement with its predicate.
#[derive(Clone, Debug)]
pub(crate) struct TypeInfo {
    pub(crate) name: String,
    /// The type it names, or the refinement's base.
    pub(crate) ty: ast::Type,
    /// A refinement's predicate, and its text as written.
    pub(crate) pred: Option<(ast::Expr, String)>,
    pub(crate) module: usize,
}

impl Program {
    pub(crate) fn new(files: &[crate::SourceSpec], mods: &[crate::ModSpec]) -> Program {
        let mut p = Program {
            texts: files.iter().map(|f| f.text.clone()).collect(),
            paths: files.iter().map(|f| f.path.clone()).collect(),
            fns: HashMap::new(),
            consts: HashMap::new(),
            types: HashMap::new(),
            own: std::collections::HashSet::new(),
            unit_items: HashMap::new(),
            dim_items: HashMap::new(),
            unit_order: Vec::new(),
            unit_infos: std::sync::Mutex::new(HashMap::new()),
            adts: HashMap::new(),
            traits: HashMap::new(),
            impls: Vec::new(),
            tests: Vec::new(),
            modules: vec![Module::default()],
            mods: Vec::new(),
            file_paths: files.iter().map(|f| f.module.clone()).collect(),
            roots: Vec::new(),
            core_os: usize::MAX,
            core_gpu: usize::MAX,
            sources: std::sync::Arc::new((files.to_vec(), mods.to_vec())),
        };
        for (i, m) in mods.iter().enumerate() {
            let root = p.modules.len();
            p.modules.push(Module {
                mod_: i,
                ..Module::default()
            });
            p.mods.push(ModEntry {
                root,
                deps: m
                    .deps
                    .iter()
                    .map(|(n, d)| (n.clone(), *d as usize))
                    .collect(),
            });
        }
        let mut file_modules = Vec::new();
        for f in files {
            let mut at = p.mods[f.mod_ as usize].root;
            for name in &f.module {
                at = match p.modules[at].children.get(name) {
                    Some(&c) => c,
                    None => {
                        let c = p.modules.len();
                        p.modules.push(Module {
                            mod_: f.mod_ as usize,
                            ..Module::default()
                        });
                        p.modules[at].children.insert(name.clone(), c);
                        c
                    }
                };
            }
            file_modules.push(at);
        }
        // The built-in `core` mod and its modules; every mod depends on it.
        let core = p.mods.len();
        let core_root = p.modules.len();
        p.modules.push(Module {
            mod_: core,
            ..Module::default()
        });
        let mut core_modules = Vec::new();
        for (name, _) in CORE_MODULES {
            let m = p.modules.len();
            p.modules.push(Module {
                mod_: core,
                ..Module::default()
            });
            p.modules[core_root].children.insert(name.to_string(), m);
            core_modules.push(m);
            if name == "os" {
                p.core_os = m;
            }
            if name == "gpu" {
                p.core_gpu = m;
            }
        }
        for m in &mut p.mods {
            m.deps.entry("core".to_string()).or_insert(core);
        }
        p.mods.push(ModEntry {
            root: core_root,
            deps: HashMap::new(),
        });
        let prelude = moddil_syntax::parse(PRELUDE).syntax();
        for item in prelude.children() {
            p.item(None, PRELUDE_MODULE, item);
        }
        p.roots.push(prelude);
        for ((_, src), m) in CORE_MODULES.iter().zip(core_modules) {
            let core_items = moddil_syntax::parse(src).syntax();
            for item in core_items.children() {
                p.item(None, m, item);
            }
            p.roots.push(core_items);
        }
        for (f, file) in files.iter().enumerate() {
            let root = moddil_syntax::parse(&file.text).syntax();
            for item in root.children() {
                p.item(Some(f as u32), file_modules[f], item);
            }
            // The examples in its doc comments, each a test (`test.doc.1`) whose code is where
            // the example is.
            let mut seen: Vec<String> = Vec::new();
            for ex in moddil_syntax::doc_examples(&root, &file.text) {
                let parse = moddil_syntax::parse(&ex.source);
                let Some(t) = parse
                    .syntax()
                    .children()
                    .filter_map(ast::TestItem::cast)
                    .find(|t| t.syntax().text_range() == ex.range)
                else {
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
                if let Some(body) = t.body() {
                    p.tests.push(TestDef {
                        name,
                        body,
                        file: f as u32,
                        module: file_modules[f] as u32,
                        instance: None,
                    });
                }
            }
            p.roots.push(root);
        }
        // Now every name is known: the refinements impls are written for, then what each impl
        // is for, and of which trait.
        for i in 0..p.impls.len() {
            let module = p.impls[i].module as usize;
            let path = type_path(p.impls[i].self_ty.syntax());
            if let Some((Def::Item(k), _)) = p.resolve(module, &path)
                && p.types.get(&k).is_some_and(|t| t.pred.is_some())
            {
                p.own.insert(k);
            }
        }
        for i in 0..p.impls.len() {
            let module = p.impls[i].module as usize;
            let head = p.head_in(module, &p.impls[i].self_ty);
            let trait_ = p.impls[i]
                .trait_path
                .clone()
                .map(|path| match p.resolve(module, &path) {
                    Some((Def::Item(k), _)) => k,
                    _ => path.join("::"),
                });
            p.impls[i].head = head;
            p.impls[i].trait_ = trait_;
        }
        p.template_impls();
        p
    }

    /// The impls derives with templates make (`comptime.template.1`): for each struct deriving
    /// a trait whose `#[derive_by(f)]` names a derive function, `f`'s template's methods, run
    /// where `f` is written, with its parameter naming the struct. And for each type a prelude
    /// derive function's `#[derive_for(…)]` lists, its template's impl for that type
    /// (`comptime.derive.for.1`).
    fn template_impls(&mut self) {
        let mut made = Vec::new();
        let odd = self.odd_kinds();
        for (key, adt) in &self.adts {
            for d in &adt.derives {
                // The prelude's derives (`attr.derive.1`) are built in here, structurally, as
                // the reference states them; the compiler runs their templates.
                if matches!(
                    d.as_str(),
                    "Clone" | "PartialEq" | "PartialOrd" | "Ord" | "Hash" | "Debug" | "Default"
                ) {
                    continue;
                }
                let Some((Def::Item(tr), 1)) = self.resolve(adt.module, std::slice::from_ref(d))
                else {
                    continue;
                };
                let Some((f, module)) = self.traits.get(&tr).and_then(|t| t.derive_by.clone())
                else {
                    continue;
                };
                let Some((Def::Item(fk), 1)) = self.resolve(module, &[f]) else {
                    continue;
                };
                let Some(def) = self.fns.get(&fk) else {
                    continue;
                };
                made.extend(template_impl(def, tr, Head::Adt(key.clone()), Some(adt)));
            }
        }
        for def in self.fns.values().filter(|d| !d.user) {
            let Some(types) = derive_for(def.node.syntax()) else {
                continue;
            };
            let Some(tr) = def.node.ret_type().and_then(|r| {
                let text = r.syntax().text().to_string();
                let t = text.trim_start_matches("->").trim();
                Some(
                    t.strip_prefix("Impl<")?
                        .strip_suffix('>')?
                        .trim()
                        .to_string(),
                )
            }) else {
                continue;
            };
            let Some((Def::Item(tr), 1)) = self.resolve(def.module as usize, &[tr]) else {
                continue;
            };
            for ty in types {
                for head in for_heads(&ty, &odd) {
                    made.extend(template_impl(def, tr.clone(), head, None));
                }
            }
        }
        self.impls.extend(made);
    }

    /// The program's sources.
    pub(crate) fn sources(&self) -> crate::machine::tasks::Sources {
        self.sources.clone()
    }

    /// How a value holds `node` (`NodeRef`).
    pub(crate) fn node_ref(&self, node: &SyntaxNode) -> crate::value::NodeRef {
        let root = node.ancestors().last().expect("a root");
        let tree = self
            .roots
            .iter()
            .position(|r| *r == root)
            .expect("a node of the program");
        crate::value::NodeRef {
            tree,
            range: node.text_range(),
            kind: node.kind(),
        }
    }

    /// The node `r` is, in this program's trees.
    pub(crate) fn node(&self, r: &crate::value::NodeRef) -> SyntaxNode {
        self.roots[r.tree]
            .descendants()
            .into_iter()
            .find(|n| n.text_range() == r.range && n.kind() == r.kind)
            .expect("a node of the program")
    }

    /// The key of item `name` of module `module`.
    fn key(module: usize, name: &str) -> String {
        if module == PRELUDE_MODULE {
            name.to_string()
        } else {
            format!("{module}:{name}")
        }
    }

    /// Declares `name` in `module` as the item `key`.
    fn declare(&mut self, module: usize, name: &str, def: Def) {
        self.modules[module].names.insert(name.to_string(), def);
    }

    /// What `name` means in `module`: its own names, its imports, the modules inside it, then the
    /// prelude's names.
    pub(crate) fn lookup(&self, module: usize, name: &str) -> Option<Def> {
        self.member(module, name, 0)
            .or_else(|| self.member(PRELUDE_MODULE, name, 0))
    }

    fn member(&self, module: usize, name: &str, depth: u32) -> Option<Def> {
        self.member_globs(module, name, depth, true)
    }

    /// What `name` is in `module`, and through its glob imports if `globs`.
    fn member_globs(&self, module: usize, name: &str, depth: u32, globs: bool) -> Option<Def> {
        let m = &self.modules[module];
        if let Some(d) = m.names.get(name) {
            return Some(d.clone());
        }
        if depth < 32
            && let Some((_, path)) = m.imports.iter().find(|(n, _)| n == name)
        {
            return match self.resolve_depth(module, path, depth + 1) {
                Some((d, n)) if n == path.len() => Some(d),
                Some((Def::Item(k), n)) if n + 1 == path.len() => {
                    Some(Def::Variant(k, path[n].clone()))
                }
                _ => None,
            };
        }
        if let Some(&c) = m.children.get(name) {
            return Some(Def::Module(c));
        }
        // A prelude imported whole (`mod.use.glob.1`): its path's first segment is looked up
        // without the globs, so a lookup through them does not look through them again.
        if depth < 32 && globs {
            for (_, path) in m.imports.iter().filter(|(n, _)| n == "*") {
                let Some((first, rest)) = path.split_first() else {
                    continue;
                };
                let here = self.modules[module].mod_;
                let start = match first.as_str() {
                    "mod" => Some(Def::Module(self.mods[here].root)),
                    "self" => Some(Def::Module(module)),
                    f => self
                        .member_globs(module, f, depth + 1, false)
                        .or_else(|| self.mods[here].root_of_dep(f, &self.mods).map(Def::Module))
                        .or_else(|| self.member(PRELUDE_MODULE, f, depth + 1)),
                };
                let mut def = start;
                for seg in rest {
                    def = match def {
                        Some(Def::Module(p)) => self.member(p, seg, depth + 1),
                        _ => None,
                    };
                }
                if let Some(Def::Module(p)) = def
                    && let Some(d) = self.member(p, name, depth + 1)
                {
                    return Some(d);
                }
            }
        }
        None
    }

    /// What the leading segments of `path`, in `module`, name, and how many they are: modules,
    /// then one item.
    pub(crate) fn resolve(&self, module: usize, path: &[String]) -> Option<(Def, usize)> {
        self.resolve_depth(module, path, 0)
    }

    fn resolve_depth(&self, module: usize, path: &[String], depth: u32) -> Option<(Def, usize)> {
        let first = path.first()?;
        let here = self.modules[module].mod_;
        let mut def = match first.as_str() {
            "mod" => Def::Module(self.mods[here].root),
            "self" => Def::Module(module),
            name => match self
                .member(module, name, depth)
                .or_else(|| self.member(PRELUDE_MODULE, name, depth))
            {
                Some(d) => d,
                None => Def::Module(self.mods[here].root_of_dep(name, &self.mods)?),
            },
        };
        for (i, seg) in path.iter().enumerate().skip(1) {
            let Def::Module(m) = def else {
                return Some((def, i));
            };
            def = self.member(m, seg, depth)?;
        }
        Some((def, path.len()))
    }

    /// Type `t`, written in module `module`, as the compiler writes it: each alias in it written
    /// as the type it stands for (a refined type keeps its name), white space squeezed.
    pub(crate) fn unaliased(&self, module: usize, t: &SyntaxNode) -> String {
        let base = t.text_range().start;
        let text = t.text().to_string();
        let mut out = String::new();
        let mut at = 0usize;
        for n in t.descendants() {
            if n.kind() != K::PATH_TYPE {
                continue;
            }
            let r = n.text_range();
            let (s, e) = ((r.start - base) as usize, (r.end - base) as usize);
            if s < at {
                continue;
            }
            if let Some(alias) = self.alias_text(module, &n) {
                out.push_str(&text[at..s]);
                out.push_str(&alias);
                at = e;
            }
        }
        out.push_str(&text[at..]);
        out.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// The type the alias the `PATH_TYPE` `n` names stands for, written as `unaliased` writes
    /// it, with its arguments for its parameters; `None` if `n` names no alias.
    fn alias_text(&self, module: usize, n: &SyntaxNode) -> Option<String> {
        let path = type_path(n);
        let (Def::Item(k), used) = self.resolve(module, &path)? else {
            return None;
        };
        let info = self
            .types
            .get(&k)
            .filter(|t| t.pred.is_none() && used == path.len())?;
        let target = self.unaliased(info.module, info.ty.syntax());
        let params = info
            .ty
            .syntax()
            .parent()
            .map(|item| generic_names(&item))
            .unwrap_or_default();
        if params.is_empty() {
            return Some(target);
        }
        let args: Vec<String> = n
            .descendants()
            .into_iter()
            .find(|g| g.kind() == K::GENERIC_ARGS)
            .map(|g| {
                g.children()
                    .filter(|a| a.kind() == K::TYPE_ARG)
                    .filter_map(|a| a.children().find_map(ast::Type::cast))
                    .map(|a| self.unaliased(module, a.syntax()))
                    .collect()
            })
            .unwrap_or_default();
        // Each parameter, as a whole word, made its argument.
        let mut out = String::new();
        let mut word = String::new();
        for c in target.chars().chain(std::iter::once('\0')) {
            if c.is_alphanumeric() || c == '_' {
                word.push(c);
                continue;
            }
            match params.iter().position(|p| *p == word) {
                Some(i) if i < args.len() => out.push_str(&args[i]),
                _ => out.push_str(&word),
            }
            word.clear();
            if c != '\0' {
                out.push(c);
            }
        }
        Some(out)
    }

    /// The kind of value a type written in module `module` has.
    pub(crate) fn head_in(&self, module: usize, t: &ast::Type) -> Head {
        match t {
            ast::Type::Tuple(n) if n.children().next().is_none() => Head::Unit,
            ast::Type::Tuple(n) => Head::Tuple(n.children().filter_map(ast::Type::cast).count()),
            ast::Type::Array(_) | ast::Type::Slice(_) => Head::Array,
            // A `&str` is its text here, so an impl for `&str` is one for the text.
            ast::Type::Ref(r)
                if r.children()
                    .find_map(ast::Type::cast)
                    .is_some_and(|x| x.syntax().text() == "str") =>
            {
                Head::Str
            }
            ast::Type::Ref(_) => Head::Ref,
            _ => {
                let path = type_path(t.syntax());
                match path
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .as_slice()
                {
                    ["int" | "i64"] => Head::Int,
                    [n] if crate::num::Kind::named(n).is_some() => {
                        Head::Num(crate::num::Kind::named(n).expect("a number type"))
                    }
                    ["bool"] => Head::Bool,
                    ["char"] => Head::Char,
                    ["str"] => Head::Str,
                    ["Buf"] => Head::Buf,
                    _ => match self.resolve(module, &path) {
                        // A refined value is its base's, but for a refinement with impls of
                        // its own; and an alias names its type.
                        Some((Def::Item(k), _)) if self.types.contains_key(&k) => {
                            let t = &self.types[&k];
                            let base = self.head_in(t.module, &t.ty);
                            if self.own.contains(&k) {
                                Head::Refined(k, Box::new(base))
                            } else {
                                base
                            }
                        }
                        Some((Def::Item(k), _)) => Head::Adt(k),
                        _ => Head::Adt(path.join("::")),
                    },
                }
            }
        }
    }

    pub(crate) fn item(&mut self, file: Option<u32>, module: usize, item: SyntaxNode) {
        let user = file.is_some();
        let site = (file.unwrap_or(u32::MAX), module as u32);
        match item.kind() {
            K::USE_ITEM => {
                if let Some(t) = item.child(K::USE_TREE) {
                    let mut out = Vec::new();
                    use_tree(&t, &[], &mut out);
                    self.modules[module].imports.extend(out);
                }
            }
            // `type X = T;` and `type X = T where p;` (`refine.1`).
            K::TYPE_ITEM => {
                let name = name_of(&item);
                let key = Program::key(module, &name);
                self.declare(module, &name, Def::Item(key.clone()));
                let ty = item
                    .children()
                    .find_map(ast::Type::cast)
                    .expect("a checked `type` names a type");
                let pred = item.children().find_map(ast::Expr::cast).map(|e| {
                    let text = e.syntax().text().to_string().trim().to_string();
                    (e, text)
                });
                self.types.insert(
                    key,
                    TypeInfo {
                        name,
                        ty,
                        pred,
                        module,
                    },
                );
            }
            // `unit m: Length;`, `dimension Length;` (`unit.decl.1`, `unit.dim.1`).
            K::UNIT_ITEM => {
                let name = name_of(&item);
                let key = Program::key(module, &name);
                self.declare(module, &name, Def::Item(key.clone()));
                self.unit_order.push(key.clone());
                self.unit_items.insert(key, (item, module));
            }
            K::DIMENSION_ITEM => {
                let name = name_of(&item);
                let key = Program::key(module, &name);
                self.declare(module, &name, Def::Item(key.clone()));
                self.dim_items.insert(key, (item, module));
            }
            // `const NAME: T = e;` (`comptime.const.1`).
            K::CONST_ITEM => {
                let name = name_of(&item);
                let key = Program::key(module, &name);
                self.declare(module, &name, Def::Item(key.clone()));
                let init = item
                    .children()
                    .find_map(ast::Expr::cast)
                    .expect("a checked const has a value");
                self.consts.insert(key, (init, module));
            }
            K::FN_ITEM => {
                let f = ast::FnItem::cast(item).expect("a function");
                let name = f.name().expect("a checked function has a name").text();
                let key = Program::key(module, &name);
                self.declare(module, &name, Def::Item(key.clone()));
                let mut def = fn_def(&f, user, false, site);
                if let Some(file) = file {
                    def.wrapping = self.wrapping(&f, &name, None, file, module).map(|mut w| {
                        w.key = key.clone();
                        std::sync::Arc::new(w)
                    });
                }
                self.fns.insert(key, def);
            }
            K::STRUCT_ITEM | K::ENUM_ITEM | K::VIEW_ITEM => {
                let name = name_of(&item);
                let variants = if matches!(item.kind(), K::STRUCT_ITEM | K::VIEW_ITEM) {
                    vec![variant_info(&item, name.clone())]
                } else {
                    item.child(K::VARIANT_LIST)
                        .map(|l| {
                            l.children()
                                .filter(|v| v.kind() == K::VARIANT)
                                .map(|v| variant_info(&v, name_of(&v)))
                                .collect()
                        })
                        .unwrap_or_default()
                };
                let derives = derives(&item);
                let key = Program::key(module, &name);
                let bare = !user && matches!(name.as_str(), "Option" | "Result");
                self.declare(module, &name, Def::Item(key.clone()));
                if bare {
                    for v in &variants {
                        self.declare(module, &v.name, Def::Variant(key.clone(), v.name.clone()));
                    }
                }
                self.adts.insert(
                    key,
                    AdtInfo {
                        name,
                        is_enum: item.kind() == K::ENUM_ITEM,
                        variants,
                        params: generic_names(&item),
                        packed: item.children().any(|a| {
                            a.kind() == K::OUTER_ATTR
                                && a.text().to_string().replace(char::is_whitespace, "")
                                    == "#[repr(packed)]"
                        }),
                        repr_c: item.children().any(|a| {
                            a.kind() == K::OUTER_ATTR
                                && a.text().to_string().replace(char::is_whitespace, "")
                                    == "#[repr(C)]"
                        }),
                        derives,
                        bare,
                        module,
                        invariants: item
                            .child(K::STRUCT_BODY)
                            .into_iter()
                            .flat_map(|b| b.children().collect::<Vec<_>>())
                            .filter(|c| c.kind() == K::INVARIANT)
                            .filter_map(|c| c.children().find_map(ast::Expr::cast))
                            .collect(),
                        file,
                    },
                );
            }
            K::TRAIT_ITEM => {
                let name = name_of(&item);
                let fns: Vec<ast::FnItem> = item
                    .child(K::TRAIT_BODY)
                    .map(|b| b.children().filter_map(ast::FnItem::cast).collect())
                    .unwrap_or_default();
                let mut methods = HashMap::new();
                for f in fns {
                    let method = f.name().expect("a name").text();
                    let mut def = fn_def(&f, user, false, site);
                    // A default body wrapped (`attr.around.method.3`): `Trait::method`, kept
                    // among the functions too for the closure its wrapper is given.
                    if let Some(file) = file
                        && f.body().is_some()
                    {
                        let full = format!("{name}::{method}");
                        if let Some(mut w) = self.wrapping(&f, &full, None, file, module) {
                            let key = Program::key(module, &format!("{full} wrapped"));
                            w.key = key.clone();
                            def.wrapping = Some(std::sync::Arc::new(w));
                            let mut kept = fn_def(&f, user, false, site);
                            kept.wrapping = def.wrapping.clone();
                            self.fns.insert(key, kept);
                        }
                    }
                    methods.insert(method, def);
                }
                let key = Program::key(module, &name);
                self.declare(module, &name, Def::Item(key.clone()));
                let derive_by = item
                    .children()
                    .filter(|c| c.kind() == K::OUTER_ATTR)
                    .find_map(|a| {
                        let t = a.text().to_string().replace(' ', "");
                        t.strip_prefix("#[derive_by(")
                            .and_then(|r| r.strip_suffix(")]"))
                            .map(|f| (f.to_string(), module))
                    });
                let consts = member_consts(item.child(K::TRAIT_BODY));
                self.traits.insert(
                    key,
                    TraitInfo {
                        methods,
                        consts,
                        derive_by,
                    },
                );
            }
            K::IMPL_ITEM => {
                let types: Vec<ast::Type> = item.children().filter_map(ast::Type::cast).collect();
                let has_trait = item.token(K::FOR_KW).is_some();
                let trait_path = has_trait.then(|| type_path(types[0].syntax()));
                let self_ty = types[usize::from(has_trait)].clone();
                // Only the prelude's `Drop` is a destructor's trait.
                let destructor = trait_path.as_deref().is_some_and(
                    |p| matches!(self.resolve(module, p), Some((Def::Item(k), _)) if k == "Drop"),
                );
                // A function without `self` that shares a method's name is kept under
                // `"name fn"`, which no name can be (`item.impl.same-name.1`).
                let mut methods: HashMap<String, FnDef> = HashMap::new();
                // The impl's type, by name, for its wrapped methods (`attr.around.method.1`),
                // and its trait's name and text as written: a trait's impl's are keyed
                // `Type::<Trait>::method`, which a qualified path's segments give
                // (`machine::segments`).
                let owner = type_path(self_ty.syntax()).last().cloned();
                let trait_named = has_trait
                    .then(|| {
                        let text = types[0].syntax().text().to_string();
                        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                        type_path(types[0].syntax())
                            .last()
                            .map(|n| (n.clone(), text))
                    })
                    .flatten();
                for f in item.child(K::IMPL_BODY).into_iter().flat_map(|b| {
                    b.children()
                        .filter_map(ast::FnItem::cast)
                        .collect::<Vec<_>>()
                }) {
                    let name = f.name().expect("a name").text();
                    let mut def = fn_def(&f, user, destructor, site);
                    if let (Some(file), Some(owner)) = (file, &owner) {
                        let full = match &trait_named {
                            Some((t, _)) => format!("{owner}::<{t}>::{name}"),
                            None => format!("{owner}::{name}"),
                        };
                        let shown = trait_named
                            .as_ref()
                            .map(|(_, text)| (owner.clone(), text.clone(), name.clone()));
                        if let Some(mut w) = self.wrapping(&f, &full, shown, file, module) {
                            // Kept among the functions too, under a key no path names, for the
                            // closure its wrapper is given.
                            let key = Program::key(module, &format!("{full} wrapped"));
                            w.key = key.clone();
                            def.wrapping = Some(std::sync::Arc::new(w));
                            let mut kept = fn_def(&f, user, destructor, site);
                            kept.wrapping = def.wrapping.clone();
                            self.fns.insert(key, kept);
                        }
                    }
                    let key = match methods.get(&name) {
                        Some(other) if other.self_kind.is_some() && def.self_kind.is_none() => {
                            format!("{name} fn")
                        }
                        Some(other) if other.self_kind.is_none() && def.self_kind.is_some() => {
                            let moved = methods.remove(&name).expect("there");
                            methods.insert(format!("{name} fn"), moved);
                            name
                        }
                        _ => name,
                    };
                    methods.insert(key, def);
                }
                let blanket = trait_path.is_some() && unbounded_self_param(&item, &self_ty);
                let trait_arg = has_trait
                    .then(|| {
                        types[0]
                            .syntax()
                            .descendants()
                            .into_iter()
                            .find(|n| n.kind() == K::TYPE_ARG)
                            .and_then(|a| a.children().find_map(ast::Type::cast))
                    })
                    .flatten();
                self.impls.push(ImplInfo {
                    trait_: None,
                    head: Head::Unit,
                    module: module as u32,
                    trait_path,
                    self_ty,
                    trait_arg,
                    params: generic_names(&item),
                    methods,
                    consts: member_consts(item.child(K::IMPL_BODY)),
                    types: member_types(item.child(K::IMPL_BODY)),
                    blanket,
                });
            }
            K::TEST_ITEM if user => {
                let t = ast::TestItem::cast(item).expect("a test");
                let name = t
                    .name_token()
                    .map(|n| n.text().trim_matches('"').to_string())
                    .unwrap_or_default();
                let body = t.body().expect("a checked test has a body");
                // One for each type it is run for (`test.for.2`).
                let instances = t.syntax().child(K::TEST_INSTANCES).and_then(|l| {
                    let param = l.child(K::NAME)?.token(K::IDENT)?.text().to_string();
                    Some((
                        param,
                        l.children().filter_map(ast::Type::cast).collect::<Vec<_>>(),
                    ))
                });
                match instances {
                    Some((param, types)) => {
                        for ty in types {
                            self.tests.push(TestDef {
                                name: format!("{name} [{param} = {}]", ty.syntax().text()),
                                body: body.clone(),
                                file: site.0,
                                module: site.1,
                                instance: Some((param.clone(), ty)),
                            });
                        }
                    }
                    None => self.tests.push(TestDef {
                        name,
                        body,
                        file: site.0,
                        module: site.1,
                        instance: None,
                    }),
                }
            }
            _ => {}
        }
    }

    /// The wrappers of function `f`, named `name`, in `file` and `module`, if it has any
    /// (`attr.around.1`); its `f::Args` struct is added, with `Debug`, `Clone` and `PartialEq`.
    /// A trait's impl's method is shown `<Type as Trait>::method`: `trait_impl` is its type's
    /// name, the trait as written and the method's name.
    fn wrapping(
        &mut self,
        f: &ast::FnItem,
        name: &str,
        trait_impl: Option<(String, String, String)>,
        file: u32,
        module: usize,
    ) -> Option<Wrapping> {
        let wrappers: Vec<ast::Expr> = f
            .syntax()
            .children()
            .filter(|c| c.kind() == K::OUTER_ATTR)
            .flat_map(|a| {
                a.children()
                    .filter(|c| c.kind() == K::ATTR)
                    .collect::<Vec<_>>()
            })
            .filter(|a| {
                a.child(K::PATH)
                    .and_then(ast::Path::cast)
                    .is_some_and(|p| p.segments() == ["around"])
            })
            .filter_map(|a| around_input(&a))
            .collect();
        if wrappers.is_empty() {
            return None;
        }
        // A method's `self`, the field `this` (`attr.around.method.1`).
        let receiver = f
            .params()
            .and_then(|l| l.syntax().child(K::SELF_PARAM))
            .map(|s| {
                let ty = match (s.token(K::AMP).is_some(), s.token(K::MUT_KW).is_some()) {
                    (true, true) => "&mut Self",
                    (true, false) => "&Self",
                    (false, _) => "Self",
                };
                ("self".to_string(), ty.to_string())
            });
        let params: Vec<(String, String)> = receiver
            .into_iter()
            .chain(
                f.params()
                    .map(|l| l.params().collect::<Vec<_>>())
                    .unwrap_or_default()
                    .iter()
                    .map(|p| {
                        let name = p
                            .pat()
                            .map(|q| {
                                q.syntax()
                                    .text()
                                    .to_string()
                                    .trim_start_matches("mut")
                                    .trim()
                                    .to_string()
                            })
                            .unwrap_or_default();
                        let ty = p
                            .ty()
                            .map(|t| t.syntax().text().to_string())
                            .unwrap_or_default();
                        (name, ty.split_whitespace().collect::<Vec<_>>().join(" "))
                    }),
            )
            .collect();
        let args = Program::key(module, &format!("{name}::Args"));
        let mut path = self.file_paths[file as usize].clone();
        let shown = match trait_impl {
            Some((ty, tr, method)) => {
                let shown = format!("<{ty} as {tr}>::{method}");
                path.push(ty);
                let head = path.join("::");
                path = vec![format!("<{head} as {tr}>"), method];
                shown
            }
            None => {
                path.push(name.to_string());
                name.to_string()
            }
        };
        let fields: Vec<String> = params
            .iter()
            .map(|(n, _)| {
                if n == "self" {
                    "this".to_string()
                } else {
                    n.clone()
                }
            })
            .collect();
        self.adts.insert(
            args.clone(),
            AdtInfo {
                name: format!("{shown}::Args"),
                is_enum: false,
                variants: vec![VariantInfo {
                    name: format!("{shown}::Args"),
                    shape: if fields.is_empty() {
                        Shape::Unit
                    } else {
                        Shape::Named
                    },
                    types: vec![None; fields.len()],
                    fields,
                    default: false,
                }],
                params: (0..params.len()).map(|i| format!("P{i}")).collect(),
                packed: false,
                repr_c: false,
                derives: ["Debug", "Clone", "PartialEq"].map(String::from).to_vec(),
                bare: false,
                module,
                invariants: Vec::new(),
                file: None,
            },
        );
        // Its attributes and its `with` clause's effects, each as written, whitespace squeezed.
        let squeezed = |n: &SyntaxNode| {
            n.text()
                .to_string()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        };
        let attrs = f
            .syntax()
            .children()
            .filter(|c| c.kind() == K::OUTER_ATTR)
            .flat_map(|a| {
                a.children()
                    .filter(|c| c.kind() == K::ATTR)
                    .collect::<Vec<_>>()
            })
            .map(|a| squeezed(&a))
            .collect();
        let effects = f
            .syntax()
            .child(K::EFFECT_CLAUSE)
            .map(|c| {
                c.children()
                    .filter(|e| e.kind() == K::SIG_EFFECT)
                    .map(|e| squeezed(&e))
                    .collect()
            })
            .unwrap_or_default();
        Some(Wrapping {
            key: String::new(),
            wrappers,
            args,
            path: path.join("::"),
            params,
            attrs,
            effects,
        })
    }

    /// The struct or variant a path names in `module`: `Point`, `Shape::Circle`, `Some`,
    /// `crate::shapes::Point`. A path that starts with a struct's or enum's key (as `Self` does)
    /// names it directly.
    pub(crate) fn ctor(
        &self,
        module: usize,
        segments: &[String],
    ) -> Option<(String, &VariantInfo)> {
        let (key, rest) = match segments.first().and_then(|s| self.adts.get_key_value(s)) {
            Some((k, _)) if k.contains(':') || self.lookup(module, k).is_none() => {
                (k.clone(), &segments[1..])
            }
            _ => match self.resolve(module, segments)? {
                // A wrapped function's arguments (`attr.around.args.2`): `f::Args`, or a
                // method's `Type::method::Args`.
                (Def::Item(k), n)
                    if segments.last().is_some_and(|l| l == "Args")
                        && n < segments.len()
                        && self
                            .adts
                            .contains_key(&format!("{k}::{}", segments[n..].join("::"))) =>
                {
                    let key = format!("{k}::{}", segments[n..].join("::"));
                    let adt = self.adts.get(&key)?;
                    return Some((key, &adt.variants[0]));
                }
                // `Type::method::Args` of the one trait's impl with that method
                // (`attr.around.method.2`).
                (Def::Item(k), n)
                    if segments.last().is_some_and(|l| l == "Args") && n + 2 == segments.len() =>
                {
                    let tail = format!("::{}::Args", segments[n]);
                    let prefix = format!("{k}::<");
                    let mut found = self
                        .adts
                        .iter()
                        .filter(|(key, _)| key.starts_with(&prefix) && key.ends_with(&tail));
                    let (key, adt) = found.next()?;
                    if found.next().is_some() {
                        return None;
                    }
                    return Some((key.clone(), &adt.variants[0]));
                }
                (Def::Item(k), n) => (k, &segments[n..]),
                (Def::Variant(k, v), n) if n == segments.len() => {
                    let adt = self.adts.get(&k)?;
                    let info = adt.variants.iter().find(|x| x.name == v)?;
                    return Some((k, info));
                }
                _ => return None,
            },
        };
        let adt = self.adts.get(&key)?;
        match rest {
            [] if !adt.is_enum => Some((key, &adt.variants[0])),
            [variant] if adt.is_enum => adt
                .variants
                .iter()
                .find(|v| v.name == *variant)
                .map(|v| (key, v)),
            _ => None,
        }
    }

    pub(crate) fn variant(&self, ty: &str, variant: &str) -> &VariantInfo {
        self.adts[ty]
            .variants
            .iter()
            .find(|v| v.name == variant)
            .expect("a known variant")
    }

    /// `v` as Moddil source, with `part` rendering the values inside it (a machine shows the
    /// borrows among them as what they point to).
    pub(crate) fn render_with(&self, v: &Value, part: &dyn Fn(&Value) -> String) -> String {
        match v {
            // As its base's value (`refine.base.1`).
            Value::Refined(_, v) => self.render_with(v, part),
            Value::Int(i) => i.to_string(),
            Value::Num(k, bits) => crate::num::text(*k, *bits),
            v @ (Value::FloatLit(_) | Value::BigLit(_) | Value::HugeLit(_)) => {
                self.render_with(&crate::num::settle(v.clone()), part)
            }
            Value::Bool(b) => b.to_string(),
            Value::Char(c) => format!("{c:?}"),
            Value::Str(s) => format!("{:?}", &**s),
            // A `String` as its text, in quotes.
            v @ Value::Adt { ty, .. } if ty == "String" => {
                format!("{:?}", crate::value::string_text(v).unwrap_or_default())
            }
            Value::Unit => "()".to_string(),
            Value::Array(xs) | Value::Buf(_, xs) => {
                let xs: Vec<String> = xs.iter().map(part).collect();
                format!("[{}]", xs.join(", "))
            }
            // A `Vec` is shown as the literal that makes one.
            Value::Adt { ty, fields, .. } if ty == "Vec" && fields.len() == 1 => part(&fields[0]),
            Value::Tuple(xs) if xs.len() == 1 => format!("({},)", part(&xs[0])),
            Value::Tuple(xs) => {
                let xs: Vec<String> = xs.iter().map(part).collect();
                format!("({})", xs.join(", "))
            }
            Value::Ref(..) => unreachable!("a borrow is shown by the machine"),
            Value::Moved => "<moved>".to_string(),
            // A quantity shows as its number (`unit.erase.1`).
            Value::Quantity(v, _) => part(v),
            Value::Closure(_) => "{closure}".to_string(),
            Value::Anon(..) => "{impl}".to_string(),
            Value::Alias(_) => unreachable!("an alias is followed"),
            Value::Adt {
                ty,
                variant,
                fields,
            } => {
                let adt = &self.adts[ty];
                let path = if adt.bare {
                    variant.clone()
                } else if adt.is_enum {
                    format!("{}::{variant}", adt.name)
                } else {
                    adt.name.clone()
                };
                let info = self.variant(ty, variant);
                match info.shape {
                    Shape::Unit => path,
                    Shape::Tuple => {
                        let xs: Vec<String> = fields.iter().map(part).collect();
                        format!("{path}({})", xs.join(", "))
                    }
                    Shape::Named => {
                        let xs: Vec<String> = info
                            .fields
                            .iter()
                            .zip(fields)
                            .map(|(n, x)| format!("{n}: {}", part(x)))
                            .collect();
                        format!("{path} {{ {} }}", xs.join(", "))
                    }
                }
            }
        }
    }
}

/// Whether impl `item`'s self type, `self_ty`, is one of its type parameters, with no bounds and
/// no `where` clause: an impl for every type.
fn unbounded_self_param(item: &SyntaxNode, self_ty: &ast::Type) -> bool {
    // Only a bare path: `&[T]` and `Vec<T>` name `T` too.
    if !matches!(self_ty, ast::Type::Path(_)) || self_ty.syntax().text().to_string().contains('<') {
        return false;
    }
    let path = type_path(self_ty.syntax());
    let [name] = path.as_slice() else {
        return false;
    };
    item.child(K::WHERE_CLAUSE).is_none()
        && item.child(K::GENERIC_PARAMS).is_some_and(|g| {
            g.children().any(|p| {
                p.kind() == K::TYPE_PARAM
                    && name_of(&p) == *name
                    && p.children().all(|c| c.kind() == K::NAME)
            })
        })
}

pub(crate) fn generic_names(node: &SyntaxNode) -> Vec<String> {
    node.child(K::GENERIC_PARAMS)
        .map(|g| {
            g.children()
                .filter(|c| matches!(c.kind(), K::TYPE_PARAM | K::CONST_PARAM))
                .map(|p| name_of(&p))
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn fn_def(f: &ast::FnItem, user: bool, destructor: bool, site: (u32, u32)) -> FnDef {
    let self_kind = f
        .syntax()
        .child(K::PARAM_LIST)
        .and_then(|l| l.child(K::SELF_PARAM))
        .map(
            |s| match (s.token(K::AMP).is_some(), s.token(K::MUT_KW).is_some()) {
                (true, true) => SelfKind::RefMut,
                (true, false) => SelfKind::Ref,
                (false, _) => SelfKind::Value,
            },
        );
    let tracked = f
        .syntax()
        .children()
        .filter(|c| c.kind() == K::OUTER_ATTR)
        .any(|a| a.text().to_string().replace(' ', "") == "#[track_caller]");
    FnDef {
        node: f.clone(),
        tracked,
        user,
        file: site.0,
        module: site.1,
        params: generic_names(f.syntax()),
        self_kind,
        destructor,
        wrapping: None,
        template: None,
    }
}

/// The path a type's first `PATH` writes, without generic arguments: `["mod", "a", "Point"]`.
pub(crate) fn type_path(node: &SyntaxNode) -> Vec<String> {
    let path = if node.kind() == K::PATH {
        Some(node.clone())
    } else {
        node.descendants().into_iter().find(|n| n.kind() == K::PATH)
    };
    path.map(|p| {
        p.children()
            .filter(|c| c.kind() == K::PATH_SEGMENT)
            .filter_map(|s| {
                s.child_tokens()
                    .find(|t| !t.kind().is_trivia())
                    .map(|t| t.text().to_string())
            })
            .collect()
    })
    .unwrap_or_default()
}

/// The imports a `USE_TREE` makes, after the path `prefix`.
fn use_tree(tree: &SyntaxNode, prefix: &[String], out: &mut Vec<(String, Vec<String>)>) {
    let mut path = prefix.to_vec();
    if let Some(p) = tree.child(K::PATH) {
        let segs = type_path(&p);
        // `self` in a group names the module the path does (`mod.use.self.1`).
        if segs == ["self"] && !prefix.is_empty() {
            let name = tree
                .child(K::NAME)
                .and_then(ast::Name::cast)
                .map(|n| n.text())
                .or_else(|| prefix.last().cloned());
            if let Some(name) = name {
                out.push((name, prefix.to_vec()));
            }
            return;
        }
        path.extend(segs);
    }
    if let Some(list) = tree.child(K::USE_LIST) {
        for sub in list.children().filter(|c| c.kind() == K::USE_TREE) {
            use_tree(&sub, &path, out);
        }
        return;
    }
    // `use a::prelude::*` (`mod.use.glob.1`).
    if tree.token(K::STAR).is_some() {
        out.push(("*".to_string(), path));
        return;
    }
    let name = tree
        .child(K::NAME)
        .and_then(ast::Name::cast)
        .map(|n| n.text())
        .or_else(|| path.last().cloned());
    if let Some(name) = name {
        out.push((name, path));
    }
}

impl ModEntry {
    /// The root module of the dependency this mod calls `name`.
    fn root_of_dep(&self, name: &str, mods: &[ModEntry]) -> Option<usize> {
        self.deps.get(name).map(|&d| mods[d].root)
    }
}

/// The first name in a type's path: `Option` for `Option<T>`.
pub(crate) fn first_name(node: &SyntaxNode) -> String {
    node.descendants()
        .into_iter()
        .find(|n| n.kind() == K::PATH_SEGMENT)
        .and_then(|s| {
            s.child_tokens()
                .find(|t| matches!(t.kind(), K::IDENT | K::SELF_TYPE_KW))
                .map(|t| t.text().to_string())
        })
        .unwrap_or_default()
}

pub(crate) fn name_of(node: &SyntaxNode) -> String {
    ast::name(node).map(|n| n.text()).unwrap_or_default()
}

/// The traits `#[derive(…)]` on an item names.
pub(crate) fn derives(node: &SyntaxNode) -> Vec<String> {
    let mut out = Vec::new();
    for attr in node.children().filter(|c| c.kind() == K::OUTER_ATTR) {
        let Some(a) = attr.child(K::ATTR) else {
            continue;
        };
        if let Some(input) = a.child(K::ATTR_INPUT) {
            out.extend(
                input
                    .child_tokens()
                    .filter(|t| t.kind() == K::IDENT)
                    .map(|t| t.text().to_string()),
            );
        }
    }
    out
}

pub(crate) fn variant_info(node: &SyntaxNode, name: String) -> VariantInfo {
    if let Some(body) = node.child(K::STRUCT_BODY) {
        let fields: Vec<SyntaxNode> = body.children().filter(|f| f.kind() == K::FIELD).collect();
        VariantInfo {
            name,
            shape: Shape::Named,
            fields: fields.iter().map(name_of).collect(),
            types: fields
                .iter()
                .map(|f| f.children().find_map(ast::Type::cast))
                .collect(),
            default: false,
        }
    } else if let Some(list) = node.child(K::TUPLE_FIELDS) {
        let fields: Vec<SyntaxNode> = list
            .children()
            .filter(|f| f.kind() == K::TUPLE_FIELD)
            .collect();
        VariantInfo {
            name,
            shape: Shape::Tuple,
            fields: (0..fields.len()).map(|i| i.to_string()).collect(),
            types: fields
                .iter()
                .map(|f| f.children().find_map(ast::Type::cast))
                .collect(),
            default: false,
        }
    } else {
        VariantInfo {
            name,
            shape: Shape::Unit,
            fields: Vec::new(),
            types: Vec::new(),
            default: node
                .children()
                .filter(|c| c.kind() == K::OUTER_ATTR)
                .filter_map(|a| a.child(K::ATTR))
                .filter_map(|a| a.child(K::PATH))
                .any(|p| p.text().to_string().trim() == "default"),
        }
    }
}

/// The input of an `#[around(…)]` attribute, `attr`, parsed as an expression where it is in its
/// file: a function's path, or a call of one.
fn around_input(attr: &SyntaxNode) -> Option<ast::Expr> {
    let input = attr.child(K::ATTR_INPUT)?;
    let text = input.text().to_string();
    let inner = text.strip_prefix('(')?.strip_suffix(')')?;
    let start = input.text_range().start as usize + 1;
    // `#[around(` comes before it, so the prefix fits.
    let prefix = "fn f(){";
    let pad = start.checked_sub(prefix.len())?;
    let source = format!("{prefix}{}{inner}}}", " ".repeat(pad));
    let parse = moddil_syntax::parse(&source);
    if !parse.errors().is_empty() {
        return None;
    }
    let body = parse
        .syntax()
        .children()
        .find_map(ast::FnItem::cast)?
        .body()?;
    let e = body.syntax().children().find_map(ast::Expr::cast)?;
    Some(e)
}

/// The kinds of value one entry of `#[derive_for(…)]` stands for: a built-in type, or each
/// size of tuple `tuples(m..=n)` names.
fn for_heads(entry: &str, odd: &[crate::num::Kind]) -> Vec<Head> {
    // The integers of odd widths the program names (`num.types.3`), or the signed ones.
    if entry == "odd_ints" || entry == "odd_signed" {
        return odd
            .iter()
            .filter(|k| {
                entry == "odd_ints" || matches!(k, crate::num::Kind::Odd { signed: true, .. })
            })
            .map(|k| Head::Num(*k))
            .collect();
    }
    let sizes = entry
        .strip_prefix("tuples(")
        .and_then(|r| r.strip_suffix(')'))
        .and_then(|r| r.split_once("..="))
        .and_then(|(m, n)| {
            Some((
                m.trim().parse::<usize>().ok()?,
                n.trim().parse::<usize>().ok()?,
            ))
        });
    match sizes {
        Some((m, n)) => (m.max(2)..=n).map(Head::Tuple).collect(),
        None => vec![name_head(entry)],
    }
}

impl Program {
    /// The integers of odd widths (`num.types.3`) the files' texts name, each once: the
    /// prelude's impls for them are made only for these (`#[derive_for(odd_ints)]`).
    fn odd_kinds(&self) -> Vec<crate::num::Kind> {
        let mut found: Vec<crate::num::Kind> = Vec::new();
        for text in &self.texts {
            for word in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
                if let Some(k) = crate::num::Kind::odd_named(word)
                    && !found.contains(&k)
                {
                    found.push(k);
                }
            }
        }
        found
    }
}

/// The kind of value built-in type `name` is (`i8`, `f64`), for `#[derive_for]`.
fn name_head(name: &str) -> Head {
    match name {
        "int" | "i64" => Head::Int,
        n if crate::num::Kind::named(n).is_some() => {
            Head::Num(crate::num::Kind::named(n).expect("a number type"))
        }
        "bool" => Head::Bool,
        "char" => Head::Char,
        "str" => Head::Str,
        _ => Head::Adt(name.to_string()),
    }
}

/// The types `#[derive_for(…)]` on function `node` lists (`comptime.derive.for.1`).
fn derive_for(node: &SyntaxNode) -> Option<Vec<String>> {
    node.children()
        .filter(|c| c.kind() == K::OUTER_ATTR)
        .find_map(|attr| {
            let text = attr.text().to_string();
            let inner = text
                .trim()
                .strip_prefix("#[derive_for(")?
                .trim_end()
                .strip_suffix(")]")?;
            Some(
                inner
                    .split(',')
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .map(str::to_string)
                    .collect(),
            )
        })
}

/// Derive function `def`'s template instantiated as an impl of trait `tr` for `head`: its
/// methods, run where `def` is written, with its parameter naming that type
/// (`comptime.template.1`).
fn template_impl(def: &FnDef, tr: String, head: Head, adt: Option<&AdtInfo>) -> Option<ImplInfo> {
    let var = def
        .node
        .params()
        .and_then(|l| l.params().next())
        .and_then(|p| p.pat())
        .map(|p| p.syntax().text().trim().to_string())
        .unwrap_or_default();
    let template = def
        .node
        .body()
        .into_iter()
        .flat_map(|b| b.syntax().descendants())
        .find(|n| n.kind() == K::IMPL_ITEM)?;
    let self_ty = template
        .children()
        .filter_map(ast::Type::cast)
        .nth(1)
        .expect("a template's self type");
    let mut methods = HashMap::new();
    for m in template.child(K::IMPL_BODY).into_iter().flat_map(|b| {
        b.children()
            .filter_map(ast::FnItem::cast)
            .collect::<Vec<_>>()
    }) {
        let name = m.name().expect("a name").text();
        let mut fd = fn_def(&m, def.user, false, (def.file, def.module));
        fd.template = Some((var.clone(), head.clone()));
        let name = if fd.self_kind.is_none() && methods.contains_key(&name) {
            format!("{name} fn")
        } else {
            name
        };
        methods.insert(name, fd);
    }
    Some(ImplInfo {
        trait_: Some(tr),
        head,
        module: def.module,
        trait_path: None,
        self_ty,
        trait_arg: None,
        params: Vec::new(),
        methods,
        consts: HashMap::new(),
        types: member_types(template.child(K::IMPL_BODY))
            .into_iter()
            .map(|(n, t)| (n, chosen_type(t, &var, adt)))
            .collect(),
        blanket: false,
    })
}

/// Type `t` of a template made for `adt` (`None` for a built-in type), with an `if const`
/// type its branch taken (`comptime.template.type.1`), the template's parameter named `var`.
fn chosen_type(t: ast::Type, var: &str, adt: Option<&AdtInfo>) -> ast::Type {
    let ast::Type::If(_) = &t else {
        return t;
    };
    let node = t.syntax();
    let taken = node
        .children()
        .find_map(ast::Expr::cast)
        .is_some_and(|c| template_cond(&c, var, adt));
    let branches: Vec<SyntaxNode> = node
        .children()
        .filter(|c| matches!(c.kind(), K::TYPE_BLOCK | K::IF_TYPE))
        .collect();
    let branch = branches[usize::from(!taken)].clone();
    let next = match branch.kind() {
        K::IF_TYPE => ast::Type::cast(branch),
        _ => branch.children().find_map(ast::Type::cast),
    };
    chosen_type(next.expect("a checked branch"), var, adt)
}

/// The value of an `if const` type's condition (`comptime.template.if.1`), which asks only
/// about the template's type: `t.variant_count()` compared with an integer, `t.is_enum()`,
/// `t.is_unit()`, `t.is_positional()`, `true` and `false`, with `!`, `&&`, `||` and
/// parentheses.
fn template_cond(e: &ast::Expr, var: &str, adt: Option<&AdtInfo>) -> bool {
    let node = e.syntax();
    let subs = e.sub_exprs();
    let op = ast::operator(node).map(|t| t.kind());
    let method = |x: &ast::Expr| -> Option<String> {
        let ast::Expr::MethodCall(_) = x else {
            return None;
        };
        let receiver = x.sub_exprs().into_iter().next()?;
        (receiver.syntax().text().trim() == var)
            .then(|| ast::member_name(x.syntax()).map(|m| m.text().to_string()))
            .flatten()
    };
    let count = adt
        .filter(|a| a.is_enum)
        .map_or(0, |a| a.variants.len() as i128);
    let number = |x: &ast::Expr| -> Option<i128> {
        if method(x).as_deref() == Some("variant_count") {
            return Some(count);
        }
        let text: String = x
            .syntax()
            .text()
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '_')
            .collect();
        text.parse().ok()
    };
    match e {
        ast::Expr::Paren(_) => template_cond(&subs[0], var, adt),
        ast::Expr::Literal(_) => node.tokens().first().map(|t| t.kind()) == Some(K::TRUE_KW),
        ast::Expr::Prefix(_) => !template_cond(&subs[0], var, adt),
        ast::Expr::Bin(_) if op == Some(K::AMP_AMP) => {
            template_cond(&subs[0], var, adt) && template_cond(&subs[1], var, adt)
        }
        ast::Expr::Bin(_) if op == Some(K::PIPE_PIPE) => {
            template_cond(&subs[0], var, adt) || template_cond(&subs[1], var, adt)
        }
        ast::Expr::Bin(_) | ast::Expr::CompareChain(_) => {
            let (Some(a), Some(b)) = (number(&subs[0]), number(&subs[1])) else {
                return false;
            };
            match op {
                Some(K::EQ_EQ) => a == b,
                Some(K::BANG_EQ) => a != b,
                Some(K::LT) => a < b,
                Some(K::LT_EQ) => a <= b,
                Some(K::GT) => a > b,
                _ => a >= b,
            }
        }
        ast::Expr::MethodCall(_) => {
            let first = adt.filter(|a| !a.is_enum).map(|a| &a.variants[0]);
            match method(e).as_deref() {
                Some("is_enum") => adt.is_some_and(|a| a.is_enum),
                Some("is_unit") => first.is_some_and(|v| v.fields.is_empty()),
                Some("is_positional") => {
                    first.is_some_and(|v| !v.fields.is_empty() && v.shape != Shape::Named)
                }
                _ => false,
            }
        }
        _ => false,
    }
}

/// The associated types an impl's body defines, by name (`type Bits = u8;`).
fn member_types(body: Option<SyntaxNode>) -> HashMap<String, ast::Type> {
    body.into_iter()
        .flat_map(|b| b.children().collect::<Vec<_>>())
        .filter(|c| c.kind() == K::ASSOC_TYPE)
        .filter_map(|c| Some((name_of(&c), c.children().find_map(ast::Type::cast)?)))
        .collect()
}

/// The consts in a trait's or an impl's body, by name, with their values (a trait's without one
/// left out).
fn member_consts(body: Option<SyntaxNode>) -> HashMap<String, ast::Expr> {
    body.into_iter()
        .flat_map(|b| b.children().collect::<Vec<_>>())
        .filter(|c| c.kind() == K::CONST_ITEM)
        .filter_map(|c| Some((name_of(&c), c.children().find_map(ast::Expr::cast)?)))
        .collect()
}

impl Program {
    /// The key of what `path` names in `module`, if it is one of `items`.
    fn unit_key(
        &self,
        module: usize,
        node: &SyntaxNode,
        items: &HashMap<String, (SyntaxNode, usize)>,
    ) -> Option<String> {
        let path = crate::units::atom_path(node);
        match self.resolve(module, &path) {
            Some((Def::Item(k), _)) if items.contains_key(&k) => Some(k),
            _ => None,
        }
    }

    /// Dimension `key`'s base dimensions and powers.
    fn dim_info(&self, key: &str) -> BTreeMap<String, crate::units::Ratio> {
        let Some((node, module)) = self.dim_items.get(key).cloned() else {
            return BTreeMap::new();
        };
        let expr = node.children().find(|c| is_unit_expr(c.kind()));
        match expr {
            None => BTreeMap::from([(key.to_string(), crate::units::Ratio::ONE)]),
            Some(e) => {
                crate::units::walk::<(BTreeMap<String, crate::units::Ratio>, crate::units::Sc)>(
                    &e,
                    &mut |a| match self.unit_key(module, a, &self.dim_items) {
                        Some(k) => (
                            self.dim_info(&k),
                            crate::units::Sc::Exact(crate::units::Ratio::ONE),
                        ),
                        None => (
                            BTreeMap::new(),
                            crate::units::Sc::Exact(crate::units::Ratio::ONE),
                        ),
                    },
                )
                .0
            }
        }
    }

    fn compute_unit(&self, key: &str) -> crate::units::UnitInfo {
        use crate::units::{Ratio, Sc, UnitInfo};
        let Some((node, module)) = self.unit_items.get(key).cloned() else {
            return UnitInfo {
                dims: BTreeMap::new(),
                scale: Sc::Exact(Ratio::ONE),
                offset: None,
            };
        };
        if node.token(K::COLON).is_some() {
            let dims = node
                .child(K::PATH_TYPE)
                .and_then(|p| self.unit_key(module, &p, &self.dim_items))
                .map(|k| self.dim_info(&k))
                .unwrap_or_default();
            return UnitInfo {
                dims,
                scale: Sc::Exact(Ratio::ONE),
                offset: None,
            };
        }
        let def = node.child(K::UNIT_DEF).expect("a checked unit");
        let expr = def
            .children()
            .find(|c| is_unit_expr(c.kind()))
            .expect("a checked unit");
        let (dims, scale) = crate::units::walk::<(BTreeMap<String, Ratio>, Sc)>(&expr, &mut |a| {
            if a.kind() == K::LITERAL {
                let t = a
                    .child_tokens()
                    .find(|t| !t.kind().is_trivia())
                    .expect("a number");
                return (
                    BTreeMap::new(),
                    Sc::Exact(crate::units::decimal(t.text()).expect("a checked number")),
                );
            }
            let k = self
                .unit_key(module, a, &self.unit_items)
                .expect("a checked unit");
            let i = self.unit_info(&k);
            (i.dims, i.scale)
        });
        let sign = def
            .child_tokens()
            .find(|t| matches!(t.kind(), K::PLUS | K::MINUS));
        let num = def
            .child_tokens()
            .find(|t| matches!(t.kind(), K::INTEGER | K::FLOAT));
        let offset = match (sign, num) {
            (Some(sign), Some(num)) => {
                let r = crate::units::decimal(num.text()).expect("a checked offset");
                let o = mul_sc(Sc::Exact(r), scale);
                Some(if sign.kind() == K::MINUS {
                    neg_sc(o)
                } else {
                    o
                })
            }
            _ => None,
        };
        UnitInfo {
            dims,
            scale,
            offset,
        }
    }

    /// Unit `key`: its dimension, scale and offset.
    pub(crate) fn unit_info(&self, key: &str) -> crate::units::UnitInfo {
        if let Some(i) = self
            .unit_infos
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(key)
        {
            return i.clone();
        }
        let i = self.compute_unit(key);
        self.unit_infos
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key.to_string(), i.clone());
        i
    }

    /// The unit key `path` (a unit atom) names in `module`, if it names a unit.
    pub(crate) fn unit_named(&self, module: usize, node: &SyntaxNode) -> Option<String> {
        self.unit_key(module, node, &self.unit_items)
    }
}

fn mul_sc(a: crate::units::Sc, b: crate::units::Sc) -> crate::units::Sc {
    use crate::units::Prod;
    let (_, s) = (BTreeMap::new(), a).mul_pow((BTreeMap::new(), b), crate::units::Ratio::ONE);
    s
}

fn neg_sc(a: crate::units::Sc) -> crate::units::Sc {
    match a {
        crate::units::Sc::Exact(r) => {
            crate::units::Sc::Exact(crate::units::Ratio { n: -r.n, d: r.d })
        }
        crate::units::Sc::Approx(x) => crate::units::Sc::Approx(-x),
    }
}

fn is_unit_expr(k: K) -> bool {
    matches!(
        k,
        K::UNIT_BIN | K::UNIT_POWER | K::UNIT_PAREN | K::PATH_TYPE | K::LITERAL
    )
}

impl crate::units::Units for Program {
    fn info(&self, key: &str) -> crate::units::UnitInfo {
        self.unit_info(key)
    }

    fn order(&self) -> Vec<String> {
        self.unit_order.clone()
    }
}
