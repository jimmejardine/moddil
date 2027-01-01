//! The conformance runner: runs `conformance/` tests on every implementation and reports any
//! disagreement with their expectations.
//!
//! A test is a `.moddil` file, or a directory with a `moddil.toml`: a mod, with its files and the
//! mods it depends on by path. Its files state its expectations in comments:
//!
//! | Comment | Expects |
//! |---|---|
//! | `// covers: expr.arith.overflow.1, …` | The reference paragraphs the test covers |
//! | `// => 3` | The expression statement or final expression it follows evaluates to `3` (in a `test` item) |
//! | `//~ E0201` | A diagnostic with this code starting on this line (several codes may follow); warnings have `W` codes, and what the reference says is not supported yet `I0001` |
//! | `//~ trap` | A trap on this line |
//! | `//~ error` | An error leaves a test on this line, failing it |
//! | `//~ trace "note"` | A step of that error's trace is on this line, with this note (or none: `//~ trace`) |
//! | `//~ error suppressed E` | The error leaving here has an error of type `E` suppressed with it |
//! | `// disputed` | The test does not count until the reference is clarified |
//! | `// native` | It calls C: only native code and the MIR interpreter run it |
//!
//! In a manifest, `#~ E0705` expects a diagnostic on its line. A test with expected diagnostics
//! is only checked; otherwise every `test` item of every mod in it runs, every `// =>` line must
//! run and produce exactly its value, and traps happen exactly on `//~ trap` lines. See this
//! crate's `README.md`.
//!
//! A backend runs every test that expects no diagnostics, but for those
//! `conformance/<edition>/skips.toml` lists for it, each with what the backend says it does not
//! compile yet ([`Skips`]): a test it refuses that the list does not name fails, and so does a
//! listed one it runs.

mod skips;

pub use skips::Skips;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use moddil_project::Project;
use moddil_sema::{Database, Program, Severity};
use moddil_syntax::target::Target;
use moddil_syntax::{Runner, SyntaxKind, line_col};

/// The edition the suite currently tests.
pub const EDITION: &str = "2027";

/// A line of a test: its file (as the project shows it) and its number (1-based).
pub type Line = (String, u32);

/// What a test expects, by line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Expectations {
    /// Reference paragraph IDs the test covers.
    pub covers: Vec<String>,
    /// `// =>` values.
    pub values: BTreeMap<Line, String>,
    /// The other values a `// =>` line may have under the parallel runtime, whose tasks run in
    /// whatever order: `// => v (in parallel, also w; x)`, or, for `(in parallel, in any
    /// order)`, none but its parts in another order.
    pub parallel: BTreeMap<Line, Vec<String>>,
    /// The `// =>` lines whose value's parts may come in any order under the parallel runtime.
    pub any_order: BTreeSet<Line>,
    /// The values of `// =>` lines on wasm32, where they are others: `// => v (on wasm32, w)`.
    pub wasm32: BTreeMap<Line, String>,
    /// `//~ E…` codes.
    pub diagnostics: BTreeSet<(Line, String)>,
    /// `//~ trap` lines.
    pub traps: BTreeSet<Line>,
    /// `//~ error` lines: where an error leaves a test, failing it.
    pub errors: BTreeSet<Line>,
    /// `//~ trace` lines: the steps of the traces of the errors that leave tests
    /// (`err.trace.1`), each with the note after its `?`. Checked only in a test that has one.
    pub traces: BTreeSet<(Line, Option<String>)>,
    /// `//~ suppressed E` marks: the types of the errors suppressed with the error that leaves a
    /// test on the line (`err.suppressed.1`).
    pub suppressed: BTreeSet<(Line, String)>,
    /// Marked `// disputed`.
    pub disputed: bool,
    /// Marked `// native`: it calls C (`ffi.extern.1`), which runs only in native code and on
    /// the MIR interpreter, so WASM skips it.
    pub native: bool,
}

/// What an implementation did with a test, by line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// The diagnostics: line and code.
    pub diagnostics: BTreeSet<(Line, String)>,
    /// Observed values: the line the expression ends on, and the value as Moddil source.
    pub observed: Vec<(Line, String)>,
    /// The lines traps happened on (where the failing check starts), one per trapping test.
    pub traps: BTreeSet<Line>,
    /// The lines errors left tests on, one per test that failed with one.
    pub errors: BTreeSet<Line>,
    /// The steps of those errors' traces: their lines and notes.
    pub traces: BTreeSet<(Line, Option<String>)>,
    /// The types of the errors suppressed with them, by the line each left its test on.
    pub suppressed: BTreeSet<(Line, String)>,
}

/// A test read from disk: the program, or the problems reading it.
pub type Loaded = Result<Project, Vec<moddil_project::Problem>>;

/// A program checked once, by the compiler's front end, for every implementation built on it to
/// run: each gets a clone, a handle to the same database, which shares what was worked out. Checking is most
/// of the cost of a conformance test (the prelude's), so it is done once a file, not once an
/// implementation.
///
/// What the check found is kept here too. The database keeps the front end's part of it, but
/// not the last part (`moddil_interp::diagnostics`: the consts evaluated, the literals held
/// to their refinements), which is worked out again each time it is asked for: six seconds
/// for a test that depends on every standard mod, which each implementation spent again.
pub struct Checked {
    db: Database,
    /// The program, as it is for this machine.
    program: Program,
    /// The program as it is as WASM: `program`, unless `if const` chooses its types or items
    /// otherwise there (`comptime.config.check.1`).
    wasm: Program,
    /// The program in each setting that chooses them differently.
    checks: moddil_sema::Checks,
    /// The diagnostics of each of those programs.
    found: Arc<Vec<(Program, Vec<moddil_sema::Diagnostic>)>>,
}

