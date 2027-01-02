//! What the command shows a person: diagnostics, traps and errors, as reports on the source.

use std::io::{IsTerminal, Write};

use ariadne::{Config, IndexType, Label, Report, ReportKind, Source};
use moddil_backend::TraceStep;
use moddil_sema::{Diagnostic, FileId, ItemTree, Severity};
use moddil_syntax::TextRange;

fn config() -> Config {
    Config::default()
        .with_index_type(IndexType::Byte)
        .with_color(std::io::stderr().is_terminal())
}

/// `n` errors, as a failed command's last line counts them.
pub(crate) fn errors(n: usize) -> String {
    format!("{n} error{}", if n == 1 { "" } else { "s" })
}

/// A problem reading the program (a manifest, a missing file).
pub(crate) fn problem(p: &moddil_project::Problem) {
    let name = p.display.as_str();
    if p.text.is_empty() {
        eprintln!("[{}] Error: {name}: {}", p.code, p.message);
        return;
    }
    let span = (name, p.range.clone());
    let r = Report::build(ReportKind::Error, span.clone())
        .with_config(config())
        .with_code(p.code)
        .with_message(&p.message)
        .with_label(Label::new(span).with_message("here"));
    // Writing to stderr can only fail if stderr is gone, and then there is nobody to tell.
    let _ = r.finish().eprint((name, Source::from(p.text.as_str())));
}

/// A diagnostic of the file `name`, whose text is `text`.
pub(crate) fn diagnostic(name: &str, text: &str, d: &Diagnostic) {
    let colour = std::io::stderr().is_terminal();
    // Writing to stderr can only fail if stderr is gone, and then there is nobody to tell.
    diagnostic_to(&mut std::io::stderr().lock(), colour, name, text, d);
}

/// [`diagnostic`], written to `w`, in colour or not.
pub(crate) fn diagnostic_to(
    w: &mut dyn Write,
    colour: bool,
    name: &str,
    text: &str,
    d: &Diagnostic,
) {
    let kind = match d.severity {
        Severity::Error => ReportKind::Error,
        Severity::Warning => ReportKind::Warning,
    };
    let span = (name, d.range.to_range());
    let mut r = Report::build(kind, span.clone())
        .with_config(config().with_color(colour))
        .with_code(d.code)
        .with_message(&d.message)
        .with_label(Label::new(span).with_message(d.code.description()));
    for (range, message) in &d.labels {
        r = r.with_label(Label::new((name, range.to_range())).with_message(message));
    }
    let _ = r.finish().write((name, Source::from(text)), w);
}

/// How a run of `main` or of a test ended, when not well: the same whichever runtime ran it.
pub(crate) enum Stopped {
    /// A trap: where, what (its class, and its reason if it has one), and, for a failed
    /// `assert`, each part of its condition with its value if it was evaluated.
    Trap {
        file: FileId,
        range: TextRange,
        what: String,
        parts: Vec<(TextRange, Option<String>)>,
        /// For a deadlock: what each task waits for.
        waits: Option<String>,
    },
    /// An error left it: where, the error as Moddil source, its trace (`err.trace.1`) and the
    /// errors suppressed with it (`err.suppressed.1`).
    Failed {
        file: FileId,
        range: TextRange,
        error: String,
        trace: Vec<TraceStep>,
        suppressed: Vec<String>,
    },
    /// The backend did not compile the program: why, on its source.
    NotCompiled(Diagnostic),
    /// The runtime itself failed (code it cannot compile yet, of no place in the program's
    /// files, a leak, no Node): what to say.
    Broken(String),
}

impl Stopped {
    /// A program a backend did not compile, for `why`: what `says` makes of it, where it is in
    /// no file of the program.
    fn refused(
        why: &moddil_mir::CompileError,
        says: impl FnOnce(&moddil_mir::CompileError) -> String,
    ) -> Stopped {
        match why.diagnostic() {
            Some(d) => Stopped::NotCompiled(d),
            None => Stopped::Broken(says(why)),
        }
    }

