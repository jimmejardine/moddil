//! The implementations the suite runs ([`runners`]): each the front end's check of a program, and
//! its tests run by one of the compiler's ways to run them.

use moddil_backend::{Backend, Options};

use crate::expect::type_of_shown;
use crate::*;
use moddil_cast::Fit;
use moddil_sema::{FileId, TestId};

/// Every implementation, in the order the suite runs them. `skips.toml` has a section for each
/// that skips tests.
pub fn runners() -> Vec<Box<dyn Implementation>> {
    vec![
        Box::new(MirInterpreter),
        Box::new(Native(Runner::Native)),
        Box::new(Native(Runner::Parallel)),
        Box::new(Native(Runner::OneThread)),
        Box::new(Native(Runner::Llvm)),
        Box::new(Wasm::default()),
    ]
}

/// The compiler's front end with the MIR interpreter.
pub struct MirInterpreter;

impl Implementation for MirInterpreter {
    fn runner(&self) -> Runner {
        Runner::Interp
    }

    fn run(&self, loaded: &Loaded, checked: Option<Checked>) -> Outcome {
        let project = match loaded {
            Ok(p) => p,
            Err(problems) => {
                let mut outcome = Outcome::default();
                for p in problems {
                    let line = line_col(&p.text, p.range.start.fit::<u32>()).0;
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
        for i in items.tests.ids() {
            let mut observed = Vec::new();
            let options = moddil_interp::TestOptions::default();
            let result =
                moddil_interp::run_test(&db, program, i, options, &mut |file, range, value| {
                    observed.push((line_of(project, file, range.end), value.render(items)));
                });
            outcome.observed.extend(observed);
            match result {
                // No time limit is set here.
                Ok(()) | Err(moddil_interp::Stop::TimedOut | moddil_interp::Stop::PerBuild(_)) => {}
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

/// This machine's code: the front end, then a file's tests compiled into one module and run in
/// process as the runner given says ([`Runner::Native`], [`Runner::Parallel`],
/// [`Runner::OneThread`] or [`Runner::Llvm`]). A file whose tests reach code it does not compile
/// yet is refused ([`Attempt::Refused`]); where no LLVM is installed, LLVM's has no host
/// ([`Attempt::NoHost`]).
struct Native(pub Runner);

impl Implementation for Native {
    fn runner(&self) -> Runner {
        self.0
    }

    fn run(&self, loaded: &Loaded, checked: Option<Checked>) -> Outcome {
        self.attempt(loaded, checked).outcome()
    }

    fn attempt(&self, loaded: &Loaded, checked: Option<Checked>) -> Attempt {
        let backend = match self.0 {
            Runner::Llvm => Backend::Llvm,
            _ => Backend::Cranelift,
        };
        if backend == Backend::Llvm
            && let Err(why) = moddil_llvm::available()
        {
            return Attempt::NoHost(why.to_string());
        }
        run_compiled(loaded, checked, Options::of(self.0), backend)
    }
}

/// A file's tests compiled to this machine's code.
enum Compiled<'db> {
    Cranelift(Box<moddil_cranelift::Tests<'db>>),
    Llvm(moddil_llvm::Tests<'db>),
}

/// A file's tests as this machine's code, with `options`, compiled by `backend`; or its refusal
/// of it.
fn run_compiled(
    loaded: &Loaded,
    checked: Option<Checked>,
    options: Options,
    backend: Backend,
) -> Attempt {
    let (Ok(project), Some(checked)) = (loaded, checked) else {
        return Attempt::Unchecked;
    };
    if checked.has_errors(checked.program) {
        return Attempt::Unchecked;
    }
    let Checked { db, program, .. } = checked;
    let items = moddil_sema::item_tree(&db, program);
    let indices: Vec<TestId> = items.tests.ids().collect();
    // The mods' C code the tests reach, loaded for the compiled code to call, as `moddil test`
    // loads it (`ffi.native.1`): `net`'s TLS, through `http`.
    let built = match moddil_backend::c_code::built(&db, program, project) {
        Ok(built) => built,
        Err(why) => panic!("building the C code: {why}"),
    };
    for b in built {
        if let Err(why) = moddil_ffi::load(&b.shared_lib) {
            panic!("loading the C code: {why}");
        }
    }
    let compiled = if backend == Backend::Llvm {
        let opt = moddil_llvm::Opt::Speed;
        moddil_llvm::Tests::compile(&db, program, &indices, options.threads, opt)
            .map(Compiled::Llvm)
    } else {
        moddil_cranelift::Tests::compile(&db, program, &indices, options.threads)
            .map(|t| Compiled::Cranelift(Box::new(t)))
    };
    let tests = match compiled {
        Ok(tests) => tests,
        Err(moddil_backend::Native::Unsupported(why)) => return Attempt::Refused(why.to_string()),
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
            Err(moddil_backend::Native::Trap(_, file, range, ..)) => {
                outcome.traps.insert(line_of(project, file, range.start));
            }
            Err(moddil_backend::Native::Failed(file, range, _, trace, suppressed)) => {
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
            Err(moddil_backend::Native::Leak(n)) => {
                outcome.observed.push((
                    line_of(project, FileId::new(0), 0),
                    format!("native code leaked {n} allocations"),
                ));
            }
            // Not a file it cannot compile: a run that ended as none should.
            Err(moddil_backend::Native::Unsupported(why)) => {
                outcome.observed.push((
                    line_of(project, FileId::new(0), 0),
                    format!("the native run stopped: {why}"),
                ));
            }
        }
    }
    Attempt::Ran(outcome)
}

/// The WASM backend: the front end, then a file's tests compiled into one WebAssembly
/// module and run in Node, in a host kept from one file to the next. A file whose tests reach
/// code it does not compile yet is refused ([`Attempt::Refused`]); where there is no Node, or
/// none that runs the module, it has no host ([`Attempt::NoHost`]).
#[derive(Default)]
struct Wasm {
    hosts: moddil_wasm::Hosts,
}

impl Implementation for Wasm {
    fn runner(&self) -> Runner {
        Runner::Wasm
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
        let tests: Vec<TestId> = items.tests.ids().collect();
        let mut outcome = Outcome::default();
        let runs = match self.hosts.run_tests(&db, program, &tests, 0) {
            Ok(r) => r,
            Err(moddil_wasm::Wasm::Unsupported(why)) => return Attempt::Refused(why.to_string()),
            Err(moddil_wasm::Wasm::NoHost(why)) => return Attempt::NoHost(why),
            // A host that stopped before any test ran is a disagreement, as one that stops in
            // a test is.
            Err(e) => {
                outcome.observed.push((
                    line_of(project, FileId::new(0), 0),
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
                    line_of(project, FileId::new(0), 0),
                    format!("the WASM run stopped: {e:?}"),
                )),
            }
        }
        Attempt::Ran(outcome)
    }
}
