//! `moddil build`: an executable, a WebAssembly package, a C library or a Python wheel, and
//! the mods' C code they and a run need.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use moddil_native::TargetSpec;
use moddil_native::target::ObjectFormat;
use moddil_project::Project;
use moddil_sema::{ItemTree, ModInfo, Program, ProgramFile, SourceFile};

use crate::program::Checked;
use crate::run::Runner;
use crate::{link, report, wheel};

/// `moddil fetch`: every mod's pinned C source, whether or not a program calls its C.
pub(crate) fn fetch(project: &Project) -> Result<ExitCode, String> {
    let mut n = 0;
    for m in &project.mods {
        for part in m.c.iter().filter(|p| p.pin().is_some()) {
            part.fetched().map_err(|why| {
                format!("fetching the C source `{}` of {}: {why}", part.name, m.name)
            })?;
            // Fetched ahead: kept as one a build read is.
            if let Some(sha) = part.pin() {
                moddil_ffi::mark_read(&moddil_project::sources_dir().join(sha));
            }
            n += 1;
        }
    }
    println!("fetched {n} C source{}", if n == 1 { "" } else { "s" });
    Ok(ExitCode::SUCCESS)
}

/// What `runner` needs of the mods' C code (`ffi.native.1`) before it runs the program: built
/// and loaded for native code and the interpreter; none reached, as WebAssembly.
pub(crate) fn load_c(checked: &Checked, runner: Runner) -> Result<(), String> {
    if matches!(runner, Runner::Wasm) {
        return checked.runs_as_wasm();
    }
    // It runs here: the C code is this machine's.
    for b in c_code(checked, &TargetSpec::host())? {
        moddil_ffi::load(&b.shared_lib)?;
    }
    Ok(())
}

/// Each mod's C code (its manifest's `[c]` table, `ffi.c.1`), compiled for `target` into a cache
/// in the system's temporary directory. A mod's shared library exports the C functions its own
/// `extern "C"` blocks declare.
pub(crate) fn c_code(
    checked: &Checked,
    target: &TargetSpec,
) -> Result<Vec<moddil_ffi::Built>, String> {
    let reached = checked.reached_c(checked.program, target.target);
    let (db, project) = (&checked.db, &checked.project);
    moddil_native::c_code::built_reached(db, checked.program, project, target, &reached)
        .map_err(|why| format!("building the C code: {why}"))
}

/// A build command's outcome as the process's exit code: on failure, its message, printed here
/// for every command.
/// Native code built for `name`, whose sources are `files`, or why it could not be: what the
/// backend refused is shown on the source here, where it is in a file of the program.
fn native_object<T>(
    name: &str,
    files: &[(String, String)],
    built: Result<T, moddil_native::Native>,
) -> Result<T, String> {
    match built {
        Ok(o) => Ok(o),
        Err(moddil_native::Native::Unsupported(what)) => {
            if let Some(d) = what.diagnostic()
                && let Some((file, text)) = files.get(d.file as usize)
            {
                report::diagnostic(file, text, &d);
                return Err(format!("`{name}` cannot be built yet"));
            }
            Err(format!("`{name}` cannot be built yet: {what}"))
        }
        // Building gives no other failure: anything else is the compiler's own.
        Err(_) => Err(format!("building `{name}` failed (a bug in moddil)")),
    }
}

/// The functions marked `#[export]` of mod `mod_` (`ffi.export.1`), in the order they are
/// declared.
fn exports(items: &ItemTree, mod_: u32) -> Vec<u32> {
    (0..items.fns.len() as u32)
        .filter(|&f| {
            let sig = &items.fns[f as usize];
            sig.export.is_some() && items.mod_of(sig.module) == mod_
        })
        .collect()
}