    /// A stop on the MIR interpreter.
    pub(crate) fn interpreted(stop: moddil_interp::Stop, items: &ItemTree) -> Stopped {
        match stop {
            moddil_interp::Stop::Trap(t) => Stopped::Trap {
                file: t.file,
                range: t.range,
                what: match &t.reason {
                    Some(r) => format!("{}: {r}", t.class),
                    None => t.class.to_string(),
                },
                parts: t
                    .parts
                    .iter()
                    .map(|(r, v)| (*r, v.as_ref().map(|v| v.render(items))))
                    .collect(),
                waits: t.waits.map(String::from),
            },
            moddil_interp::Stop::Failed {
                file,
                range,
                error,
                trace,
            } => Stopped::Failed {
                file,
                range,
                error: error.render(items),
                trace: trace
                    .steps
                    .iter()
                    .map(|s| (s.file, s.range, s.note.clone()))
                    .collect(),
                suppressed: trace.suppressed,
            },
            moddil_interp::Stop::PerBuild(f) => Stopped::Broken(moddil_interp::per_build(&f)),
            moddil_interp::Stop::TimedOut => Stopped::Broken("timed out".to_string()),
        }
    }

    /// What a trap of `class` at `range` of file `file` is called: its class, and its reason
    /// if it was written with one (`trap.1`), which compiled code does not carry.
    fn what(
        db: &dyn moddil_sema::Db,
        program: moddil_sema::Program,
        class: moddil_mir::TrapClass,
        file: FileId,
        range: TextRange,
    ) -> String {
        use moddil_mir::TrapClass;
        let written = matches!(
            class,
            TrapClass::Unexpected | TrapClass::Unreachable | TrapClass::Unimplemented
        );
        match written.then(|| moddil_mir::trap_reason(db, program, class, file, range)) {
            Some(Some(reason)) if !reason.is_empty() => format!("{class}: {reason}"),
            _ => class.to_string(),
        }
    }

    /// A stop in native code, of `program`.
    pub(crate) fn native(
        db: &dyn moddil_sema::Db,
        program: moddil_sema::Program,
        stop: moddil_backend::Native,
    ) -> Stopped {
        use moddil_backend::Native;
        match stop {
            Native::Trap(class, file, range, parts, waits) => Stopped::Trap {
                file,
                range,
                what: Stopped::what(db, program, class, file, range),
                parts,
                waits,
            },
            Native::Failed(file, range, error, trace, suppressed) => Stopped::Failed {
                file,
                range,
                error,
                trace,
                suppressed,
            },
            // Native code compiles every checked program, so this is the compiler's own failure.
            Native::Unsupported(why) => Stopped::refused(&why, |what| {
                format!("native code cannot compile {what} (a bug in moddil)")
            }),
            Native::Leak(n) => Stopped::Broken(format!(
                "native code leaked {n} allocations (a bug in the backend)"
            )),
        }
    }

    /// A stop of a WebAssembly run, of `program`.
    pub(crate) fn wasm(
        db: &dyn moddil_sema::Db,
        program: moddil_sema::Program,
        stop: moddil_wasm::Wasm,
    ) -> Stopped {
        use moddil_wasm::Wasm;
        match stop {
            Wasm::Trap(class, file, range, parts, waits) => Stopped::Trap {
                file,
                range,
                what: Stopped::what(db, program, class, file, range),
                parts,
                waits,
            },
            Wasm::Failed(file, range, error, trace, suppressed) => Stopped::Failed {
                file,
                range,
                error,
                trace,
                suppressed,
            },
            Wasm::Unsupported(why) => {
                Stopped::refused(&why, |what| format!("not compiled to WASM yet: {what}"))
            }
            Wasm::NoHost(why) | Wasm::OldHost(why) => {
                Stopped::Broken(format!("no Node to run WASM in: {why}"))
            }
            Wasm::Crash(how) => {
                Stopped::Broken(format!("the WASM run stopped (a backend bug): {how}"))
            }
            Wasm::Leak(n) => Stopped::Broken(format!(
                "the WASM run leaked {n} allocations (a backend bug)"
            )),
            Wasm::TimedOut => Stopped::Broken("timed out".to_string()),
        }
    }

