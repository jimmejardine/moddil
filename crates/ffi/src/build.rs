//! A mod's C sources, compiled by the system's C compiler (the `cc` crate) into a static library
//! and a shared one, cached under a directory keyed by everything that went into them.

use std::path::{Path, PathBuf};
use std::process::Command;

/// A mod's C code, as its manifest's `[c]` table gives it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CSpec {
    /// The source files.
    pub sources: Vec<PathBuf>,
    /// The directories headers are found in.
    pub include: Vec<PathBuf>,
    /// The preprocessor definitions: a name, and its value if it has one.
    pub defines: Vec<(String, Option<String>)>,
    /// The system libraries the code needs, linked by name (`m`, `pthread`).
    pub libs: Vec<String>,
    /// Whether to make the shared library too (the JIT's and the interpreter's), not only the
    /// static one.
    pub shared: bool,
    /// Static libraries built already, linked in too.
    pub static_libs: Vec<PathBuf>,
    /// A CMake project built with its own `CMakeLists.txt`, whose static libraries are linked in.
    pub cmake: Option<CMake>,
}

/// A CMake project to build (`[c.cmake]`).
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
    /// For a project in a fetched source, the archive's SHA-256: its build's key, in place of
    /// its files, which its own build may write to.
    pub pinned: Option<String>,
}

/// What [`build`] makes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Built {
    /// The static library of the mod's own sources, for `moddil build` to link.
    pub static_lib: PathBuf,
    /// The other static libraries linked with it: prebuilt ones, and those a CMake project made.
    pub more_libs: Vec<PathBuf>,
    /// The shared library, for the JIT and the MIR interpreter to load.
    pub shared_lib: PathBuf,
    /// The system libraries to link with it.
    pub libs: Vec<String>,
}

const TARGET: &str = env!("MODDIL_FFI_TARGET");

/// FNV-1a, 64 bits: stable across runs and Rust versions, for the cache's key.
fn fnv(h: &mut u64, bytes: &[u8]) {
    for b in bytes {
        *h ^= u64::from(*b);
        *h = h.wrapping_mul(0x0100_0000_01b3);
    }
}