/// `moddil build --wasm`: `main` compiled to WebAssembly, written as the files that run it in a
/// browser or in Node.
pub(crate) fn wasm(checked: &Checked, path: &Path, output: Option<&Path>) -> Result<(), String> {
    let (db, program, name) = (&checked.db, checked.program, &checked.name);
    let main = checked.main_fn()?;
    let glue = output.map_or_else(
        || {
            let stem = path
                .file_stem()
                .map_or_else(|| "main".into(), |s| s.to_os_string());
            PathBuf::from(stem).with_extension("mjs")
        },
        Path::to_path_buf,
    );
    let stem = glue
        .file_stem()
        .map_or_else(|| "main".to_string(), |s| s.to_string_lossy().into_owned());
    let dir = glue.parent().unwrap_or(Path::new("")).to_path_buf();
    let started = std::time::Instant::now();
    let (p, kept) = moddil_wasm::package_kept(db, program, main, &stem)
        .map_err(|what| format!("{name} cannot be built for WASM yet: {what}"))?;
    if crate::program::TIMINGS.get() == Some(&true) {
        if kept {
            eprintln!("timings: the code from the cache, as a build made it before");
        } else {
            let took = crate::program::took(started.elapsed());
            eprintln!("timings: the code generated in {took}");
        }
    }
    let files: [(&str, &[u8]); 4] = [
        (&p.glue.0, p.glue.1.as_bytes()),
        (&p.program.0, &p.program.1),
        (&p.runtime.0, p.runtime.1),
        (&p.html.0, p.html.1.as_bytes()),
    ];
    for (file, bytes) in files {
        let at = dir.join(file);
        std::fs::write(&at, bytes).map_err(|e| format!("writing {}: {e}", at.display()))?;
    }
    Ok(())
}

/// What generates a release build's code (`moddil build --release --backend`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Backend {
    Llvm,
    Cranelift,
}

impl Backend {
    /// The backend `--backend` names.
    pub(crate) fn parse(name: &str) -> Result<Backend, String> {
        match name {
            "llvm" => Ok(Backend::Llvm),
            "cranelift" => Ok(Backend::Cranelift),
            _ => Err("a backend is `llvm` or `cranelift`".to_string()),
        }
    }
}

/// How an executable is built.
pub(crate) struct How<'a> {
    pub(crate) release: bool,
    /// The backend asked for, if one was.
    pub(crate) backend: Option<Backend>,
    pub(crate) options: &'a moddil_native::Options,
    pub(crate) target: &'a TargetSpec,
}

/// The objects of `main`, built as `how` says. A release build's code is LLVM's unless
/// Cranelift is asked for: where no LLVM is installed, or the program reaches what LLVM's
/// lowering does not compile yet, the build fails, and says `--backend cranelift` builds
/// it without (unless LLVM was asked for by name).
fn objects(checked: &Checked, main: u32, how: &How<'_>) -> Result<Vec<Vec<u8>>, String> {
    let (db, program) = (&checked.db, checked.program);
    let build = moddil_native::Build {
        target: *how.target,
        release: how.release,
        threads: how.options.threads,
        parallel: how.options.parallel,
        workers: how.options.workers,
    };
    let llvm = how.release && how.backend != Some(Backend::Cranelift);
    // All the code depends on beside the program and this compiler: the build's options,
    // what generates it, and the checks a verifying build keeps.
    let by = if llvm { moddil_llvm::version() } else { None };
    let verifying = moddil_env::VERIFY_ELIDED.is_set();
    let made_as = format!("objects {build:?} llvm {llvm} {by:?} verifying {verifying}");
    // A build that shows LLVM's IR generates it, and one by an LLVM that is not there fails
    // as it says.
    let kept = !moddil_env::LLVM_IR.is_set() && (by.is_some() || !llvm);
    let started = std::time::Instant::now();
    if kept && let Some(objects) = moddil_interp::checked::made(db, program, &made_as) {
        if crate::program::TIMINGS.get() == Some(&true) {
            eprintln!("timings: the code from the cache, as a build made it before");
        }
        return Ok(objects);
    }
    // The code is an object for each mod, each kept by what it is made from: a debug
    // build's by Cranelift, a release build's by LLVM.
    if kept {
        let built = if llvm {
            moddil_llvm::build_parts(db, program, main, build, &made_as)
        } else {
            moddil_native::build_parts(db, program, main, build, &made_as)
        };
        if let Some(built) = native_object(&checked.name, &checked.files, built)? {
            if crate::program::TIMINGS.get() == Some(&true) {
                let took = crate::program::took(started.elapsed());
                if built.kept {
                    eprintln!("timings: the code from the cache, read in {took}");
                } else {
                    eprintln!("timings: the code generated in {took}");
                }
                if let Some(line) = crate::program::code_parts(&built.parts) {
                    eprintln!("timings: {line}");
                }
            }
            return Ok(built.objects);
        }
    }
    let objects = generated(checked, main, how, build, llvm)?;
    if crate::program::TIMINGS.get() == Some(&true) {
        let took = crate::program::took(started.elapsed());
        eprintln!("timings: the code generated in {took}");
    }
    if kept {
        moddil_interp::checked::keep_made(db, program, &made_as, &objects);
    }
    Ok(objects)
}

