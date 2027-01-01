//! The mods' C code a program reaches (`ffi.c.1`, `ffi.native.1`): each mod whose C functions
//! its entry points may call, fetched and built into the cache as a shared library that exports
//! them. `moddil` loads these before running a program, and so do the conformance tests; a
//! build links their static libraries, made for what it is built for.

use moddil_layout::TargetSpec;
use moddil_project::{Build, CPart, Project, cache_dir, sources_dir};
use moddil_sema::{Db, FnId, ModId, Program};

/// Each reached mod's C code, built for the machine this runs on, to load and run here: a mod
/// whose C the program never calls is not fetched.
pub fn built(
    db: &dyn Db,
    program: Program,
    project: &Project,
) -> Result<Vec<moddil_ffi::Built>, String> {
    built_for(db, program, project, &TargetSpec::host())
}

/// As [`built`], for `target`: the parts its manifest gives that target, compiled for its
/// processor, for a build to link.
fn built_for(
    db: &dyn Db,
    program: Program,
    project: &Project,
    target: &TargetSpec,
) -> Result<Vec<moddil_ffi::Built>, String> {
    let reached = moddil_mir::reached_c(db, program, target.target);
    built_reached(db, program, project, target, &reached)
}

/// As [`built`], for `target`: the parts its manifest gives that target, compiled for its
/// processor, for a build to link. `reached` is the C functions the program may call when
/// compiled for it (`moddil_mir::reached_c`'s).
pub fn built_reached(
    db: &dyn Db,
    program: Program,
    project: &Project,
    target: &TargetSpec,
    reached: &[FnId],
) -> Result<Vec<moddil_ffi::Built>, String> {
    let items = moddil_sema::item_tree(db, program);
    // Only the mods whose C the program may call: one it never calls is not fetched or built.
    let host = target.target;
    let reached: std::collections::HashSet<ModId> = reached
        .iter()
        .map(|&f| items.mod_of(items.fns[f].module))
        .collect();
    let mut out = Vec::new();
    for (i, m) in project.mods.iter().enumerate() {
        if m.c.is_empty() || !reached.contains(&ModId::new(i)) {
            continue;
        }
        let exports: Vec<String> = items
            .fns
            .iter()
            .filter(|f| f.is_c() && items.mod_of(f.module) == ModId::new(i))
            .map(|f| f.name.clone())
            .collect();
        // Each part fetched, in order: a later one may name an earlier one's files.
        let mut parts = Vec::new();
        for part in
            m.c.iter()
                .filter(|p| p.when.as_ref().is_none_or(|w| w.eval(&host)))
        {
            let part = part.fetched()?;
            parts.push(ffi_part(&part, target)?);
        }
        let spec = moddil_ffi::CSpec {
            parts,
            shared: true,
            of: m.name.clone(),
            fetched: Some(sources_dir()),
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
        let dir = cache_dir().join("c");
        out.push(moddil_ffi::build(&spec, name, &dir, &exports, target)?);
    }
    Ok(out)
}

/// A part of a mod's C code, fetched, as `moddil_ffi` builds it for `target`.
fn ffi_part(part: &CPart, target: &TargetSpec) -> Result<moddil_ffi::Part, String> {
    let kind = match &part.build {
        Build::Sources {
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
        Build::CMake {
            dir,
            options,
            targets,
            link,
        } => moddil_ffi::PartKind::CMake(moddil_ffi::CMake {
            dir: dir.clone(),
            options: options.clone(),
            targets: targets.clone(),
            link: link.clone(),
        }),
        Build::Prebuilt { .. } => {
            moddil_ffi::PartKind::Prebuilt(part.static_libs(target.target.os)?)
        }
    };
    Ok(moddil_ffi::Part {
        name: part.name.clone(),
        kind,
        libs: part.libs.clone(),
    })
}
