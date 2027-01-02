//! A program read from disk and checked: what every command but `fmt` and `lsp` starts from.

use std::path::Path;

use moddil_project::Project;
use moddil_sema::{Database, Diagnostic, FnId, ItemTree, ModId, Program, Severity, TestId};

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

/// What `--timings` shows of a check that read the program in `read` and was done after
/// `done`, `cached` being what `moddil_check::cache::diagnostics` gave of the cache.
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

/// What `--timings` says of code compiled and kept a mod at a time (`parts`): the mods whose
/// code was generated, and those whose code was read from the cache, each with how many
/// functions it has. `None` for code that is not in parts.
pub(crate) fn code_parts(parts: &[moddil_backend::CodePart]) -> Option<String> {
    if parts.is_empty() {
        return None;
    }
    let of = |kept: bool| {
        let parts: Vec<_> = parts.iter().filter(|p| p.kept == kept).collect();
        let functions: usize = parts.iter().map(|p| p.functions).sum();
        let functions = match functions {
            1 => "1 function".to_string(),
            n => format!("{n} functions"),
        };
        let names: Vec<&str> = parts.iter().map(|p| p.name.as_str()).collect();
        match names.len() {
            0 => "of no mod".to_string(),
            1 => format!("of 1 mod ({}: {functions})", names[0]),
            n => format!("of {n} mods ({}: {functions})", names.join(", ")),
        }
    };
    Some(format!(
        "the code {} generated, {} from the cache",
        of(false),
        of(true)
    ))
}

/// `--timings`: whether the command shows how long reading and checking took, and what the
/// cache of checked mods gave.
pub(crate) static TIMINGS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// A length of time as `--timings` shows it.
pub(crate) fn took(d: std::time::Duration) -> String {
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
        Checked::read(path, |_| false, None)
    }

    /// As [`Checked::new`], for a command that runs, builds or tests the program: a cache
    /// process that runs checks it, if this would have to
    /// ([`crate::cache_process::checked`]), and this reads what that kept. `wasm` is
    /// whether the command is for WebAssembly, and not for this machine.
    ///
    /// # Errors
    ///
    /// As [`Checked::new`]'s, the diagnostics reported as the cache process gave them.
    pub(crate) fn asking(path: &Path, wasm: bool) -> Result<Checked, String> {
        Checked::read(path, |_| false, Some(wasm))
    }

    /// As [`Checked::new`], the diagnostics `excused` says left out: those the command is run
    /// to mend.
    pub(crate) fn but_for(
        path: &Path,
        excused: impl Fn(&Diagnostic) -> bool,
    ) -> Result<Checked, String> {
        Checked::read(path, excused, None)
    }

    /// The program at `path`, checked by a cache process first if one runs and `asking` is
    /// given: whether the command is for WebAssembly, and not for this machine.
    fn read(
        path: &Path,
        excused: impl Fn(&Diagnostic) -> bool,
        asking: Option<bool>,
    ) -> Result<Checked, String> {
        let started = std::time::Instant::now();
        let project = load(path)?;
        let read = started.elapsed();
        let files: Vec<(String, String)> = project
            .files
            .iter()
            .map(|f| (f.display.clone(), f.text.clone()))
            .collect();
        let mut db = moddil_check::database();
        // Each setting that chooses its types or items differently is a program of its own,
        // and each is checked: a diagnostic only some settings have says which.
        let checks = moddil_sema::Checks::of(&db, &project);
        let program = checks.program();
        // What the cache process found is in the cache of checked mods from here on, which
        // is where the check below reads it: the program whole, and nothing is checked.
        if let Some(wasm) = asking {
            let anew = || moddil_check::cache::checks_anew(&db, &checks);
            crate::cache_process::checked(path, wasm, anew)?;
        }
        let (all, cached) = moddil_check::cache::diagnostics(&mut db, &checks);
        if TIMINGS.get() == Some(&true) {
            for line in timings(read, started.elapsed(), &cached) {
                eprintln!("{line}");
            }
        }
        let shown: Vec<&Diagnostic> = all.iter().filter(|d| !excused(d)).collect();
        for d in &shown {
            let (name, text) = &files[d.file.index()];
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
    pub(crate) fn main_fn(&self) -> Result<FnId, String> {
        self.items()
            .main_fn()
            .ok_or_else(|| format!("{} has no `fn main()`", self.name))
    }

    /// The tests of the mod being built, not of its dependencies.
    pub(crate) fn tests(&self) -> Vec<TestId> {
        let items = self.items();
        items
            .tests
            .ids()
            .filter(|&i| items.mod_of(items.tests[i].module) == ModId::ROOT)
            // One that is not written, of a function that needs more than a test has, is none.
            .filter(|&i| moddil_sema::runs(&self.db, self.program, &items.tests[i]))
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
        let program = self.program_for(wasm);
        // The one found last, as `moddil_mir::reaches_c` names it.
        match self.reached_c(program, wasm).last() {
            Some(&f) => Err(format!(
                "{} calls C (`{}`), which runs only in native code and on the MIR interpreter, \
                 not as WebAssembly yet",
                self.name,
                moddil_sema::item_tree(&self.db, program).fns[f].name
            )),
            None => Ok(()),
        }
    }

    /// The C functions `program` (this one, as it is for `target`) may call from its entry
    /// points when compiled for `target` ([`reached_c`]).
    pub(crate) fn reached_c(
        &self,
        program: Program,
        target: moddil_syntax::target::Target,
    ) -> Vec<FnId> {
        reached_c(&self.db, program, target)
    }
}

/// The C functions `program` may call from its entry points when compiled for `target`, in
/// the order found (`moddil_mir::reached_c`): what decides which mods' C code a run loads and
/// a build links, and whether it runs as WebAssembly. Finding them walks every instance the
/// program reaches, a second for a small program on the standard mods, so they are kept with
/// what this compiler made of the program (`moddil_check::cache::made`): a program that
/// did not change reaches what it did, and a cache process that checked it found them for
/// the command.
pub(crate) fn reached_c(
    db: &Database,
    program: Program,
    target: moddil_syntax::target::Target,
) -> Vec<FnId> {
    let how = format!("the C reached for {target:?}");
    if let Some(parts) = moddil_check::cache::made(db, program, &how)
        && let [kept] = &parts[..]
        && let (fns, []) = kept.as_chunks::<4>()
    {
        return fns
            .iter()
            .map(|b| FnId::new(u32::from_le_bytes(*b) as usize))
            .collect();
    }
    let reached = moddil_mir::reached_c(db, program, target);
    let kept = reached.iter().flat_map(|f| f.raw().to_le_bytes()).collect();
    moddil_check::cache::keep_made(db, program, &how, &[kept]);
    reached
}