impl Checked {
    /// `project` checked, its diagnostics worked out. Its mods in the directory `standard`
    /// (the repository's `mods/`) are checked, and their MIR validated, once for all the
    /// tests that depend on them, and then trusted
    /// ([`moddil_interp::checked::diagnostics_trusting`]); its own are checked here.
    pub fn new(project: &Project, standard: &Path) -> Checked {
        let mut db = moddil_interp::database();
        let checks = moddil_sema::Checks::of(&db, project);
        let program = checks.program();
        let wasm = checks.program_for(project, Target::WASM);
        // Not as the paths are written, which go through the test's own directory.
        let standard = standard.canonicalize().ok();
        let theirs: Vec<u32> = (1..project.mods.len())
            .filter(|m| {
                let manifest = project.mods[*m].manifest.as_ref();
                let manifest = manifest.and_then(|p| p.canonicalize().ok());
                manifest
                    .zip(standard.as_ref())
                    .is_some_and(|(p, dir)| p.starts_with(dir))
            })
            .map(|m| m as u32)
            .collect();
        let sound = |db: &Database, p: Program, under: Program| {
            let targets = [(program, Target::host()), (wasm, Target::WASM)];
            let of_it = targets.iter().filter(|(q, _)| *q == p);
            let mut of_it: Vec<Target> = of_it.map(|(_, target)| *target).collect();
            // Another setting's entries are read for these too, where the target is the same.
            if of_it.is_empty() {
                of_it.push(*under.target(db));
            }
            (of_it.iter()).all(|target| invalid(db, under, *target).is_empty())
        };
        let found = moddil_interp::checked::diagnostics_trusting(&mut db, &checks, &theirs, sound);
        Checked {
            found: Arc::new(found),
            db,
            program,
            wasm,
            checks,
        }
    }

    /// The diagnostics of `program`, one of the settings' programs.
    fn found(&self, program: Program) -> Vec<moddil_sema::Diagnostic> {
        match self.found.iter().find(|(p, _)| *p == program) {
            Some((_, found)) => found.clone(),
            None => moddil_interp::diagnostics(&self.db, program),
        }
    }

    /// The diagnostics of every setting, each once.
    fn diagnostics(&self) -> Vec<moddil_sema::Diagnostic> {
        self.checks.diagnostics(|p| self.found(p))
    }

    /// Whether `program`, one of the settings' programs, has errors.
    fn has_errors(&self, program: Program) -> bool {
        match self.found.iter().find(|(p, _)| *p == program) {
            Some((_, found)) => found.iter().any(|d| d.severity == Severity::Error),
            None => moddil_interp::has_errors(&self.db, program),
        }
    }
}

impl Checked {
    /// The report of each body of the program's own functions, tests and closures that is not
    /// valid MIR ([`moddil_mir::validate`]), as built and as compiled for this machine and for
    /// WASM: none, unless the compiler is wrong. (A program with errors has no MIR.) Those of
    /// the mods it trusts were validated when they were checked.
    fn invalid_mir(&self) -> Vec<String> {
        let mut found = Vec::new();
        for (program, target) in [(self.program, Target::host()), (self.wasm, Target::WASM)] {
            for report in invalid(&self.db, program, target) {
                if !found.contains(&report) {
                    found.push(report);
                }
            }
        }
        found
    }
}

/// The report of each body of `program`'s own that is not valid MIR for `target`.
fn invalid(db: &Database, program: Program, target: Target) -> Vec<String> {
    let owners = moddil_sema::reported_owners(db, program);
    moddil_mir::validate_all(db, &owners, target)
}

impl Clone for Checked {
    fn clone(&self) -> Checked {
        Checked {
            db: self.db.clone(),
            program: self.program,
            wasm: self.wasm,
            checks: self.checks.clone(),
            found: self.found.clone(),
        }
    }
}

/// What an implementation did when asked to run a test.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Attempt {
    /// It ran it.
    Ran(Outcome),
    /// It does not compile the program yet: what it said of it. The test is skipped for it,
    /// which `skips.toml` must say ([`Skips`]).
    Refused(String),
    /// It has nothing to run the program in on this machine (WASM, without a Node that runs
    /// it): why. Not the program's doing, so no list says it; the report counts them.
    NoHost(String),
    /// The program did not load or has errors, so there is nothing to run: the implementation
    /// that checks programs reports them.
    Unchecked,
}

impl Attempt {
    /// The outcome, if it ran; otherwise an empty one.
    fn outcome(self) -> Outcome {
        match self {
            Attempt::Ran(outcome) => outcome,
            _ => Outcome::default(),
        }
    }
}

/// An implementation of Moddil the suite can run.
pub trait Implementation: Sync {
    /// Its name, for reports, and for its section of `skips.toml`.
    fn name(&self) -> &str;
    /// Checks the program (or reads `checked`, the front end's check of it, where it is built
    /// on the front end) and, if it has no errors, runs all its tests.
    fn run(&self, program: &Loaded, checked: Option<Checked>) -> Outcome;
    /// As [`Implementation::run`], or why it did not run this program (a backend, for code it
    /// does not compile yet).
    fn attempt(&self, program: &Loaded, checked: Option<Checked>) -> Attempt {
        Attempt::Ran(self.run(program, checked))
    }
    /// Whether it checks programs. One that does not (a backend, given the front end's check)
    /// only runs tests that expect no diagnostics.
    fn checks(&self) -> bool {
        true
    }
    /// Whether it runs tasks in parallel, so that a `// =>` line may also have the values it
    /// lists `in parallel`.
    fn parallel(&self) -> bool {
        false
    }
    /// Whether it runs wasm32 code, whose `usize` and `isize` are 32 bits wide, so that a `// =>`
    /// line has the value it gives `on wasm32`.
    fn wasm32(&self) -> bool {
        false
    }
}

/// The line `offset` of a project file is on.
fn line_of(project: &Project, file: u32, offset: u32) -> Line {
    let f = &project.files[file as usize];
    (f.display.clone(), line_col(&f.text, offset).0)
}

/// The compiler's front end with the MIR interpreter.
pub struct MirInterpreter;

impl Implementation for MirInterpreter {
    fn name(&self) -> &str {
        "MIR interpreter"
    }

