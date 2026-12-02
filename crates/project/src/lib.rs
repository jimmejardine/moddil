//! Reads a Moddil program from disk (`modules.md`): a single file, or a mod's directory with its
//! manifest (`moddil.toml`), its module tree and the mods it depends on by path. The result is
//! plain data that the compiler and the reference interpreter both take. See this crate's
//! `README.md`.
//!
//! - **The file tree is the module tree.** Every `.moddil` file under the mod's source directory
//!   is a module: the library root (`[lib] root`, by default `src/lib.moddil`) is the root module,
//!   and `src/book/levels.moddil` is `book::levels`. A directory with its own manifest is another
//!   mod, and is left out.
//! - **Dependencies are by path**, and form a DAG: a cycle is a problem (E0705).

use std::collections::HashMap;
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};

mod fetch;
mod manifest;

pub use fetch::cache_dir;

use manifest::{Table, Value};

/// The manifest's file name.
pub const MANIFEST: &str = "moddil.toml";

/// The only edition there is.
pub const EDITION: &str = "2027";

/// A program on disk: its files and its mods. The first mod is the one being built.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Project {
    /// The files, each a module of a mod.
    pub files: Vec<File>,
    /// The mods.
    pub mods: Vec<Mod>,
}

/// A source file of a project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    /// Its path on disk.
    pub path: PathBuf,
    /// Its path as shown in messages: relative to the root mod's directory, with `/`.
    pub display: String,
    /// Its text, with `\r\n` line ends made `\n`.
    pub text: String,
    /// The mod it belongs to, by index.
    pub mod_: u32,
    /// Its module path in the mod: empty for the root module.
    pub module: Vec<String>,
    /// Whether it is an executable's main module.
    pub exe: bool,
}

/// A mod of a project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mod {
    /// Its name.
    pub name: String,
    /// The mods it depends on: the name it calls each by, and the mod's index.
    pub deps: Vec<(String, u32)>,
    /// Its manifest, if it has one (a single file has none).
    pub manifest: Option<PathBuf>,
    /// Whether its manifest says `stub = true`: its functions may be signatures only
    /// (`mod.stub.1`).
    pub stub: bool,
    /// Whether its manifest declares the `unsafe` capability, so its code may use `unsafe`
    /// blocks (`mod.caps.1`).
    pub unsafe_ok: bool,
    /// Whether its manifest declares the `os` capability, so its code may name `core::os`
    /// (`os.cap.1`).
    pub os_ok: bool,
    /// Its C code, from its manifest's `[c]` table (`ffi.c.1`), with paths resolved.
    pub c: Option<CTable>,
    /// Its version, from its manifest's `[mod] version` (`mod.1`), if it gives one.
    pub version: Option<String>,
    /// What its executables' `[[exe]] runtime` says they run on (`task.runtime.1`): `sim` or
    /// `parallel`, if it says.
    pub runtime: Option<String>,
    /// What their `[[exe]] threads` says: `one` for a one-thread build, or `many`, if it says.
    pub threads: Option<String>,
    /// Its components' recorded contracts (`dist.contract.1`): each `contracts/<component>.json`
    /// beside its manifest, by the component's name (`shop.api` for `shop::api`), with its text.
    pub contracts: Vec<(String, String)>,
}

/// What a manifest's `[mod]` table says.
#[derive(Default)]
struct ModSection {
    name: String,
    stub: bool,
    unsafe_ok: bool,
    os_ok: bool,
    version: Option<String>,
}

/// A mod's `[c]` table: the C sources compiled with it, the directories their headers are in,
/// the preprocessor definitions (`NAME` or `NAME=value`) and the system libraries it links.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CTable {
    /// The sources, each a file (`dir/*.c` names every `.c` file in `dir`).
    pub sources: Vec<PathBuf>,
    /// The include directories.
    pub include: Vec<PathBuf>,
    /// The definitions, as written.
    pub defines: Vec<String>,
    /// The system libraries, by name.
    pub libs: Vec<String>,
    /// Static libraries built already, linked in: each found by name (`crypto`: `crypto.lib`,
    /// `libcrypto.a`) in `lib_dirs`.
    pub static_libs: Vec<PathBuf>,
    /// A CMake project built with the mod, by its own `CMakeLists.txt` (`[c.cmake]`).
    pub cmake: Option<CMakeTable>,
    /// The source `{src}` names (`[c.fetch]`): fetched by [`CTable::fetched`], when the C code
    /// is built, not when the manifest is read, so a program that never calls the mod's C does
    /// not fetch it.
    pub fetch: Option<Fetch>,
}

