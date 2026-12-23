//! The tests a runner is known not to run yet: `conformance/<edition>/skips.toml`.
//!
//! A section a runner, named as [`crate::Implementation::name`] names it, and in it a line a
//! test: its path from the edition's directory, and what the runner says it does not compile
//! yet, word for word.
//!
//! ```toml
//! [native]
//! "simd/shuffled.moddil" = "a value of type `[u8]`"
//!
//! ["native, parallel"]
//! ```
//!
//! The suite holds the list to what happens, both ways: a test a runner refuses fails unless
//! its line is here with that reason, and a test listed here fails once the runner runs it, so
//! the list neither hides a new gap nor outlives an old one.

use std::collections::BTreeMap;
use std::path::Path;

/// The list's file, in the edition's directory.
const FILE: &str = "skips.toml";

/// The tests each runner skips, and why.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Skips {
    /// By runner, then by the test's path from the edition's directory.
    runners: BTreeMap<String, BTreeMap<String, String>>,
}

impl Skips {
    /// The list of `repo/conformance/<edition>/skips.toml`.
    ///
    /// # Errors
    ///
    /// That the file cannot be read, or its first line that is not a comment, a section or a
    /// test with its reason.
    pub fn read(repo: &Path, edition: &str) -> Result<Skips, String> {
        let path = repo.join("conformance").join(edition).join(FILE);
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Skips::parse(&text).map_err(|why| format!("{}: {why}", path.display()))
    }

    /// The list `text` gives.
    ///
    /// # Errors
    ///
    /// The first line that is not a comment, a section (`[runner]`, `["a runner"]`) or a test
    /// with its reason (`"path" = "reason"`), or that names a section or a test twice.
    pub fn parse(text: &str) -> Result<Skips, String> {
        let mut skips = Skips::default();
        let mut runner: Option<String> = None;
        for (i, line) in text.lines().enumerate() {
            let bad = |why: &str| format!("line {}: {why}", i + 1);
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                let name = match string(name) {
                    Some((name, "")) => name,
                    _ if !name.is_empty() && !name.contains(['"', ' ', ',']) => name.to_string(),
                    _ => return Err(bad("a section is `[runner]` or `[\"a runner\"]`")),
                };
                if skips.runners.contains_key(&name) {
                    return Err(bad("this runner has a section already"));
                }
                skips.runners.insert(name.clone(), BTreeMap::new());
                runner = Some(name);
                continue;
            }
            let Some(tests) = runner.as_ref().and_then(|r| skips.runners.get_mut(r)) else {
                return Err(bad("a test before any `[runner]` section"));
            };
            let entry = string(line).and_then(|(test, rest)| {
                let (reason, rest) = string(rest.trim_start().strip_prefix('=')?.trim_start())?;
                rest.is_empty().then_some((test, reason))
            });
            let Some((test, reason)) = entry else {
                return Err(bad("a test is `\"its/path.moddil\" = \"the reason\"`"));
            };
            if tests.insert(test, reason).is_some() {
                return Err(bad("this test is listed already for the runner"));
            }
        }
        Ok(skips)
    }

    /// Why `runner` skips `test` (its path from the edition's directory), if the list says it
    /// does.
    pub fn reason(&self, runner: &str, test: &str) -> Option<&str> {
        self.runners.get(runner)?.get(test).map(String::as_str)
    }

    /// The runners with a section, and the tests each skips with the reasons, in order.
    pub fn runners(&self) -> impl Iterator<Item = (&str, &BTreeMap<String, String>)> {
        self.runners.iter().map(|(r, tests)| (r.as_str(), tests))
    }

    /// What in the list names nothing: a section for a runner that is none of `runners`, and a
    /// line for a test `repo/conformance/<edition>/` does not have (a `.moddil` file, or a
    /// directory with a manifest).
    pub fn stale(&self, repo: &Path, edition: &str, runners: &[&str]) -> Vec<String> {
        let root = repo.join("conformance").join(edition);
        let mut found = Vec::new();
        for (runner, tests) in self.runners() {
            if !runners.contains(&runner) {
                found.push(format!("`{runner}` has a section, and is no runner"));
            }
            for test in tests.keys() {
                let path = root.join(test);
                let is_test = if path.is_dir() {
                    path.join(moddil_project::MANIFEST).is_file()
                } else {
                    path.is_file() && path.extension().is_some_and(|e| e == "moddil")
                };
                if !is_test {
                    found.push(format!("`{runner}` lists {test}, which is no test"));
                }
            }
        }
        found
    }

    /// The line that lists `test` with `reason`, as the file has it.
    pub fn line(test: &str, reason: &str) -> String {
        format!("{} = {}", quoted(test), quoted(reason))
    }
}

/// The string `text` starts with, a TOML basic string on one line, and what follows it.
fn string(text: &str) -> Option<(String, &str)> {
    let mut out = String::new();
    let mut chars = text.strip_prefix('"')?.char_indices();
    while let Some((at, c)) = chars.next() {
        match c {
            '"' => return Some((out, &text[at + 2..])),
            '\\' => out.push(match chars.next()?.1 {
                'n' => '\n',
                't' => '\t',
                c @ ('"' | '\\') => c,
                _ => return None,
            }),
            c => out.push(c),
        }
    }
    None
}

/// `text` as a TOML basic string.
fn quoted(text: &str) -> String {
    let mut out = String::from('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_sections_and_tests() {
        let text = "# Why.\n[native]\n\"simd/a.moddil\" = \"a value of type `[u8]`\"\n\n\
                    [\"native, parallel\"]\n\"rc/dyn\" = \"a \\\"quoted\\\" word\\\\\"\n[wasm]\n";
        let skips = Skips::parse(text).expect("valid");
        assert_eq!(
            skips.reason("native", "simd/a.moddil"),
            Some("a value of type `[u8]`")
        );
        assert_eq!(
            skips.reason("native, parallel", "rc/dyn"),
            Some("a \"quoted\" word\\")
        );
        assert_eq!(skips.reason("wasm", "simd/a.moddil"), None);
        assert_eq!(skips.reason("llvm", "simd/a.moddil"), None);
        let names: Vec<&str> = skips.runners().map(|(r, _)| r).collect();
        assert_eq!(names, ["native", "native, parallel", "wasm"]);
    }

    #[test]
    fn a_line_reads_back_as_written() {
        let reason = "no `x`: \"y\"\\z\nnext";
        let text = format!("[wasm]\n{}\n", Skips::line("a/b.moddil", reason));
        let skips = Skips::parse(&text).expect("valid");
        assert_eq!(skips.reason("wasm", "a/b.moddil"), Some(reason));
    }

    #[test]
    fn refuses_what_it_cannot_read() {
        for (text, line) in [
            ("\"a.moddil\" = \"why\"\n", 1),
            ("[native]\n\"a.moddil\"\n", 2),
            ("[native]\n\"a.moddil\" = \"why\" more\n", 2),
            (
                "[native]\n\"a.moddil\" = \"why\"\n\"a.moddil\" = \"again\"\n",
                3,
            ),
            ("[native]\n[native]\n", 2),
            ("[native, parallel]\n", 1),
            ("[native]\na.moddil = \"why\"\n", 2),
        ] {
            let why = Skips::parse(text).expect_err(text);
            assert!(why.starts_with(&format!("line {line}:")), "{text}: {why}");
        }
    }
}
