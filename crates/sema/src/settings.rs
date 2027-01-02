//! The settings a program is checked for (`comptime.config.check.1`).
//!
//! A type or an item `if const` chooses outside a template exists for one target and one
//! configuration, so a program that has any is not one program: it is checked once for each
//! *setting*, a target and a configuration of the mod being built, that decides some such
//! condition differently. An `if const` expression in compile-time code (a `const fn`, a const
//! item, a `const { }` block, a refinement's predicate, an invariant) counts too: its value may be
//! a length or a const argument, or say that a literal is of a refinement. Whether the build is a
//! debug one (`target.debug`) is part of the target. The conditions are read from the files'
//! syntax, before anything is collected, so a program with none is checked once, as it always was.
//! A value of the configuration that is used as one (`config.LIMIT`) is another in each
//! configuration that changes it, so it distinguishes them as a condition does.
//! Code that names `usize` or `isize` is a condition too: compile-time code may find another value
//! of one where a pointer is 32 bits wide (`num.types.2`).

use moddil_project::Project;

use crate::{Db, Diagnostic, FileId, ModId, Program};
use moddil_syntax::SyntaxKind as K;
use moddil_syntax::ast::{self, AstNode};
use moddil_syntax::target::{Arch, ConfigValue, Field, Os, Pred, Target};

/// What a program is checked for: a target, and a configuration of the mod being built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Setting {
    /// The target, a debug build or a release one.
    pub target: Target,
    /// The configuration of the mod being built, if not its defaults.
    pub configuration: Option<String>,
}

/// The targets a program is checked for: each operating system on each architecture it runs on.
const TARGETS: [(Os, Arch); 7] = [
    (Os::Linux, Arch::X86_64),
    (Os::Linux, Arch::Aarch64),
    (Os::Windows, Arch::X86_64),
    (Os::Windows, Arch::Aarch64),
    (Os::Macos, Arch::X86_64),
    (Os::Macos, Arch::Aarch64),
    (Os::Browser, Arch::Wasm32),
];

/// The settings of a project: the conditions that choose its types and items, and the settings
/// that decide them differently.
#[derive(Clone, Debug)]
pub struct Settings {
    /// Each condition: the mod it is in, and the predicate.
    conditions: Vec<(ModId, Pred)>,
    /// The values of the configuration of the mod being built that its code uses as values.
    used: Vec<String>,
    /// The settings that differ, the one the project is read for first, each with what it
    /// decides.
    distinct: Vec<(Setting, Decided)>,
    /// A branch of the mod being built that no setting takes, which nothing checks: an error
    /// (`comptime.config.check.1`).
    untaken: Vec<Diagnostic>,
}

/// What a setting decides: how each condition goes, and each value of the configuration used.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Decided {
    conditions: Vec<bool>,
    values: Vec<Option<ConfigValue>>,
}

impl Settings {
    /// The settings of `project`, the first the one for this machine and the configuration
    /// the project has chosen.
    pub fn of(project: &Project) -> Settings {
        let mut conditions = Vec::new();
        // Whether an expression asks for `target.debug`. (A type or an item that does is an
        // error in every build.)
        let mut by_build = false;
        let narrow = Pred::Is(Field::Arch(Arch::Wasm32), true);
        for m in by_width(project) {
            conditions.push((m, narrow.clone()));
        }
        for f in &project.files {
            // A file with none, as most are, is not parsed for them.
            if !f.text.contains("if const") {
                continue;
            }
            let root = moddil_syntax::parse(&f.text).syntax();
            for node in root.descendants_of(|k| matches!(k, K::IF_TYPE | K::ITEM_IF | K::IF_EXPR)) {
                // An expression's chooses no type or item, unless compile-time code has it:
                // its value may be a length or a const argument (`generic.const.4`).
                if node.kind() == K::IF_EXPR
                    && !(node.token(K::CONST_KW).is_some() && comptime(&node))
                {
                    continue;
                }
                let mod_ = ModId::new(f.mod_ as usize);
                // One in a template is decided by its type, and is no predicate.
                if let Some(Ok(p)) = node
                    .children()
                    .find_map(ast::Expr::cast)
                    .map(|c| Pred::from_expr(&c))
                {
                    by_build |= node.kind() == K::IF_EXPR && p.has_debug();
                    if !conditions.contains(&(mod_, p.clone())) {
                        conditions.push((mod_, p));
                    }
                }
            }
        }
        let mut out = Settings {
            conditions,
            used: used(project),
            distinct: Vec::new(),
            untaken: Vec::new(),
        };
        // This machine first, and the configuration chosen first: the first setting is the one
        // the project is read for, and each other is named by the first target that has it.
        let own = &project.mods[0].config;
        let host = Target::host();
        let mut targets = vec![host];
        targets.extend(
            TARGETS
                .iter()
                .map(|&(os, arch)| Target {
                    os,
                    arch,
                    debug: true,
                })
                .filter(|t| *t != host),
        );
        // A release build decides what asks for one otherwise (`target.debug`): the same
        // targets again, but WebAssembly's, which has none.
        if by_build {
            let native: Vec<Target> = (targets.iter())
                .filter(|t| t.arch != Arch::Wasm32)
                .map(|t| t.release())
                .collect();
            targets.extend(native);
        }
        let mut configurations = vec![own.chosen.clone()];
        for c in std::iter::once(None).chain(own.named.iter().map(|(n, _)| Some(n.clone()))) {
            if !configurations.contains(&c) {
                configurations.push(c);
            }
        }
        let mut all = Vec::new();
        for configuration in &configurations {
            for &target in &targets {
                all.push(Setting {
                    target,
                    configuration: configuration.clone(),
                });
            }
        }
        out.untaken = untaken(project, &all);
        for s in all {
            let goes = out.goes(project, &s);
            if !out.distinct.iter().any(|(_, g)| *g == goes) {
                out.distinct.push((s, goes));
            }
        }
        out
    }