/// A mod's `[c.fetch]` table (`ffi.c.1`): an archive of C source, pinned by its SHA-256.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fetch {
    /// Where it is: an `https://`, `http://` or `file://` URL.
    pub url: String,
    /// Its SHA-256, in lowercase hex.
    pub sha256: String,
    /// Its top directory, the source's root; empty for none.
    pub strip: String,
}

impl CTable {
    /// The table with its fetched source in place: fetched into the cache if it is not there
    /// yet, and each `{src}/dir/*.c` source made the `.c` files in that directory.
    ///
    /// # Errors
    ///
    /// Why the source could not be fetched, or a source it names is not in it.
    pub fn fetched(&self) -> Result<CTable, String> {
        let mut c = self.clone();
        let Some(f) = &self.fetch else {
            return Ok(c);
        };
        let root = fetch::source(&f.url, &f.sha256, &f.strip)?;
        c.sources.clear();
        for s in &self.sources {
            if !s.starts_with(&root) {
                c.sources.push(s.clone());
            } else if s.file_name().is_some_and(|n| n == "*.c") {
                let d = s.parent().unwrap_or(&root);
                let mut found: Vec<PathBuf> = fs::read_dir(d)
                    .into_iter()
                    .flatten()
                    .filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| p.extension().is_some_and(|x| x == "c"))
                    .collect();
                if found.is_empty() {
                    return Err(format!("there is no `.c` file in {}", d.display()));
                }
                found.sort();
                c.sources.extend(found);
            } else if s.is_file() {
                c.sources.push(s.clone());
            } else {
                return Err(format!("the fetched source has no file {}", s.display()));
            }
        }
        if let Some(cm) = &c.cmake
            && !cm.dir.join("CMakeLists.txt").is_file()
        {
            return Err(format!(
                "there is no `CMakeLists.txt` in {}",
                cm.dir.display()
            ));
        }
        Ok(c)
    }
}

/// A mod's `[c.cmake]` table (`ffi.c.1`): a CMake project, built by moddil with its own
/// `CMakeLists.txt` into the cache, and the static libraries of it that are linked in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CMakeTable {
    /// The project's directory: where its `CMakeLists.txt` is.
    pub dir: PathBuf,
    /// Its options, each `NAME=value`, passed as `-DNAME=value`.
    pub options: Vec<String>,
    /// The targets to build; all of them if none.
    pub targets: Vec<String>,
    /// The static libraries it makes that are linked in, by name (`crypto`).
    pub link: Vec<String>,
    /// For a project in a fetched source (`dir` under `{src}`): the archive's SHA-256, which
    /// keys its build in place of its files.
    pub pinned: Option<String>,
}

/// A problem reading a project: a manifest that is wrong, or a file that cannot be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    /// The code: `E0704` (an invalid manifest) or `E0705` (a dependency cycle).
    pub code: &'static str,
    /// The file it is in, as shown in messages.
    pub display: String,
    /// The file's path on disk, and its text, if it could be read.
    pub path: PathBuf,
    /// The file's text, if it could be read (to show the problem in it).
    pub text: String,
    /// Where in the text, as a byte range (empty if nowhere in particular).
    pub range: Range<usize>,
    /// What is wrong.
    pub message: String,
}

/// The recorded contracts in `dir`'s `contracts/` directory, sorted by name: each `.json` file's
/// stem and text.
fn contracts(dir: &Path) -> Vec<(String, String)> {
    let Ok(entries) = fs::read_dir(dir.join("contracts")) else {
        return Vec::new();
    };
    let mut out: Vec<(String, String)> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| {
            let name = p.file_stem()?.to_str()?.to_string();
            let text = fs::read_to_string(&p).ok()?.replace("\r\n", "\n");
            Some((name, text))
        })
        .collect();
    out.sort();
    out
}

