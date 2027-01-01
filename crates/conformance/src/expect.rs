//! What a test says it expects, read from its comments and its manifest, and compared with
//! what a run gave.

use super::*;
use moddil_cast::Fit;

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
pub(crate) fn manifest_expectations(
    file: &str,
    text: &str,
    e: &mut Expectations,
) -> Result<(), String> {
    for (i, l) in text.lines().enumerate() {
        if let Some(at) = l.find("#~") {
            marks(&l[at + 2..], &(file.to_string(), i.fit::<u32>() + 1), e)?;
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
pub(crate) fn type_of_shown(shown: &str) -> String {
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
