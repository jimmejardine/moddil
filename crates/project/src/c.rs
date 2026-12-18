//! A mod's C code (`ffi.c.1`): its manifest's `[[c]]` tables, each one **part**. A part has a
//! root, where its files are: a pinned archive fetched into the cache (`url`, `sha256`, `strip`),
//! a directory beside the manifest (`path`), or the mod's own directory. It is made into static
//! libraries one way: by its own CMake (`build = "cmake"`), compiled from its `sources`, or built
//! already (`static_libs`). Its paths are relative to its root; `{name}` at the start of one
//! names an earlier part's root (for its headers). A fetched part is fetched when its C is
//! built, not when the manifest is read ([`CPart::fetched`]).

use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};

use moddil_syntax::target::{Os, Pred, Target};

use crate::fetch;
use crate::manifest::{Table, Value};

/// One part of a mod's C code: a `[[c]]` table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CPart {
    /// Its name, unique in the mod; `{name}` names its root in a later part's paths.
    pub name: String,
    /// Where its files are.
    pub origin: Origin,
    /// How it is made into static libraries.
    pub build: Build,
    /// The system libraries it needs, by name.
    pub libs: Vec<String>,
    /// The targets it is for, if not all: `[[when."<pred>".c]]` (`comptime.target.1`).
    pub when: Option<Pred>,
}

/// Where a part's files are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// A directory on disk: the mod's own, or one beside its manifest (`path`).
    Dir(PathBuf),
    /// A pinned archive, fetched into the cache.
    Fetch(Fetch),
}

/// A pinned archive of C source (`url`, `sha256`, `strip`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fetch {
    /// Where it is: an `https://`, `http://` or `file://` URL.
    pub url: String,
    /// Its SHA-256, in lowercase hex.
    pub sha256: String,
    /// Its top directory, the source's root; empty for none.
    pub strip: String,
}

/// How a part is made into static libraries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Build {
    /// Compiled by moddil from its sources (`dir/*.c` names every `.c` file in `dir`).
    Sources {
        /// The source files.
        sources: Vec<PathBuf>,
        /// The include directories.
        include: Vec<PathBuf>,
        /// The definitions, `NAME` or `NAME=value`.
        defines: Vec<String>,
    },
    /// Built by its own `CMakeLists.txt`.
    CMake {
        /// Where its `CMakeLists.txt` is: its root, or `dir` under it.
        dir: PathBuf,
        /// Its options, each `NAME=value`, passed as `-DNAME=value`.
        options: Vec<String>,
        /// The targets to build; all if none.
        targets: Vec<String>,
        /// The static libraries it makes that are linked in, by name (`crypto`).
        link: Vec<String>,
    },
    /// Built already: static libraries found by name (`crypto`: `crypto.lib`, `libcrypto.a`) in
    /// `lib_dirs`.
    Prebuilt {
        /// Where they are.
        lib_dirs: Vec<PathBuf>,
        /// Their names.
        names: Vec<String>,
    },
}

impl Origin {
    /// The part's root: for a fetched one, where the cache keeps it once fetched.
    pub fn root(&self) -> PathBuf {
        match self {
            Origin::Dir(d) => d.clone(),
            Origin::Fetch(f) => fetch::root(&f.sha256, &f.strip),
        }
    }
}

impl CPart {
    /// For a part from a pinned archive, its SHA-256: what keys a CMake build of it.
    pub fn pin(&self) -> Option<&str> {
        match &self.origin {
            Origin::Fetch(f) => Some(&f.sha256),
            Origin::Dir(_) => None,
        }
    }

    /// The part with its source in place: fetched into the cache if it is from an archive not
    /// there yet, and each `dir/*.c` source made the `.c` files in `dir`. Parts are fetched in
    /// order, so one whose paths name an earlier part's root finds it there.
    ///
    /// # Errors
    ///
    /// Why the source could not be fetched, or a file the part names is not there.
    pub fn fetched(&self) -> Result<CPart, String> {
        if let Origin::Fetch(f) = &self.origin {
            fetch::source(&f.url, &f.sha256, &f.strip)?;
        }
        let mut part = self.clone();
        match &mut part.build {
            Build::Sources { sources, .. } => {
                let mut found = Vec::new();
                for s in sources.iter() {
                    if s.file_name().is_some_and(|n| n == "*.c") {
                        let d = s.parent().unwrap_or(Path::new("."));
                        let cs = c_files(d);
                        if cs.is_empty() {
                            return Err(format!("there is no `.c` file in {}", d.display()));
                        }
                        found.extend(cs);
                    } else if s.is_file() {
                        found.push(s.clone());
                    } else {
                        return Err(format!("there is no file {}", s.display()));
                    }
                }
                *sources = found;
            }
            Build::CMake { dir, .. } => {
                if !dir.join("CMakeLists.txt").is_file() {
                    return Err(format!("there is no `CMakeLists.txt` in {}", dir.display()));
                }
            }
            Build::Prebuilt { .. } => {
                self.static_libs(Target::host().os)?;
            }
        }
        Ok(part)
    }

