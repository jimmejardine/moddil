//! The program's supply chain, audited (`mod.caps.2`): each mod's capabilities and C code, and
//! a hash of its tree, written to `moddil.lock` beside the root manifest by `moddil lock`, and
//! compared with it by `moddil audit`, which flags a mod that now uses `ffi` or `unsafe`, or whose
//! C code changed (`specs/packages-and-supply-chain.md`: Capability-scoped dependencies).
//!
//! The lockfile is written in the manifest's own syntax: a `[[mod]]` table for each mod, then a
//! `[[mod.c]]` table for each of its C parts.
//!
//! ```toml
//! [[mod]]
//! name = "aws_lc"
//! version = "0.1.0"
//! tree = "sha256:9b1d…"
//! capabilities = ["ffi", "unsafe"]
//!
//! [[mod.c]]
//! name = "aws-lc"
//! url = "https://github.com/aws/aws-lc/archive/refs/tags/v1.61.4.tar.gz"
//! sha256 = "9a93…"
//! ```

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::manifest::{self, Value};
use crate::{CPart, Mod, Origin, Project};

/// The lockfile's name, beside the root manifest.
pub const LOCKFILE: &str = "moddil.lock";

/// A mod as the lockfile records it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Locked {
    /// Its name.
    pub name: String,
    /// Its version, if its manifest gives one.
    pub version: Option<String>,
    /// The SHA-256 of its tree: its manifest, sources and any other files beside them.
    pub tree: String,
    /// The capabilities it declares, in order.
    pub capabilities: Vec<String>,
    /// Its C parts.
    pub c: Vec<LockedC>,
}

/// A C part as the lockfile records it: an archive by URL and SHA-256, or a directory by path and
/// the SHA-256 of its files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LockedC {
    /// Its name.
    pub name: String,
    /// The archive's URL, or the directory's path from the mod's manifest.
    pub source: String,
    /// The archive's SHA-256, or the directory's tree's.
    pub sha256: String,
}

impl Mod {
    /// The capabilities its manifest declares that are checked (`mod.caps.1`), in order.
    pub fn capabilities(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.ffi_ok {
            out.push("ffi");
        }
        if self.os_ok {
            out.push("os");
        }
        if self.runtime_ok {
            out.push("runtime");
        }
        if self.unsafe_ok {
            out.push("unsafe");
        }
        out
    }
}

/// What the lockfile records of each of `project`'s mods, in the project's order.
pub fn locked(project: &Project) -> Vec<Locked> {
    project
        .mods
        .iter()
        .filter(|m| m.manifest.is_some())
        .map(|m| {
            let dir = m
                .manifest
                .as_deref()
                .and_then(Path::parent)
                .unwrap_or(Path::new("."));
            Locked {
                name: m.name.clone(),
                version: m.version.clone(),
                tree: tree_hash(dir),
                capabilities: m.capabilities().iter().map(|c| (*c).to_string()).collect(),
                c: m.c.iter().map(|p| locked_c(p, dir)).collect(),
            }
        })
        .collect()
}

/// What the lockfile records of C part `p` of the mod whose manifest is in `dir`.
fn locked_c(p: &CPart, dir: &Path) -> LockedC {
    match &p.origin {
        Origin::Fetch(f) => LockedC {
            name: p.name.clone(),
            source: f.url.clone(),
            sha256: f.sha256.clone(),
        },
        Origin::Dir(d) => LockedC {
            name: p.name.clone(),
            source: relative(d, dir),
            sha256: tree_hash(d),
        },
    }
}

/// `path` from `base`, with `/`: `.` for `base` itself.
fn relative(path: &Path, base: &Path) -> String {
    let p = path.strip_prefix(base).unwrap_or(path);
    let s = p.to_string_lossy().replace('\\', "/");
    if s.is_empty() { ".".to_string() } else { s }
}

/// The SHA-256 of the tree at `dir`, as `sha256:<hex>`: every file's path from `dir` and its
/// bytes, in order of path, with `\r\n` line ends made `\n` so a checkout on any system gives
/// the same hash. A `target` directory, one whose name starts with `.`, another mod's (one with
/// a `moddil.toml`) and the lockfile are left out.
pub fn tree_hash(dir: &Path) -> String {
    let mut files = Vec::new();
    collect(dir, dir, &mut files);
    files.sort();
    let mut h = Sha256::new();
    for (rel, path) in files {
        let bytes = fs::read(&path).unwrap_or_default();
        let mut normal = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                i += 1;
                continue;
            }
            normal.push(bytes[i]);
            i += 1;
        }
        h.update(rel.as_bytes());
        h.update([0]);
        h.update((normal.len() as u64).to_le_bytes());
        h.update(&normal);
    }
    let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}

/// The files under `at`, with their paths from `root`.
fn collect(root: &Path, at: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = fs::read_dir(at) else {
        return;
    };
    for e in entries.flatten() {
        let path = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name == LOCKFILE {
            continue;
        }
        if path.is_dir() {
            if name == "target" || path.join("moddil.toml").is_file() {
                continue;
            }
            collect(root, &path, out);
        } else {
            out.push((relative(&path, root), path));
        }
    }
}

