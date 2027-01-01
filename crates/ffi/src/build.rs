//! A mod's C code (`ffi.c.1`), as a list of parts, each made into static libraries: compiled from
//! its sources by the system's C compiler (the `cc` crate), built by its own CMake, or built
//! already. The shared library the JIT and the MIR interpreter load is linked from all of them.
//! Everything is cached under a directory keyed by what went into it.

use std::path::{Path, PathBuf};
use std::process::Command;

use moddil_layout::TargetSpec;
use moddil_layout::target::{Cpu, Linker};

use crate::includes;
use crate::kept::{self, Scratch, mark_read};

/// A mod's C code: its parts, built in order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CSpec {
    /// Its parts.
    pub parts: Vec<Part>,
    /// Whether to make the shared library too (the JIT's and the interpreter's), not only the
    /// static ones.
    pub shared: bool,
    /// The mod it is of, by its name: what an entry of the cache says it was made for.
    pub of: String,
    /// Where fetched sources are, if any is: each in a directory its archive's SHA-256 names,
    /// which says what is in it.
    pub fetched: Option<PathBuf>,
}

/// One part of a mod's C code (`[[c]]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    /// Its name, unique in the mod: part of its libraries' names.
    pub name: String,
    /// How it is made into static libraries.
    pub kind: PartKind,
    /// The system libraries it needs, linked by name (`m`, `pthread`).
    pub libs: Vec<String>,
}

/// How a part is made into static libraries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PartKind {
    /// Compiled by moddil from its sources.
    Sources {
        /// The source files.
        sources: Vec<PathBuf>,
        /// The directories headers are found in.
        include: Vec<PathBuf>,
        /// The preprocessor definitions: a name, and its value if it has one.
        defines: Vec<(String, Option<String>)>,
    },
    /// Built by its own CMake.
    CMake(CMake),
    /// Built already: the static libraries.
    Prebuilt(Vec<PathBuf>),
}

/// A CMake project to build.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CMake {
    /// Where its `CMakeLists.txt` is.
    pub dir: PathBuf,
    /// Its options, each `NAME=value`.
    pub options: Vec<String>,
    /// The targets to build; all if none.
    pub targets: Vec<String>,
    /// The static libraries it makes that are linked in, by name.
    pub link: Vec<String>,
}

/// What [`build`] makes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Built {
    /// The static libraries of every part, in order, for `moddil build` to link.
    pub static_libs: Vec<PathBuf>,
    /// The shared library, for the JIT and the MIR interpreter to load (if asked for).
    pub shared_lib: PathBuf,
    /// The system libraries to link with them.
    pub libs: Vec<String>,
}

/// A cache's key as it is made: FNV-1a, 64 bits, which is stable across runs and Rust versions.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Key(u64);

impl Key {
    /// The key of what `how` names, a way of making things and its version.
    pub(crate) fn new(how: &str) -> Key {
        let mut k = Key(0xcbf2_9ce4_8422_2325);
        k.add(how);
        k
    }

    /// Adds `part`, with its length: two parts are not one.
    pub(crate) fn add(&mut self, part: impl AsRef<[u8]>) {
        let part = part.as_ref();
        for b in (part.len() as u64).to_le_bytes().iter().chain(part) {
            self.0 ^= u64::from(*b);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }

    /// The entry of `out` under it, `name`'s.
    fn entry(&self, out: &Path, name: &str) -> PathBuf {
        out.join(format!("{name}-{:016x}", self.0))
    }
}

/// Where fetched sources are ([`CSpec::fetched`]), and which of them were met.
pub(crate) struct Fetched<'a> {
    root: Option<&'a Path>,
    met: Vec<String>,
}

impl<'a> Fetched<'a> {
    pub(crate) fn new(root: Option<&'a Path>) -> Self {
        Fetched {
            root,
            met: Vec::new(),
        }
    }