/// Reads the program at `path`: a `.moddil` file, which is a program of one module, or a
/// directory with a `moddil.toml`.
///
/// # Errors
///
/// The problems found, if the program cannot be read.
pub fn load(path: &Path) -> Result<Project, Vec<Problem>> {
    if path.is_dir() {
        let mut l = Loader {
            base: path.to_path_buf(),
            project: Project::default(),
            loaded: HashMap::new(),
            stack: Vec::new(),
            problems: Vec::new(),
        };
        l.load_mod(path, None);
        return if l.problems.is_empty() {
            Ok(l.project)
        } else {
            Err(l.problems)
        };
    }
    let display = path.display().to_string().replace('\\', "/");
    match fs::read_to_string(path) {
        Ok(text) => Ok(Project {
            files: vec![File {
                path: path.to_path_buf(),
                display,
                text: text.replace("\r\n", "\n"),
                mod_: 0,
                module: Vec::new(),
                exe: false,
            }],
            mods: vec![Mod {
                name: String::new(),
                deps: Vec::new(),
                manifest: None,
                stub: false,
                unsafe_ok: false,
                os_ok: false,
                c: None,
                version: None,
                runtime: None,
                threads: None,
                contracts: Vec::new(),
            }],
        }),
        Err(e) => Err(vec![Problem {
            code: "E0704",
            display,
            path: path.to_path_buf(),
            text: String::new(),
            range: 0..0,
            message: format!("cannot read the file: {e}"),
        }]),
    }
}

struct Loader {
    /// The root mod's directory, which paths are shown relative to.
    base: PathBuf,
    project: Project,
    /// The mods read so far, by their directory.
    loaded: HashMap<PathBuf, u32>,
    /// The mods being read, outermost first, to find cycles.
    stack: Vec<PathBuf>,
    problems: Vec<Problem>,
}

impl Loader {
    fn display(&self, p: &Path) -> String {
        let rel = p.strip_prefix(&self.base).unwrap_or(p);
        let s = rel.display().to_string().replace('\\', "/");
        s.trim_start_matches("./").to_string()
    }

    fn problem(
        &mut self,
        code: &'static str,
        path: &Path,
        text: &str,
        range: Range<usize>,
        message: String,
    ) {
        self.problems.push(Problem {
            code,
            display: self.display(path),
            path: path.to_path_buf(),
            text: text.to_string(),
            range,
            message,
        });
    }