/// [`objects`], generated.
fn generated(
    checked: &Checked,
    main: u32,
    how: &How<'_>,
    build: moddil_native::Build,
    llvm: bool,
) -> Result<Vec<Vec<u8>>, String> {
    let (db, program, name) = (&checked.db, checked.program, &checked.name);
    if llvm {
        match moddil_llvm::build_object(db, program, main, build) {
            Ok(objects) => return Ok(objects),
            Err(why) => {
                let Err(why) = native_object::<()>(name, &checked.files, Err(why)) else {
                    unreachable!("an error is given back")
                };
                return Err(if how.backend == Some(Backend::Llvm) {
                    why
                } else {
                    format!(
                        "{why}\nmoddil: a release build is LLVM's: `--backend cranelift` \
                         builds it with Cranelift instead"
                    )
                });
            }
        }
    }
    let built = moddil_native::build_object(db, program, main, build);
    Ok(vec![native_object(name, &checked.files, built)?])
}

/// `moddil build`: `main` compiled ahead of time for `how.target`, linked into an
/// executable.
pub(crate) fn executable(
    checked: &Checked,
    path: &Path,
    output: Option<&Path>,
    how: &How<'_>,
    c: &[moddil_ffi::Built],
) -> Result<(), String> {
    let (release, target) = (how.release, how.target);
    let main = checked.main_fn()?;
    let objects = objects(checked, main, how)?;
    let out = output.map_or_else(
        || {
            let stem = path
                .file_stem()
                .map_or_else(|| "main".into(), |s| s.to_os_string());
            PathBuf::from(stem).with_extension(target.exe_suffix().trim_start_matches('.'))
        },
        Path::to_path_buf,
    );
    let started = std::time::Instant::now();
    link::link(&objects, &out, release, c, target)
        .map_err(|why| format!("linking {}: {why}", out.display()))?;
    if crate::program::TIMINGS.get() == Some(&true) {
        let took = crate::program::took(started.elapsed());
        eprintln!("timings: linked in {took}");
    }
    Ok(())
}

/// `moddil build --wheel` (`ffi.python.1`): the root mod's `#[export(python)]` functions and
/// structs as a Python extension module for `target`, its stubs and a wheel, in `dir`.
pub(crate) fn wheel(
    checked: &Checked,
    dir: Option<&Path>,
    c: &[moddil_ffi::Built],
    target: &TargetSpec,
) -> Result<(), String> {
    let (db, program, project) = (&checked.db, checked.program, &checked.project);
    let items = checked.items();
    let name = project
        .mods
        .first()
        .map_or("module", |m| m.name.as_str())
        .to_string();
    let bindings = moddil_py::generate(items, &name, 0).map_err(|problems| {
        let mut lines = problems.iter().map(ToString::to_string).collect::<Vec<_>>();
        lines.push(format!("`{name}` cannot be built as a Python module yet"));
        lines.join("\nmoddil: ")
    })?;
    let python = wheel::find_python(target)?;
    // The program with the shims: a mod of their own, over the user's.
    let shim_mod = project.mods.len() as u32;
    let mut files: Vec<ProgramFile> = program.files(db).clone();
    files.push(ProgramFile {
        source: SourceFile::new(db, "<python shims>".to_string(), bindings.shims.clone()),
        mod_: shim_mod,
        module: Vec::new(),
        exe: false,
        compiler_from: Some(0),
    });
    let mut mods: Vec<ModInfo> = program.mods(db).clone();
    mods.push(ModInfo {
        name: "__python".to_string(),
        deps: vec![(name.clone(), 0)],
        stub: false,
        unsafe_ok: true,
        os_ok: false,
        // The shims are the glue C calls: foreign code (`mod.caps.2`).
        ffi_ok: true,
        runtime_ok: true,
        alloc_checked: false,
        contracts_tested: false,
        contracts: Vec::new(),
        config: Vec::new(),
    });
    let with_shims = Program::new(db, files, mods, *program.target(db));
    let diagnostics = moddil_interp::diagnostics(db, with_shims);
    if moddil_interp::has_errors(db, with_shims) {
        let shim_file = with_shims.files(db).len() as u32 - 1;
        for d in &diagnostics {
            if d.file == shim_file {
                report::diagnostic("<python shims>", &bindings.shims, d);
            }
        }
        return Err(format!(
            "the Python shims for `{name}` do not check (a bug in moddil)"
        ));
    }
    let shim_items = moddil_sema::item_tree(db, with_shims);
    let exports = exports(shim_items, shim_mod);
    let object = native_object(
        &name,
        &checked.files,
        moddil_native::build_library(db, with_shims, &exports, *target),
    )?;
    let dir = dir.map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let build = dir.join("build");
    std::fs::create_dir_all(&build).map_err(|e| format!("creating {}: {e}", build.display()))?;
    let glue_c = build.join(format!("{name}_glue.c"));
    std::fs::write(&glue_c, &bindings.glue)
        .map_err(|e| format!("writing {}: {e}", glue_c.display()))?;
    let spec = moddil_ffi::CSpec {
        parts: vec![moddil_ffi::Part {
            name: "glue".to_string(),
            kind: moddil_ffi::PartKind::Sources {
                sources: vec![glue_c],
                include: vec![python.include.clone()],
                defines: Vec::new(),
            },
            libs: Vec::new(),
        }],
        shared: false,
        of: name.clone(),
        fetched: None,
    };
    let glue = moddil_ffi::build(&spec, &format!("{name}_glue"), &build, &[], target)
        .map_err(|why| format!("compiling the Python glue: {why}"))?;
    let module_name = if target.object_format() == ObjectFormat::Coff {
        format!("{name}.pyd")
    } else {
        format!("{name}.abi3.so")
    };
    let module = dir.join(&module_name);
    link::link_extension(
        &object,
        &module,
        &name,
        &glue.static_libs[0],
        python.lib.as_deref(),
        c,
        target,
    )
    .map_err(|why| format!("linking the Python module `{name}`: {why}"))?;
    let pyi = dir.join(format!("{name}.pyi"));
    std::fs::write(&pyi, &bindings.pyi).map_err(|e| format!("writing {}: {e}", pyi.display()))?;
    // The manifest's version (`mod.1`), or 0.1.0.
    let version = project
        .mods
        .first()
        .and_then(|m| m.version.as_deref())
        .unwrap_or("0.1.0");
    let w = wheel::write(
        &dir,
        &name,
        version,
        &module,
        &module_name,
        &bindings.pyi,
        target,
    )?;
    eprintln!(
        "moddil: wrote {} (for {}), and {} beside it",
        w.display(),
        python.exe,
        module.display()
    );
    Ok(())
}