    /// For a part built already, its static libraries for `os`: each name found in its
    /// `lib_dirs`, as that OS names a static library's file.
    ///
    /// # Errors
    ///
    /// A library that is in none of them.
    pub fn static_libs(&self, os: Os) -> Result<Vec<PathBuf>, String> {
        let Build::Prebuilt { lib_dirs, names } = &self.build else {
            return Ok(Vec::new());
        };
        names
            .iter()
            .map(|n| {
                let file = lib_file(n, os);
                lib_dirs
                    .iter()
                    .map(|d| d.join(&file))
                    .find(|p| p.is_file())
                    .ok_or_else(|| format!("there is no `{file}` in `lib_dirs`"))
            })
            .collect()
    }
}

/// A static library's file name on `os`.
fn lib_file(name: &str, os: Os) -> String {
    if os == Os::Windows {
        format!("{name}.lib")
    } else {
        format!("lib{name}.a")
    }
}

/// The `.c` files in `d`, sorted.
fn c_files(d: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = fs::read_dir(d)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|f| f.extension().is_some_and(|x| x == "c"))
        .collect();
    found.sort();
    found
}

/// The keys a part may have, for the message about one it may not.
const KEYS: &str = "`name`; `url`, `sha256` and `strip`, or `path`; `build = \"cmake\"` with `dir`, \
                    `options`, `targets` and `link`, or `sources`, `include` and `defines`, or \
                    `lib_dirs` and `static_libs`; and `libs`";

/// A problem with a part: where in the manifest, and what.
pub(crate) type PartProblem = (Range<usize>, String);

