//! Names across modules (`modules.md`): what a name means in a module, what a path names, and
//! who can see what.
//!
//! A module's names are the items it declares, the names it imports with `use`, and the modules
//! inside it; then the prelude's, which any of those shadow. A path starts at `mod` (the root
//! module of the mod), at a dependency's name (its root module), at `self`, or at a name in scope,
//! and each further segment is a name in the module before it that the naming module can see.
//! Imports are followed when a name is looked up, so they may name each other in any order.
//!
//! The code the compiler writes is in the module of what it is written for, whose names may
//! shadow the prelude's and the dependencies': it names the prelude's items from
//! [`PRELUDE_ROOT`], the prelude's module, the built-in `core` mod's from [`CORE_ROOT`], and
//! another mod's from [`DEPS_ROOT`] and the name its mod depends on that one by, so what it names
//! is theirs whatever the module declares and whatever its mod calls its dependencies.

use crate::{FnId, ModId, ModuleId};
use moddil_syntax::{CORE_ROOT, DEPS_ROOT, PRELUDE_ROOT};

use crate::items::{Def, ItemTree, Vis};

/// How deeply imports may lead to imports before a name is taken not to resolve: a cycle of
/// imports names nothing.
const MAX_DEPTH: u32 = 32;

/// What a name in a module is, as another module names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Member {
    /// What it stands for.
    Found(Def),
    /// It names something the naming module cannot see.
    Hidden(Def),
    /// There is nothing by that name.
    Missing,
}

/// Why a path does not resolve: the index of the segment that fails, and how.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathError {
    /// The segment names nothing.
    Unresolved(usize),
    /// The segment names something the naming module cannot see.
    Private(usize, Def),
}

impl ItemTree {
    /// Whether an item of module `owner` that `vis` describes can be named from module `from`.
    pub fn visible(&self, owner: ModuleId, vis: Vis, from: ModuleId) -> bool {
        match vis {
            Vis::Pub => true,
            // What the prelude and `core` keep to themselves, either may name.
            _ if self.built_in(owner) => self.built_in(from),
            Vis::Mod => self.modules[owner].mod_ == self.modules[from].mod_,
            Vis::Private => owner == from,
        }
    }

    /// What the mod of module `m` may do: everything, where it is in no mod.
    pub(crate) fn capabilities(&self, m: ModuleId) -> moddil_project::Capabilities {
        (self.mods.get(self.mod_of(m)))
            .map_or(moddil_project::Capabilities::ALL, |d| d.capabilities)
    }

    /// The mod module `m` belongs to.
    pub fn mod_of(&self, m: ModuleId) -> ModId {
        self.modules[m].mod_
    }

    /// The root module of the mod that the mod of module `from` depends on as `name`. The
    /// prelude belongs to no mod, and names `core` as every mod does.
    pub fn dependency(&self, from: ModuleId, name: &str) -> Option<ModuleId> {
        let dep = match self.mods.get(self.mod_of(from)) {
            Some(m) => m.deps.get(name).copied(),
            None => self.core_mod().filter(|_| name == "core"),
        };
        dep.map(|d| self.mods[d].root)
    }

    /// What `name` is in module `m`, as module `from` names it: an item, an import or a module
    /// inside it. Not the prelude's names.
    pub fn member(&self, m: ModuleId, name: &str, from: ModuleId) -> Member {
        self.member_depth(m, name, from, 0)
    }

    fn member_depth(&self, m: ModuleId, name: &str, from: ModuleId, depth: u32) -> Member {
        self.member_globs(m, name, from, depth, true)
    }