    fn run(&self, loaded: &Loaded, checked: Option<Checked>) -> Outcome {
        let project = match loaded {
            Ok(p) => p,
            Err(problems) => {
                let mut outcome = Outcome::default();
                for p in problems {
                    let line = line_col(&p.text, p.range.start as u32).0;
                    outcome
                        .diagnostics
                        .insert(((p.display.clone(), line), p.code.to_string()));
                }
                return outcome;
            }
        };
        let checked = checked.expect("a loaded project is checked");
        let every = checked.diagnostics();
        let Checked { db, program, .. } = checked;
        let mut outcome = Outcome {
            diagnostics: every
                .iter()
                .map(|d| {
                    (
                        line_of(project, d.file, d.range.start),
                        d.code.as_str().to_string(),
                    )
                })
                .collect(),
            ..Outcome::default()
        };
        if every.iter().any(|d| d.severity == Severity::Error) {
            return outcome;
        }
        let items = moddil_sema::item_tree(&db, program);
        for i in 0..items.tests.len() as u32 {
            let mut observed = Vec::new();
            let options = moddil_interp::TestOptions::default();
            let result =
                moddil_interp::run_test(&db, program, i, options, &mut |file, range, value| {
                    observed.push((line_of(project, file, range.end), value.render(items)));
                });
            outcome.observed.extend(observed);
            match result {
                // No time limit is set here.
                Ok(()) | Err(moddil_interp::Stop::TimedOut) => {}
                Err(moddil_interp::Stop::Trap(trap)) => {
                    outcome
                        .traps
                        .insert(line_of(project, trap.file, trap.range.start));
                }
                Err(moddil_interp::Stop::Failed {
                    file, range, trace, ..
                }) => {
                    let at = line_of(project, file, range.start);
                    outcome.errors.insert(at.clone());
                    for s in trace.steps {
                        let line = line_of(project, s.file, s.range.start);
                        outcome.traces.insert((line, s.note));
                    }
                    for n in trace.suppressed {
                        outcome.suppressed.insert((at.clone(), type_of_shown(&n)));
                    }
                }
            }
        }
        outcome
    }
}

/// The native backend (M1): the front end, then a file's tests compiled by Cranelift into one
/// module and run in process. A file whose tests reach code it does not compile yet is refused
/// ([`Attempt::Refused`]).
pub struct Native;

/// Native code under the parallel runtime (`task.runtime.1`): its tasks run at once.
pub struct NativeParallel;

/// Native code built for one thread (`--threads one`, `main.threads.1`): atomics as plain reads
/// and writes, no safe points, the running task's number by a call. Under the deterministic
/// runtime, it gives what the build for many threads gives.
pub struct NativeOneThread;

impl Implementation for Native {
    fn name(&self) -> &str {
        "native"
    }

    fn run(&self, loaded: &Loaded, checked: Option<Checked>) -> Outcome {
        self.attempt(loaded, checked).outcome()
    }

    fn attempt(&self, loaded: &Loaded, checked: Option<Checked>) -> Attempt {
        run_native(loaded, checked, moddil_native::Options::default())
    }

    fn checks(&self) -> bool {
        false
    }
}

impl Implementation for NativeParallel {
    fn name(&self) -> &str {
        "native, parallel"
    }

    fn run(&self, loaded: &Loaded, checked: Option<Checked>) -> Outcome {
        self.attempt(loaded, checked).outcome()
    }

    fn attempt(&self, loaded: &Loaded, checked: Option<Checked>) -> Attempt {
        let options = moddil_native::Options {
            parallel: true,
            ..moddil_native::Options::default()
        };
        run_native(loaded, checked, options)
    }

    fn checks(&self) -> bool {
        false
    }

    fn parallel(&self) -> bool {
        true
    }
}

impl Implementation for NativeOneThread {
    fn name(&self) -> &str {
        "native, one thread"
    }

    fn run(&self, loaded: &Loaded, checked: Option<Checked>) -> Outcome {
        self.attempt(loaded, checked).outcome()
    }

    fn attempt(&self, loaded: &Loaded, checked: Option<Checked>) -> Attempt {
        let options = moddil_native::Options {
            threads: moddil_native::Threads::One,
            ..moddil_native::Options::default()
        };
        run_native(loaded, checked, options)
    }

    fn checks(&self) -> bool {
        false
    }
}

/// The LLVM release backend (`specs/compiler.md`: Backends): the front end, then a file's
/// tests compiled by LLVM into one module, optimised as a release build is, loaded and run
/// in process. A file whose tests reach code it does not compile yet is refused
/// ([`Attempt::Refused`]); where no LLVM is installed it has no host ([`Attempt::NoHost`]).
pub struct Llvm;

impl Implementation for Llvm {
    fn name(&self) -> &str {
        "llvm"
    }

    fn run(&self, loaded: &Loaded, checked: Option<Checked>) -> Outcome {
        self.attempt(loaded, checked).outcome()
    }

    fn attempt(&self, loaded: &Loaded, checked: Option<Checked>) -> Attempt {
        if let Err(why) = moddil_llvm::available() {
            return Attempt::NoHost(why);
        }
        run_compiled(loaded, checked, moddil_native::Options::default(), true)
    }

    fn checks(&self) -> bool {
        false
    }
}

/// A file's tests natively, with `options`, or native code's refusal of it.
fn run_native(
    loaded: &Loaded,
    checked: Option<Checked>,
    options: moddil_native::Options,
) -> Attempt {
    run_compiled(loaded, checked, options, false)
}

