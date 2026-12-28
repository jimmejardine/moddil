//! What the benchmarks share: a mod of `benches/` read and checked, each of its tests a
//! benchmark whose name ends with its count of operations, the arguments after
//! `cargo bench … --`, and the CSV a run leaves for `ci.py`.

use std::path::Path;

use moddil_native::Observed;
use moddil_project::Project;
use moddil_sema::{Database, Program};

/// A benchmark: a test of the mod, named `the name, 1000`.
pub(crate) struct Benchmark {
    /// Its test, by index in the program.
    pub(crate) test: u32,
    /// The test's whole name, with the count.
    pub(crate) title: String,
    /// Its name, without the count.
    pub(crate) name: String,
    /// How many operations a run of it does: what a run's time is divided by.
    pub(crate) ops: f64,
}

/// A mod of benchmarks, checked once for every run of them.
pub(crate) struct Suite {
    pub(crate) db: Database,
    pub(crate) program: Program,
    pub(crate) project: Project,
    /// The mod's own tests (not those of the mods it depends on) the filter keeps.
    pub(crate) benchmarks: Vec<Benchmark>,
}

impl Suite {
    /// The benchmarks of `benches/<dir>/` whose names contain `filter`, or one of its
    /// alternatives (`a|b`).
    ///
    /// # Panics
    ///
    /// If the mod does not load, or has errors.
    pub(crate) fn load(dir: &str, filter: Option<&str>) -> Suite {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("benches")
            .join(dir);
        let project = moddil_project::load(&path).unwrap_or_else(|p| panic!("{dir}: {p:?}"));
        let db = moddil_interp::database();
        let program = Program::of_project(&db, &project);
        let errors: Vec<String> = moddil_interp::diagnostics(&db, program)
            .iter()
            .filter(|d| d.severity == moddil_sema::Severity::Error)
            .map(|d| {
                let f = &project.files[d.file as usize];
                let line = moddil_syntax::line_col(&f.text, d.range.start).0;
                format!(
                    "{} line {line}: {} {}",
                    f.display,
                    d.code.as_str(),
                    d.message
                )
            })
            .collect();
        assert!(errors.is_empty(), "{dir}:\n{}", errors.join("\n"));
        let items = moddil_sema::item_tree(&db, program);
        let benchmarks = items
            .tests
            .iter()
            .enumerate()
            .filter(|(_, t)| items.mod_of(t.module) == 0)
            .filter(|(_, t)| filter.is_none_or(|f| f.split('|').any(|f| t.name.contains(f))))
            .map(|(i, t)| {
                let (name, ops) = match t.name.rsplit_once(", ") {
                    Some((name, n)) => (name, n.parse().unwrap_or(1.0)),
                    None => (t.name.as_str(), 1.0),
                };
                Benchmark {
                    test: i as u32,
                    title: t.name.clone(),
                    name: name.to_string(),
                    ops,
                }
            })
            .collect();
        Suite {
            db,
            program,
            project,
            benchmarks,
        }
    }

    /// Why what a run `observed` is not what the benchmark's `// =>` lines say; `None` if it
    /// is. A benchmark of a wrong result measures nothing.
    pub(crate) fn wrong(&self, observed: &[Observed]) -> Option<String> {
        if observed.is_empty() {
            return Some("it has no `// =>` line that ran: nothing checks its result".to_string());
        }
        for (file, range, value) in observed {
            let f = &self.project.files[*file as usize];
            let line = moddil_syntax::line_col(&f.text, range.end).0;
            let text = f.text.lines().nth(line as usize - 1).unwrap_or("");
            let expected = text
                .find("// =>")
                .and_then(|at| moddil_syntax::expected(&text[at..]))
                .and_then(Result::ok);
            match expected {
                Some(x) if x.value == value => {}
                Some(x) => {
                    return Some(format!("line {line}: expected {}, found {value}", x.value));
                }
                None => return Some(format!("line {line}: no expectation, found {value}")),
            }
        }
        None
    }
}

/// The arguments after `cargo bench … --`: a filter (the first that is not a flag) and flags,
/// `--name` or `--name=value`.
pub(crate) struct Args(Vec<String>);

impl Args {
    pub(crate) fn read() -> Args {
        Args(std::env::args().skip(1).collect())
    }

    /// The filter: only the benchmarks whose names contain it, or one of the alternatives it
    /// lists (`timer|a box`), run.
    pub(crate) fn filter(&self) -> Option<&str> {
        self.0
            .iter()
            .find(|a| !a.starts_with('-'))
            .map(String::as_str)
    }

    /// Whether `--name` is given.
    pub(crate) fn flag(&self, name: &str) -> bool {
        self.0.iter().any(|a| a.strip_prefix("--") == Some(name))
    }

    /// The value of `--name=value`.
    pub(crate) fn value(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find_map(|a| a.strip_prefix("--")?.strip_prefix(name)?.strip_prefix('='))
    }
}

/// Writes `rows`, the first its header, to the `--csv` path, if one is given.
///
/// # Panics
///
/// If the file cannot be written.
pub(crate) fn write_csv(args: &Args, mut rows: Vec<String>) {
    if let Some(path) = args.value("csv") {
        rows.push(String::new());
        std::fs::write(path, rows.join("\n")).unwrap_or_else(|e| panic!("{path}: {e}"));
    }
}