    /// Reads the mod in `dir` and those it depends on; its index. `from` is the dependency line
    /// that names it (the manifest, its text and the line's range), for a cycle.
    fn load_mod(&mut self, dir: &Path, from: Option<(&Path, &str, Range<usize>)>) -> Option<u32> {
        let key = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        if self.stack.contains(&key) {
            if let Some((m, text, range)) = from {
                let names: Vec<String> = self
                    .stack
                    .iter()
                    .skip_while(|p| **p != key)
                    .filter_map(|p| self.loaded.get(p))
                    .map(|&i| self.project.mods[i as usize].name.clone())
                    .collect();
                self.problem(
                    "E0705",
                    m,
                    text,
                    range,
                    format!(
                        "mods depend on each other in a cycle ({} and back): mods form a DAG",
                        names.join(" → ")
                    ),
                );
            }
            return None;
        }
        if let Some(&i) = self.loaded.get(&key) {
            return Some(i);
        }
        let manifest = dir.join(MANIFEST);
        let text = match fs::read_to_string(&manifest) {
            Ok(t) => t.replace("\r\n", "\n"),
            Err(e) => {
                let (m, t, r) = from.map_or((manifest.as_path(), "", 0..0), |(m, t, r)| (m, t, r));
                let m = m.to_path_buf();
                let t = t.to_string();
                self.problem(
                    "E0704",
                    &m,
                    &t,
                    r,
                    format!("cannot read `{}`: {e}", self.display(&manifest)),
                );
                return None;
            }
        };
        let tables = match manifest::parse(&text) {
            Ok(t) => t,
            Err((range, message)) => {
                self.problem("E0704", &manifest, &text, range, message);
                return None;
            }
        };
        let index = self.project.mods.len() as u32;
        self.loaded.insert(key.clone(), index);
        self.stack.push(key);
        self.project.mods.push(Mod {
            name: String::new(),
            deps: Vec::new(),
            manifest: Some(manifest.clone()),
            stub: false,
            unsafe_ok: false,
            os_ok: false,
            c: None,
            version: None,
            runtime: None,
            threads: None,
            contracts: Vec::new(),
        });
        let m = Manifest {
            path: &manifest,
            text: &text,
            tables: &tables,
        };
        let section = self.mod_section(&m);
        let this = &mut self.project.mods[index as usize];
        this.name = section.name;
        this.stub = section.stub;
        this.unsafe_ok = section.unsafe_ok;
        this.os_ok = section.os_ok;
        this.version = section.version;
        this.contracts = contracts(dir);
        self.project.mods[index as usize].c = self.c_table(&m, dir);
        let (src_dir, root) = self.lib_root(&m, dir);
        let exes = self.exes(&m, dir, index);
        self.module_tree(dir, &src_dir, root.as_deref(), &exes, index);
        let mut deps = Vec::new();
        for t in tables.iter().filter(|t| t.name == "dependencies") {
            for p in &t.pairs {
                let path = match &p.value {
                    Value::Table(kv) => {
                        kv.iter().find(|(k, _)| k == "path").map(|(_, v)| v.clone())
                    }
                    Value::Str(_) | Value::Bool(_) | Value::Array(_) => None,
                };
                let Some(path) = path else {
                    self.problem(
                        "E0704",
                        &manifest,
                        &text,
                        p.range.clone(),
                        "a dependency names its directory: `name = { path = \"../name\" }`"
                            .to_string(),
                    );
                    continue;
                };
                if !is_name(&p.key) {
                    self.problem(
                        "E0704",
                        &manifest,
                        &text,
                        p.range.clone(),
                        format!("`{}` is not a name a path can start with", p.key),
                    );
                    continue;
                }
                if let Some(d) =
                    self.load_mod(&dir.join(&path), Some((&manifest, &text, p.range.clone())))
                {
                    deps.push((p.key.clone(), d));
                }
            }
        }
        self.project.mods[index as usize].deps = deps;
        self.stack.pop();
        Some(index)
    }