/// A file's tests compiled to this machine's code, by LLVM if `llvm` and else by Cranelift.
enum Compiled<'db> {
    Cranelift(Box<moddil_native::Tests<'db>>),
    Llvm(moddil_llvm::Tests<'db>),
}

/// A file's tests as this machine's code, with `options`, compiled by LLVM if `llvm` and
/// else by Cranelift; or the code generator's refusal of it.
fn run_compiled(
    loaded: &Loaded,
    checked: Option<Checked>,
    options: moddil_native::Options,
    llvm: bool,
) -> Attempt {
    let (Ok(project), Some(checked)) = (loaded, checked) else {
        return Attempt::Unchecked;
    };
    if checked.has_errors(checked.program) {
        return Attempt::Unchecked;
    }
    let Checked { db, program, .. } = checked;
    let items = moddil_sema::item_tree(&db, program);
    let indices: Vec<u32> = (0..items.tests.len() as u32).collect();
    // The mods' C code the tests reach, loaded for the compiled code to call, as `moddil test`
    // loads it (`ffi.native.1`): `net`'s TLS, through `http`.
    let built = match moddil_native::c_code::built(&db, program, project) {
        Ok(built) => built,
        Err(why) => panic!("building the C code: {why}"),
    };
    for b in built {
        if let Err(why) = moddil_ffi::load(&b.shared_lib) {
            panic!("loading the C code: {why}");
        }
    }
    let compiled = if llvm {
        let opt = moddil_llvm::Opt::Speed;
        moddil_llvm::Tests::compile(&db, program, &indices, options.threads, opt)
            .map(Compiled::Llvm)
    } else {
        moddil_native::Tests::compile(&db, program, &indices, options.threads)
            .map(|t| Compiled::Cranelift(Box::new(t)))
    };
    let tests = match compiled {
        Ok(tests) => tests,
        Err(moddil_native::Native::Unsupported(why)) => return Attempt::Refused(why),
        // Compiling gives no other error.
        Err(other) => return Attempt::Refused(format!("{other:?}")),
    };
    let mut outcome = Outcome::default();
    for k in 0..indices.len() {
        let (observed, result) = match &tests {
            Compiled::Cranelift(tests) => tests.run(k, options),
            Compiled::Llvm(tests) => tests.run(k, options),
        };
        outcome.observed.extend(
            observed
                .into_iter()
                .map(|(file, range, value)| (line_of(project, file, range.end), value)),
        );
        match result {
            Ok(()) => {}
            Err(moddil_native::Native::Trap(_, file, range, ..)) => {
                outcome.traps.insert(line_of(project, file, range.start));
            }
            Err(moddil_native::Native::Failed(file, range, _, trace, suppressed)) => {
                let at = line_of(project, file, range.start);
                outcome.errors.insert(at.clone());
                for (f, r, note) in trace {
                    outcome.traces.insert((line_of(project, f, r.start), note));
                }
                for n in suppressed {
                    outcome.suppressed.insert((at.clone(), type_of_shown(&n)));
                }
            }
            // A leak is a disagreement: no interpreter observes one.
            Err(moddil_native::Native::Leak(n)) => {
                outcome.observed.push((
                    line_of(project, 0, 0),
                    format!("native code leaked {n} allocations"),
                ));
            }
            // Not a file it cannot compile: a run that ended as none should.
            Err(moddil_native::Native::Unsupported(why)) => {
                outcome.observed.push((
                    line_of(project, 0, 0),
                    format!("the native run stopped: {why}"),
                ));
            }
        }
    }
    Attempt::Ran(outcome)
}

/// The WASM backend (M1): the front end, then a file's tests compiled into one WebAssembly
/// module and run in Node, in a host kept from one file to the next. A file whose tests reach
/// code it does not compile yet is refused ([`Attempt::Refused`]); where there is no Node, or
/// none that runs the module, it has no host ([`Attempt::NoHost`]).
#[derive(Default)]
pub struct Wasm {
    hosts: moddil_wasm::Hosts,
}

impl Implementation for Wasm {
    fn name(&self) -> &str {
        "wasm"
    }

    fn wasm32(&self) -> bool {
        true
    }

    fn run(&self, loaded: &Loaded, checked: Option<Checked>) -> Outcome {
        self.attempt(loaded, checked).outcome()
    }

    fn attempt(&self, loaded: &Loaded, checked: Option<Checked>) -> Attempt {
        // The program as it is as WASM.
        let (Ok(project), Some(checked)) = (loaded, checked) else {
            return Attempt::Unchecked;
        };
        if checked.has_errors(checked.wasm) {
            return Attempt::Unchecked;
        }
        let Checked {
            db, wasm: program, ..
        } = checked;
        let items = moddil_sema::item_tree(&db, program);
        let tests: Vec<u32> = (0..items.tests.len() as u32).collect();
        let mut outcome = Outcome::default();
        let runs = match self.hosts.run_tests(&db, program, &tests, 0) {
            Ok(r) => r,
            Err(moddil_wasm::Wasm::Unsupported(why)) => return Attempt::Refused(why),
            Err(moddil_wasm::Wasm::NoHost(why)) => return Attempt::NoHost(why),
            // A host that stopped before any test ran is a disagreement, as one that stops in
            // a test is.
            Err(e) => {
                outcome.observed.push((
                    line_of(project, 0, 0),
                    format!("the WASM run stopped: {e:?}"),
                ));
                Vec::new()
            }
        };
        for (observed, result) in runs {
            outcome.observed.extend(
                observed
                    .into_iter()
                    .map(|(file, range, value)| (line_of(project, file, range.end), value)),
            );
            match result {
                Ok(()) => {}
                Err(moddil_wasm::Wasm::Trap(_, file, range, ..)) => {
                    outcome.traps.insert(line_of(project, file, range.start));
                }
                Err(moddil_wasm::Wasm::Failed(file, range, _, trace, suppressed)) => {
                    let at = line_of(project, file, range.start);
                    outcome.errors.insert(at.clone());
                    for (f, r, note) in trace {
                        outcome.traces.insert((line_of(project, f, r.start), note));
                    }
                    for n in suppressed {
                        outcome.suppressed.insert((at.clone(), type_of_shown(&n)));
                    }
                }
                // A crash is a disagreement: no interpreter has one.
                Err(e) => outcome.observed.push((
                    line_of(project, 0, 0),
                    format!("the WASM run stopped: {e:?}"),
                )),
            }
        }
        Attempt::Ran(outcome)
    }

    fn checks(&self) -> bool {
        false
    }
}

/// Reads the expectations in a test file's comments into `e`, under the file's name `file`.
///
/// # Errors
///
/// A message for a malformed expectation comment.
pub fn read_expectations(file: &str, text: &str, e: &mut Expectations) -> Result<(), String> {
    // The `// =>` lines of the examples in its doc comments, each in its own source, whose lines
    // are the file's (`test.doc.1`).
    let parse = moddil_syntax::parse(text);
    for ex in moddil_syntax::doc_examples(&parse.syntax(), text) {
        let mut values = Expectations::default();
        read_comments(file, &ex.source, &mut values)?;
        e.values.extend(values.values);
    }
    read_comments(file, text, e)
}

/// Reads the expectations in the comments of `text` into `e`, as [`read_expectations`].
fn read_comments(file: &str, text: &str, e: &mut Expectations) -> Result<(), String> {
    let mut offset = 0u32;
    let at_line = |line: u32| (file.to_string(), line);
    for tok in moddil_syntax::lex(text).0 {
        let at = offset;
        offset += tok.len;
        let comment = &text[at as usize..offset as usize];
        let line = line_col(text, at).0;
        // A doc comment's line may end with a mark for a problem in it (`[[link]]`): there is
        // no room for a comment of its own after it.
        if matches!(tok.kind, SyntaxKind::DOC_OUTER | SyntaxKind::DOC_INNER)
            && let Some((_, rest)) = comment.split_once("  //~")
        {
            marks(rest, &at_line(line), e)?;
            continue;
        }
        if tok.kind != SyntaxKind::LINE_COMMENT {
            continue;
        }
        if let Some(rest) = comment.strip_prefix("//~") {
            marks(rest, &at_line(line), e)?;
        } else if let Some(x) = moddil_syntax::expected(comment) {
            let x = x.map_err(|why| format!("line {line}: {why}"))?;
            let at = at_line(line);
            if x.any_order {
                e.any_order.insert(at.clone());
            }
            if !x.also.is_empty() {
                let also = x.also.iter().map(|a| a.to_string()).collect();
                e.parallel.insert(at.clone(), also);
            }
            if let Some(w) = x.wasm32 {
                e.wasm32.insert(at.clone(), w.to_string());
            }
            e.values.insert(at, x.value.to_string());
        } else if let Some(rest) = comment.strip_prefix("// covers:") {
            e.covers.extend(
                rest.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from),
            );
        } else if comment.trim_end() == "// disputed" || comment.starts_with("// disputed:") {
            e.disputed = true;
        } else if comment.trim_end() == "// native" {
            e.native = true;
        }
    }
    Ok(())
}

