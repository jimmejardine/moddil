//! Linking a built program: its object file and `moddil-rt-main`, the runtime's static library,
//! into an executable (`compiler.md`: Builds).
//!
//! - **A build** links with the system's linker: MSVC's `link.exe` on Windows, `cc` elsewhere.
//! - **A release build** links with `lld`, the one the Rust toolchain ships as `rust-lld`, or
//!   with `mold` where it is installed. On Linux, its line tables are then split off into
//!   `name.debug`, which the executable names (`.gnu_debuglink`); on macOS, `dsymutil` gathers
//!   them into `name.dSYM` where it is installed.
//!
//! Each takes the target the object was built for ([`TargetSpec`]): its linker's kind and its
//! files' names are the description's, not the machine's this runs on. The tools themselves run
//! here, and the runtime library is this machine's, so a link for another target is refused
//! ([`library`]).
//!
//! The program's object file is on disk while its link runs, and no longer ([`Object`]), as is
//! the directory `ar` makes a static library in ([`Staging`]); nothing else beside the output is
//! written but what the build makes.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use moddil_native::TargetSpec;
use moddil_native::target::{Linker, ObjectFormat};

/// The runtime library's file name for target `t`.
fn library_name(t: &TargetSpec) -> String {
    t.static_lib("moddil_rt_main")
}