    /// What `name` is in module `m`, and through its glob imports if `globs`.
    fn member_globs(
        &self,
        m: ModuleId,
        name: &str,
        from: ModuleId,
        depth: u32,
        globs: bool,
    ) -> Member {
        let module = &self.modules[m];
        if let Some(e) = module.items.get(name) {
            return if self.visible(m, e.vis, from) {
                Member::Found(e.def)
            } else {
                Member::Hidden(e.def)
            };
        }
        // A module inside it, before its imports: `use mod::shapes::{self, …}` in the root
        // names the module it declares, not the import being resolved.
        if let Some(&c) = module.children.get(name) {
            return Member::Found(Def::Module(c));
        }
        if let Some(i) = module.imports.iter().find(|i| i.name == name && !i.glob) {
            let Some(def) = self.import_target(m, i, depth) else {
                return Member::Missing;
            };
            return if self.visible(m, i.vis, from) {
                Member::Found(def)
            } else {
                Member::Hidden(def)
            };
        }
        // Then the names of the preludes it imports whole (`mod.use.glob.1`), each as this
        // module sees it.
        for i in module.imports.iter().filter(|i| i.glob && globs) {
            let Some(p) = self.glob_target(m, i, depth) else {
                continue;
            };
            if let Member::Found(def) = self.member_depth(p, name, m, depth + 1) {
                return if self.visible(m, i.vis, from) {
                    Member::Found(def)
                } else {
                    Member::Hidden(def)
                };
            }
        }
        Member::Missing
    }

    /// The module glob import `i` of module `m` names (`mod.use.glob.1`). Its first segment is
    /// looked up without the module's globs, so looking up a name through them does not look
    /// through them again.
    pub fn glob_target(
        &self,
        m: ModuleId,
        i: &crate::items::Import,
        depth: u32,
    ) -> Option<ModuleId> {
        if depth > MAX_DEPTH {
            return None;
        }
        let segs: Vec<&str> = i.path.iter().map(|(s, _)| s.as_str()).collect();
        let (&first, rest) = segs.split_first()?;
        let mod_def = self.mods.get(self.mod_of(m));
        let mut def = match first {
            "mod" => Def::Module(mod_def?.root),
            "self" => Def::Module(m),
            name => match self.member_globs(m, name, m, depth + 1, false) {
                Member::Found(d) => d,
                _ => match mod_def.and_then(|d| d.deps.get(name)) {
                    Some(&d) => Def::Module(self.mods[d].root),
                    None => match self.member_depth(ModuleId::PRELUDE, name, m, depth + 1) {
                        Member::Found(d) => d,
                        _ => return None,
                    },
                },
            },
        };
        for seg in rest {
            let Def::Module(p) = def else { return None };
            def = match self.member_depth(p, seg, m, depth + 1) {
                Member::Found(d) => d,
                _ => return None,
            };
        }
        match def {
            Def::Module(p) => Some(p),
            _ => None,
        }
    }

    /// What import `i` of module `m` names, if it resolves.
    pub fn import_target(&self, m: ModuleId, i: &crate::items::Import, depth: u32) -> Option<Def> {
        if depth > MAX_DEPTH {
            return None;
        }
        let segs: Vec<&str> = i.path.iter().map(|(s, _)| s.as_str()).collect();
        match self.path_depth(m, &segs, depth + 1) {
            Ok((def, n)) if n == segs.len() => Some(def),
            Ok((Def::Adt(a, ..), n)) if n + 1 == segs.len() => {
                let v = self.adts[a].variant(segs[n])?;
                Some(Def::Variant(a, v))
            }
            _ => None,
        }
    }

    /// What `name` means in module `from`, unqualified: its own names, then the prelude's.
    pub fn lookup(&self, from: ModuleId, name: &str) -> Option<Def> {
        self.lookup_depth(from, name, 0)
    }

    fn lookup_depth(&self, from: ModuleId, name: &str, depth: u32) -> Option<Def> {
        [from, ModuleId::PRELUDE].into_iter().find_map(|m| {
            match self.member_depth(m, name, from, depth) {
                Member::Found(d) => Some(d),
                _ => None,
            }
        })
    }

    /// What the leading segments of the path `segs`, named in module `from`, stand for: the
    /// longest prefix that names modules and then one item, and how many segments it takes. The
    /// rest (a variant, an associated function) are the caller's.
    pub fn path(&self, from: ModuleId, segs: &[&str]) -> Result<(Def, usize), PathError> {
        self.path_depth(from, segs, 0)
    }

