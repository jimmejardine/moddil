//! `moddil build`: an executable, a WebAssembly package, a C library or a Python wheel, and
//! the mods' C code they and a run need.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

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
    for b in c_code(checked)? {
        moddil_ffi::load(&b.shared_lib)?;
    }
    Ok(())
}

/// Each mod's C code (its manifest's `[c]` table, `ffi.c.1`), compiled into a cache in the
/// system's temporary directory. A mod's shared library exports the C functions its own
/// `extern "C"` blocks declare.
pub(crate) fn c_code(checked: &Checked) -> Result<Vec<moddil_ffi::Built>, String> {
    built_c(checked).map_err(|why| format!("building the C code: {why}"))
}

fn built_c(checked: &Checked) -> Result<Vec<moddil_ffi::Built>, String> {
    let (db, program, project) = (&checked.db, checked.program, &checked.project);
    let items = checked.items();
    // Only the mods whose C the program may call: one it never calls is not fetched or built.
    let host = moddil_syntax::target::Target::host();
    let reached: std::collections::HashSet<u32> = moddil_mir::reached_c(db, program, host)
        .into_iter()
        .map(|f| items.mod_of(items.fns[f as usize].module))
        .collect();
    let mut out = Vec::new();
    for (i, m) in project.mods.iter().enumerate() {
        if m.c.is_empty() || !reached.contains(&(i as u32)) {
            continue;
        }
        let exports: Vec<String> = items
            .fns
            .iter()
            .filter(|f| f.foreign && items.mod_of(f.module) == i as u32)
            .map(|f| f.name.clone())
            .collect();
        // Each part fetched, in order: a later one may name an earlier one's files.
        let mut parts = Vec::new();
        for part in
            m.c.iter()
                .filter(|p| p.when.as_ref().is_none_or(|w| w.eval(&host)))
        {
            let part = part.fetched()?;
            parts.push(ffi_part(&part)?);
        }
        let spec = moddil_ffi::CSpec {
            parts,
            shared: true,
        };
        // A file name: `moddil.com/aws-lc` is `moddil_com_aws_lc`.
        let name: String = if m.name.is_empty() {
            "c".to_string()
        } else {
            m.name
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                .collect()
        };
        let name = name.as_str();
        let dir = moddil_project::cache_dir().join("c");
        out.push(moddil_ffi::build(&spec, name, &dir, &exports)?);
    }
    Ok(out)
}

/// A part of a mod's C code, fetched, as `moddil_ffi` builds it.
fn ffi_part(part: &moddil_project::CPart) -> Result<moddil_ffi::Part, String> {
    let kind = match &part.build {
        moddil_project::Build::Sources {
            sources,
            include,
            defines,
        } => moddil_ffi::PartKind::Sources {
            sources: sources.clone(),
            include: include.clone(),
            defines: defines
                .iter()
                .map(|d| match d.split_once('=') {
                    Some((k, v)) => (k.to_string(), Some(v.to_string())),
                    None => (d.clone(), None),
                })
                .collect(),
        },
        moddil_project::Build::CMake {
            dir,
            options,
            targets,
            link,
        } => moddil_ffi::PartKind::CMake(moddil_ffi::CMake {
            dir: dir.clone(),
            options: options.clone(),
            targets: targets.clone(),
            link: link.clone(),
            pinned: part.pin().map(str::to_string),
        }),
        moddil_project::Build::Prebuilt { .. } => {
            moddil_ffi::PartKind::Prebuilt(part.static_libs()?)
        }
    };
    Ok(moddil_ffi::Part {
        name: part.name.clone(),
        kind,
        libs: part.libs.clone(),
    })
}

/// A build command's outcome as the process's exit code: on failure, its message, printed here
/// for every command.
/// Native code built for `name`, or why it could not be.
fn native_object(
    name: &str,
    built: Result<Vec<u8>, moddil_native::Native>,
) -> Result<Vec<u8>, String> {
    match built {
        Ok(o) => Ok(o),
        Err(moddil_native::Native::Unsupported(what)) => {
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
            sig.export && items.mod_of(sig.module) == mod_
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
    let p = moddil_wasm::package(db, program, main, &stem)
        .map_err(|what| format!("{name} cannot be built for WASM yet: {what}"))?;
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

/// `moddil build`: `main` compiled ahead of time, linked into an executable.
pub(crate) fn executable(
    checked: &Checked,
    path: &Path,
    output: Option<&Path>,
    release: bool,
    options: &moddil_native::Options,
    c: &[moddil_ffi::Built],
) -> Result<(), String> {
    let (db, program, name) = (&checked.db, checked.program, &checked.name);
    let main = checked.main_fn()?;
    let how = moddil_native::Build {
        release,
        threads: options.threads,
        parallel: options.parallel,
        workers: options.workers,
    };
    let built = moddil_native::build_object(db, program, main, how);
    let object = native_object(name, built)?;
    let out = output.map_or_else(
        || {
            let stem = path
                .file_stem()
                .map_or_else(|| "main".into(), |s| s.to_os_string());
            PathBuf::from(stem).with_extension(std::env::consts::EXE_EXTENSION)
        },
        Path::to_path_buf,
    );
    link::link(&object, &out, release, c).map_err(|why| format!("linking {}: {why}", out.display()))
}

/// `moddil build --wheel` (`ffi.python.1`): the root mod's `#[export(python)]` functions and
/// structs as a Python extension module, its stubs and a wheel, in `dir`.
pub(crate) fn wheel(
    checked: &Checked,
    dir: Option<&Path>,
    c: &[moddil_ffi::Built],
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
    let python = wheel::find_python()?;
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
        contracts: Vec::new(),
    });
    let with_shims = Program::new(db, files, mods);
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
        moddil_native::build_library(db, with_shims, &exports),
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
    };
    let glue = moddil_ffi::build(&spec, &format!("{name}_glue"), &build, &[])
        .map_err(|why| format!("compiling the Python glue: {why}"))?;
    let module_name = if cfg!(windows) {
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
    let w = wheel::write(&dir, &name, version, &module, &module_name, &bindings.pyi)?;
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
/// header, in `dir`.
pub(crate) fn library(
    checked: &Checked,
    dir: Option<&Path>,
    static_lib: bool,
    c: &[moddil_ffi::Built],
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
    let object = native_object(&name, moddil_native::build_library(db, program, &exports))?;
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
        let (lib, args) = link::archive_library(&object, &dir, &name, c)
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
    let lib = link::link_library(&object, &dir, &name, &symbols, c)
        .map_err(|why| format!("linking `{name}`: {why}"))?;
    eprintln!("moddil: wrote {} and {}", lib.display(), h.display());
    Ok(())
}