/// The expectations of a single test file.
///
/// # Errors
///
/// A message for a malformed expectation comment.
pub fn expectations(text: &str) -> Result<Expectations, String> {
    let mut e = Expectations::default();
    read_expectations("", text, &mut e)?;
    Ok(e)
}

/// Reads a manifest's `#~ E…` expectations into `e`.
fn manifest_expectations(file: &str, text: &str, e: &mut Expectations) -> Result<(), String> {
    for (i, l) in text.lines().enumerate() {
        if let Some(at) = l.find("#~") {
            marks(&l[at + 2..], &(file.to_string(), i as u32 + 1), e)?;
        }
    }
    Ok(())
}

/// The marks after `//~` (or `#~`) on `line`.
fn marks(rest: &str, line: &Line, e: &mut Expectations) -> Result<(), String> {
    // `trace` takes the rest of the line: the note, quoted, if there is one.
    let (rest, trace) = match rest.find("trace") {
        Some(at) => (&rest[..at], Some(rest[at + "trace".len()..].trim())),
        None => (rest, None),
    };
    if let Some(note) = trace {
        let note = (!note.is_empty()).then(|| note.trim_matches('"').to_string());
        e.traces.insert((line.clone(), note));
    }
    let words: Vec<&str> = rest.split_whitespace().collect();
    if words.is_empty() && trace.is_none() {
        return Err(format!("line {}: `//~` without an expectation", line.1));
    }
    let mut words = words.into_iter();
    while let Some(w) = words.next() {
        if w == "suppressed" {
            let Some(name) = words.next() else {
                return Err(format!("line {}: `suppressed` without a type", line.1));
            };
            e.suppressed.insert((line.clone(), name.to_string()));
        } else if w == "trap" {
            e.traps.insert(line.clone());
        } else if w == "error" {
            e.errors.insert(line.clone());
        } else if is_code(w) {
            e.diagnostics.insert((line.clone(), w.to_string()));
        } else {
            return Err(format!(
                "line {}: `{w}` is not `trap`, `error` or a code like E0201, W0201 or I0001",
                line.1
            ));
        }
    }
    Ok(())
}

/// Whether `w` is a diagnostic's code: an error's (`E`), a warning's (`W`), or that of what is
/// not supported yet where the reference says so (`I`).
fn is_code(w: &str) -> bool {
    w.len() == 5
        && (w.starts_with('E') || w.starts_with('W') || w.starts_with('I'))
        && w[1..].chars().all(|c| c.is_ascii_digit())
}

/// Why an outcome does not meet its expectations; empty if it does.
pub fn compare(expected: &Expectations, outcome: &Outcome) -> Vec<String> {
    compare_in(expected, outcome, Runner::default())
}

/// As [`compare`], for an implementation that is `runner`: under the parallel runtime a value
/// may also be one its line lists `in parallel`, and on wasm32 it is the one it gives for wasm32.
pub fn compare_in(expected: &Expectations, outcome: &Outcome, runner: Runner) -> Vec<String> {
    let mut problems = Vec::new();
    // A file that expects diagnostics is only checked, so what it says of running would never
    // be checked.
    let runs =
        !expected.values.is_empty() || !expected.traps.is_empty() || !expected.errors.is_empty();
    if !expected.diagnostics.is_empty() && runs {
        problems.push(
            "this file expects diagnostics, so it is only checked, never run: its `// =>`, \
             `//~ trap` and `//~ error` lines would never be checked; move them to a file of \
             their own"
                .to_string(),
        );
    }
    for (line, code) in outcome.diagnostics.difference(&expected.diagnostics) {
        let line = show(line);
        problems.push(format!("{line}: unexpected diagnostic {code}"));
    }
    for (line, code) in expected.diagnostics.difference(&outcome.diagnostics) {
        let line = show(line);
        problems.push(format!("{line}: expected diagnostic {code}, none reported"));
    }
    if !outcome.diagnostics.is_empty() || !expected.diagnostics.is_empty() {
        return problems;
    }
    for (line, value) in &expected.values {
        let seen: Vec<&str> = outcome
            .observed
            .iter()
            .filter(|(l, _)| l == line)
            .map(|(_, v)| v.as_str())
            .collect();
        let shown = show(line);
        let x = moddil_syntax::Expected {
            value,
            also: expected
                .parallel
                .get(line)
                .map(|a| a.iter().map(String::as_str).collect())
                .unwrap_or_default(),
            any_order: expected.any_order.contains(line),
            wasm32: expected.wasm32.get(line).map(String::as_str),
        };
        for why in x.wrong(&seen, runner) {
            problems.push(format!("{shown}: {why}"));
        }
    }
    for line in outcome.traps.difference(&expected.traps) {
        problems.push(format!("{}: unexpected trap", show(line)));
    }
    for line in expected.traps.difference(&outcome.traps) {
        problems.push(format!("{}: expected a trap, none happened", show(line)));
    }
    for line in outcome.errors.difference(&expected.errors) {
        problems.push(format!("{}: an error unexpectedly left a test", show(line)));
    }
    for line in expected.errors.difference(&outcome.errors) {
        problems.push(format!(
            "{}: expected an error to leave a test, none did",
            show(line)
        ));
    }
    for (line, n) in outcome.suppressed.difference(&expected.suppressed) {
        problems.push(format!("{}: an unexpected suppressed `{n}`", show(line)));
    }
    for (line, n) in expected.suppressed.difference(&outcome.suppressed) {
        problems.push(format!("{}: expected a suppressed `{n}`, none", show(line)));
    }
    // Traces are checked where a test states them.
    if !expected.traces.is_empty() {
        let note = |n: &Option<String>| n.as_ref().map(|n| format!(" \"{n}\"")).unwrap_or_default();
        for (line, n) in outcome.traces.difference(&expected.traces) {
            problems.push(format!(
                "{}: an unexpected trace step{}",
                show(line),
                note(n)
            ));
        }
        for (line, n) in expected.traces.difference(&outcome.traces) {
            problems.push(format!(
                "{}: expected a trace step{}, none",
                show(line),
                note(n)
            ));
        }
    }
    problems
}