    /// The report of it on the source, written to `w`: nothing for a broken runtime, whose
    /// message is the caller's to place.
    pub(crate) fn report(&self, w: &mut dyn Write, files: &[(String, String)]) {
        match self {
            Stopped::Trap {
                file,
                range,
                what,
                parts,
                waits,
            } => {
                let (name, text) = &files[file.index()];
                let span = (name.as_str(), range.to_range());
                let mut report = Report::build(ReportKind::Error, span.clone())
                    .with_config(config())
                    .with_message(format!("trap: {what}"))
                    .with_label(Label::new(span).with_message("here"));
                // A failed `assert` shows the value of each part of its condition.
                if !parts.is_empty() {
                    report = report.with_note(parts_note(text, parts));
                }
                if let Some(waits) = waits {
                    report = report.with_note(waits.trim_end());
                }
                let _ = report
                    .finish()
                    .write((name.as_str(), Source::from(text.as_str())), w);
            }
            Stopped::Failed {
                file,
                range,
                error,
                trace,
                suppressed,
            } => {
                let (name, text) = &files[file.index()];
                let span = (name.as_str(), range.to_range());
                let mut report = Report::build(ReportKind::Error, span.clone())
                    .with_config(config())
                    .with_message(format!("error: {error}"))
                    .with_label(Label::new(span).with_message("the error leaves the test here"));
                for line in trace_lines(files, trace) {
                    report = report.with_note(line);
                }
                for s in suppressed {
                    report = report.with_note(format!("suppressed: {s}"));
                }
                let _ = report
                    .finish()
                    .write((name.as_str(), Source::from(text.as_str())), w);
            }
            Stopped::NotCompiled(d) => {
                let (name, text) = &files[d.file.index()];
                let colour = std::io::stderr().is_terminal();
                diagnostic_to(w, colour, name, text, d);
            }
            Stopped::Broken(_) => {}
        }
    }
}

/// Each part of a failed `assert`'s condition, its source and its value, a line each.
fn parts_note(text: &str, parts: &[(TextRange, Option<String>)]) -> String {
    let width = parts
        .iter()
        .map(|(r, _)| text[r.to_range()].len())
        .max()
        .unwrap_or(0);
    parts
        .iter()
        .map(|(r, v)| {
            let shown = v.as_deref().unwrap_or("not evaluated");
            format!("{:width$} = {shown}", &text[r.to_range()])
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// An error's trace (`err.trace.1`), a line a step: where it was raised, then each `?` that
/// passed it on, with the note written after it.
fn trace_lines(files: &[(String, String)], trace: &[TraceStep]) -> Vec<String> {
    trace
        .iter()
        .enumerate()
        .map(|(i, (file, range, note))| {
            let (name, text) = files
                .get(file.index())
                .map_or(("", ""), |(n, t)| (n.as_str(), t.as_str()));
            let (line, col) = moddil_syntax::line_col(text, range.start);
            let what = if i == 0 { "raised at" } else { "passed on at" };
            match note {
                Some(n) => format!("{what} {name}:{line}:{col}, while {n}"),
                None => format!("{what} {name}:{line}:{col}"),
            }
        })
        .collect()
}

/// The `// =>` lines of file `file` whose values were not what they say: each comment's range,
/// and what was wrong.
pub(crate) fn wrong_values(
    w: &mut dyn Write,
    files: &[(String, String)],
    file: FileId,
    wrong: &[(TextRange, String)],
) {
    let (name, text) = &files[file.index()];
    for (range, message) in wrong {
        let span = (name.as_str(), range.to_range());
        let report = Report::build(ReportKind::Error, span.clone())
            .with_config(config())
            .with_message(message)
            .with_label(Label::new(span).with_message("this value"));
        let _ = report
            .finish()
            .write((name.as_str(), Source::from(text.as_str())), &mut *w);
    }
}
