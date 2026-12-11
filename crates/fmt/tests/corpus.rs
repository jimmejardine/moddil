//! The formatter over every Moddil source in the repository: each case of the grammar's corpus
//! (which together use every production) and its samples, and every `.moddil` file of the
//! prelude, the mods, the tour, the examples and the conformance suite that parses. Each one
//! formats (which checks that its tokens and comments are kept and that the result parses),
//! and formatting it again changes nothing.

use moddil_test_support::{corpus_cases, moddil_files, repo};

/// What is wrong with formatting `text`, if anything: it fails, or a second pass changes it.
fn check(text: &str) -> Option<String> {
    let once = match moddil_fmt::format(text) {
        Ok(s) => s,
        Err(moddil_fmt::Error::Syntax(_)) => return None,
        Err(e) => return Some(format!("{e}")),
    };
    match moddil_fmt::format(&once) {
        Ok(twice) if twice == once => None,
        Ok(twice) => Some(format!("not idempotent:\n{once}\n=== becomes ===\n{twice}")),
        Err(e) => Some(format!("the second pass fails: {e}\n{once}")),
    }
}

fn report(failures: &[String], total: usize) -> String {
    let shown: Vec<&str> = failures.iter().take(10).map(String::as_str).collect();
    format!(
        "{} of {total} fail:\n\n{}",
        failures.len(),
        shown.join("\n---\n")
    )
}

#[test]
fn every_case_of_the_grammar_formats() {
    let cases: Vec<String> = corpus_cases("valid.moddil")
        .into_iter()
        .chain(corpus_cases("samples.moddil"))
        .collect();
    let mut failures = Vec::new();
    for (i, case) in cases.iter().enumerate() {
        if let Some(why) = check(case) {
            failures.push(format!("case {i}:\n{case}\n: {why}"));
        }
    }
    assert!(failures.is_empty(), "{}", report(&failures, cases.len()));
}

#[test]
fn every_file_in_the_repository_formats() {
    let paths: Vec<_> = [
        "reference/2027/prelude",
        "mods",
        "tour",
        "examples",
        "conformance",
    ]
    .iter()
    .flat_map(|dir| moddil_files(&repo().join(dir)))
    .collect();
    assert!(paths.len() > 300, "found only {} files", paths.len());
    let mut failures = Vec::new();
    for path in &paths {
        let text =
            std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        if let Some(why) = check(&text) {
            failures.push(format!("{}: {why}", path.display()));
        }
    }
    assert!(failures.is_empty(), "{}", report(&failures, paths.len()));
}