    /// `[mod]`: the mod's name, its edition, which must be 2027, whether it is a stub, its
    /// capabilities, and its version.
    fn mod_section(&mut self, m: &Manifest) -> ModSection {
        for t in m.tables {
            if !matches!(
                t.name.as_str(),
                "" | "mod" | "lib" | "exe" | "dependencies" | "c" | "c.fetch" | "c.cmake"
            ) {
                self.problem(
                    "E0704",
                    m.path,
                    m.text,
                    t.range.clone(),
                    format!("there is no table `{}` in a manifest yet", t.name),
                );
            }
        }
        let Some(t) = m.table("mod") else {
            self.problem(
                "E0704",
                m.path,
                m.text,
                0..0,
                "a manifest has a `[mod]` table".to_string(),
            );
            return ModSection::default();
        };
        let mut out = ModSection::default();
        for p in &t.pairs {
            match (p.key.as_str(), &p.value) {
                ("name", Value::Str(s)) => out.name = s.clone(),
                ("stub", Value::Bool(b)) => out.stub = *b,
                // The capabilities the mod may use (`mod.caps.1`); `unsafe` and `os` are checked.
                ("capabilities", Value::Array(caps)) => {
                    out.unsafe_ok = caps.iter().any(|c| c == "unsafe");
                    out.os_ok = caps.iter().any(|c| c == "os");
                }
                // Three numbers, as packages are versioned (`1.4.0`).
                ("version", Value::Str(v))
                    if v.split('.').count() == 3
                        && v.split('.')
                            .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) =>
                {
                    out.version = Some(v.clone());
                }
                ("version", _) => self.problem(
                    "E0704",
                    m.path,
                    m.text,
                    p.range.clone(),
                    "a version is three numbers: `version = \"1.4.0\"`".to_string(),
                ),
                ("edition", Value::Str(s)) if s == EDITION => {}
                ("edition", _) => self.problem(
                    "E0704",
                    m.path,
                    m.text,
                    p.range.clone(),
                    format!("the edition is \"{EDITION}\", the only one there is"),
                ),
                _ => self.problem(
                    "E0704",
                    m.path,
                    m.text,
                    p.range.clone(),
                    format!("`[mod]` has no `{}`", p.key),
                ),
            }
        }
        if out.name.is_empty() {
            self.problem(
                "E0704",
                m.path,
                m.text,
                t.range.clone(),
                "a mod has a `name`".to_string(),
            );
        }
        out
    }

    /// `[c]`: the mod's C code (`ffi.c.1`), its paths relative to the manifest's directory.
    fn c_table(&mut self, m: &Manifest, dir: &Path) -> Option<CTable> {
        if m.table("c").is_none() && m.table("c.cmake").is_none() {
            return None;
        }
        let empty = Table {
            name: "c".to_string(),
            array: false,
            range: 0..0,
            pairs: Vec::new(),
        };
        let t = m.table("c").unwrap_or(&empty);
        let mut c = CTable::default();
        let mut lib_dirs: Vec<PathBuf> = Vec::new();
        let mut static_names: Vec<String> = Vec::new();
        // The fetched source's root, which `{src}` names in its paths (`ffi.c.1`).
        let fetched = self.c_fetch(m, dir);
        let src = fetched.as_ref().map(|f| fetch::root(&f.sha256, &f.strip));
        c.fetch = fetched.clone();
        let path = |s: &str| -> Option<PathBuf> {
            match s.strip_prefix("{src}") {
                Some(rest) => src
                    .as_ref()
                    .map(|r| r.join(rest.trim_start_matches(['/', '\\']))),
                None => Some(dir.join(s)),
            }
        };
        if src.is_none()
            && t.pairs.iter().any(|p| match &p.value {
                Value::Array(xs) => xs.iter().any(|x| x.starts_with("{src}")),
                _ => false,
            })
            && m.table("c.fetch").is_none()
        {
            self.problem(
                "E0704",
                m.path,
                m.text,
                t.range.clone(),
                "`{src}` names a fetched source's root: give `[c.fetch]` its `url` and `sha256`"
                    .to_string(),
            );
            return Some(c);
        }
        for p in &t.pairs {
            let Value::Array(items) = &p.value else {
                self.problem(
                    "E0704",
                    m.path,
                    m.text,
                    p.range.clone(),
                    format!("`[c]` `{}` is a list of strings", p.key),
                );
                continue;
            };
            match p.key.as_str() {
                "sources" => {
                    for s in items {
                        let Some(f) = path(s) else {
                            continue;
                        };
                        // In the fetched source: checked when it is fetched.
                        if s.starts_with("{src}") {
                            c.sources.push(f);
                            continue;
                        }
                        match s.strip_suffix("/*.c") {
                            Some(d) => {
                                let mut found: Vec<PathBuf> =
                                    fs::read_dir(path(d).unwrap_or_default())
                                        .into_iter()
                                        .flatten()
                                        .filter_map(|e| e.ok().map(|e| e.path()))
                                        .filter(|f| f.extension().is_some_and(|x| x == "c"))
                                        .collect();
                                found.sort();
                                if found.is_empty() {
                                    self.problem(
                                        "E0704",
                                        m.path,
                                        m.text,
                                        p.range.clone(),
                                        format!("there is no `.c` file in `{d}`"),
                                    );
                                }
                                c.sources.extend(found);
                            }
                            None => {
                                let f = path(s).unwrap_or_default();
                                if !f.is_file() {
                                    self.problem(
                                        "E0704",
                                        m.path,
                                        m.text,
                                        p.range.clone(),
                                        format!("there is no file `{s}`"),
                                    );
                                }
                                c.sources.push(f);
                            }
                        }
                    }
                }
                "include" => c.include.extend(items.iter().filter_map(|s| path(s))),
                "lib_dirs" => lib_dirs.extend(items.iter().filter_map(|s| path(s))),
                "static_libs" => static_names.extend(items.iter().cloned()),
                "defines" => c.defines.extend(items.iter().cloned()),
                "libs" => c.libs.extend(items.iter().cloned()),
                k => self.problem(
                    "E0704",
                    m.path,
                    m.text,
                    p.range.clone(),
                    format!(
                        "`[c]` has no `{k}`: it has `sources`, `include`, `defines`, `libs`, \
                         `lib_dirs` and `static_libs`"
                    ),
                ),
            }
        }
        // Each prebuilt static library, found in `lib_dirs` by its platform's name.
        for n in static_names {
            let file = if cfg!(windows) {
                format!("{n}.lib")
            } else {
                format!("lib{n}.a")
            };
            match lib_dirs.iter().map(|d| d.join(&file)).find(|p| p.is_file()) {
                Some(p) => c.static_libs.push(p),
                None => self.problem(
                    "E0704",
                    m.path,
                    m.text,
                    t.range.clone(),
                    format!("there is no `{file}` in `lib_dirs`"),
                ),
            }
        }
        if let Some(cm) = m.table("c.cmake") {
            let mut table = CMakeTable::default();
            for p in &cm.pairs {
                match (p.key.as_str(), &p.value) {
                    ("dir", Value::Str(s)) => {
                        table.dir = path(s).unwrap_or_default();
                        if s.starts_with("{src}") {
                            table.pinned = fetched.as_ref().map(|f| f.sha256.clone());
                        }
                    }
                    ("options", Value::Array(xs)) => table.options = xs.clone(),
                    ("targets", Value::Array(xs)) => table.targets = xs.clone(),
                    ("link", Value::Array(xs)) => table.link = xs.clone(),
                    (k, _) => self.problem(
                        "E0704",
                        m.path,
                        m.text,
                        p.range.clone(),
                        format!(
                            "`[c.cmake]` has `dir` (a string), and `options`, `targets` and \
                             `link` (lists of strings): not `{k}` as written"
                        ),
                    ),
                }
            }
            if table.pinned.is_none() && !table.dir.join("CMakeLists.txt").is_file() {
                self.problem(
                    "E0704",
                    m.path,
                    m.text,
                    cm.range.clone(),
                    format!("there is no `CMakeLists.txt` in `{}`", table.dir.display()),
                );
            }
            c.cmake = Some(table);
        }
        Some(c)
    }

    /// `[c.fetch]` (`ffi.c.1`): the root of the C source it fetches (`url`, or a path
    /// beside the manifest, `sha256` and the archive's top directory, `strip`), fetched into the
    /// cache the first time; `None` if
    /// there is none, or it could not be fetched (a problem says why).
    fn c_fetch(&mut self, m: &Manifest, dir: &Path) -> Option<Fetch> {
        let t = m.table("c.fetch")?;
        let (mut url, mut sha, mut strip) = (None, None, String::new());
        for p in &t.pairs {
            match (p.key.as_str(), &p.value) {
                ("url", Value::Str(s)) => url = Some(s.clone()),
                ("sha256", Value::Str(s)) => sha = Some(s.clone()),
                ("strip", Value::Str(s)) => strip = s.clone(),
                (k, _) => self.problem(
                    "E0704",
                    m.path,
                    m.text,
                    p.range.clone(),
                    format!(
                        "`[c.fetch]` has `url`, `sha256` and `strip`, each a string: not `{k}` as \
                         written"
                    ),
                ),
            }
        }
        let (Some(url), Some(sha)) = (url, sha) else {
            self.problem(
                "E0704",
                m.path,
                m.text,
                t.range.clone(),
                "`[c.fetch]` needs a `url` and its `sha256`".to_string(),
            );
            return None;
        };
        // A path without a scheme is an archive beside the manifest.
        let url = if url.contains("://") {
            url
        } else {
            let at = dir.join(&url).display().to_string().replace('\\', "/");
            format!("file:///{}", at.trim_start_matches('/'))
        };
        let sha256 = sha.to_ascii_lowercase();
        if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            self.problem(
                "E0704",
                m.path,
                m.text,
                t.range.clone(),
                format!("`sha256` is 64 hex digits, not `{sha}`"),
            );
            return None;
        }
        Some(Fetch { url, sha256, strip })
    }

    /// `[lib] root`: the source directory and the root module's file, if there is a library.
    fn lib_root(&mut self, m: &Manifest, dir: &Path) -> (PathBuf, Option<PathBuf>) {
        let written = m.table("lib").and_then(|t| {
            t.pairs
                .iter()
                .find_map(|p| match (p.key.as_str(), &p.value) {
                    ("root", Value::Str(s)) => Some((s.clone(), p.range.clone())),
                    _ => None,
                })
        });
        match written {
            Some((root, range)) => {
                let path = dir.join(&root);
                if !path.is_file() {
                    self.problem(
                        "E0704",
                        m.path,
                        m.text,
                        range,
                        format!("there is no file `{root}`"),
                    );
                    return (dir.join("src"), None);
                }
                let src = path
                    .parent()
                    .map_or_else(|| dir.to_path_buf(), Path::to_path_buf);
                (src, Some(path))
            }
            None => {
                let path = dir.join("src").join("lib.moddil");
                let root = path.is_file().then_some(path);
                (dir.join("src"), root)
            }
        }
    }

    /// `[[exe]] main`: each executable's main file; and its `runtime` and `threads`, kept as mod
    /// `index`'s.
    fn exes(&mut self, m: &Manifest, dir: &Path, index: u32) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for t in m.tables.iter().filter(|t| t.name == "exe") {
            for p in &t.pairs {
                let (allowed, why): (&[&str], _) = match p.key.as_str() {
                    "runtime" => (&["sim", "parallel"], "`runtime` is \"sim\" or \"parallel\""),
                    "threads" => (&["one", "many"], "`threads` is \"one\" or \"many\""),
                    _ => continue,
                };
                match &p.value {
                    Value::Str(s) if allowed.contains(&s.as_str()) => {
                        let this = &mut self.project.mods[index as usize];
                        let slot = if p.key == "runtime" {
                            &mut this.runtime
                        } else {
                            &mut this.threads
                        };
                        *slot = Some(s.clone());
                    }
                    _ => self.problem("E0704", m.path, m.text, p.range.clone(), why.to_string()),
                }
            }
            let main = t
                .pairs
                .iter()
                .find_map(|p| match (p.key.as_str(), &p.value) {
                    ("main", Value::Str(s)) => Some((s.clone(), p.range.clone())),
                    _ => None,
                });
            match main {
                Some((main, range)) => {
                    let path = dir.join(&main);
                    if path.is_file() {
                        out.push(path);
                    } else {
                        self.problem(
                            "E0704",
                            m.path,
                            m.text,
                            range,
                            format!("there is no file `{main}`"),
                        );
                    }
                }
                None => self.problem(
                    "E0704",
                    m.path,
                    m.text,
                    t.range.clone(),
                    "an executable names its main file: `main = \"src/main.moddil\"`".to_string(),
                ),
            }
        }
        out
    }

    /// Every `.moddil` file under `src_dir` (but in directories with a manifest of their own),
    /// as a module of mod `index`.
    fn module_tree(
        &mut self,
        dir: &Path,
        src_dir: &Path,
        root: Option<&Path>,
        exes: &[PathBuf],
        index: u32,
    ) {
        let mut found = Vec::new();
        moddil_files(src_dir, true, &mut found);
        for path in found {
            let rel = path.strip_prefix(src_dir).unwrap_or(&path);
            let is_root = root.is_some_and(|r| same(r, &path));
            let module: Vec<String> = if is_root {
                Vec::new()
            } else {
                let mut parts: Vec<String> = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect();
                if let Some(last) = parts.last_mut() {
                    *last = last.trim_end_matches(".moddil").to_string();
                }
                parts
            };
            let display = self.display(&path);
            let text = match fs::read_to_string(&path) {
                Ok(t) => t.replace("\r\n", "\n"),
                Err(e) => {
                    self.problem(
                        "E0704",
                        &path,
                        "",
                        0..0,
                        format!("cannot read the file: {e}"),
                    );
                    continue;
                }
            };
            if let Some(bad) = module.iter().find(|p| !is_name(p)) {
                self.problem(
                    "E0704",
                    &path,
                    &text,
                    0..0,
                    format!("`{bad}` is not a name, so this file cannot be a module"),
                );
                continue;
            }
            let exe = exes.iter().any(|e| same(e, &path));
            self.project.files.push(File {
                path,
                display,
                text,
                mod_: index,
                module,
                exe,
            });
        }
        for e in exes {
            if !e.starts_with(src_dir) {
                let manifest = dir.join(MANIFEST);
                self.problem(
                    "E0704",
                    &manifest,
                    "",
                    0..0,
                    format!(
                        "`{}` is not under the mod's source directory",
                        self.display(e)
                    ),
                );
            }
        }
    }
}