/// Builds `spec` as the library `name` under `out` (a cache: built again only when the sources,
/// the flags or the exported symbols change). `exports` are the symbols the shared library must
/// export (Windows exports only those named).
///
/// # Errors
///
/// A source that cannot be read, or what the C compiler or the linker reported.
pub fn build(spec: &CSpec, name: &str, out: &Path, exports: &[String]) -> Result<Built, String> {
    // The libraries built already, and a CMake project's: linked in, and part of the key.
    let mut more_libs = spec.static_libs.clone();
    if let Some(cm) = &spec.cmake {
        more_libs.extend(cmake(cm, name, out)?);
    }
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    // The cache's own version: a change to how libraries are made rebuilds them.
    fnv(&mut h, b"moddil-ffi 3");
    fnv(&mut h, TARGET.as_bytes());
    for l in &more_libs {
        fnv(&mut h, l.to_string_lossy().as_bytes());
        fnv(&mut h, &stamp(l).to_le_bytes());
    }
    for s in &spec.sources {
        let text = std::fs::read(s).map_err(|e| format!("reading {}: {e}", s.display()))?;
        fnv(&mut h, s.to_string_lossy().as_bytes());
        fnv(&mut h, &text);
    }
    for i in &spec.include {
        fnv(&mut h, i.to_string_lossy().as_bytes());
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
    for (k, v) in &spec.defines {
        fnv(&mut h, k.as_bytes());
        fnv(&mut h, v.as_deref().unwrap_or("").as_bytes());
    }
    for e in exports {
        fnv(&mut h, e.as_bytes());
    }
    fnv(&mut h, &[u8::from(spec.shared)]);
    let done = out.join(format!("{name}-{h:016x}"));
    // Built in a directory of this process's own, then moved into place: two runs building the
    // same code at once (tests do) do not write over each other.
    let dir = out.join(format!("{name}-{h:016x}.{}", std::process::id()));
    let windows = TARGET.contains("windows");
    let (static_name, shared_name) = if windows {
        (format!("{name}.lib"), format!("{name}.dll"))
    } else if TARGET.contains("apple") {
        (format!("lib{name}.a"), format!("lib{name}.dylib"))
    } else {
        (format!("lib{name}.a"), format!("lib{name}.so"))
    };
    let built = Built {
        static_lib: done.join(&static_name),
        more_libs: more_libs.clone(),
        shared_lib: done.join(&shared_name),
        libs: spec.libs.clone(),
    };
    if built.static_lib.exists() && (built.shared_lib.exists() || !spec.shared) {
        return Ok(built);
    }
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    // A mod whose C code is all in libraries still has a library of its own: of one stub.
    let mut sources = spec.sources.clone();
    if sources.is_empty() {
        let stub = dir.join("moddil_stub.c");
        std::fs::write(&stub, format!("int moddil_stub_{h:016x};\n"))
            .map_err(|e| format!("writing {}: {e}", stub.display()))?;
        sources.push(stub);
    }
    let mut cc = cc::Build::new();
    cc.target(TARGET)
        .host(TARGET)
        .opt_level(2)
        .debug(false)
        .out_dir(&dir)
        .cargo_metadata(false)
        .warnings(false)
        .pic(true)
        .files(&sources)
        .includes(&spec.include);
    for (k, v) in &spec.defines {
        cc.define(k, v.as_deref());
    }
    let objects = cc
        .try_compile_intermediates()
        .map_err(|e| format!("compiling the C sources: {e}"))?;
    let tool = cc.try_get_compiler().map_err(|e| e.to_string())?;
    let run = |mut c: Command, what: &str| -> Result<(), String> {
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
    };
    if windows {
        let lib = cc::windows_registry::find_tool(TARGET, "lib.exe")
            .ok_or("MSVC's lib.exe (install Visual Studio's C++ build tools)")?;
        let mut c = lib.to_command();
        c.arg("/NOLOGO")
            .arg(format!("/OUT:{}", dir.join(&static_name).display()))
            .args(&objects);
        run(c, "lib.exe")?;
    } else {
        let mut c = Command::new("ar");
        c.arg("crs").arg(dir.join(&static_name)).args(&objects);
        run(c, "ar")?;
    }
    if spec.shared && windows {
        let link = cc::windows_registry::find_tool(TARGET, "link.exe")
            .ok_or("MSVC's link.exe (install Visual Studio's C++ build tools)")?;
        let mut c = link.to_command();
        c.arg("/NOLOGO")
            .arg("/DLL")
            .arg(format!("/OUT:{}", dir.join(&shared_name).display()))
            // Its import library apart from the static one, which has the same name otherwise.
            .arg(format!(
                "/IMPLIB:{}",
                dir.join(format!("{name}-dll.lib")).display()
            ))
            .args(&objects)
            .args(&more_libs);
        for e in exports {
            c.arg(format!("/EXPORT:{e}"));
        }
        for l in &spec.libs {
            c.arg(format!("{l}.lib"));
        }
        run(c, "link.exe")?;
    } else if spec.shared {
        let mut c = tool.to_command();
        if TARGET.contains("apple") {
            c.args(["-dynamiclib", "-undefined", "dynamic_lookup"]);
        } else {
            c.arg("-shared");
        }
        c.args(&objects);
        // Every member of the libraries, so each C function is in it whether or not the mod's
        // own code calls it.
        if TARGET.contains("apple") {
            for l in &more_libs {
                c.arg(format!("-Wl,-force_load,{}", l.display()));
            }
        } else if !more_libs.is_empty() {
            c.arg("-Wl,--whole-archive")
                .args(&more_libs)
                .arg("-Wl,--no-whole-archive");
        }
        c.arg("-o").arg(dir.join(&shared_name));
        for l in &spec.libs {
            c.arg(format!("-l{l}"));
        }
        run(c, "linking the shared library")?;
    }
    // Into place; if another run got there first, its copy is the same, and is kept.
    if std::fs::rename(&dir, &done).is_err() {
        let _ = std::fs::remove_dir_all(&dir);
        if !(built.static_lib.exists() && (built.shared_lib.exists() || !spec.shared)) {
            return Err(format!("moving the built C code to {}", done.display()));
        }
    }
    Ok(built)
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
fn cmake(cm: &CMake, name: &str, out: &Path) -> Result<Vec<PathBuf>, String> {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    fnv(&mut h, b"moddil-cmake 1");
    fnv(&mut h, TARGET.as_bytes());
    match &cm.pinned {
        Some(sha) => {
            fnv(&mut h, sha.as_bytes());
            fnv(&mut h, cm.dir.to_string_lossy().as_bytes());
        }
        None => tree(&cm.dir, &mut h),
    }
    for o in cm.options.iter().chain(&cm.targets).chain(&cm.link) {
        fnv(&mut h, o.as_bytes());
    }
    let build = out.join(format!("{name}-cmake-{h:016x}"));
    let windows = TARGET.contains("windows");
    let file = |l: &str| {
        if windows {
            format!("{l}.lib")
        } else {
            format!("lib{l}.a")
        }
    };
    let find = |build: &Path| -> Vec<Option<PathBuf>> {
        cm.link.iter().map(|l| find_file(build, &file(l))).collect()
    };
    let done = build.join("moddil-built");
    if !done.is_file() {
        // Built in a directory of this process's own, then moved into place, as the mod's own
        // code is: two runs building it at once do not configure over each other.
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