    fn path_depth(
        &self,
        from: ModuleId,
        segs: &[&str],
        depth: u32,
    ) -> Result<(Def, usize), PathError> {
        let Some(&first) = segs.first() else {
            return Err(PathError::Unresolved(0));
        };
        // Where the path starts, and how many segments say so.
        let (start, taken) = match first {
            "mod" => (self.mods.get(self.mod_of(from)).map(|m| m.root), 1),
            "self" => (Some(from), 1),
            PRELUDE_ROOT => (Some(ModuleId::PRELUDE), 1),
            CORE_ROOT => (self.core_mod().map(|c| self.mods[c].root), 1),
            DEPS_ROOT => match segs.get(1) {
                Some(name) => (self.dependency(from, name), 2),
                None => (None, 1),
            },
            name => match self.lookup_depth(from, name, depth) {
                Some(Def::Module(m)) => (Some(m), 1),
                Some(d) => return Ok((d, 1)),
                None => (self.dependency(from, name), 1),
            },
        };
        let Some(start) = start else {
            return Err(PathError::Unresolved(taken - 1));
        };
        let mut def = Def::Module(start);
        for (i, seg) in segs.iter().enumerate().skip(taken) {
            let Def::Module(m) = def else {
                return Ok((def, i));
            };
            def = match self.member_depth(m, seg, from, depth) {
                Member::Found(d) => d,
                Member::Hidden(d) => return Err(PathError::Private(i, d)),
                Member::Missing => return Err(PathError::Unresolved(i)),
            };
        }
        Ok((def, segs.len()))
    }

    /// How module `m` is written as a path: `mod::book::levels`, or the prelude's.
    pub fn module_path(&self, m: ModuleId) -> String {
        let module = &self.modules[m];
        if m == ModuleId::PRELUDE {
            return "the prelude".to_string();
        }
        // Another mod's modules start at its name.
        let mut s = match self.mods.get(module.mod_) {
            Some(m) if module.mod_ != ModId::ROOT => m.name.clone(),
            _ => "mod".to_string(),
        };
        for p in &module.path {
            s.push_str("::");
            s.push_str(p);
        }
        s
    }

    /// How the item `def` is called, for messages.
    pub fn def_name(&self, def: Def) -> String {
        match def {
            Def::Fn(f) => self.fns[f].name.clone(),
            Def::Adt(a) => self.adts[a].name.clone(),
            Def::Type(t) => self.types[t].name.clone(),
            Def::Trait(t) => self.traits[t].name.clone(),
            Def::Variant(a, v) => self.variant(a, v).name.clone(),
            Def::Module(m) => self.modules[m]
                .path
                .last()
                .cloned()
                .unwrap_or_else(|| "mod".to_string()),
            Def::Dimension(d) => self.dimensions[d].name.clone(),
            Def::Unit(u) => self.units[u].name.clone(),
        }
    }

    /// The `fn main` the program runs: an executable's main module's, or else the root module's
    /// of the mod being built.
    pub fn main_fn(&self) -> Option<FnId> {
        let entry = self
            .modules
            .id_of(|m| m.mod_ == ModId::ROOT && m.exe)
            .or_else(|| self.mods.first().map(|m| m.root))?;
        match self.modules[entry].items.get("main") {
            Some(e) => match e.def {
                Def::Fn(f) => Some(f),
                _ => None,
            },
            None => None,
        }
    }

    /// Whether function `f` is an entry point `main`: a free function `main` of the root module
    /// of the mod being built, or of one of its executables' main modules.
    pub fn is_main(&self, f: FnId) -> bool {
        let sig = &self.fns[f];
        if sig.name != "main" || !sig.src.is_file() {
            return false;
        }
        let module = &self.modules[sig.module];
        module.mod_ == ModId::ROOT
            && (module.exe || self.mods.first().is_some_and(|m| m.root == sig.module))
            && module.items.get("main").map(|e| e.def) == Some(Def::Fn(f))
    }
}