/// The name of the type of a value shown as Moddil source: a suppressed error's
/// (`err.suppressed.1`), which a `//~ suppressed E` mark names.
fn type_of_shown(shown: &str) -> String {
    let end = shown.find([' ', '{', '(']).unwrap_or(shown.len());
    let name = &shown[..end];
    name.rsplit(':').next().unwrap_or(name).to_string()
}

/// A line, for messages: `line 3`, or `src/a.moddil line 3` in a test of several files.
fn show(line: &Line) -> String {
    if line.0.is_empty() {
        format!("line {}", line.1)
    } else {
        format!("{} line {}", line.0, line.1)
    }
}

/// The result of running the suite.
#[derive(Debug, Default)]
pub struct Report {
    /// Test files run.
    pub files: usize,
    /// Disputed files, not counted.
    pub disputed: Vec<String>,
    /// Failures: file, implementation and problem.
    pub failures: Vec<String>,
    /// Paragraph IDs in the reference that no test cites.
    pub uncovered: Vec<String>,
    /// Paragraph IDs tests cite that the reference does not have.
    pub unknown: Vec<String>,
    /// Paragraph IDs in the reference.
    pub paragraphs: usize,
    /// For each implementation: how many files it ran.
    pub ran: BTreeMap<String, usize>,
    /// For each implementation: how many files it refused, each of them named in `skips.toml`
    /// (one that is not is a failure).
    pub skipped: BTreeMap<String, usize>,
    /// For each implementation that had no host for some files here: how many, and why (the
    /// first's reason).
    pub no_host: BTreeMap<String, (usize, String)>,
}

impl Report {
    /// Whether everything passed and every paragraph is covered.
    pub fn is_clean(&self) -> bool {
        self.failures.is_empty() && self.uncovered.is_empty() && self.unknown.is_empty()
    }
}

/// Every file with extension `ext` under `dir`, sorted.
fn files_with_extension(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            files_with_extension(&p, ext, out);
        } else if p.extension().is_some_and(|e| e == ext) {
            out.push(p);
        }
    }
}

/// The paragraph IDs in the reference for `edition`: every paragraph starting with a bold ID such
/// as `**expr.arith.overflow.1**`.
pub fn paragraph_ids(repo: &Path, edition: &str) -> BTreeSet<String> {
    let mut files = Vec::new();
    files_with_extension(&repo.join("reference").join(edition), "md", &mut files);
    let mut ids = BTreeSet::new();
    for f in files {
        let Ok(text) = fs::read_to_string(&f) else {
            continue;
        };
        for line in text.lines() {
            if let Some(id) = paragraph_id(line) {
                ids.insert(id.to_string());
            }
        }
    }
    ids
}

/// The ID a reference paragraph starts with, if the line starts one.
fn paragraph_id(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches("- ").strip_prefix("**")?;
    let id = &rest[..rest.find("**")?];
    let valid = id.contains('.')
        && id.split('.').all(|p| {
            !p.is_empty()
                && p.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        })
        && id
            .rsplit('.')
            .next()
            .is_some_and(|n| n.chars().all(|c| c.is_ascii_digit()));
    valid.then_some(id)
}

/// The tests under `dir`, sorted: each directory with a `moddil.toml` (whose contents are its
/// own), and each other `.moddil` file.
fn tests_in(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() && p.join(moddil_project::MANIFEST).is_file() {
            out.push(p);
        } else if p.is_dir() {
            tests_in(&p, out);
        } else if p.extension().is_some_and(|e| e == "moddil") {
            out.push(p);
        }
    }
}

/// A test's expectations, from all its files and manifests.
fn test_expectations(path: &Path, loaded: &Loaded) -> Result<Expectations, String> {
    let mut e = Expectations::default();
    if path.is_file() {
        let text = fs::read_to_string(path)
            .map_err(|x| x.to_string())?
            .replace("\r\n", "\n");
        let display = match loaded {
            Ok(p) => p.files[0].display.clone(),
            Err(_) => String::new(),
        };
        read_expectations(&display, &text, &mut e)?;
        return Ok(e);
    }
    let mut files = Vec::new();
    files_with_extension(path, "moddil", &mut files);
    for f in files {
        let text = fs::read_to_string(&f)
            .map_err(|x| x.to_string())?
            .replace("\r\n", "\n");
        read_expectations(&shown_path(path, &f), &text, &mut e)
            .map_err(|m| format!("{}: {m}", shown_path(path, &f)))?;
    }
    let mut manifests = Vec::new();
    files_with_extension(path, "toml", &mut manifests);
    for f in manifests {
        let text = fs::read_to_string(&f)
            .map_err(|x| x.to_string())?
            .replace("\r\n", "\n");
        manifest_expectations(&shown_path(path, &f), &text, &mut e)?;
    }
    Ok(e)
}

/// `f` as a project rooted at `dir` shows it: relative, with `/`.
fn shown_path(dir: &Path, f: &Path) -> String {
    f.strip_prefix(dir)
        .unwrap_or(f)
        .to_string_lossy()
        .replace('\\', "/")
}

/// Runs every test of `edition` under `repo/conformance/` on each implementation, and checks the
/// paragraph IDs the tests cite against `repo/reference/`.
pub fn run_suite(repo: &Path, edition: &str, implementations: &[&dyn Implementation]) -> Report {
    run_tests(repo, edition, None, (0, 1), implementations)
}

/// Runs only the tests of one area, `repo/conformance/<edition>/<area>/`, so that areas can run
/// in parallel. Its coverage lists describe only that area's tests; [`coverage`] checks the
/// whole suite's.
pub fn run_area(
    repo: &Path,
    edition: &str,
    area: &str,
    implementations: &[&dyn Implementation],
) -> Report {
    run_tests(repo, edition, Some(area), (0, 1), implementations)
}