/// A manifest being read.
struct Manifest<'a> {
    path: &'a Path,
    text: &'a str,
    tables: &'a [Table],
}

impl Manifest<'_> {
    fn table(&self, name: &str) -> Option<&Table> {
        self.tables.iter().find(|t| t.name == name)
    }
}

/// Whether `a` and `b` are the same file.
fn same(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

/// Whether `s` is a name: a letter or `_`, then letters, digits and `_`.
fn is_name(s: &str) -> bool {
    let mut cs = s.chars();
    cs.next().is_some_and(|c| c.is_alphabetic() || c == '_')
        && cs.all(|c| c.is_alphanumeric() || c == '_')
}

/// The `.moddil` files under `dir`, sorted, leaving out directories with a manifest of their own
/// (but `dir` itself, if `top`).
fn moddil_files(dir: &Path, top: bool, out: &mut Vec<PathBuf>) {
    if !top && dir.join(MANIFEST).is_file() {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            moddil_files(&p, false, out);
        } else if p.extension().is_some_and(|e| e == "moddil") {
            out.push(p);
        }
    }
}

/// This crate's version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests;

/// A topology of a mod's `topology.toml` (`dist.topology.1`): how its components are run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Topology {
    /// `single-process`, `processes` or `sim`.
    pub mode: String,
    /// Each component's name, as its module's path (`shop::api`), and its address
    /// (`127.0.0.1:8080`), for `processes`.
    pub components: Vec<(String, String)>,
    /// The simulation's seed, for `sim` (`seed = "42"`): `0` if it gives none.
    pub seed: String,
}