/// `moddil build --lib` (`ffi.export.1`): the root mod's `#[export]` functions, as a shared
/// library linked with the runtime (or, `static_lib`, a static library holding it), and their
/// header, in `dir`, for `target`.
pub(crate) fn library(
    checked: &Checked,
    dir: Option<&Path>,
    static_lib: bool,
    c: &[moddil_ffi::Built],
    target: &TargetSpec,
) -> Result<(), String> {
    let (db, program, project) = (&checked.db, checked.program, &checked.project);
    let items = checked.items();
    let exports = exports(items, 0);
    let name = project
        .mods
        .first()
        .map_or("lib", |m| m.name.as_str())
        .to_string();
    if exports.is_empty() {
        return Err(format!(
            "`{name}` has no `#[export]` function to build a library of"
        ));
    }
    let object = native_object(
        &name,
        &checked.files,
        moddil_native::build_library(db, program, &exports, *target),
    )?;
    let dir = dir.map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    // The exports, and `moddil_trapped`, which says whether the last call trapped (`ffi.export.3`).
    let symbols: Vec<String> = exports
        .iter()
        .map(|&f| items.fns[f as usize].name.clone())
        .chain(["moddil_trapped".to_string()])
        .collect();
    let header = moddil_native::header(db, program, &exports, &name);
    let h = dir.join(format!("{name}.h"));
    std::fs::write(&h, header).map_err(|e| format!("writing {}: {e}", h.display()))?;
    if static_lib {
        let (lib, args) = link::archive_library(&object, &dir, &name, c, target)
            .map_err(|why| format!("archiving `{name}`: {why}"))?;
        let line = dir.join(format!("{name}.link"));
        std::fs::write(&line, format!("{}\n", args.join(" ")))
            .map_err(|e| format!("writing {}: {e}", line.display()))?;
        eprintln!(
            "moddil: wrote {}, {} and {} (link a program with it and: {})",
            lib.display(),
            h.display(),
            line.display(),
            args.join(" ")
        );
        return Ok(());
    }
    let lib = link::link_library(&object, &dir, &name, &symbols, c, target)
        .map_err(|why| format!("linking `{name}`: {why}"))?;
    eprintln!("moddil: wrote {} and {}", lib.display(), h.display());
    Ok(())
}