/// Runs one part of an area's tests, so that a long area's parts can run in parallel: of its
/// tests in order, each `parts`-th from the `part`-th (from 0). The parts `0..parts` together
/// are the area, each test in one of them.
pub fn run_area_part(
    repo: &Path,
    edition: &str,
    area: &str,
    (part, parts): (usize, usize),
    implementations: &[&dyn Implementation],
) -> Report {
    assert!(part < parts, "part {part} of {parts}");
    run_tests(repo, edition, Some(area), (part, parts), implementations)
}

/// Reads every test's expectations without running anything, and checks the paragraph IDs they
/// cite against `repo/reference/`: the suite's coverage, cheaply.
pub fn coverage(repo: &Path, edition: &str) -> Report {
    run_tests(repo, edition, None, (0, 1), &[])
}

/// The suite's areas: the directories directly under `repo/conformance/<edition>/`, sorted. A
/// directory with a manifest is a test, not an area, and is not listed.
pub fn areas(repo: &Path, edition: &str) -> Vec<String> {
    let Ok(entries) = fs::read_dir(repo.join("conformance").join(edition)) else {
        return Vec::new();
    };
    let mut areas: Vec<String> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir() && !p.join(moddil_project::MANIFEST).is_file())
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    areas.sort();
    areas
}

/// What running one test found, to merge into the [`Report`].
#[derive(Default)]
struct TestResult {
    failures: Vec<String>,
    covers: Vec<String>,
    /// The test's path, if it is disputed (and so not run).
    disputed: Option<String>,
    /// Whether it counts as a file run.
    counted: bool,
    /// The implementations that ran it.
    ran: Vec<String>,
    /// Those that refused it, as `skips.toml` says they do.
    skipped: Vec<String>,
    /// Those that had no host for it, and why.
    no_host: Vec<(String, String)>,
}

/// Reads test `t`'s expectations and runs it on each implementation, each on a thread of its
/// own. A backend's refusal is held to `skips`, where the test is named by `listed` (its path
/// from the edition's directory).
fn run_test(
    repo: &Path,
    t: &Path,
    listed: &str,
    skips: &Skips,
    implementations: &[&dyn Implementation],
) -> TestResult {
    let mut r = TestResult::default();
    let rel = t
        .strip_prefix(repo)
        .unwrap_or(t)
        .to_string_lossy()
        .replace('\\', "/");
    let loaded = if t.is_file() {
        // A single file is named by its path from the repository, as the suite shows it.
        moddil_project::load(t).map(|mut p| {
            p.files[0].display = rel.clone();
            p
        })
    } else {
        moddil_project::load(t)
    };
    let expected = match test_expectations(t, &loaded) {
        Ok(e) => e,
        Err(e) => {
            r.failures.push(format!("{rel}: {e}"));
            return r;
        }
    };
    if expected.covers.is_empty() {
        r.failures.push(format!("{rel}: no `// covers:` line"));
    }
    r.covers.clone_from(&expected.covers);
    if expected.disputed {
        for imp in implementations {
            if skips.reason(imp.name(), listed).is_some() {
                r.failures.push(format!(
                    "{rel} ({}): skips.toml lists it, but it is disputed and runs nowhere: \
                     remove its line",
                    imp.name()
                ));
            }
        }
        r.disputed = Some(rel);
        return r;
    }
    r.counted = true;
    let runs: Vec<bool> = implementations
        .iter()
        .map(|imp| {
            !((!imp.checks() && !expected.diagnostics.is_empty())
                || (expected.native && imp.name() == "wasm"))
        })
        .collect();
    // Checked once, for every implementation that runs it.
    let compiled = runs.iter().any(|run| *run);
    let checked = match &loaded {
        Ok(project) if compiled => Some(Checked::new(project, &repo.join("mods"))),
        _ => None,
    };
    // Whatever it expects of running, its MIR is valid.
    if let Some(checked) = &checked {
        for report in checked.invalid_mir() {
            r.failures.push(format!("{rel}: {report}"));
        }
    }
    let attempts: Vec<Option<Attempt>> = std::thread::scope(|s| {
        let running: Vec<_> = implementations
            .iter()
            .zip(&runs)
            .map(|(imp, run)| {
                let mine = checked.clone();
                run.then(|| s.spawn(|| imp.attempt(&loaded, mine)))
            })
            .collect();
        running
            .into_iter()
            .map(|h| h.map(|h| h.join().expect("an implementation's thread")))
            .collect()
    });
    for (imp, attempt) in implementations.iter().zip(attempts) {
        let name = imp.name();
        let reason = skips.reason(name, listed);
        let outcome = match attempt {
            Some(Attempt::Ran(outcome)) => {
                if reason.is_some() {
                    r.failures.push(format!(
                        "{rel} ({name}): it runs now, but skips.toml lists it as skipped: \
                         remove its line"
                    ));
                }
                outcome
            }
            Some(Attempt::Refused(why)) => {
                match reason {
                    Some(given) if given == why => r.skipped.push(name.to_string()),
                    Some(_) => r.failures.push(format!(
                        "{rel} ({name}): skipped for another reason than skips.toml gives. Its \
                         line is now: {}",
                        Skips::line(listed, &why)
                    )),
                    None => r.failures.push(format!(
                        "{rel} ({name}): not run, and skips.toml does not list it. Make it run, \
                         or add to the runner's section: {}",
                        Skips::line(listed, &why)
                    )),
                }
                continue;
            }
            Some(Attempt::NoHost(why)) => {
                r.no_host.push((name.to_string(), why));
                continue;
            }
            Some(Attempt::Unchecked) => continue,
            // Not asked to run it: it expects diagnostics, or calls C.
            None => {
                if reason.is_some() {
                    r.failures.push(format!(
                        "{rel} ({name}): skips.toml lists it, but {name} is never asked to \
                         run it: remove its line"
                    ));
                }
                continue;
            }
        };
        r.ran.push(name.to_string());
        let runner = Runner {
            parallel: imp.parallel(),
            wasm32: imp.wasm32(),
        };
        for p in compare_in(&expected, &outcome, runner) {
            r.failures.push(format!("{rel} ({}): {p}", imp.name()));
        }
    }
    r
}

