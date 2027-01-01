//! A mod's C code (`ffi.c.1`), as a list of parts, each made into static libraries: compiled from
//! its sources by the system's C compiler (the `cc` crate), built by its own CMake, or built
//! already. The shared library the JIT and the MIR interpreter load is linked from all of them.
//! Everything is cached under a directory keyed by what went into it.

use std::path::{Path, PathBuf};
use std::process::Command;

use moddil_layout::TargetSpec;
use moddil_layout::target::{Cpu, Linker};

/// A mod's C code: its parts, built in order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CSpec {
    /// Its parts.
    pub parts: Vec<Part>,
    /// Whether to make the shared library too (the JIT's and the interpreter's), not only the
    /// static ones.
    pub shared: bool,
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
    /// For a project in a fetched source, the archive's SHA-256: its build's key, with where
    /// the project is inside the archive, in place of its files, which its own build may
    /// write to. The source is in a directory the SHA-256 names.
    pub pinned: Option<String>,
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

/// FNV-1a, 64 bits: stable across runs and Rust versions, for the cache's key.
fn fnv(h: &mut u64, bytes: &[u8]) {
    for b in bytes {
        *h ^= u64::from(*b);
        *h = h.wrapping_mul(0x0100_0000_01b3);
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
    for part in &spec.parts {
        let pname = format!("{name}_{}", file_safe(&part.name));
        match &part.kind {
            PartKind::Sources {
                sources,
                include,
                defines,
            } => {
                let lib = compile(sources, include, defines, &pname, out, t)?;
                whole.push(lib.clone());
                static_libs.push(lib);
            }
            PartKind::CMake(cm) => static_libs.extend(cmake(cm, &pname, out, t)?),
            PartKind::Prebuilt(files) => static_libs.extend(files.iter().cloned()),
        }
        for l in &part.libs {
            if !libs.contains(l) {
                libs.push(l.clone());
            }
        }
    }
    let linker = t.linker();
    let shared_name = t.shared_lib(name);
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    // The cache's own version: a change to how libraries are made rebuilds them.
    fnv(&mut h, b"moddil-ffi 4");
    fnv(&mut h, key_of(t).as_bytes());
    for l in &static_libs {
        fnv(&mut h, l.to_string_lossy().as_bytes());
        fnv(&mut h, &stamp(l).to_le_bytes());
    }
    for l in &libs {
        fnv(&mut h, l.as_bytes());
    }
    for e in exports {
        fnv(&mut h, e.as_bytes());
    }
    let done = out.join(format!("{name}-{h:016x}"));
    let built = Built {
        static_libs: static_libs.clone(),
        shared_lib: done.join(&shared_name),
        libs: libs.clone(),
    };
    if !spec.shared || built.shared_lib.exists() {
        return Ok(built);
    }
    // Built in a directory of this process's own, then moved into place: two runs building the
    // same code at once (tests do) do not write over each other.
    let dir = out.join(format!("{name}-{h:016x}.{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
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
        let tool = cc_build(&dir, t)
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
    // Into place; if another run got there first, its copy is the same, and is kept.
    if std::fs::rename(&dir, &done).is_err() {
        let _ = std::fs::remove_dir_all(&dir);
        if !built.shared_lib.exists() {
            return Err(format!("moving the built C code to {}", done.display()));
        }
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
/// reaches it its own way, and was built again for each.
fn place(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// Compiles `sources` into the static library `name` under `out`, cached by the sources
/// (where each is, and its text), the headers in `include` and the definitions: its path.
fn compile(
    sources: &[PathBuf],
    include: &[PathBuf],
    defines: &[(String, Option<String>)],
    name: &str,
    out: &Path,
    t: &TargetSpec,
) -> Result<PathBuf, String> {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    fnv(&mut h, b"moddil-cc 1");
    fnv(&mut h, key_of(t).as_bytes());
    for s in sources {
        let text = std::fs::read(s).map_err(|e| format!("reading {}: {e}", s.display()))?;
        fnv(&mut h, place(s).to_string_lossy().as_bytes());
        fnv(&mut h, &text);
    }
    for i in include {
        fnv(&mut h, place(i).to_string_lossy().as_bytes());
        // A header's change rebuilds too.
        if let Ok(rd) = std::fs::read_dir(i) {
            let mut hs: Vec<PathBuf> = rd
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|x| x == "h"))
                .collect();
            hs.sort();
            for p in hs {
                fnv(&mut h, &std::fs::read(&p).unwrap_or_default());
            }
        }
    }
    for (k, v) in defines {
        fnv(&mut h, k.as_bytes());
        fnv(&mut h, v.as_deref().unwrap_or("").as_bytes());
    }
    let file = t.static_lib(name);
    let done = out.join(format!("{name}-{h:016x}"));
    if done.join(&file).is_file() {
        return Ok(done.join(&file));
    }
    let dir = out.join(format!("{name}-{h:016x}.{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    let mut cc = cc_build(&dir, t);
    cc.files(sources).includes(include);
    for (k, v) in defines {
        cc.define(k, v.as_deref());
    }
    let objects = match cc.try_compile_intermediates() {
        Ok(objects) => objects,
        Err(e) => return Err(compile_failure(&cc, sources, &dir, &e.to_string())),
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
    if std::fs::rename(&dir, &done).is_err() {
        let _ = std::fs::remove_dir_all(&dir);
        if !done.join(&file).is_file() {
            return Err(format!("moving the compiled C code to {}", done.display()));
        }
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
fn tree(dir: &Path, h: &mut u64) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            tree(&p, h);
        } else {
            fnv(h, p.to_string_lossy().as_bytes());
            fnv(
                h,
                &std::fs::metadata(&p).map_or(0, |m| m.len()).to_le_bytes(),
            );
            fnv(h, &stamp(&p).to_le_bytes());
        }
    }
}

/// Builds CMake project `cm` (for mod `name`) into the cache under `out`, once for its sources,
/// options and target, by its own `CMakeLists.txt`; the static libraries it makes that are
/// linked in. moddil passes only what must agree with how it links the rest: a release build,
/// position-independent code, and on Windows the DLL C runtime (`/MD`).
///
/// # Errors
///
/// No `cmake`, what CMake reported, or a library it did not make.
fn cmake(cm: &CMake, name: &str, out: &Path, t: &TargetSpec) -> Result<Vec<PathBuf>, String> {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    fnv(&mut h, b"moddil-cmake 2");
    // The triple alone: a CMake project's code is its own default's, whichever processor the
    // build is for.
    fnv(&mut h, t.triple().as_bytes());
    match &cm.pinned {
        Some(sha) => {
            fnv(&mut h, sha.as_bytes());
            // Where the project is inside the archive, which the pin names the directory of:
            // not where the cache is, so one build serves every checkout that shares it.
            let mut inside = cm
                .dir
                .components()
                .skip_while(|c| c.as_os_str() != sha.as_str());
            if inside.next().is_some() {
                for c in inside {
                    fnv(&mut h, c.as_os_str().to_string_lossy().as_bytes());
                    fnv(&mut h, b"/");
                }
            } else {
                fnv(&mut h, place(&cm.dir).to_string_lossy().as_bytes());
            }
        }
        None => tree(&place(&cm.dir), &mut h),
    }
    for o in cm.options.iter().chain(&cm.targets).chain(&cm.link) {
        fnv(&mut h, o.as_bytes());
    }
    let build = out.join(format!("{name}-cmake-{h:016x}"));
    let windows = t.linker() == Linker::Msvc;
    let file = |l: &str| t.static_lib(l);
    let find = |build: &Path| -> Vec<Option<PathBuf>> {
        cm.link.iter().map(|l| find_file(build, &file(l))).collect()
    };
    let done = build.join("moddil-built");
    // One run builds it, and the others wait for it: a project's own CMake may write into its
    // source, which every run shares, and a large one takes minutes.
    let _lock = if done.is_file() {
        None
    } else {
        Some(Lock::take(
            &out.join(format!("{name}-cmake-{h:016x}.lock")),
        )?)
    };
    if !done.is_file() {
        // Built in a directory of this process's own, then moved into place, as the mod's own
        // code is: a run that stopped half way leaves nothing behind that looks built.
        let final_dir = build.clone();
        let build = out.join(format!("{name}-cmake-{h:016x}.{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&build);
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
        std::fs::create_dir_all(&build)
            .map_err(|e| format!("creating {}: {e}", build.display()))?;
        let mut c = Command::new("cmake");
        c.arg("-S")
            .arg(&cm.dir)
            .arg("-B")
            .arg(&build)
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
            .arg(&build)
            .args(["--config", "Release", "--parallel"]);
        for t in &cm.targets {
            c.args(["--target", t]);
        }
        run(c, &format!("building {} with CMake", cm.dir.display()))?;
        std::fs::write(build.join("moddil-built"), "")
            .map_err(|e| format!("writing {}: {e}", build.display()))?;
        if std::fs::rename(&build, &final_dir).is_err() {
            // Another run got there first: its build is the same.
            let _ = std::fs::remove_dir_all(&build);
        }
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

/// A lock on a build, held by one process at a time: a file made only if it is not there,
/// removed when the lock is dropped. One left by a process that stopped is taken over once it is
/// an hour old.
struct Lock(PathBuf);

impl Lock {
    /// Takes the lock at `path`, waiting while another process holds it.
    ///
    /// # Errors
    ///
    /// Why the lock's file could not be made.
    fn take(path: &Path) -> Result<Lock, String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
        }
        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
            {
                Ok(_) => return Ok(Lock(path.to_path_buf())),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let age = std::fs::metadata(path)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.elapsed().ok());
                    if age.is_some_and(|a| a.as_secs() > 3600) {
                        let _ = std::fs::remove_file(path);
                    } else {
                        std::thread::sleep(std::time::Duration::from_millis(250));
                    }
                }
                Err(e) => return Err(format!("locking {}: {e}", path.display())),
            }
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
