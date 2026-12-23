//! A program read from disk and checked: what every command but `fmt` and `lsp` starts from.

use std::path::Path;

use moddil_project::Project;
use moddil_sema::{Database, Diagnostic, ItemTree, Program, Severity};

use crate::report;

/// The program at `path` (a file, or a mod's directory), read, in the configuration the command
/// names.
///
/// # Errors
///
/// How many problems reading it had, each reported, or that it has no such configuration.
pub(crate) fn load(path: &Path) -> Result<Project, String> {
    let mut project = moddil_project::load(path).map_err(|problems| {
        for p in &problems {
            report::problem(p);
        }
        report::errors(problems.len())
    })?;
    if let Some(Some(name)) = CONFIGURATION.get() {
        project.configure(name)?;
    }
    Ok(project)
}

/// `--configuration`: the configuration of the mod being built that the command is for
/// (`comptime.config.1`), set once as the command starts.
pub(crate) static CONFIGURATION: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();

/// The argument that gives a process this command starts the configuration it is for.
pub(crate) fn configuration_arg() -> Option<String> {
    let name = CONFIGURATION.get()?.as_ref()?;
    Some(format!("--configuration={name}"))
}

/// A program read and checked, with no errors.
pub(crate) struct Checked {
    /// The path it was read from, as given.
    pub(crate) name: String,
    pub(crate) project: Project,
    /// Its files: each one's name and text, by index.
    pub(crate) files: Vec<(String, String)>,
    pub(crate) db: Database,
    /// The program, as it is for this machine and the configuration the command names.
    pub(crate) program: Program,
    /// The program in each setting it was checked for (`comptime.config.check.1`).
    checks: moddil_sema::Checks,
}

impl Checked {
    /// The program at `path`, its warnings reported.
    ///
    /// # Errors
    ///
    /// How many diagnostics it has, each reported, if any is an error.
    pub(crate) fn new(path: &Path) -> Result<Checked, String> {
        Checked::but_for(path, |_| false)
    }

    /// As [`Checked::new`], the diagnostics `excused` says left out: those the command is run
    /// to mend.
    pub(crate) fn but_for(
        path: &Path,
        excused: impl Fn(&Diagnostic) -> bool,
    ) -> Result<Checked, String> {
        let project = load(path)?;
        let files: Vec<(String, String)> = project
            .files
            .iter()
            .map(|f| (f.display.clone(), f.text.clone()))
            .collect();
        let db = moddil_interp::database();
        // Each setting that chooses its types or items differently is a program of its own,
        // and each is checked: a diagnostic only some settings have says which.
        let checks = moddil_sema::Checks::of(&db, &project);
        let program = checks.program();
        let all = checks.diagnostics(|p| moddil_interp::diagnostics(&db, p));
        let shown: Vec<&Diagnostic> = all.iter().filter(|d| !excused(d)).collect();
        for d in &shown {
            let (name, text) = &files[d.file as usize];
            report::diagnostic(name, text, d);
        }
        if shown.iter().any(|d| d.severity == Severity::Error) {
            return Err(report::errors(shown.len()));
        }
        Ok(Checked {
            name: path.display().to_string(),
            project,
            files,
            db,
            program,
            checks,
        })
    }

    /// This, for a command that runs or builds for `target`: its program is the one checked
    /// for that target.
    pub(crate) fn retarget(mut self, target: moddil_syntax::target::Target) -> Checked {
        self.program = self.program_for(target);
        self
    }

    /// The program as it is for `target`: `program`, unless `if const` chooses its types or
    /// items otherwise there (`comptime.config.type.1`).
    pub(crate) fn program_for(&self, target: moddil_syntax::target::Target) -> Program {
        self.checks.program_for(&self.project, target)
    }

    pub(crate) fn items(&self) -> &ItemTree {
        moddil_sema::item_tree(&self.db, self.program)
    }

    /// Its `fn main()`.
    ///
    /// # Errors
    ///
    /// That it has none.
    pub(crate) fn main_fn(&self) -> Result<u32, String> {
        self.items()
            .main_fn()
            .ok_or_else(|| format!("{} has no `fn main()`", self.name))
    }

    /// The tests of the mod being built, not of its dependencies.
    pub(crate) fn tests(&self) -> Vec<u32> {
        let items = self.items();
        (0..items.tests.len() as u32)
            .filter(|&i| items.mod_of(items.tests[i as usize].module) == 0)
            .collect()
    }

    /// That nothing it reaches is C, which does not run as WebAssembly yet (`ffi.native.1`). Only
    /// a function it reaches stops it: one its dependencies declare but it never calls does not.
    ///
    /// # Errors
    ///
    /// The C function it calls.
    pub(crate) fn runs_as_wasm(&self) -> Result<(), String> {
        let wasm = moddil_syntax::target::Target::WASM;
        match moddil_mir::reaches_c(&self.db, self.program_for(wasm), wasm) {
            Some(f) => Err(format!(
                "{} calls C (`{f}`), which runs only in native code and on the MIR interpreter, \
                 not as WebAssembly yet",
                self.name
            )),
            None => Ok(()),
        }
    }
}