/// The lockfile's text for `mods`.
pub fn lock_text(mods: &[Locked]) -> String {
    let mut out = String::from(
        "# Each mod of the program: its version, a hash of its tree, the capabilities it declares\n\
         # and its C code (`mod.caps.2`). Written by `moddil lock`; `moddil audit` compares the\n\
         # program with it.\n",
    );
    let list = |xs: &[String]| {
        let quoted: Vec<String> = xs.iter().map(|x| format!("\"{x}\"")).collect();
        format!("[{}]", quoted.join(", "))
    };
    for m in mods {
        let _ = write!(out, "\n[[mod]]\nname = \"{}\"\n", m.name);
        if let Some(v) = &m.version {
            let _ = writeln!(out, "version = \"{v}\"");
        }
        let _ = writeln!(out, "tree = \"{}\"", m.tree);
        let _ = writeln!(out, "capabilities = {}", list(&m.capabilities));
        for c in &m.c {
            let _ = write!(
                out,
                "\n[[mod.c]]\nname = \"{}\"\nsource = \"{}\"\nsha256 = \"{}\"\n",
                c.name, c.source, c.sha256
            );
        }
    }
    out
}

/// The mods the lockfile `text` records.
///
/// # Errors
///
/// Where the text is not a lockfile, and why.
pub fn parse_lock(text: &str) -> Result<Vec<Locked>, String> {
    let tables = manifest::parse(text).map_err(|(_, why)| why)?;
    let mut out: Vec<Locked> = Vec::new();
    for t in tables {
        let str_of = |k: &str| {
            t.pairs.iter().find_map(|p| match (&p.key, &p.value) {
                (key, Value::Str(s)) if key == k => Some(s.clone()),
                _ => None,
            })
        };
        match (t.name.as_str(), t.array) {
            ("", _) if t.pairs.is_empty() => {}
            ("mod", true) => out.push(Locked {
                name: str_of("name").unwrap_or_default(),
                version: str_of("version"),
                tree: str_of("tree").unwrap_or_default(),
                capabilities: t
                    .pairs
                    .iter()
                    .find_map(|p| match (&p.key, &p.value) {
                        (k, Value::Array(xs)) if k == "capabilities" => Some(xs.clone()),
                        _ => None,
                    })
                    .unwrap_or_default(),
                c: Vec::new(),
            }),
            ("mod.c", true) => {
                let m = out
                    .last_mut()
                    .ok_or("a `[[mod.c]]` table comes after its `[[mod]]`")?;
                m.c.push(LockedC {
                    name: str_of("name").unwrap_or_default(),
                    source: str_of("source").unwrap_or_default(),
                    sha256: str_of("sha256").unwrap_or_default(),
                });
            }
            (name, _) => return Err(format!("a lockfile has no `{name}` table")),
        }
    }
    Ok(out)
}

/// What changed from `before` (the lockfile's) to `now` (the program's): each a line, and
/// whether it is one an audit stops at, a capability or C code. A mod is matched by name.
pub fn changes(before: &[Locked], now: &[Locked]) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    for m in now {
        let shown = match &m.version {
            Some(v) => format!("`{}` {v}", m.name),
            None => format!("`{}`", m.name),
        };
        let Some(old) = before.iter().find(|o| o.name == m.name) else {
            let caps = if m.capabilities.is_empty() {
                String::new()
            } else {
                format!(", using {}", ticked(&m.capabilities))
            };
            out.push((
                format!("{shown} is new{caps}"),
                !m.capabilities.is_empty() || !m.c.is_empty(),
            ));
            for c in &m.c {
                out.push((
                    format!("{shown} has C code `{}` from {}", c.name, c.source),
                    true,
                ));
            }
            continue;
        };
        let added: Vec<String> = m
            .capabilities
            .iter()
            .filter(|c| !old.capabilities.contains(c))
            .cloned()
            .collect();
        if !added.is_empty() {
            out.push((format!("{shown} now uses {}", ticked(&added)), true));
        }
        let dropped: Vec<String> = old
            .capabilities
            .iter()
            .filter(|c| !m.capabilities.contains(c))
            .cloned()
            .collect();
        if !dropped.is_empty() {
            out.push((
                format!("{shown} no longer uses {}", ticked(&dropped)),
                false,
            ));
        }
        for c in &m.c {
            match old.c.iter().find(|o| o.name == c.name) {
                None => out.push((
                    format!("{shown} has new C code `{}` from {}", c.name, c.source),
                    true,
                )),
                Some(o) if o.source != c.source => out.push((
                    format!(
                        "{shown}'s C code `{}` now comes from {} (was {})",
                        c.name, c.source, o.source
                    ),
                    true,
                )),
                Some(o) if o.sha256 != c.sha256 => out.push((
                    format!("{shown}'s C code `{}` changed (its SHA-256)", c.name),
                    true,
                )),
                Some(_) => {}
            }
        }
        for o in old
            .c
            .iter()
            .filter(|o| !m.c.iter().any(|c| c.name == o.name))
        {
            out.push((format!("{shown} no longer has C code `{}`", o.name), false));
        }
        if old.version != m.version {
            out.push((
                format!(
                    "`{}` is now version {} (was {})",
                    m.name,
                    m.version.as_deref().unwrap_or("none"),
                    old.version.as_deref().unwrap_or("none")
                ),
                false,
            ));
        }
        if old.tree != m.tree {
            out.push((format!("{shown}'s sources changed"), false));
        }
    }
    for o in before
        .iter()
        .filter(|o| !now.iter().any(|m| m.name == o.name))
    {
        out.push((
            format!("`{}` is no longer a mod of the program", o.name),
            false,
        ));
    }
    out
}

/// `a`, `b` and `c`, each in backticks.
fn ticked(xs: &[String]) -> String {
    let t: Vec<String> = xs.iter().map(|x| format!("`{x}`")).collect();
    match t.as_slice() {
        [] => String::new(),
        [one] => one.clone(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    }
}