    /// For a path in a fetched source, its archive's SHA-256 and where it is inside: a name
    /// of what is there that is the same wherever the cache is, since a pinned archive's files
    /// do not change.
    pub(crate) fn inside(&mut self, p: &Path) -> Option<String> {
        let inside = p.strip_prefix(self.root?).ok()?;
        let parts: Option<Vec<String>> = inside
            .components()
            .map(|c| match c {
                std::path::Component::Normal(c) => Some(c.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        let parts = parts?;
        let sha = parts.first()?;
        if !self.met.contains(sha) {
            self.met.push(sha.clone());
        }
        Some(parts.join("/"))
    }
}

/// What names target `t` in a cache's key: its triple, and its processor where that is not the
/// baseline (so a baseline build's key is its triple alone).
fn key_of(t: &TargetSpec) -> String {
    match t.cpu {
        Cpu::Baseline => t.triple(),
        Cpu::Native => format!("{}+native", t.triple()),
    }
}

/// Builds `spec`, mod `name`'s C code, for target `t`, under `out` (a cache: each part built
/// again only when what went into it changes). `exports` are the symbols the shared library must
/// export (Windows exports only those named).
///
/// The sources moddil compiles itself are compiled for the target's processor: with no flag for
/// the baseline, which is at or above every C compiler's default for the target (the triple's
/// own), and for [`Cpu::Native`] with GCC's and clang's flag for the build machine's (MSVC has
/// none: its code stays the baseline's). A CMake project chooses its own flags.
///
/// # Errors
///
/// A target other than the machine this runs on, whose C compiler and libraries are not here; a
/// source that cannot be read, or what the C compiler, CMake or the linker reported.
pub fn build(
    spec: &CSpec,
    name: &str,
    out: &Path,
    exports: &[String],
    t: &TargetSpec,
) -> Result<Built, String> {
    t.host_only("a C compiler")?;
    // One build at a time in a process: its scratch directories are named by the process, and
    // threads running programs at once (the conformance tests) may build the same part.
    static BUILDING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = BUILDING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut static_libs: Vec<PathBuf> = Vec::new();
    // The libraries to put whole into the shared library on Windows: the compiled parts', whose
    // every object was in it before, not a CMake project's, of which the exports are enough.
    let mut whole: Vec<PathBuf> = Vec::new();
    let mut libs: Vec<String> = Vec::new();
    let mut fetched = Fetched::new(spec.fetched.as_deref());
    for part in &spec.parts {
        let pname = format!("{name}_{}", file_safe(&part.name));
        let mut into = Into {
            out,
            of: &spec.of,
            fetched: &mut fetched,
        };
        match &part.kind {
            PartKind::Sources {
                sources,
                include,
                defines,
            } => {
                let lib = compile(sources, include, defines, &pname, &mut into, t)?;
                whole.push(lib.clone());
                static_libs.push(lib);
            }
            PartKind::CMake(cm) => static_libs.extend(cmake(cm, &pname, &mut into, t)?),
            PartKind::Prebuilt(files) => {
                for f in files {
                    // So that it is known to be of a fetched source, if it is.
                    fetched.inside(f);
                    static_libs.push(f.clone());
                }
            }
        }
        for l in &part.libs {
            if !libs.contains(l) {
                libs.push(l.clone());
            }
        }
    }
    // Read by this, whether or not a library is made of them: kept as long as that is done.
    if let Some(root) = fetched.root {
        for sha in &fetched.met {
            mark_read(&root.join(sha));
        }
    }
    let linker = t.linker();
    let shared_name = t.shared_lib(name);
    // The version is the cache's own: a change to how libraries are made rebuilds them.
    let mut key = Key::new("moddil-ffi 5");
    key.add(key_of(t));
    for l in &static_libs {
        if let Ok(made) = l.strip_prefix(out) {
            // An entry's: its name has the key of what it was made of.
            key.add(made.to_string_lossy().replace('\\', "/"));
        } else if let Some(inside) = fetched.inside(l) {
            key.add(inside);
        } else {
            key.add(place(l).to_string_lossy().as_bytes());
            key.add(std::fs::metadata(l).map_or(0, |m| m.len()).to_le_bytes());
            key.add(stamp(l).to_le_bytes());
        }
    }
    for l in &libs {
        key.add(l);
    }
    key.add("exports");
    for e in exports {
        key.add(e);
    }
    let done = key.entry(out, name);
    let built = Built {
        static_libs: static_libs.clone(),
        shared_lib: done.join(&shared_name),
        libs: libs.clone(),
    };
    if !spec.shared {
        return Ok(built);
    }
    if built.shared_lib.exists() {
        mark_read(&done);
        return Ok(built);
    }
    // Built in a directory of this process's own, then moved into place: two runs building the
    // same code at once (tests do) do not write over each other.
    let scratch = Scratch::new(&done)?;
    let dir = &scratch.dir;
    if linker == Linker::Msvc {
        let link = cc::windows_registry::find_tool(&t.triple(), "link.exe")
            .ok_or("MSVC's link.exe (install Visual Studio's C++ build tools)")?;
        let mut c = link.to_command();
        c.arg("/NOLOGO")
            .arg("/DLL")
            .arg(format!("/OUT:{}", dir.join(&shared_name).display()))
            .arg(format!(
                "/IMPLIB:{}",
                dir.join(format!("{name}-dll.lib")).display()
            ));
        for l in &static_libs {
            if whole.contains(l) {
                c.arg(format!("/WHOLEARCHIVE:{}", l.display()));
            } else {
                c.arg(l);
            }
        }
        for e in exports {
            c.arg(format!("/EXPORT:{e}"));
        }
        for l in &libs {
            c.arg(format!("{l}.lib"));
        }
        run(c, "link.exe")?;
    } else {
        let tool = cc_build(dir, t)
            .try_get_compiler()
            .map_err(|e| e.to_string())?;
        let mut c = tool.to_command();
        if linker == Linker::Darwin {
            c.args(["-dynamiclib", "-undefined", "dynamic_lookup"]);
            // Every member of the libraries, so each C function is in it whether or not the
            // mod's own code calls it.
            for l in &static_libs {
                c.arg(format!("-Wl,-force_load,{}", l.display()));
            }
        } else {
            c.arg("-shared")
                .arg("-Wl,--whole-archive")
                .args(&static_libs)
                .arg("-Wl,--no-whole-archive");
        }
        c.arg("-o").arg(dir.join(&shared_name));
        for l in &libs {
            c.arg(format!("-l{l}"));
        }
        run(c, "linking the shared library")?;
    }
    scratch.keep(&spec.of, &fetched.met)?;
    if !built.shared_lib.exists() {
        return Err(format!("moving the built C code to {}", done.display()));
    }
    Ok(built)
}

/// `name` with each character other than a letter or a digit made `_`, for a file's name.
fn file_safe(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

/// A `cc` build for target `t`, on the machine this runs on, writing under `dir`.
fn cc_build(dir: &Path, t: &TargetSpec) -> cc::Build {
    let mut cc = cc::Build::new();
    cc.target(&t.triple())
        .host(&TargetSpec::host().triple())
        .opt_level(2)
        .debug(false)
        .out_dir(dir)
        .cargo_metadata(false)
        .warnings(false)
        // Not into the program's output: MSVC writes each file's name there. A failure is
        // reported with the compiler's output all the same (`compile`).
        .cargo_output(false)
        .pic(true);
    if t.cpu == Cpu::Native {
        // The build machine's processor, where the compiler has a flag for it (GCC's and
        // clang's; MSVC has none). AArch64's `-march` names an architecture, not a processor.
        cc.flag_if_supported(native_flag(t));
    }
    cc
}

/// GCC's and clang's flag for the processor of the machine they run on, for target `t`.
fn native_flag(t: &TargetSpec) -> &'static str {
    match t.target.arch {
        moddil_layout::target::Arch::Aarch64 => "-mcpu=native",
        _ => "-march=native",
    }
}

/// Runs `c`; what it reported if it failed.
fn run(mut c: Command, what: &str) -> Result<(), String> {
    let o = c.output().map_err(|e| format!("{what}: {e}"))?;
    if o.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{what} failed:\n{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        ))
    }
}

/// Why compiling `sources` with `cc` failed: the compiler's own output for the first source that
/// does not compile, which `cc` was told not to forward, or `cc`'s reason if none fails alone.
fn compile_failure(cc: &cc::Build, sources: &[PathBuf], dir: &Path, reason: &str) -> String {
    if let Ok(compiler) = cc.try_get_compiler() {
        let msvc = compiler.is_like_msvc();
        for s in sources {
            let mut c = compiler.to_command();
            let obj = dir.join("failed.o");
            if msvc {
                c.arg("/c").arg(s).arg(format!("/Fo{}", obj.display()));
            } else {
                c.arg("-c").arg(s).arg("-o").arg(&obj);
            }
            if let Err(e) = run(c, &format!("compiling {}", s.display())) {
                return e;
            }
        }
    }
    format!("compiling the C sources: {reason}")
}

/// The one spelling of where `p` is, for a cache's key: absolute, with no `..` and no link
/// in it. A mod reached through another's `path = "../…"` is spelled by each project that
/// reaches it its own way.
pub(crate) fn place(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// Where a part's libraries go.
struct Into<'a, 'f> {
    /// The cache.
    out: &'a Path,
    /// The mod they are for.
    of: &'a str,
    /// The fetched sources, and those the mod's parts are of so far.
    fetched: &'a mut Fetched<'f>,
}

/// Compiles `sources` into the static library `name`, cached by what the compiler reads (each
/// source's text and its headers', wherever they are: [`includes`]) and the definitions, so a
/// mod in two worktrees is compiled once: its path. What its C says of where it is
/// (`__FILE__`, as an `assert` that fails does) is where it was compiled first.
fn compile(
    sources: &[PathBuf],
    include: &[PathBuf],
    defines: &[(String, Option<String>)],
    name: &str,
    into: &mut Into<'_, '_>,
    t: &TargetSpec,
) -> Result<PathBuf, String> {
    let mut key = Key::new("moddil-cc 2");
    key.add(key_of(t));
    for (k, v) in defines {
        key.add(k);
        key.add(v.as_deref().map_or(String::new(), |v| format!("={v}")));
    }
    includes::add(&mut key, sources, include, into.fetched)?;
    let file = t.static_lib(name);
    let done = key.entry(into.out, name);
    if done.join(&file).is_file() {
        mark_read(&done);
        return Ok(done.join(&file));
    }
    let scratch = Scratch::new(&done)?;
    let dir = &scratch.dir;
    let mut cc = cc_build(dir, t);
    cc.files(sources).includes(include);
    for (k, v) in defines {
        cc.define(k, v.as_deref());
    }
    let objects = match cc.try_compile_intermediates() {
        Ok(objects) => objects,
        Err(e) => return Err(compile_failure(&cc, sources, dir, &e.to_string())),
    };
    if t.linker() == Linker::Msvc {
        let lib = cc::windows_registry::find_tool(&t.triple(), "lib.exe")
            .ok_or("MSVC's lib.exe (install Visual Studio's C++ build tools)")?;
        let mut c = lib.to_command();
        c.arg("/NOLOGO")
            .arg(format!("/OUT:{}", dir.join(&file).display()))
            .args(&objects);
        run(c, "lib.exe")?;
    } else {
        let mut c = Command::new("ar");
        c.arg("crs").arg(dir.join(&file)).args(&objects);
        run(c, "ar")?;
    }
    scratch.keep(into.of, &into.fetched.met)?;
    if !done.join(&file).is_file() {
        return Err(format!("moving the compiled C code to {}", done.display()));
    }
    Ok(done.join(&file))
}

/// When the file at `p` last changed, in seconds, or 0: what says a library built elsewhere
/// changed.
fn stamp(p: &Path) -> u64 {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

/// Every file under `dir`, sorted, with its size and when it last changed: what a CMake
/// project's cache key covers, without reading a large tree.
fn tree(dir: &Path, key: &mut Key) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            tree(&p, key);
        } else {
            key.add(p.to_string_lossy().as_bytes());
            key.add(std::fs::metadata(&p).map_or(0, |m| m.len()).to_le_bytes());
            key.add(stamp(&p).to_le_bytes());
        }
    }
}

