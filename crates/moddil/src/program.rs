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

/// The diagnostics of every setting of a project (`checks`), and how many of its mods were
/// found in the cache of checked mods with the names of those that were checked: a mod checked
/// before, as it is now, is not checked again (`cache`).
pub(crate) fn diagnostics(
    db: &mut Database,
    checks: &moddil_sema::Checks,
) -> (Vec<Diagnostic>, (usize, Vec<String>)) {
    let programs = checks.programs().to_vec();
    let mods: Vec<crate::cache::Mods> = programs
        .iter()
        .map(|p| crate::cache::Mods::trusted(db, *p))
        .collect();
    let db = &*db;
    let all = checks.diagnostics(|p| {
        let found = moddil_interp::diagnostics(db, p);
        match programs.iter().position(|q| *q == p) {
            Some(i) => mods[i].settled(db, found),
            None => found,
        }
    });
    (all, mods[0].counts(db))
}

/// What `--timings` shows of a check that read the program in `read` and was done after
/// `done`, `cached` being what [`diagnostics`] gave of the cache.
pub(crate) fn timings(
    read: std::time::Duration,
    done: std::time::Duration,
    cached: &(usize, Vec<String>),
) -> [String; 2] {
    let (hits, checked) = cached;
    [
        format!(
            "timings: read in {}, checked in {}",
            took(read),
            took(done.saturating_sub(read))
        ),
        format!(
            "timings: {hits} mod{} from the cache of checked mods, {} checked{}{}",
            if *hits == 1 { "" } else { "s" },
            checked.len(),
            if checked.is_empty() { "" } else { ": " },
            checked.join(", ")
        ),
    ]
}

/// `--timings`: whether the command shows how long reading and checking took, and what the
/// cache of checked mods gave.
pub(crate) static TIMINGS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// A length of time as `--timings` shows it.
fn took(d: std::time::Duration) -> String {
    if d.as_secs() >= 1 {
        format!("{:.1} s", d.as_secs_f64())
    } else {
        format!("{} ms", d.as_millis())
    }
}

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
        let started = std::time::Instant::now();
        let project = load(path)?;
        let read = started.elapsed();
        let files: Vec<(String, String)> = project
            .files
            .iter()
            .map(|f| (f.display.clone(), f.text.clone()))
            .collect();
        let mut db = moddil_interp::database();
        // Each setting that chooses its types or items differently is a program of its own,
        // and each is checked: a diagnostic only some settings have says which.
        let checks = moddil_sema::Checks::of(&db, &project);
        let program = checks.program();
        let (all, cached) = diagnostics(&mut db, &checks);
        if TIMINGS.get() == Some(&true) {
            for line in timings(read, started.elapsed(), &cached) {
                eprintln!("{line}");
            }
        }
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