/// The topology `name` of `topology.toml` in `dir`: its `[topology.<name>]` table, with `mode`,
/// for `sim` a `seed`, and, for each component, `<component> = { address = "host:port" }`
/// (`shop.api` for `shop::api`).
///
/// # Errors
///
/// Why it cannot be read: no file, no such topology, or a value that is not one.
pub fn topology(dir: &Path, name: &str) -> Result<Topology, String> {
    let path = dir.join("topology.toml");
    let text = fs::read_to_string(&path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?
        .replace("\r\n", "\n");
    let tables = manifest::parse(&text).map_err(|(_, why)| format!("topology.toml: {why}"))?;
    let header = format!("topology.{name}");
    let table = tables
        .iter()
        .find(|t| t.name == header)
        .ok_or_else(|| format!("topology.toml has no topology `{name}`"))?;
    let mut mode = None;
    let mut seed = "0".to_string();
    let mut components = Vec::new();
    for pair in &table.pairs {
        match (pair.key.as_str(), &pair.value) {
            ("mode", Value::Str(m)) => mode = Some(m.clone()),
            ("seed", Value::Str(s)) if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) => {
                seed = s.clone();
            }
            (component, Value::Table(fields)) => {
                let address = fields
                    .iter()
                    .find(|(k, _)| k == "address")
                    .map(|(_, v)| v.clone())
                    .ok_or_else(|| format!("`{component}` in `{header}` has no `address`"))?;
                components.push((component.replace('.', "::"), address));
            }
            (key, _) => return Err(format!("`{key}` in `{header}` is not a topology's key")),
        }
    }
    let mode = mode.ok_or_else(|| format!("`{header}` has no `mode`"))?;
    if !["single-process", "processes", "sim"].contains(&mode.as_str()) {
        return Err(format!(
            "`{header}`'s mode is `single-process`, `processes` or `sim`, not `{mode}`"
        ));
    }
    Ok(Topology {
        mode,
        components,
        seed,
    })
}