fn run_tests(
    repo: &Path,
    edition: &str,
    area: Option<&str>,
    (part, parts): (usize, usize),
    implementations: &[&dyn Implementation],
) -> Report {
    let mut root = repo.join("conformance").join(edition);
    if let Some(area) = area {
        root.push(area);
    }
    let mut tests = Vec::new();
    tests_in(&root, &mut tests);
    let mut at = 0..tests.len();
    tests.retain(|_| at.next().is_some_and(|i| i % parts == part));
    let ids = paragraph_ids(repo, edition);
    let mut report = Report {
        paragraphs: ids.len(),
        ..Report::default()
    };
    let edition_root = repo.join("conformance").join(edition);
    let skips = if implementations.is_empty() {
        Skips::default()
    } else {
        Skips::read(repo, edition).unwrap_or_else(|why| {
            report.failures.push(why);
            Skips::default()
        })
    };
    // The tests run a few at a time, each on every implementation at once, on a thread each:
    // about a core a run. They share nothing, but every run checks a program from scratch,
    // allocating as it goes, and all of an area's at once (26 files, 130 threads) spent most of
    // their time waiting on each other: `comptime` took 23 seconds so, and 13 like this. The
    // results are merged in the tests' order, so the report is the same as run one by one.
    let cores = std::thread::available_parallelism().map_or(4, usize::from);
    let workers = (cores / implementations.len().max(1)).clamp(2, tests.len().max(2));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let done: Vec<std::sync::Mutex<Option<TestResult>>> =
        tests.iter().map(|_| std::sync::Mutex::new(None)).collect();
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(t) = tests.get(i) else {
                        return;
                    };
                    let listed = shown_path(&edition_root, t);
                    let r = run_test(repo, t, &listed, &skips, implementations);
                    *done[i].lock().expect("a test's slot") = Some(r);
                }
            });
        }
    });
    let results: Vec<TestResult> = done
        .into_iter()
        .map(|m| {
            m.into_inner()
                .expect("a test's slot")
                .expect("every test ran")
        })
        .collect();
    let mut cited = BTreeSet::new();
    for r in results {
        report.failures.extend(r.failures);
        cited.extend(r.covers);
        match r.disputed {
            Some(rel) => report.disputed.push(rel),
            None if r.counted => report.files += 1,
            None => {}
        }
        for name in r.ran {
            *report.ran.entry(name).or_default() += 1;
        }
        for name in r.skipped {
            *report.skipped.entry(name).or_default() += 1;
        }
        for (name, why) in r.no_host {
            report.no_host.entry(name).or_insert((0, why)).0 += 1;
        }
    }
    report.uncovered = ids.difference(&cited).cloned().collect();
    report.unknown = cited.difference(&ids).cloned().collect();
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_expectations() {
        let text = "// covers: a.b.1, c.2\n// disputed\ntest \"t\" {\n    1 + 2 // => 3\n}\nfn f() { x } //~ E0101 E0201\n//~ trap\n";
        let e = expectations(text).expect("valid");
        assert_eq!(e.covers, vec!["a.b.1", "c.2"]);
        assert!(e.disputed);
        assert_eq!(
            e.values.get(&(String::new(), 4)).map(String::as_str),
            Some("3")
        );
        assert_eq!(e.diagnostics.len(), 2);
        assert!(e.traps.contains(&(String::new(), 7)));
        assert!(expectations("//~ E99\n").is_err());
        // A code of what is not supported yet is marked as an error's is.
        let e = expectations("fn f(#[secret] x: int) {} //~ I0001\n").expect("valid");
        assert!(
            e.diagnostics
                .contains(&((String::new(), 1), "I0001".to_string()))
        );
        assert!(expectations("//~ X0001\n").is_err());
        assert!(expectations("// =>\n").is_err());
    }

    #[test]
    fn a_checked_file_expects_nothing_of_running() {
        let e = expectations("test \"t\" {\n    1 // => 1\n}\nfn f() { x } //~ E0101\n")
            .expect("valid");
        assert_eq!(compare(&e, &Outcome::default()).len(), 2);
        let e = expectations("fn f() { x } //~ E0101\n").expect("valid");
        assert_eq!(compare(&e, &Outcome::default()).len(), 1);
    }

    #[test]
    fn paragraph_ids_are_bold_at_the_start() {
        assert_eq!(
            paragraph_id("**expr.arith.overflow.1** Text"),
            Some("expr.arith.overflow.1")
        );
        assert_eq!(paragraph_id("- **fn.decl.2** Text"), Some("fn.decl.2"));
        assert_eq!(paragraph_id("**Note** text"), None);
        assert_eq!(paragraph_id("**expr.arith** text"), None);
    }

    fn outcome(text: &str) -> Vec<String> {
        let project = Project {
            files: vec![moddil_project::File {
                path: PathBuf::new(),
                display: String::new(),
                text: text.to_string(),
                mod_: 0,
                module: Vec::new(),
                exe: false,
            }],
            mods: vec![moddil_project::Mod {
                name: String::new(),
                deps: Vec::new(),
                manifest: None,
                stub: false,
                unsafe_ok: false,
                os_ok: false,
                ffi_ok: false,
                runtime_ok: false,
                alloc_checked: false,
                c: Vec::new(),
                version: None,
                runtime: None,
                threads: None,
                cores: None,
                contracts: Vec::new(),
                config: moddil_project::Config::default(),
            }],
        };
        compare(
            &expectations(text).expect("valid"),
            &MirInterpreter.run(
                &Ok(project.clone()),
                Some(Checked::new(&project, Path::new(""))),
            ),
        )
    }

    #[test]
    fn values_traps_and_diagnostics() {
        assert!(outcome("test \"t\" {\n    1 + 2 // => 3\n}").is_empty());
        assert_eq!(
            outcome("test \"t\" {\n    1 + 2 // => 4\n}"),
            vec!["line 2: expected 4, found 3"]
        );
        assert_eq!(
            outcome("test \"t\" {\n    return;\n    1 // => 1\n}"),
            vec!["line 3: expected 1, but the line never ran"]
        );
        assert!(
            outcome("test \"t\" {\n    { let max = 9223372036854775807; max + 1 }; //~ trap\n}")
                .is_empty()
        );
        assert_eq!(
            outcome("test \"t\" {\n    { let max = 9223372036854775807; max + 1 };\n}"),
            vec!["line 2: unexpected trap"]
        );
        assert!(outcome("fn f() -> int { true } //~ E0201\n").is_empty());
        assert_eq!(
            outcome("fn f() -> int { 1 } //~ E0201\n"),
            vec!["line 1: expected diagnostic E0201, none reported"]
        );
    }
}