    /// The branches of the mod being built that no setting takes.
    fn untaken(&self) -> &[Diagnostic] {
        &self.untaken
    }

    /// How each condition goes under `setting`. One that is not of its mod's configuration
    /// is reported where it is checked, and goes neither way here.
    fn goes(&self, project: &Project, setting: &Setting) -> Decided {
        let own = &project.mods[0].config;
        let own = own.values_of(setting.configuration.as_deref());
        let own = own.unwrap_or_default();
        let value = |name: &String| own.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone());
        let conditions = self
            .conditions
            .iter()
            .map(|(m, p)| {
                let config = &project.mods[m.index()].config;
                let values = if *m == ModId::ROOT {
                    config.values_of(setting.configuration.as_deref())
                } else {
                    Some(config.values())
                };
                values
                    .and_then(|v| p.configured(&v).ok())
                    .is_some_and(|p| p.eval(&setting.target))
            })
            .collect();
        Decided {
            conditions,
            values: self.used.iter().map(value).collect(),
        }
    }

    /// The settings that differ: the first is the one the project was read for.
    pub fn distinct(&self) -> impl Iterator<Item = &Setting> {
        self.distinct.iter().map(|(s, _)| s)
    }

    /// Which of [`Settings::distinct`] decides every condition as `setting` does.
    pub fn like(&self, project: &Project, setting: &Setting) -> usize {
        let goes = self.goes(project, setting);
        self.distinct
            .iter()
            .position(|(_, g)| *g == goes)
            .unwrap_or(0)
    }

    /// How many settings differ.
    pub fn len(&self) -> usize {
        self.distinct.len()
    }

    /// Whether there is but one setting: the program is one program.
    pub fn is_empty(&self) -> bool {
        self.distinct.len() <= 1
    }

    /// How the settings at `indices` of [`Settings::distinct`] are named beside a diagnostic
    /// only they have: the configuration and the target of the first, each only if the
    /// diagnostic is not there under every one. Nothing if every setting has it.
    pub fn label(&self, indices: &[usize]) -> String {
        let Some(&first) = indices.first() else {
            return String::new();
        };
        let (setting, _) = &self.distinct[first];
        let has = |f: &dyn Fn(&Setting) -> bool| {
            self.distinct
                .iter()
                .enumerate()
                .filter(|(_, (s, _))| f(s))
                .all(|(i, _)| indices.contains(&i))
        };
        // Under every configuration that has this target, and for every target that has this
        // configuration.
        let every_configuration = has(&|s| s.target == setting.target);
        let every_target = has(&|s| s.configuration == setting.configuration);
        // For every target of this kind of build, and no other.
        let every_build = has(&|s| s.target.debug == setting.target.debug);
        let mut parts = Vec::new();
        if !every_target || every_configuration {
            // It is the target's, or both's.
            if indices.len() < self.distinct.len() && !(every_target && every_configuration) {
                // The build is named if the same target has it in one kind only: WebAssembly has
                // no release build.
                let machine = |s: &Setting| (s.target.os, s.target.arch);
                let by_build = setting.target.arch != Arch::Wasm32
                    && self.distinct.iter().any(|(s, _)| !s.target.debug)
                    && (every_build || !has(&|s| machine(s) == machine(setting)));
                let build = match (by_build, setting.target.debug) {
                    (false, _) => "",
                    (true, true) => "in a debug build",
                    (true, false) => "in a release build",
                };
                if !build.is_empty() {
                    parts.push(build.to_string());
                }
                if build.is_empty() || !every_build {
                    parts.push(format!(
                        "for `Os::{:?}` on `Arch::{:?}`",
                        setting.target.os, setting.target.arch
                    ));
                }
            }
        }
        if !every_configuration {
            parts.insert(
                0,
                match &setting.configuration {
                    Some(name) => format!("in configuration `{name}`"),
                    None => "in the default configuration".to_string(),
                },
            );
        }
        parts.join(", ")
    }
}

