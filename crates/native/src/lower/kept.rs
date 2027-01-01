//! A run's code, kept: what the entries of a program reach compiled into an object file,
//! which is loaded ([`crate::Image`]) in place of code made in memory and kept in the cache
//! of what a compiler made (`moddil_interp::checked::made`), under the key of the program
//! whole, so the next run of the program as it is generates nothing.
//!
//! The object is for this machine's own processor, as the code made in memory is, and its
//! key says which. With it are kept what a run reads beside the code: each entry's symbols
//! and types, the sites by their numbers, and the types its vtables are of.

#![allow(unsafe_code)]

use cranelift_module::Module;
use moddil_layout::TargetSpec;
use moddil_mir::CompileError;
use moddil_sema::{Database, Item, Program, Ty};

use super::build::build;
use super::{Code, Compiled, Ready, Site, Threads, compile, files_of, isa};
use crate::Image;

/// What a run reads beside the code of [`compile_kept`]'s object.
#[derive(serde::Serialize, serde::Deserialize)]
struct Beside {
    /// Each entry: its trampoline's symbol, the symbol of what drops its result, its result's
    /// type and the errors it can fail with.
    entries: Vec<(String, String, Ty, Vec<Ty>)>,
    sites: Vec<Site>,
    dyn_types: Vec<Ty>,
}

/// As [`compile`], the code kept: read from the cache if this compiler made it before for
/// the program as it is, made as an object and kept if not. Where objects are not loaded
/// (another processor, another object format) or nothing is kept, [`compile`].
pub(crate) fn compile_kept<'db>(
    db: &'db Database,
    program: Program,
    entries: &[Item],
    threads: Threads,
) -> Result<Compiled<'db>, CompileError> {
    if !Image::loads() || cfg!(moddil_tsan) || !moddil_interp::checked::keeps() {
        return compile(db, program, entries, threads);
    }
    // It runs here: for this machine's own processor.
    let spec = TargetSpec::host().native();
    let isa = isa(&spec, false)?;
    let cpu: Vec<String> = isa.isa_flags().iter().map(ToString::to_string).collect();
    // All the code depends on beside the program and this compiler.
    let verifying = moddil_env::VERIFY_ELIDED.is_set();
    let how = format!(
        "code {entries:?} {threads:?} {} verifying {verifying}",
        cpu.join(" ")
    );
    // A mod's code an object, where the program's functions are listed.
    if !whole()
        && let Some(compiled) =
            super::units::compile(db, program, entries, threads, spec, &isa, &how)?
    {
        return Ok(compiled);
    }
    if let Some(parts) = moddil_interp::checked::made(db, program, &how)
        && let [beside, object] = &parts[..]
        && let Ok(beside) = postcard::from_bytes::<Beside>(beside)
        && let Ok(compiled) = load(db, program, beside, object, true)
    {
        return Ok(compiled);
    }
    let builder = cranelift_object::ObjectBuilder::new(
        isa,
        "moddil",
        cranelift_module::default_libcall_names(),
    )
    .map_err(CompileError::internal)?;
    let module = cranelift_object::ObjectModule::new(builder);
    let b = build(db, program, entries, module, false, threads, spec)?;
    let mut c = b.c;
    c.unwind_table()?.ok_or("the code unwinds")?;
    let name = |id| {
        let decl = c.module.declarations().get_function_decl(id);
        decl.linkage_name(id).into_owned()
    };
    let entries = b
        .entries
        .into_iter()
        .map(|e| (name(e.entry), name(e.drop_result), e.ret, e.errors))
        .collect();
    let beside = Beside {
        entries,
        sites: c.sites,
        dyn_types: c.dyn_types,
    };
    let object = c.module.finish().emit().map_err(CompileError::internal)?;
    let written = postcard::to_stdvec(&beside).map_err(CompileError::internal)?;
    let compiled = load(db, program, beside, &object, false)?;
    moddil_interp::checked::keep_made(db, program, &how, &[written, object]);
    Ok(compiled)
}

/// Whether a run's code is kept as one object of the program whole, as it is for a program
/// too large to list: `MODDIL_CODE_PARTS=off` says so, for measuring one against the other.
pub(crate) fn whole() -> bool {
    static OFF: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| moddil_env::CODE_PARTS.is("off"));
    *OFF
}

/// A debug build's objects, a mod's code each ([`super::units::build`]): `None` where the
/// build is one object (a release build, the cache off, `MODDIL_CODE_PARTS=off`).
pub(crate) fn build_parts(
    db: &Database,
    program: Program,
    main: Item,
    how: crate::Build,
    made_as: &str,
) -> Result<Option<crate::BuiltParts>, CompileError> {
    if whole() || how.release || !moddil_interp::checked::keeps() {
        return Ok(None);
    }
    super::units::build(db, program, main, how, made_as)
}

/// The code of `object` loaded, with what is `beside` it: `kept` if it was read from the cache.
fn load<'db>(
    db: &'db Database,
    program: Program,
    beside: Beside,
    object: &[u8],
    kept: bool,
) -> Result<Compiled<'db>, CompileError> {
    let image = Image::load(object)?;
    let entries = beside
        .entries
        .into_iter()
        .map(|(entry, drop_result, ret, errors)| {
            Ok(Ready {
                entry: image.symbol(&entry)?,
                drop_result: image.symbol(&drop_result)?,
                ret,
                errors,
            })
        })
        .collect::<Result<_, CompileError>>()?;
    let table = image.symbol(super::unwind::TABLE)?;
    // SAFETY: the lowering wrote the table as the runtime reads it, its functions' addresses
    // relocated as the image was loaded; the image, and so its code, lives as long as the
    // registration, which is dropped first.
    let unwinding = unsafe { moddil_rt::unwind::register(table as *const u8) };
    Ok(Compiled {
        parts: Vec::new(),
        _unwinding: vec![unwinding],
        _code: Code::Loaded(image),
        entries,
        sites: beside.sites,
        items: moddil_sema::item_tree(db, program),
        dyn_types: beside.dyn_types,
        files: files_of(db, program),
        kept,
    })
}
