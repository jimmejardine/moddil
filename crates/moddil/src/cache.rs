//! `moddil cache show` and `moddil cache clean`: what the per-user cache holds
//! (`moddil_project::cache_dir`), shown and removed. The cache of checked mods itself is
//! `moddil_interp::checked`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use moddil_ffi::size;

/// The parts of the per-user cache, each a directory of it: its name and what it holds.
pub(crate) const PARTS: [(&str, &str); 3] = [
    ("checked", "checked mods"),
    ("src", "fetched sources"),
    ("c", "built C code"),
];

/// A part's entries: each one's path, size and how long ago it was read (or made, if nothing
/// read it since). The files that lock the built C code's are none.
fn entries(part: &str) -> Vec<(PathBuf, u64, Duration)> {
    let dir = moddil_project::cache_dir().join(part);
    let now = SystemTime::now();
    let Ok(found) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    found
        .flatten()
        .filter(|e| e.file_name() != "pruned")
        .filter(|e| part != "c" || e.path().is_dir())
        .map(|e| {
            let at = e.metadata().and_then(|m| m.modified()).unwrap_or(now);
            let age = now.duration_since(at).unwrap_or_default();
            (e.path(), size(&e.path()), age)
        })
        .collect()
}

/// `n` bytes, as a person reads them.
fn bytes(n: u64) -> String {
    match n {
        0..1024 => format!("{n} B"),
        1024..1_048_576 => format!("{:.1} KiB", n as f64 / 1024.0),
        _ => format!("{:.1} MiB", n as f64 / 1_048_576.0),
    }
}

const DAY: u64 = 24 * 60 * 60;

/// What each mod has of a part: how many of `what`, and their bytes, the largest first.
fn by_mod(of: BTreeMap<String, (u64, u64)>, what: (&str, &str)) {
    let mut of: Vec<(String, (u64, u64))> = of.into_iter().collect();
    of.sort_by_key(|(_, (_, size))| std::cmp::Reverse(*size));
    for (name, (n, size)) in of {
        let name = if name.is_empty() {
            "(a mod with no name)"
        } else {
            &name
        };
        let what = if n == 1 { what.0 } else { what.1 };
        println!("{:<11}{name}: {n} {what}, {}", "", bytes(size));
    }
}

/// `moddil cache show`.
pub(crate) fn show() {
    println!("{}", moddil_project::cache_dir().display());
    for (part, holds) in PARTS {
        let all = entries(part);
        // The checked mods are rows of a database a compiler.
        if part == "checked" {
            let held = moddil_interp::checked::held();
            let (compilers, mods, oldest) = (held.compilers, held.mods.0, held.oldest);
            let total: u64 = all.iter().map(|e| e.1).sum();
            println!(
                "{part:<8} {holds}: {mods} mod{} of {compilers} compiler{}, {}{}",
                if mods == 1 { "" } else { "s" },
                if compilers == 1 { "" } else { "s" },
                bytes(total),
                if compilers == 0 {
                    String::new()
                } else {
                    format!(", the oldest {} days old", oldest.as_secs() / DAY)
                }
            );
            // What the databases hold beside the mods' diagnostics.
            if compilers != 0 {
                println!(
                    "{:<8} of it: the mods {}, {} program{} kept {}, {} of built code {}",
                    "",
                    bytes(held.mods.1),
                    held.programs.0,
                    if held.programs.0 == 1 { "" } else { "s" },
                    bytes(held.programs.1),
                    held.made.0,
                    bytes(held.made.1)
                );
            }
            by_mod(held.by_mod, ("state", "states"));
            continue;
        }
        let total: u64 = all.iter().map(|e| e.1).sum();
        let oldest = all.iter().map(|e| e.2).max().unwrap_or_default();
        println!(
            "{part:<8} {holds}: {} entr{}, {}{}",
            all.len(),
            if all.len() == 1 { "y" } else { "ies" },
            bytes(total),
            if all.is_empty() {
                String::new()
            } else {
                format!(
                    ", the one read longest ago {} days ago",
                    oldest.as_secs() / DAY
                )
            }
        );
        // Whose each is, by what the built code says it was made for and of.
        let built = moddil_ffi::entries(&moddil_project::cache_dir().join("c"));
        let mut of: BTreeMap<String, (u64, u64)> = BTreeMap::new();
        for (path, size, _) in &all {
            let whose = if part == "c" {
                let made = built.iter().find(|b| b.path == *path);
                match made.and_then(|b| b.made.as_ref()) {
                    Some((of, _)) => of.clone(),
                    None => "(not said)".to_string(),
                }
            } else {
                let sha = path.file_name().unwrap_or_default().to_string_lossy();
                let mut mods: Vec<&str> = built
                    .iter()
                    .filter_map(|b| b.made.as_ref())
                    .filter(|(_, sources)| sources.iter().any(|s| *s == sha))
                    .map(|(of, _)| of.as_str())
                    .collect();
                mods.sort_unstable();
                mods.dedup();
                if mods.is_empty() {
                    "(no built code is of it)".to_string()
                } else {
                    mods.join(", ")
                }
            };
            let sum = of.entry(whose).or_default();
            *sum = (sum.0 + 1, sum.1 + size);
        }
        by_mod(of, ("entry", "entries"));
    }
}

/// `moddil cache clean`: the entries of `parts` (all, if none is named) removed, those at
/// not read for `older_than` days if it is given. Only what is in the cache's own parts is
/// removed, whatever else the directory holds.
pub(crate) fn clean(parts: &[String], older_than: Option<u64>) {
    let least = Duration::from_secs(older_than.unwrap_or(0).saturating_mul(DAY));
    let (mut removed, mut freed) = (0usize, 0u64);
    for (part, _) in PARTS {
        if !parts.is_empty() && !parts.iter().any(|p| p == part) {
            continue;
        }
        for (path, size, age) in entries(part) {
            if age < least {
                continue;
            }
            let gone = if path.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            if gone.is_ok() {
                removed += 1;
                freed += size;
            }
        }
    }
    println!(
        "moddil: removed {removed} entr{}, {}",
        if removed == 1 { "y" } else { "ies" },
        bytes(freed)
    );
}