/// The values of the configuration of `project`'s own mod that its code uses as values
/// (`comptime.config.3`), not in an `if const` condition: each once.
fn used(project: &Project) -> Vec<String> {
    let mut out = Vec::new();
    let config = &project.mods[0].config;
    if config.named.is_empty() {
        return out;
    }
    for f in &project.files {
        if f.mod_ != 0 || !f.text.contains("config") {
            continue;
        }
        let root = moddil_syntax::parse(&f.text).syntax();
        for node in root.descendants_of(|k| k == K::FIELD_EXPR) {
            let Some(name) = ast::Expr::cast(node.clone())
                .and_then(|e| moddil_syntax::target::config(&e))
                .filter(|n| config.defaults.iter().any(|(d, _)| d == n))
            else {
                continue;
            };
            if !out.contains(&name) && !in_condition(&node) {
                out.push(name);
            }
        }
    }
    out
}

/// Whether `node` is in the condition of an `if const`.
fn in_condition(node: &moddil_syntax::SyntaxNode) -> bool {
    let up: Vec<_> = node.ancestors().collect();
    up.windows(2).any(|w| {
        let (of, parent) = (&w[0], &w[1]);
        let chooses = match parent.kind() {
            K::IF_TYPE | K::ITEM_IF => true,
            K::IF_EXPR => parent.token(K::CONST_KW).is_some(),
            _ => false,
        };
        chooses && (parent.children().find_map(ast::Expr::cast)).is_some_and(|c| c.syntax() == of)
    })
}

/// The mods of `project` whose code names `usize` or `isize`, each once. What compile-time code
/// finds may then be another where a pointer is 32 bits wide, whether or not it names one itself:
/// it may have a struct's field, or a refinement's `self`.
fn by_width(project: &Project) -> Vec<ModId> {
    let word = |t: &str| t == "usize" || t == "isize";
    let mut out = Vec::new();
    for f in &project.files {
        let mod_ = ModId::new(f.mod_ as usize);
        let may = f.text.contains("usize") || f.text.contains("isize");
        if may
            && !out.contains(&mod_)
            && (moddil_syntax::parse(&f.text).syntax().tokens().iter()).any(|t| word(t.text()))
        {
            out.push(mod_);
        }
    }
    out
}

/// Whether `node` is in compile-time code: a `const fn`, a const item or a `const { }` block, or
/// what is asked of a value made there: a refinement's predicate, which a literal is asked when
/// compiling (`refine.lit.1`), or a struct's invariant; or a parameter's or a field's default
/// value. (A trait's method is none, though compile-time code may call it: one with an `if const`
/// stops the evaluation, `moddil_interp::Stop::PerBuild`.)
fn comptime(node: &moddil_syntax::SyntaxNode) -> bool {
    node.ancestors().any(|a| match a.kind() {
        K::CONST_ITEM
        | K::CONST_BLOCK
        | K::TYPE_ITEM
        | K::REFINED_TYPE
        | K::INVARIANT
        | K::PARAM
        | K::FIELD => true,
        K::FN_ITEM => a
            .child_tokens()
            .take_while(|t| t.kind() != K::FN_KW)
            .any(|t| t.kind() == K::CONST_KW),
        _ => false,
    })
}

