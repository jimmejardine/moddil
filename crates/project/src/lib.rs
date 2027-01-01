//! Reads a Moddil program from disk (`modules.md`): a single file, or a mod's directory with its
//! manifest (`moddil.toml`), its module tree and the mods it depends on by path. The result is
//! plain data that the compiler takes. See this crate's `README.md`.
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

pub mod audit;
mod c;
mod fetch;
mod manifest;

pub use c::{Build, CPart, Fetch, Origin};
pub use fetch::{cache_dir, sources_dir};

use manifest::{Table, Value};
pub use moddil_syntax::target::ConfigValue;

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

/// A mod of a project. Its default is a mod of no manifest: no name, no dependencies, and
/// nothing allowed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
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
    /// Whether its manifest declares the `ffi` capability, so it may use foreign code: declare C
    /// functions, name `core::ffi`, and have `[[c]]` parts (`mod.caps.2`).
    pub ffi_ok: bool,
    /// Whether its manifest declares the `runtime` capability, so its code may name the
    /// prelude's `__` items, which the language's runtimes are built on (`names.reserved.1`).
    pub runtime_ok: bool,
    /// Whether its manifest has `alloc = "checked"` (`alloc.checked.1`).
    pub alloc_checked: bool,
    /// Whether its manifest has `contracts = "tested"`: each of its functions with contracts is
    /// tested with values made for its parameters (`test.property.8`).
    pub contracts_tested: bool,
    /// Its C code, its manifest's `[[c]]` parts (`ffi.c.1`), with paths resolved; none if it has
    /// no C.
    pub c: Vec<CPart>,
    /// Its version, from its manifest's `[mod] version` (`mod.1`), if it gives one.
    pub version: Option<String>,
    /// What its executables' `[[exe]] runtime` says they run on (`task.runtime.1`): `sim` or
    /// `parallel`, if it says.
    pub runtime: Option<String>,
    /// What their `[[exe]] threads` says: `one` for a one-thread build, or `many`, if it says.
    pub threads: Option<String>,
    /// How many cores their `[[exe]] cores` gives the parallel runtime, if it says.
    pub cores: Option<usize>,
    /// Its components' recorded contracts (`dist.contract.1`): each `contracts/<component>.json`
    /// beside its manifest, by the component's name (`shop.api` for `shop::api`), with its text.
    pub contracts: Vec<(String, String)>,
    /// Its configuration (`comptime.config.1`).
    pub config: Config,
}

/// A mod's configuration (`comptime.config.1`): the values its manifest's `[config]` declares,
/// the configurations its `[configurations.<name>]` tables name, and the one chosen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// Each value's name and its default, in the manifest's order.
    pub defaults: Vec<(String, ConfigValue)>,
    /// Each named configuration: the values it changes.
    pub named: Vec<(String, Vec<(String, ConfigValue)>)>,
    /// The configuration chosen, if not the defaults: by the command, for the mod being built,
    /// or by that mod's manifest, for a dependency.
    pub chosen: Option<String>,
}

impl Config {
    /// The values under configuration `name`, or the defaults: `None` if it names none.
    pub fn values_of(&self, name: Option<&str>) -> Option<Vec<(String, ConfigValue)>> {
        let mut out = self.defaults.clone();
        if let Some(name) = name {
            let (_, changes) = self.named.iter().find(|(n, _)| n == name)?;
            for (k, v) in changes {
                if let Some(slot) = out.iter_mut().find(|(n, _)| n == k) {
                    slot.1 = *v;
                }
            }
        }
        Some(out)
    }

    /// The values under the configuration chosen.
    pub fn values(&self) -> Vec<(String, ConfigValue)> {
        self.values_of(self.chosen.as_deref())
            .unwrap_or_else(|| self.defaults.clone())
    }
}

