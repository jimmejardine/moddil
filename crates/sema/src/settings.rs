//! The settings a program is checked for (`comptime.config.check.1`).
//!
//! A type or an item `if const` chooses outside a template exists for one target and one
//! configuration, so a program that has any is not one program: it is checked once for each
//! *setting*, a target and a configuration of the mod being built, that decides some such
//! condition differently. An `if const` expression in compile-time code (a `const fn`, a const
//! item, a `const { }` block) counts too: its value may be a length or a const argument. The
//! conditions are read from the files' syntax, before anything is collected, so a program with
//! none is checked once, as it always was. Compile-time code that names `usize` or `isize` is a
//! condition too: a value of one may be another where a pointer is 32 bits wide
//! (`num.types.2`).

use moddil_project::Project;

use crate::{Db, Diagnostic, FileId, ModId, Program};
use moddil_syntax::SyntaxKind as K;
use moddil_syntax::ast;
use moddil_syntax::target::{Arch, Field, Os, Pred, Target};

/// What a program is checked for: a target, and a configuration of the mod being built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Setting {
    /// The target: `debug` is true, as a program is checked (`crate::db::checked_for`).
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
    /// The settings that differ, the one the project is read for first, each with how its
    /// conditions go.
    distinct: Vec<(Setting, Vec<bool>)>,
    /// A branch of the mod being built that no setting takes, which nothing checks: an error
    /// (`comptime.config.check.1`).
    untaken: Vec<Diagnostic>,
}

impl Settings {
    /// The settings of `project`, the first the one for this machine and the configuration
    /// the project has chosen.
    pub fn of(project: &Project) -> Settings {
        let mut conditions = Vec::new();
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
                    && !conditions.contains(&(mod_, p.clone()))
                {
                    conditions.push((mod_, p));
                }
            }
        }
        let mut out = Settings {
            conditions,
            distinct: Vec::new(),
            untaken: Vec::new(),
        };
        // This machine first, and the configuration chosen first: the first setting is the one
        // the project is read for, and each other is named by the first target that has it.
        let own = &project.mods[0].config;
        let host = crate::db::checked_for(Target::host());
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
    fn goes(&self, project: &Project, setting: &Setting) -> Vec<bool> {
        self.conditions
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
            .collect()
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
        let mut parts = Vec::new();
        if !every_target || every_configuration {
            // It is the target's, or both's.
            if indices.len() < self.distinct.len() && !(every_target && every_configuration) {
                parts.push(format!(
                    "for `Os::{:?}` on `Arch::{:?}`",
                    setting.target.os, setting.target.arch
                ));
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

/// The mods of `project` whose compile-time code names `usize` or `isize`, or an alias of either,
/// each once.
fn by_width(project: &Project) -> Vec<ModId> {
    let word = |t: &str| t == "usize" || t == "isize";
    if !(project.files.iter()).any(|f| f.text.contains("usize") || f.text.contains("isize")) {
        return Vec::new();
    }
    // The types declared as one: `type Size = usize;`.
    let mut names: Vec<String> = Vec::new();
    for f in &project.files {
        if !f.text.contains("usize") && !f.text.contains("isize") {
            continue;
        }
        for alias in moddil_syntax::parse(&f.text)
            .syntax()
            .descendants_of(|k| k == K::TYPE_ITEM)
        {
            if alias.tokens().iter().any(|t| word(t.text()))
                && let Some(name) = alias.children().find(|c| c.kind() == K::NAME)
            {
                names.push(name.text().trim().to_string());
            }
        }
    }
    let named = |t: &str| word(t) || names.iter().any(|n| n == t);
    let mut out = Vec::new();
    for f in &project.files {
        let text = &f.text;
        let may = text.contains("const")
            && (text.contains("usize")
                || text.contains("isize")
                || names.iter().any(|n| text.contains(n.as_str())));
        let mod_ = ModId::new(f.mod_ as usize);
        if out.contains(&mod_) || !may {
            continue;
        }
        let code = moddil_syntax::parse(text)
            .syntax()
            .descendants_of(|k| matches!(k, K::CONST_ITEM | K::CONST_BLOCK | K::FN_ITEM));
        let found = code
            .iter()
            .any(|n| comptime(n) && !is_template(n) && n.tokens().iter().any(|t| named(t.text())));
        if found {
            out.push(mod_);
        }
    }
    out
}

/// Whether `node` is a template, `const fn … -> Impl`: its code is that of the impls it makes.
fn is_template(node: &moddil_syntax::SyntaxNode) -> bool {
    let ret = node.children().find(|c| c.kind() == K::RET_TYPE);
    ret.is_some_and(|r| r.tokens().iter().any(|t| t.text() == "Impl"))
}

/// Whether `node` is in compile-time code: a `const fn`, a const item or a `const { }` block.
fn comptime(node: &moddil_syntax::SyntaxNode) -> bool {
    node.ancestors().any(|a| match a.kind() {
        K::CONST_ITEM | K::CONST_BLOCK => true,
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
            target: crate::db::checked_for(target),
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
