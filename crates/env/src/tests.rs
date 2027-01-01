//! The list is what the sources read, and the page is made from it.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use moddil_test_support::repo;

/// The sources under `dir`, but for what a build makes.
fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("a directory").flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if path.is_dir() {
            if !["target", "node_modules"].iter().any(|n| name == *n) {
                sources(&path, out);
            }
        } else if path
            .extension()
            .is_some_and(|x| ["rs", "py", "moddil", "js", "mjs"].iter().any(|e| x == *e))
        {
            out.push(path);
        }
    }
}

/// The names `MODDIL_…` in `text`, each whole.
fn names(text: &str) -> BTreeSet<&str> {
    let part = |c: char| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_';
    text.match_indices("MODDIL_")
        .filter(|(at, _)| !text[..*at].ends_with(|c: char| c.is_alphanumeric() || c == '_'))
        .map(|(at, _)| {
            let rest = &text[at..];
            &rest[..rest.find(|c| !part(c)).unwrap_or(rest.len())]
        })
        .filter(|n| *n != "MODDIL_")
        .collect()
}

#[test]
fn every_variable_the_sources_name_is_listed() {
    let root = repo();
    let mut files = Vec::new();
    for dir in ["crates", "mods", "tools"] {
        sources(&root.join(dir), &mut files);
    }
    let listed: BTreeSet<&str> = crate::ALL.iter().map(|v| v.name()).collect();
    let own = Path::new("crates").join("env");
    let (mut named, mut wrong) = (BTreeSet::new(), Vec::new());
    for path in &files {
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        let at = path.strip_prefix(&root).unwrap_or(path);
        if at.starts_with(&own) {
            continue;
        }
        for name in names(&text) {
            named.insert(name.to_string());
            if !listed.contains(name) {
                wrong.push(format!("{}: `{name}` is not listed", at.display()));
            }
        }
        // `moddil-test-support` depends on no crate, and is only the tests'.
        let may = at.starts_with("crates/test-support")
            || at.components().any(|c| c.as_os_str() == "tests");
        if !may
            && ["var(\"MODDIL_", "var_os(\"MODDIL_"]
                .iter()
                .any(|r| text.contains(r))
        {
            wrong.push(format!("{}: reads a variable itself", at.display()));
        }
    }
    for v in crate::ALL {
        let const_name = format!("moddil_env::{}", &v.name()["MODDIL_".len()..]);
        let used = named.contains(v.name())
            || files
                .iter()
                .any(|p| std::fs::read_to_string(p).is_ok_and(|t| t.contains(&const_name)));
        if !used {
            wrong.push(format!("`{}` is listed, and nothing reads it", v.name()));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn the_page_is_current() {
    let path = repo().join("reference/2027/environment.md");
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    assert_eq!(
        text.replace("\r\n", "\n"),
        crate::page(),
        "`cargo run -p moddil-env` writes it"
    );
}