/// Builds CMake project `cm` into the cache, once for its sources, options and target, by its
/// own `CMakeLists.txt`; the static libraries it makes that are linked in. One in a fetched
/// source is keyed by the archive and where it is inside, not its files, which its own build
/// may write to; one in a directory by where that is and its files' sizes and times, since it
/// may be large, and may read what is beside it: each worktree builds its own. moddil passes only
/// what must agree with how it links the rest: a release build, position-independent code, and on
/// Windows the DLL C runtime (`/MD`).
///
/// # Errors
///
/// No `cmake`, what CMake reported, or a library it did not make.
fn cmake(
    cm: &CMake,
    name: &str,
    into: &mut Into<'_, '_>,
    t: &TargetSpec,
) -> Result<Vec<PathBuf>, String> {
    let mut key = Key::new("moddil-cmake 3");
    // The triple alone: a CMake project's code is its own default's, whichever processor the
    // build is for.
    key.add(t.triple());
    match into.fetched.inside(&cm.dir) {
        Some(inside) => key.add(inside),
        None => tree(&place(&cm.dir), &mut key),
    }
    for of in [&cm.options, &cm.targets, &cm.link] {
        key.add(of.len().to_le_bytes());
        for o in of {
            key.add(o);
        }
    }
    let build = key.entry(into.out, &format!("{name}-cmake"));
    let windows = t.linker() == Linker::Msvc;
    let file = |l: &str| t.static_lib(l);
    let find = |build: &Path| -> Vec<Option<PathBuf>> {
        cm.link.iter().map(|l| find_file(build, &file(l))).collect()
    };
    let done = build.join("moddil-built");
    // One run builds it, and the others wait for it: a project's own CMake may write into its
    // source, which every run shares, and a large one takes minutes.
    let _lock = if done.is_file() {
        mark_read(&build);
        None
    } else {
        Some(kept::lock(&build)?)
    };
    if !done.is_file() {
        // Built in a directory of this process's own, then moved into place, as the mod's own
        // code is: a run that stopped half way leaves nothing behind that looks built.
        let scratch = Scratch::new(&build)?;
        let build = &scratch.dir;
        let run = |mut c: Command, what: &str| -> Result<(), String> {
            let o = c
                .output()
                .map_err(|e| format!("{what}: {e} (CMake must be installed, on the PATH)"))?;
            if o.status.success() {
                Ok(())
            } else {
                Err(format!(
                    "{what} failed:\n{}{}",
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                ))
            }
        };
        let mut c = Command::new("cmake");
        c.arg("-S")
            .arg(&cm.dir)
            .arg("-B")
            .arg(build)
            .arg("-DCMAKE_BUILD_TYPE=Release")
            .arg("-DCMAKE_POSITION_INDEPENDENT_CODE=ON")
            // CMake 4 refuses projects that ask for an older one without this.
            .arg("-DCMAKE_POLICY_VERSION_MINIMUM=3.5");
        if windows {
            c.arg("-DCMAKE_POLICY_DEFAULT_CMP0091=NEW")
                .arg("-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreadedDLL");
        }
        for o in &cm.options {
            c.arg(format!("-D{o}"));
        }
        run(c, &format!("configuring {} with CMake", cm.dir.display()))?;
        let mut c = Command::new("cmake");
        c.arg("--build")
            .arg(build)
            .args(["--config", "Release", "--parallel"]);
        for t in &cm.targets {
            c.args(["--target", t]);
        }
        run(c, &format!("building {} with CMake", cm.dir.display()))?;
        std::fs::write(build.join("moddil-built"), "")
            .map_err(|e| format!("writing {}: {e}", build.display()))?;
        scratch.keep(into.of, &into.fetched.met)?;
    }
    find(&build)
        .into_iter()
        .zip(&cm.link)
        .map(|(f, l)| {
            f.ok_or_else(|| {
                format!(
                    "building {} with CMake made no `{}`: is `{l}` one of its libraries?",
                    cm.dir.display(),
                    file(l)
                )
            })
        })
        .collect()
}

/// The first file named `file` under `dir`, depth first.
fn find_file(dir: &Path, file: &str) -> Option<PathBuf> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    entries.sort();
    for p in &entries {
        if p.file_name().is_some_and(|n| n == file) && p.is_file() {
            return Some(p.clone());
        }
    }
    entries
        .iter()
        .filter(|p| p.is_dir())
        .find_map(|p| find_file(p, file))
}