/// Where the runtime library for target `t` is: where `MODDIL_RT_LIB` says, or beside the
/// `moddil` executable (where the workspace's build puts it). The one there is built for the
/// machine this runs on, so another target is refused.
fn library(t: &TargetSpec) -> Result<PathBuf, String> {
    t.host_only("the runtime library")?;
    if let Some(p) = std::env::var_os("MODDIL_RT_LIB") {
        return Ok(PathBuf::from(p));
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = exe.parent().ok_or("the moddil executable's directory")?;
    let at = dir.join(library_name(t));
    if at.exists() {
        return Ok(at);
    }
    Err(format!(
        "the runtime library {} is not beside {} (build it with `cargo build -p moddil-rt-main`, \
         or say where it is with MODDIL_RT_LIB)",
        library_name(t),
        exe.display()
    ))
}

/// Links `objects` (the object files' bytes, built for `t`: the program's first) with the
/// runtime into executable `out`.
pub(crate) fn link(
    objects: &[Vec<u8>],
    out: &Path,
    release: bool,
    c: &[moddil_ffi::Built],
    t: &TargetSpec,
) -> Result<(), String> {
    let lib = library(t)?;
    let (object, more) = objects.split_first().ok_or("no object to link")?;
    let obj = Object::beside(out, object, t)?;
    let mut cmd = if release {
        release_linker(obj.path(), &lib, out, t)?
    } else {
        linker(obj.path(), &lib, out, t)?
    };
    let more = (more.iter())
        .map(|bytes| Object::beside(out, bytes, t))
        .collect::<Result<Vec<_>, _>>()?;
    for o in &more {
        cmd.arg(o.path());
    }
    c_libs(&mut cmd, c, t);
    run(cmd, "the linker")?;
    if release {
        // While the object is there: macOS's line tables are read from it.
        split_debug(out, t)?;
    }
    Ok(())
}

/// Links `object` (a library's, `moddil build --lib`, built for `t`) with the runtime and the
/// mods' C code into a shared library in `dir`, exporting `symbols`: `name.dll` (and its import
/// library, `name.lib`) for Windows, `libname.dylib` for macOS, `libname.so` elsewhere. Its path.
pub(crate) fn link_library(
    object: &[u8],
    dir: &Path,
    name: &str,
    symbols: &[String],
    c: &[moddil_ffi::Built],
    t: &TargetSpec,
) -> Result<PathBuf, String> {
    let out = dir.join(t.shared_lib(name));
    link_shared(&Shared {
        t,
        object,
        out: &out,
        implib: &dir.join(format!("{name}.lib")),
        exports: symbols,
        inputs: &[],
        windows_inputs: &[],
        python: false,
        c,
    })?;
    Ok(out)
}

/// Links `object` (the Python shims' library) with the runtime, the C glue `glue` (a static
/// library), the mods' C code and Python's stable ABI into the extension module `out`, which
/// exports `PyInit_name` (`ffi.python.1`).
pub(crate) fn link_extension(
    object: &[u8],
    out: &Path,
    name: &str,
    glue: &Path,
    python_lib: Option<&Path>,
    c: &[moddil_ffi::Built],
    t: &TargetSpec,
) -> Result<(), String> {
    let dir = out.parent().ok_or("the module's directory")?;
    let python: Vec<PathBuf> = python_lib.map(Path::to_path_buf).into_iter().collect();
    link_shared(&Shared {
        t,
        object,
        out,
        implib: &dir.join(format!("{name}-module.lib")),
        exports: &[format!("PyInit_{name}")],
        inputs: &[glue.to_path_buf()],
        windows_inputs: &python,
        python: true,
        c,
    })
}

/// Merges `object` (a library's, `moddil build --lib --static`) with the runtime and the mods' C
/// code into the static library `name.lib` (Windows) or `libname.a` in `dir`, with `lib.exe`,
/// macOS's `libtool`, or `ar`; the archiver replaces the library that is there. Its path, and
/// the arguments a C program's link needs beside it: the system libraries the runtime and the C
/// code use.
pub(crate) fn archive_library(
    object: &[u8],
    dir: &Path,
    name: &str,
    c: &[moddil_ffi::Built],
    t: &TargetSpec,
) -> Result<(PathBuf, Vec<String>), String> {
    let lib = library(t)?;
    let out = dir.join(t.static_lib(name));
    let inputs: Vec<&Path> = std::iter::once(lib.as_path())
        .chain(
            c.iter()
                .flat_map(|b| b.static_libs.iter().map(PathBuf::as_path)),
        )
        .collect();
    if t.linker() == Linker::Gnu {
        ar(object, &out, &inputs)?;
    } else {
        let obj = Object::beside(&out, object, t)?;
        captured(archiver(&out, obj.path(), &inputs, t)?, &[], "the archiver")?;
    }
    let mut args = system_lib_args(t);
    for b in c {
        args.extend(b.libs.iter().map(|l| lib_arg(l, t)));
    }
    Ok((out, args))
}

/// The command of the archiver that takes its inputs as arguments, over `obj` and the static
/// libraries `inputs`, into `out`: `lib.exe` for Windows, `libtool` elsewhere (macOS's).
fn archiver(out: &Path, obj: &Path, inputs: &[&Path], t: &TargetSpec) -> Result<Command, String> {
    let mut cmd;
    if t.linker() == Linker::Msvc {
        cmd = msvc_tool("lib.exe", "lib.exe", t)?.to_command();
        cmd.arg("/NOLOGO")
            .arg(format!("/OUT:{}", out.display()))
            .arg(obj)
            .args(inputs);
    } else {
        cmd = Command::new("libtool");
        cmd.arg("-static").arg("-o").arg(out).arg(obj).args(inputs);
    }
    Ok(cmd)
}

/// Merges `object` and the static libraries `inputs` into `out` with `ar` (GNU's, or LLVM's).
/// It adds an archive's members only by an MRI script, whose paths are bare words: a space ends
/// one, older ones end at a `+` too, and nothing quotes either. So the archive is made in a
/// [`Staging`] directory, where every file has a name a script can hold, and moved to `out`.
fn ar(object: &[u8], out: &Path, inputs: &[&Path]) -> Result<(), String> {
    let staging = Staging::beside(out)?;
    let dir = staging.path();
    let wrote = |at: PathBuf, r: std::io::Result<()>| {
        r.map_err(|e| format!("writing {}: {e}", at.display()))
    };
    let at = dir.join(STAGED_OBJECT);
    wrote(at.clone(), std::fs::write(&at, object))?;
    for (k, input) in inputs.iter().enumerate() {
        let at = dir.join(staged_input(k));
        let to = std::path::absolute(input);
        wrote(at.clone(), to.and_then(|to| link_to(&to, &at)))?;
    }
    let mut cmd = tool("AR", "ar");
    cmd.arg("-M").current_dir(dir);
    captured(cmd, ar_script(inputs.len()).as_bytes(), "the archiver")?;
    wrote(
        out.to_path_buf(),
        std::fs::rename(dir.join(STAGED_ARCHIVE), out),
    )
}

/// The object file's name in a [`Staging`] directory, and so its member's in the archive.
const STAGED_OBJECT: &str = "moddil.o";

/// The archive's name in a [`Staging`] directory.
const STAGED_ARCHIVE: &str = "out.a";

/// The name of the link to static library `k` of the inputs in a [`Staging`] directory.
fn staged_input(k: usize) -> String {
    format!("{k}.a")
}

/// `ar`'s MRI script, run in a [`Staging`] directory: the object, and each member of the `inputs`
/// static libraries, into the archive.
fn ar_script(inputs: usize) -> String {
    let mut script = format!("create {STAGED_ARCHIVE}\naddmod {STAGED_OBJECT}\n");
    for k in 0..inputs {
        script.push_str(&format!("addlib {}\n", staged_input(k)));
    }
    script.push_str("save\nend\n");
    script
}

/// Makes `at` a link to the file `to`.
fn link_to(to: &Path, at: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(to, at);
    #[cfg(windows)]
    return std::os::windows::fs::symlink_file(to, at);
}

/// A directory of `ar`'s, on disk while it runs: removed with what is in it when dropped,
/// however the archiver ends.
struct Staging(PathBuf);

impl Staging {
    /// Makes the directory beside `out`, the archive, as a new one: `out`'s name and the first
    /// `.N.ar` nothing there has, so it is never a directory of the user's.
    fn beside(out: &Path) -> Result<Self, String> {
        let mut n = 0u32;
        loop {
            let at = out.with_added_extension(format!("{n}.ar"));
            match std::fs::create_dir(&at) {
                Ok(()) => return Ok(Self(at)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
                Err(e) => return Err(format!("writing {}: {e}", at.display())),
            }
        }
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A shared library's link ([`link_shared`]).
struct Shared<'a> {
    /// What it is linked for.
    t: &'a TargetSpec,
    /// The Moddil object's bytes.
    object: &'a [u8],
    /// The library.
    out: &'a Path,
    /// On Windows, where its import library goes.
    implib: &'a Path,
    /// The symbols it exports.
    exports: &'a [String],
    /// More inputs, before the runtime (a static library whose symbols are exported).
    inputs: &'a [PathBuf],
    /// More inputs on Windows only, after the runtime (Python's `python3.lib`).
    windows_inputs: &'a [PathBuf],
    /// A Python extension module: on macOS, Python's symbols are left for the interpreter
    /// that loads it.
    python: bool,
    /// The mods' C code.
    c: &'a [moddil_ffi::Built],
}

/// Links a shared library of `l.object` with the runtime: on Windows with `link.exe`, its
/// exports named; elsewhere with `cc`, each export kept even if only a static input defines it.
fn link_shared(l: &Shared<'_>) -> Result<(), String> {
    let lib = library(l.t)?;
    let obj = Object::beside(l.out, l.object, l.t)?;
    let mut cmd = shared_linker(l, obj.path(), &lib)?;
    system_libs(&mut cmd, l.t);
    c_libs(&mut cmd, l.c, l.t);
    captured(cmd, &[], "the linker")
}

/// The linker's command for the shared library `l` of `obj` and `lib`, before the system's and
/// the C code's libraries.
fn shared_linker(l: &Shared<'_>, obj: &Path, lib: &Path) -> Result<Command, String> {
    let mut cmd;
    if l.t.linker() == Linker::Msvc {
        cmd = msvc_link(l.t)?;
        cmd.arg("/NOLOGO")
            .arg("/DLL")
            .arg(format!("/OUT:{}", l.out.display()))
            .arg(format!("/IMPLIB:{}", l.implib.display()));
        for s in l.exports {
            cmd.arg(format!("/EXPORT:{s}"));
        }
        cmd.arg(obj).args(l.inputs).arg(lib).args(l.windows_inputs);
    } else {
        let mac = l.t.linker() == Linker::Darwin;
        cmd = tool("CC", "cc");
        cmd.arg(if mac { "-dynamiclib" } else { "-shared" });
        if mac && l.python {
            cmd.args(["-undefined", "dynamic_lookup"]);
        }
        // An export only a static input defines would be left out without `-u`, as nothing
        // in the link refers to it (Windows has `/EXPORT` for this).
        if !l.inputs.is_empty() {
            for s in l.exports {
                cmd.arg(format!("-Wl,-u,{}{s}", if mac { "_" } else { "" }));
            }
        }
        cmd.arg(obj).args(l.inputs).arg(lib).arg("-o").arg(l.out);
    }
    Ok(cmd)
}

/// A program's object file, a link's input, on disk while the link runs: removed when dropped,
/// however the link ends.
struct Object(PathBuf);

impl Object {
    /// Writes the object `bytes` beside `out`, the link's output, as a new file: `out`'s name
    /// and the first `.N.obj` (or `.N.o`) no file there has, so it is never a file of the
    /// user's, whatever `out` is called.
    fn beside(out: &Path, bytes: &[u8], t: &TargetSpec) -> Result<Self, String> {
        if out.file_name().is_none() {
            return Err("its path names no file".to_string());
        }
        let extension = t.object_extension();
        let mut n = 0u32;
        loop {
            let at = out.with_added_extension(format!("{n}.{extension}"));
            match std::fs::File::create_new(&at) {
                Ok(mut file) => {
                    let object = Self(at);
                    return match file.write_all(bytes) {
                        Ok(()) => Ok(object),
                        Err(e) => Err(format!("writing {}: {e}", object.0.display())),
                    };
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
                Err(e) => return Err(format!("writing {}: {e}", at.display())),
            }
        }
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Object {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Runs `cmd`, named `what` in the error if it does not run or fails; its output is the
/// user's to read.
fn run(mut cmd: Command, what: &str) -> Result<(), String> {
    let s = cmd.status().map_err(|e| format!("running {what}: {e}"))?;
    if s.success() {
        Ok(())
    } else {
        Err(format!("{what} failed ({s})"))
    }
}

/// Runs `cmd`, named `what` in the error if it does not run or fails, with `input` on its
/// standard input; what it printed is in the error if it failed. The input is written while
/// the output is read, so neither waits for the other.
fn captured(mut cmd: Command, input: &[u8], what: &str) -> Result<(), String> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("running {what}: {e}"))?;
    let stdin = child.stdin.take();
    let o = std::thread::scope(|s| {
        // A tool that ends without reading it all says why itself.
        s.spawn(move || stdin.map(|mut stdin| stdin.write_all(input)));
        child.wait_with_output()
    })
    .map_err(|e| format!("running {what}: {e}"))?;
    if !o.status.success() {
        return Err(format!(
            "{what} failed ({}):\n{}{}",
            o.status,
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        ));
    }
    Ok(())
}

/// The tool the environment variable `var` names, or `default` from the path.
fn tool(var: &str, default: &str) -> Command {
    Command::new(std::env::var_os(var).unwrap_or_else(|| default.into()))
}

/// MSVC's tool `exe` for target `t` (its triple), with its environment; `what` names what is
/// missing without it.
fn msvc_tool(exe: &str, what: &str, t: &TargetSpec) -> Result<cc::Tool, String> {
    cc::windows_registry::find_tool(&t.triple(), exe)
        .ok_or_else(|| format!("MSVC's {what} (install Visual Studio's C++ build tools)"))
}

/// MSVC's `link.exe` for target `t`, with its environment.
fn msvc_link(t: &TargetSpec) -> Result<Command, String> {
    Ok(msvc_tool("link.exe", "link.exe", t)?.to_command())
}

/// The system libraries the runtime needs (Rust's standard library's): the ones
/// `rustc --print native-static-libs` lists for `moddil-rt-main` on each target.
fn system_lib_args(t: &TargetSpec) -> Vec<String> {
    let libs: &[&str] = match t.linker() {
        Linker::Msvc => &WINDOWS_LIBS,
        // `-lobjc`: the runtime's signal handling (`ctrlc`, through `dispatch2` and `objc2`)
        // uses Apple's Objective-C runtime; libdispatch is part of libSystem.
        Linker::Darwin => &["-lSystem", "-lobjc", "-lc", "-lm"],
        Linker::Gnu => &[
            "-lgcc_s",
            "-lutil",
            "-lrt",
            "-lpthread",
            "-lm",
            "-ldl",
            "-lc",
        ],
        // Nothing is linked: the compiler writes the module.
        Linker::Wasm => &[],
    };
    libs.iter().map(|s| (*s).to_string()).collect()
}

fn system_libs(cmd: &mut Command, t: &TargetSpec) {
    cmd.args(system_lib_args(t));
}

/// The argument for the system library `l` of target `t`'s linker.
fn lib_arg(l: &str, t: &TargetSpec) -> String {
    if t.linker() == Linker::Msvc {
        format!("{l}.lib")
    } else {
        format!("-l{l}")
    }
}

/// The mods' C code (`ffi.c.1`): its static libraries, and the system libraries it needs.
fn c_libs(cmd: &mut Command, c: &[moddil_ffi::Built], t: &TargetSpec) {
    for b in c {
        cmd.args(&b.static_libs);
        for l in &b.libs {
            cmd.arg(lib_arg(l, t));
        }
    }
}

/// Where the Rust toolchain's own tools are (`rust-lld`, `rust-objcopy`, the `gcc-ld` wrappers):
/// `lib/rustlib/<host>/bin` in its sysroot, both as `rustc` names them.
fn rust_tools() -> Result<PathBuf, String> {
    let why = "to find rust-lld (release builds link with Rust's lld)";
    let out = tool("RUSTC", "rustc")
        .args(["--print", "sysroot", "--print", "host-tuple"])
        .output()
        .map_err(|e| format!("running rustc, {why}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "rustc, asked for its sysroot and host {why}, failed ({}):\n{}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let printed = String::from_utf8_lossy(&out.stdout);
    let mut lines = printed.lines().map(str::trim);
    let (Some(sysroot), Some(host)) = (lines.next(), lines.next()) else {
        return Err(format!(
            "rustc, asked for its sysroot and host {why}, printed: {printed}"
        ));
    };
    let dir = Path::new(sysroot)
        .join("lib/rustlib")
        .join(host)
        .join("bin");
    if dir.join(exe("rust-lld")).exists() {
        Ok(dir)
    } else {
        Err(format!("rust-lld is not in {}", dir.display()))
    }
}

/// `name` with the executable extension of the machine this runs on: a tool's, run here.
fn exe(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// Whether `name` runs from the path.
fn on_path(name: &str) -> bool {
    Command::new(name)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// A release build's linker command: `rust-lld` as `lld-link` for Windows, with the MSVC
/// libraries' paths from `link.exe`'s environment; elsewhere `cc` with `mold` if it is on the
/// path, else with Rust's `lld` (through its `gcc-ld` wrappers).
fn release_linker(obj: &Path, lib: &Path, out: &Path, t: &TargetSpec) -> Result<Command, String> {
    if t.linker() == Linker::Msvc {
        let tools = rust_tools()?;
        let msvc = msvc_tool("link.exe", "libraries", t)?;
        let mut cmd = Command::new(tools.join(exe("rust-lld")));
        cmd.args(["-flavor", "link"]);
        for (k, v) in msvc.get_envs() {
            cmd.env(k, v);
        }
        cmd.arg("/NOLOGO")
            .arg(format!("/OUT:{}", out.display()))
            .arg("/SUBSYSTEM:CONSOLE")
            .arg("/OPT:REF,ICF")
            .arg(obj)
            .arg(lib);
        system_libs(&mut cmd, t);
        return Ok(cmd);
    }
    let mut cmd = linker(obj, lib, out, t)?;
    if on_path("mold") {
        cmd.arg("-fuse-ld=mold");
    } else {
        let tools = rust_tools()?;
        cmd.arg("-B").arg(tools.join("gcc-ld")).arg("-fuse-ld=lld");
    }
    Ok(cmd)
}

/// Splits a release build's line tables off executable `out`, where its target has a place
/// for them: on Linux into `name.debug` (`rust-objcopy`, or the system's `objcopy`), which the
/// executable then names; on macOS into `name.dSYM`, if `dsymutil` is installed (it reads them
/// from the object, which is removed after). `name` is the executable's whole file name.
/// Windows has none yet.
fn split_debug(out: &Path, t: &TargetSpec) -> Result<(), String> {
    match t.object_format() {
        ObjectFormat::MachO => {
            if on_path("dsymutil") {
                let _ = Command::new("dsymutil").arg(out).status();
            }
            return Ok(());
        }
        ObjectFormat::Coff | ObjectFormat::Wasm => return Ok(()),
        ObjectFormat::Elf => {}
    }
    let objcopy = rust_tools()
        .map(|d| d.join(exe("rust-objcopy")))
        .ok()
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from("objcopy"));
    let debug = out.with_added_extension("debug");
    let copy = |args: &[&std::ffi::OsStr]| -> Result<(), String> {
        let mut cmd = Command::new(&objcopy);
        cmd.args(args);
        run(cmd, &objcopy.display().to_string())
    };
    copy(&[
        "--only-keep-debug".as_ref(),
        out.as_os_str(),
        debug.as_os_str(),
    ])?;
    let link = format!("--add-gnu-debuglink={}", debug.display());
    copy(&["--strip-debug".as_ref(), link.as_ref(), out.as_os_str()])
}

/// The system libraries a Windows program needs beside the runtime (Rust's standard library's).
const WINDOWS_LIBS: [&str; 7] = [
    "kernel32.lib",
    "ntdll.lib",
    "userenv.lib",
    "ws2_32.lib",
    "dbghelp.lib",
    "synchronization.lib",
    "msvcrt.lib",
];

/// The linker's command for `obj` and `lib` into `out`: MSVC's `link.exe` for Windows, with the
/// system libraries Rust's standard library needs; the system's `cc` elsewhere.
fn linker(obj: &Path, lib: &Path, out: &Path, t: &TargetSpec) -> Result<Command, String> {
    let mut cmd = if t.linker() == Linker::Msvc {
        let mut cmd = msvc_link(t)?;
        cmd.arg("/NOLOGO")
            .arg(format!("/OUT:{}", out.display()))
            .arg("/SUBSYSTEM:CONSOLE")
            .arg(obj)
            .arg(lib);
        cmd
    } else {
        let mut cmd = tool("CC", "cc");
        cmd.arg(obj).arg(lib).arg("-o").arg(out);
        cmd
    };
    system_libs(&mut cmd, t);
    Ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `ar`'s script names only the staged files, by names with nothing a script ends a path
    /// at: where the library is built, and where its inputs are, is not in it.
    #[test]
    fn ars_script_names_only_staged_files() {
        let script = ar_script(2);
        assert_eq!(
            script,
            "create out.a\naddmod moddil.o\naddlib 0.a\naddlib 1.a\nsave\nend\n"
        );
        for line in script.lines() {
            let path = line.split_once(' ').map_or("", |(_, path)| path);
            assert!(
                path.chars().all(|c| c.is_ascii_alphanumeric() || c == '.'),
                "{line}"
            );
        }
    }

    /// A tool that prints as it reads, more of both than a pipe holds, is run to its end:
    /// writing all its input before reading any of its output would wait for ever.
    #[test]
    fn a_tool_that_prints_as_it_reads_ends() {
        let input = "a line of an archiver's script\n".repeat(100_000);
        // Each echoes its input, and then fails.
        let cmd = if cfg!(windows) {
            let mut cmd = Command::new("cmd");
            cmd.args(["/C", "findstr line & exit 3"]);
            cmd
        } else {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", "cat; exit 3"]);
            cmd
        };
        let failed = captured(cmd, input.as_bytes(), "the echo").expect_err("it fails");
        assert!(failed.starts_with("the echo failed"), "{}", &failed[..200]);
        assert_eq!(
            failed.matches("a line of an archiver's script").count(),
            100_000
        );
    }
}