/// The parts `tables` (each a `[[c]]`, with the targets it is for if not all) describe, for a
/// mod whose manifest is in `dir`, and the problems with them. Local files are checked here; a
/// fetched part's, when it is fetched.
pub(crate) fn parts(
    tables: &[(&Table, Option<Pred>)],
    dir: &Path,
) -> (Vec<CPart>, Vec<PartProblem>) {
    let mut out: Vec<CPart> = Vec::new();
    let mut problems: Vec<PartProblem> = Vec::new();
    // Each part's root, and whether it is fetched (its files checked later), by name.
    let mut roots: Vec<(String, PathBuf, bool)> = Vec::new();
    for (t, when) in tables {
        let mut problem = |range: &Range<usize>, why: String| problems.push((range.clone(), why));
        let str_of = |k: &str| {
            t.pairs.iter().find_map(|p| match (&p.value, p.key == k) {
                (Value::Str(s), true) => Some(s.clone()),
                _ => None,
            })
        };
        let list_of = |k: &str| -> Vec<String> {
            t.pairs
                .iter()
                .find_map(|p| match (&p.value, p.key == k) {
                    (Value::Array(xs), true) => Some(xs.clone()),
                    _ => None,
                })
                .unwrap_or_default()
        };
        for p in &t.pairs {
            let ok = matches!(
                (p.key.as_str(), &p.value),
                (
                    "name" | "url" | "sha256" | "strip" | "path" | "build" | "dir",
                    Value::Str(_)
                ) | (
                    "options"
                        | "targets"
                        | "link"
                        | "sources"
                        | "include"
                        | "defines"
                        | "lib_dirs"
                        | "static_libs"
                        | "libs",
                    Value::Array(_),
                )
            );
            if !ok {
                problem(
                    &p.range,
                    format!("a `[[c]]` part has {KEYS}: not `{}` as written", p.key),
                );
            }
        }
        let Some(name) = str_of("name") else {
            problem(&t.range, "a `[[c]]` part has a `name`".to_string());
            continue;
        };
        if roots.iter().any(|(n, _, _)| *n == name) {
            problem(&t.range, format!("two `[[c]]` parts are named `{name}`"));
            continue;
        }
        // Where its files are.
        let origin = match (str_of("url"), str_of("sha256"), str_of("path")) {
            (Some(_), _, Some(_)) => {
                problem(
                    &t.range,
                    format!("part `{name}` has a `url` and a `path`: it is one or the other"),
                );
                continue;
            }
            (Some(url), Some(sha), None) => {
                let sha256 = sha.to_ascii_lowercase();
                if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
                    problem(&t.range, format!("`sha256` is 64 hex digits, not `{sha}`"));
                    continue;
                }
                // A path without a scheme is an archive beside the manifest.
                let url = if url.contains("://") {
                    url
                } else {
                    let at = dir.join(&url).display().to_string().replace('\\', "/");
                    format!("file:///{}", at.trim_start_matches('/'))
                };
                Origin::Fetch(Fetch {
                    url,
                    sha256,
                    strip: str_of("strip").unwrap_or_default(),
                })
            }
            (Some(_), None, None) => {
                problem(
                    &t.range,
                    format!("part `{name}` has a `url` without its `sha256`"),
                );
                continue;
            }
            (None, _, Some(p)) => {
                let d = dir.join(p);
                if !d.is_dir() {
                    problem(&t.range, format!("there is no directory `{}`", d.display()));
                }
                Origin::Dir(d)
            }
            (None, _, None) => Origin::Dir(dir.to_path_buf()),
        };
        let root = origin.root();
        let fetched_root = matches!(origin, Origin::Fetch(_));
        // A path of this part: under its root, or under an earlier part's (`{name}/…`); and
        // whether it is in a fetched source, so checked when that is fetched.
        let resolve = |s: &str| -> Result<(PathBuf, bool), String> {
            if let Some(rest) = s.strip_prefix('{') {
                let Some((other, rest)) = rest.split_once('}') else {
                    return Err(format!("`{s}`: `{{` starts a part's name, which `}}` ends"));
                };
                let Some((_, r, fetched)) = roots.iter().find(|(n, _, _)| n == other) else {
                    return Err(format!("`{s}`: there is no earlier part `{other}`"));
                };
                return Ok((r.join(rest.trim_start_matches(['/', '\\'])), *fetched));
            }
            Ok((root.join(s), fetched_root))
        };
        let paths = |k: &str, problems: &mut Vec<PartProblem>| -> Vec<(PathBuf, bool)> {
            list_of(k)
                .iter()
                .filter_map(|s| match resolve(s) {
                    Ok(p) => Some(p),
                    Err(why) => {
                        problems.push((t.range.clone(), why));
                        None
                    }
                })
                .collect()
        };
        let has = |k: &str| t.pairs.iter().any(|p| p.key == k);
        let cmake = str_of("build");
        let ways = [cmake.is_some(), has("sources"), has("static_libs")]
            .iter()
            .filter(|w| **w)
            .count();
        if ways != 1 {
            problems.push((
                t.range.clone(),
                format!(
                    "part `{name}` is made one way: `build = \"cmake\"`, `sources` (compiled by \
                     moddil) or `static_libs` (built already)"
                ),
            ));
            continue;
        }
        let build = if let Some(b) = cmake {
            if b != "cmake" {
                problems.push((
                    t.range.clone(),
                    format!("`build` is `\"cmake\"`, not `\"{b}\"`"),
                ));
                continue;
            }
            let (cm_dir, fetched) = match str_of("dir") {
                Some(d) => match resolve(&d) {
                    Ok(p) => p,
                    Err(why) => {
                        problems.push((t.range.clone(), why));
                        continue;
                    }
                },
                None => (root.clone(), fetched_root),
            };
            if !fetched && !cm_dir.join("CMakeLists.txt").is_file() {
                problems.push((
                    t.range.clone(),
                    format!("there is no `CMakeLists.txt` in `{}`", cm_dir.display()),
                ));
            }
            Build::CMake {
                dir: cm_dir,
                options: list_of("options"),
                targets: list_of("targets"),
                link: list_of("link"),
            }
        } else if has("sources") {
            let mut sources = Vec::new();
            for (s, fetched) in paths("sources", &mut problems) {
                if !fetched {
                    let ok = if s.file_name().is_some_and(|n| n == "*.c") {
                        !c_files(s.parent().unwrap_or(Path::new("."))).is_empty()
                    } else {
                        s.is_file()
                    };
                    if !ok {
                        problems.push((
                            t.range.clone(),
                            format!("there is no file `{}`", s.display()),
                        ));
                    }
                }
                sources.push(s);
            }
            Build::Sources {
                sources,
                include: paths("include", &mut problems)
                    .into_iter()
                    .map(|(p, _)| p)
                    .collect(),
                defines: list_of("defines"),
            }
        } else {
            let dirs = paths("lib_dirs", &mut problems);
            let local = dirs.iter().all(|(_, f)| !f);
            let b = Build::Prebuilt {
                lib_dirs: dirs.into_iter().map(|(p, _)| p).collect(),
                names: list_of("static_libs"),
            };
            if local {
                let part = CPart {
                    name: name.clone(),
                    origin: origin.clone(),
                    build: b.clone(),
                    libs: Vec::new(),
                    when: None,
                };
                if let Err(why) = part.static_libs(Target::host().os) {
                    problems.push((t.range.clone(), why));
                }
            }
            b
        };
        roots.push((name.clone(), root, fetched_root));
        out.push(CPart {
            name,
            origin,
            build,
            libs: list_of("libs"),
            when: when.clone(),
        });
    }
    (out, problems)
}