impl Project {
    /// Chooses configuration `name` for the mod being built (`--configuration`).
    ///
    /// # Errors
    ///
    /// That the mod declares none of that name, and those it declares.
    pub fn configure(&mut self, name: &str) -> Result<(), String> {
        let config = &mut self.mods[0].config;
        if config.named.iter().any(|(n, _)| n == name) {
            config.chosen = Some(name.to_string());
            return Ok(());
        }
        let known: Vec<String> = config.named.iter().map(|(n, _)| format!("`{n}`")).collect();
        Err(if known.is_empty() {
            format!(
                "there is no configuration `{name}`: the manifest declares none \
                 (`[configurations.{name}]`)"
            )
        } else {
            format!(
                "there is no configuration `{name}`: the manifest declares {}",
                known.join(", ")
            )
        })
    }
}

/// What a manifest's `[mod]` table says.
#[derive(Default)]
struct ModSection {
    name: String,
    stub: bool,
    unsafe_ok: bool,
    os_ok: bool,
    ffi_ok: bool,
    runtime_ok: bool,
    alloc_checked: bool,
    contracts_tested: bool,
    version: Option<String>,
}

/// A problem reading a project: a manifest that is wrong, or a file that cannot be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    /// The code: `E0704` (an invalid manifest), `E0705` (a dependency cycle), `E0114` (a
    /// dependency or a module with a reserved name, `names.reserved.1`) or `E0232` (C code
    /// without the `ffi` capability, `mod.caps.2`).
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
            mods: vec![Mod::default()],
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
            manifest: Some(manifest.clone()),
            ..Mod::default()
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
        this.ffi_ok = section.ffi_ok;
        this.runtime_ok = section.runtime_ok;
        this.alloc_checked = section.alloc_checked;
        this.contracts_tested = section.contracts_tested;
        this.version = section.version;
        this.contracts = contracts(dir);
        let config = self.config(&m);
        self.project.mods[index as usize].config = config;
        let ffi_ok = self.project.mods[index as usize].ffi_ok;
        self.project.mods[index as usize].c = self.c_parts(&m, dir, ffi_ok);
        let (src_dir, root) = self.lib_root(&m, dir);
        let exes = self.exes(&m, dir, index);
        self.module_tree(dir, &src_dir, root.as_deref(), &exes, index);
        let mut deps = Vec::new();
        // Under `when."<pred>".` too: loaded for every target, as every branch of an
        // `if const` is checked (`comptime.target.1`).
        for t in tables.iter().filter(|t| {
            t.name == "dependencies" || when(&t.name).is_some_and(|(_, r)| r == "dependencies")
        }) {
            for p in &t.pairs {
                let path = match &p.value {
                    Value::Table(kv) => {
                        kv.iter().find(|(k, _)| k == "path").map(|(_, v)| v.clone())
                    }
                    Value::Str(_) | Value::Bool(_) | Value::Int(_) | Value::Array(_) => None,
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
                if moddil_syntax::is_reserved(&p.key) {
                    self.problem(
                        "E0114",
                        &manifest,
                        &text,
                        p.range.clone(),
                        format!(
                            "`{}` is a reserved name: a dependency's name does not start with `__`",
                            p.key
                        ),
                    );
                    continue;
                }
                let Some(d) =
                    self.load_mod(&dir.join(&path), Some((&manifest, &text, p.range.clone())))
                else {
                    continue;
                };
                deps.push((p.key.clone(), d));
                // The configuration the mod being built chooses for it (`comptime.config.1`).
                let chosen = match &p.value {
                    Value::Table(kv) => kv.iter().find(|(k, _)| k == "configuration"),
                    _ => None,
                };
                let Some((_, name)) = chosen else { continue };
                let dep = &mut self.project.mods[d as usize].config;
                let why = if index != 0 {
                    Some(
                        "only the mod being built chooses a dependency's configuration: a mod \
                         that others depend on takes each of its own as it comes"
                            .to_string(),
                    )
                } else if !dep.named.iter().any(|(n, _)| n == name) {
                    Some(format!("`{}` declares no configuration `{name}`", p.key))
                } else {
                    dep.chosen = Some(name.clone());
                    None
                };
                if let Some(why) = why {
                    self.problem("E0704", &manifest, &text, p.range.clone(), why);
                }
            }
        }
        self.project.mods[index as usize].deps = deps;
        self.stack.pop();
        Some(index)
    }

    /// `[config]` and each `[configurations.<name>]` (`comptime.config.1`): the values the mod's
    /// code is decided by, and the named sets of them it is checked and built with.
    fn config(&mut self, m: &Manifest) -> Config {
        let mut out = Config::default();
        let value = |v: &Value| match v {
            Value::Bool(b) => Some(ConfigValue::Bool(*b)),
            Value::Int(n) => Some(ConfigValue::Int(*n)),
            Value::Str(_) | Value::Table(_) | Value::Array(_) => None,
        };
        if let Some(t) = m.table("config") {
            for p in &t.pairs {
                match value(&p.value) {
                    Some(v) if is_name(&p.key) => out.defaults.push((p.key.clone(), v)),
                    _ => self.problem(
                        "E0704",
                        m.path,
                        m.text,
                        p.range.clone(),
                        "a value of the configuration is a name and `true`, `false` or a whole \
                         number: `TRACING = false`"
                            .to_string(),
                    ),
                }
            }
        }
        for t in m.tables {
            let Some(name) = configuration(&t.name) else {
                continue;
            };
            if !is_name(name) {
                self.problem(
                    "E0704",
                    m.path,
                    m.text,
                    t.range.clone(),
                    format!("`{name}` is not a name for a configuration"),
                );
                continue;
            }
            let mut changes = Vec::new();
            for p in &t.pairs {
                let declared = out.defaults.iter().find(|(n, _)| *n == p.key);
                let why = match (declared, value(&p.value)) {
                    (None, _) => Some(format!(
                        "`[config]` declares no `{}` for a configuration to change",
                        p.key
                    )),
                    (Some((_, d)), Some(v))
                        if std::mem::discriminant(d) == std::mem::discriminant(&v) =>
                    {
                        changes.push((p.key.clone(), v));
                        None
                    }
                    (Some((_, d)), _) => Some(format!(
                        "`{}` is {} in `[config]`, and so here",
                        p.key,
                        match d {
                            ConfigValue::Bool(_) => "`true` or `false`",
                            ConfigValue::Int(_) => "a whole number",
                        }
                    )),
                };
                if let Some(why) = why {
                    self.problem("E0704", m.path, m.text, p.range.clone(), why);
                }
            }
            out.named.push((name.to_string(), changes));
        }
        out
    }

    /// `[mod]`: the mod's name, its edition, which must be 2027, whether it is a stub, its
    /// capabilities, and its version.
    fn mod_section(&mut self, m: &Manifest) -> ModSection {
        for t in m.tables {
            // `[when."<pred>".dependencies]` and `[[when."<pred>".c]]`: for the targets the
            // predicate holds for (`comptime.target.1`).
            if let Some((pred, rest)) = when(&t.name) {
                let why = match moddil_syntax::target::Pred::parse(pred) {
                    Err(why) => Some(why),
                    Ok(p) if p.has_config() => Some(
                        "`when.\"…\".` is decided by the target, not by the configuration"
                            .to_string(),
                    ),
                    Ok(_) if !matches!(rest, "dependencies" | "c") => Some(format!(
                        "`when.\"…\".` qualifies `dependencies` and `[[c]]` parts, not `{rest}`"
                    )),
                    Ok(_) => None,
                };
                if let Some(why) = why {
                    self.problem("E0704", m.path, m.text, t.range.clone(), why);
                }
                continue;
            }
            if !matches!(
                t.name.as_str(),
                "" | "mod"
                    | "lib"
                    | "exe"
                    | "dependencies"
                    | "c"
                    | "c.fetch"
                    | "c.cmake"
                    | "config"
            ) && configuration(&t.name).is_none()
            {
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
                // The capabilities the mod may use (`mod.caps.1`); `unsafe`, `os`, `ffi` and
                // `runtime` are checked.
                ("capabilities", Value::Array(caps)) => {
                    out.unsafe_ok = caps.iter().any(|c| c == "unsafe");
                    out.os_ok = caps.iter().any(|c| c == "os");
                    out.ffi_ok = caps.iter().any(|c| c == "ffi");
                    out.runtime_ok = caps.iter().any(|c| c == "runtime");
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
                // Storage is asked for only with forms that fail (`alloc.checked.1`).
                ("alloc", Value::Str(s)) if s == "checked" => out.alloc_checked = true,
                ("alloc", _) => self.problem(
                    "E0704",
                    m.path,
                    m.text,
                    p.range.clone(),
                    "`alloc` is \"checked\", or left out".to_string(),
                ),
                // Its functions' contracts are tested unasked (`test.property.8`), which takes
                // the mod that makes their values.
                ("contracts", Value::Str(s)) if s == "tested" => {
                    out.contracts_tested = true;
                    let prop = (m.table("dependencies"))
                        .is_some_and(|t| t.pairs.iter().any(|p| p.key == "prop"));
                    if !prop {
                        self.problem(
                            "E0704",
                            m.path,
                            m.text,
                            p.range.clone(),
                            "`contracts = \"tested\"` needs the mod `prop`, which makes the \
                             values: add it to `[dependencies]`"
                                .to_string(),
                        );
                    }
                }
                ("contracts", _) => self.problem(
                    "E0704",
                    m.path,
                    m.text,
                    p.range.clone(),
                    "`contracts` is \"tested\", or left out".to_string(),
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

    /// `[[c]]`: the mod's C code (`ffi.c.1`), its parts in order.
    fn c_parts(&mut self, m: &Manifest, dir: &Path, ffi_ok: bool) -> Vec<CPart> {
        for t in m.tables {
            let old = (t.name == "c" && !t.array) || t.name == "c.fetch" || t.name == "c.cmake";
            if old {
                self.problem(
                    "E0704",
                    m.path,
                    m.text,
                    t.range.clone(),
                    "a mod's C code is a list of parts, each a `[[c]]` table: a pinned archive \
                     (`url`, `sha256`), a directory (`path`) or the mod's own, built by CMake \
                     (`build = \"cmake\"`), from `sources`, or already (`static_libs`)"
                        .to_string(),
                );
            }
        }
        let tables: Vec<(&Table, Option<moddil_syntax::target::Pred>)> = m
            .tables
            .iter()
            .filter(|t| t.array)
            .filter_map(|t| match when(&t.name) {
                Some((pred, "c")) => moddil_syntax::target::Pred::parse(pred)
                    .ok()
                    .map(|p| (t, Some(p))),
                _ if t.name == "c" => Some((t, None)),
                _ => None,
            })
            .collect();
        let (parts, problems) = c::parts(&tables, dir);
        // C code is foreign code: only a mod with the `ffi` capability has it (`mod.caps.2`).
        if !ffi_ok && let Some((t, _)) = tables.first() {
            self.problem(
                "E0232",
                m.path,
                m.text,
                t.range.clone(),
                "a mod's C code is foreign code: its manifest lists the `ffi` capability, \
                 `capabilities = [\"ffi\", \"unsafe\"]` under `[mod]`"
                    .to_string(),
            );
        }
        for (range, why) in problems {
            self.problem("E0704", m.path, m.text, range, why);
        }
        parts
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

    /// `[[exe]] main`: each executable's main file; and its `runtime`, `threads` and `cores`,
    /// kept as mod `index`'s.
    fn exes(&mut self, m: &Manifest, dir: &Path, index: u32) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for t in m.tables.iter().filter(|t| t.name == "exe") {
            for p in &t.pairs {
                if p.key == "cores" {
                    match p.value {
                        Value::Int(n) if n >= 1 => {
                            self.project.mods[index as usize].cores = usize::try_from(n).ok();
                        }
                        _ => self.problem(
                            "E0704",
                            m.path,
                            m.text,
                            p.range.clone(),
                            "`cores` is a whole number, 1 or more".to_string(),
                        ),
                    }
                    continue;
                }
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
            if let Some(bad) = module.iter().find(|p| moddil_syntax::is_reserved(p)) {
                self.problem(
                    "E0114",
                    &path,
                    &text,
                    0..0,
                    format!("`{bad}` is a reserved name: a module's name does not start with `__`"),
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

/// A table's name qualified by a predicate on the target, `when."<pred>".<rest>`: the
/// predicate's text and the rest.
fn when(name: &str) -> Option<(&str, &str)> {
    let inner = name.strip_prefix("when.\"")?;
    let (pred, rest) = inner.split_once("\".")?;
    Some((pred, rest))
}

/// The configuration a table declares: `double` for `[configurations.double]`.
fn configuration(table: &str) -> Option<&str> {
    table.strip_prefix("configurations.")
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
    /// Each component's calls' default deadline, in milliseconds, and retries
    /// (`dist.retry.2`), for those that give either: `--moddil-policy`'s entries, `api=500:3`.
    pub policies: Vec<String>,
}

/// The topology `name` of `topology.toml` in `dir`: its `[topology.<name>]` table, with `mode`,
/// for `sim` a `seed`, and, for each component, `<component> = { address = "host:port" }`
/// (`shop.api` for `shop::api`), the address required for `processes`, and its calls' default
/// `deadline` (`"500ms"`, `"2s"`) and `retries` (`"3"`) (`dist.retry.2`).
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
    let mut policies = Vec::new();
    let mut unplaced = Vec::new();
    for pair in &table.pairs {
        match (pair.key.as_str(), &pair.value) {
            ("mode", Value::Str(m)) => mode = Some(m.clone()),
            ("seed", Value::Str(s)) if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) => {
                seed = s.clone();
            }
            (component, Value::Table(fields)) => {
                let name = component.replace('.', "::");
                let get = |k: &str| fields.iter().find(|(f, _)| f == k).map(|(_, v)| v.clone());
                for (k, _) in fields {
                    if !["address", "deadline", "retries"].contains(&k.as_str()) {
                        return Err(format!(
                            "`{k}` in `{component}` of `{header}` is not a component's key:                              `address`, `deadline` or `retries`"
                        ));
                    }
                }
                let deadline = match get("deadline") {
                    Some(d) => Some(millis(&d).ok_or_else(|| {
                        format!(
                            "`{component}`'s deadline in `{header}` is a time, `\"500ms\"` or                              `\"2s\"`, not `{d}`"
                        )
                    })?),
                    None => None,
                };
                let retries = match get("retries") {
                    Some(r) if !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit()) => Some(r),
                    Some(r) => {
                        return Err(format!(
                            "`{component}`'s retries in `{header}` are a number, not `{r}`"
                        ));
                    }
                    None => None,
                };
                if deadline.is_some() || retries.is_some() {
                    policies.push(format!(
                        "{name}={}:{}",
                        deadline.unwrap_or(0),
                        retries.unwrap_or_else(|| "0".to_string())
                    ));
                }
                match get("address") {
                    Some(address) => components.push((name, address)),
                    None => unplaced.push(component.to_string()),
                }
            }
            (key, _) => return Err(format!("`{key}` in `{header}` is not a topology's key")),
        }
    }
    let mode = mode.ok_or_else(|| format!("`{header}` has no `mode`"))?;
    if mode == "processes"
        && let Some(component) = unplaced.first()
    {
        return Err(format!("`{component}` in `{header}` has no `address`"));
    }
    if !["single-process", "processes", "sim"].contains(&mode.as_str()) {
        return Err(format!(
            "`{header}`'s mode is `single-process`, `processes` or `sim`, not `{mode}`"
        ));
    }
    Ok(Topology {
        mode,
        components,
        seed,
        policies,
    })
}

/// A time written `500ms` or `2s` (or a bare number of milliseconds), in milliseconds.
fn millis(text: &str) -> Option<u64> {
    let t = text.trim();
    let (digits, scale) = if let Some(n) = t.strip_suffix("ms") {
        (n, 1)
    } else if let Some(n) = t.strip_suffix('s') {
        (n, 1000)
    } else {
        (t, 1)
    };
    let n: u64 = digits.trim().parse().ok()?;
    n.checked_mul(scale)
}
