//! `moddil cache show` and `moddil cache clean`: what the per-user cache holds
//! (`moddil_project::cache_dir`), shown and removed. The cache of checked mods itself is
//! `moddil_interp::checked`.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

/// The parts of the per-user cache, each a directory of it: its name and what it holds.
pub(crate) const PARTS: [(&str, &str); 3] = [
    ("checked", "checked mods"),
    ("src", "fetched sources"),
    ("c", "built C code"),
];

/// The size of all under `path`, in bytes.
fn size(path: &std::path::Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if !meta.is_dir() {
        return meta.len();
    }
    std::fs::read_dir(path)
        .map(|es| es.flatten().map(|e| size(&e.path())).sum())
        .unwrap_or(0)
}

/// A part's entries: each one's path, size and age.
fn entries(part: &str) -> Vec<(PathBuf, u64, Duration)> {
    let dir = moddil_project::cache_dir().join(part);
    let now = SystemTime::now();
    let Ok(found) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    found
        .flatten()
        .filter(|e| e.file_name() != "pruned")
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
                format!(", the oldest {} days old", oldest.as_secs() / DAY)
            }
        );
    }
}

/// `moddil cache clean`: the entries of `parts` (all, if none is named) removed, those at
/// least `older_than` days old if it is given. Only what is in the cache's own parts is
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