/// The branches of `if const` types and items in the mod being built that none of `settings`
/// takes: each an error, since nothing checks one. A dependency's are its own to check, under
/// its own configurations.
fn untaken(project: &Project, settings: &[Setting]) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let own = &project.mods[0].config;
    for (f, file) in project.files.iter().enumerate() {
        if file.mod_ != 0 || !file.text.contains("if const") {
            continue;
        }
        let root = moddil_syntax::parse(&file.text).syntax();
        for head in root.descendants_of(|k| matches!(k, K::IF_TYPE | K::ITEM_IF)) {
            // A chain is taken from its first `if const`.
            if head.parent().is_some_and(|p| p.kind() == head.kind()) {
                continue;
            }
            // Its conditions in order, and its branches: one more, if it ends in an `else`.
            let mut conditions = Vec::new();
            let mut branches = Vec::new();
            let mut at = Some(head.clone());
            while let Some(n) = at.take() {
                let Some(Ok(p)) = n
                    .children()
                    .find_map(ast::Expr::cast)
                    .map(|c| Pred::from_expr(&c))
                else {
                    // In a template, or not a condition: reported where it is checked.
                    conditions.clear();
                    break;
                };
                // Whether a build is a debug one chooses no type or item: reported where it is.
                if p.has_debug() {
                    conditions.clear();
                    break;
                }
                conditions.push(p);
                let mut inner = n.children().filter(|c| {
                    matches!(c.kind(), K::TYPE_BLOCK | K::ITEM_BLOCK) || c.kind() == n.kind()
                });
                branches.extend(inner.next());
                match inner.next() {
                    Some(next) if next.kind() == n.kind() => at = Some(next),
                    Some(last) => branches.push(last),
                    None => {}
                }
            }
            if conditions.is_empty() {
                continue;
            }
            let mut taken = vec![false; branches.len()];
            let mut decided = true;
            for s in settings {
                let Some(values) = own.values_of(s.configuration.as_deref()) else {
                    continue;
                };
                let holds: Option<Vec<bool>> = conditions
                    .iter()
                    .map(|p| p.configured(&values).ok().map(|p| p.eval(&s.target)))
                    .collect();
                let Some(holds) = holds else {
                    decided = false;
                    break;
                };
                let branch = holds.iter().position(|h| *h).unwrap_or(conditions.len());
                if let Some(t) = taken.get_mut(branch) {
                    *t = true;
                }
            }
            if !decided {
                continue;
            }
            for (b, _) in branches.iter().zip(&taken).filter(|(_, t)| !**t) {
                let mut d = Diagnostic::error(
                    crate::Code::E1007,
                    b.text_range(),
                    "no target and no configuration the manifest declares takes this branch, so \
                     nothing checks it",
                );
                d.file = FileId::new(f);
                out.push(d);
            }
        }
    }
    out
}

/// A project checked for each of its settings (`comptime.config.check.1`): the program in each,
/// sharing their files.
#[derive(Clone, Debug)]
pub struct Checks {
    settings: Settings,
    /// The configuration the project chose for the mod being built.
    chosen: Option<String>,
    /// The program in each of the settings that differ: the first is the one the project is
    /// read for, this machine's with the configuration chosen.
    programs: Vec<Program>,
}

impl Checks {
    /// `project`'s programs, one for each setting that differs.
    pub fn of(db: &dyn Db, project: &Project) -> Checks {
        let settings = Settings::of(project);
        let first = Program::of_project(db, project);
        let programs = settings
            .distinct()
            .map(|s| first.in_setting(db, project, s))
            .collect();
        Checks {
            settings,
            chosen: project.mods[0].config.chosen.clone(),
            programs,
        }
    }

    /// The program in each setting that differs, [`Checks::program`] first.
    pub fn programs(&self) -> &[Program] {
        &self.programs
    }

    /// The program the project is read for: this machine's, with the configuration chosen.
    pub fn program(&self) -> Program {
        self.programs[0]
    }

    /// The program as it is for `target`: [`Checks::program`], unless `if const` chooses its
    /// types or items otherwise there.
    pub fn program_for(&self, project: &Project, target: Target) -> Program {
        let setting = Setting {
            target,
            configuration: self.chosen.clone(),
        };
        self.programs[self.settings.like(project, &setting)]
    }

    /// The diagnostics of every setting, `of` giving a program's: each once, one that not
    /// every setting has saying which do.
    pub fn diagnostics(&self, of: impl Fn(Program) -> Vec<Diagnostic>) -> Vec<Diagnostic> {
        let mut found: Vec<(Diagnostic, Vec<usize>)> = Vec::new();
        for (i, &p) in self.programs.iter().enumerate() {
            for d in of(p) {
                match found.iter_mut().find(|(a, _)| *a == d) {
                    Some((_, at)) => at.push(i),
                    None => found.push((d, vec![i])),
                }
            }
        }
        let mut all: Vec<Diagnostic> = found
            .into_iter()
            .map(|(mut d, at)| {
                let label = self.settings.label(&at);
                if !label.is_empty() {
                    d.message = format!("{} ({label})", d.message);
                }
                d
            })
            .collect();
        // What no setting checks.
        all.extend(self.settings.untaken().iter().cloned());
        all
    }
}
