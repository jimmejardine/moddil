//! Compiling a program's entry points into one WASM module: the native lowering, built into a
//! [`WasmModule`], each function translated from its Cranelift IR.
//!
//! A run's module is kept ([`compile_kept`]) in the cache of what a compiler made
//! (`moddil_interp::checked::made`), under the key of the program whole, as a native run's
//! object is: the next run of the program as it is lowers and generates nothing. With the
//! module's bytes is kept what a run reads beside them: where its scratch is, each entry's
//! types, the sites by their numbers, and the types its vtables are of.

use moddil_layout::Layouts;
use moddil_mir::CompileError;
use moddil_native::backend::Site;
use moddil_sema::{Database, Db, Item, ItemTree, Program, Ty};

use crate::module::{Layout, WasmModule};

/// A program's entry points compiled into one module.
pub struct Compiled<'db> {
    /// The module's bytes.
    pub bytes: Vec<u8>,
    /// Where its scratch is, and how much memory it starts with.
    pub layout: Layout,
    /// Each entry (its trampoline is exported as `moddil_entry`, or `moddil_entry_k` for the
    /// `k`th past the first, and its result's drop as `moddil_drop_result`, likewise): its
    /// result type and the errors it can fail with.
    pub entries: Vec<(Ty, Vec<Ty>)>,
    /// Every site, by number.
    pub sites: Vec<Site>,
    /// The program's items.
    pub items: &'db ItemTree,
    /// The types `dyn` borrows point to, by the number their vtables start with.
    pub dyn_types: Vec<Ty>,
    /// Whether the module was read from the cache ([`compile_kept`]).
    pub kept: bool,
}

/// What a run reads beside the bytes of [`compile_kept`]'s module.
#[derive(serde::Serialize, serde::Deserialize)]
struct Beside {
    layout: Layout,
    entries: Vec<(Ty, Vec<Ty>)>,
    sites: Vec<Site>,
    dyn_types: Vec<Ty>,
}

/// As [`compile`], the module kept: read from the cache if this compiler made it before for
/// these entries of the program as it is, and kept there if not. Where nothing is kept
/// (`MODDIL_CACHE_CHECKED=off`), [`compile`].
///
/// # Errors
///
/// As [`compile`]'s.
pub fn compile_kept<'db>(
    db: &'db Database,
    program: Program,
    entries: &[Item],
) -> Result<Compiled<'db>, CompileError> {
    kept(db, program, &format!("a run's {entries:?}"), || {
        compile(db, program, entries)
    })
}

/// As [`compile_main`], the module kept, as [`compile_kept`] keeps a run's.
///
/// # Errors
///
/// As [`compile_main`]'s.
pub fn compile_main_kept(
    db: &Database,
    program: Program,
    main: u32,
) -> Result<Compiled<'_>, CompileError> {
    kept(db, program, &format!("a build's `main` {main}"), || {
        compile_main(db, program, main)
    })
}

/// What `compile` makes, the module `of` what `of` says of `program`: read from the cache if
/// it was kept there, and kept there if not.
fn kept<'db>(
    db: &'db Database,
    program: Program,
    of: &str,
    compile: impl FnOnce() -> Result<Compiled<'db>, CompileError>,
) -> Result<Compiled<'db>, CompileError> {
    if !moddil_interp::checked::keeps() {
        return compile();
    }
    // All the code depends on beside the program and this compiler.
    let verifying = moddil_env::VERIFY_ELIDED.is_set();
    let how = format!("a WebAssembly module, {of}, verifying {verifying}");
    if let Some(parts) = moddil_interp::checked::made(db, program, &how)
        && let Ok([beside, bytes]) = <[Vec<u8>; 2]>::try_from(parts)
        && let Ok(beside) = postcard::from_bytes::<Beside>(&beside)
    {
        return Ok(Compiled {
            bytes,
            layout: beside.layout,
            entries: beside.entries,
            sites: beside.sites,
            items: moddil_sema::item_tree(db, program),
            dyn_types: beside.dyn_types,
            kept: true,
        });
    }
    let c = compile()?;
    let beside = Beside {
        layout: c.layout,
        entries: c.entries,
        sites: c.sites,
        dyn_types: c.dyn_types,
    };
    let written = postcard::to_stdvec(&beside).map_err(CompileError::internal)?;
    let parts = [written, c.bytes];
    moddil_interp::checked::keep_made(db, program, &how, &parts);
    let [_, bytes] = parts;
    Ok(Compiled {
        bytes,
        layout: beside.layout,
        entries: beside.entries,
        sites: beside.sites,
        items: c.items,
        dyn_types: beside.dyn_types,
        kept: false,
    })
}

/// Compiles `entries` (tests, or `main`) of `program` into one module.
///
/// # Errors
///
/// What the program reaches that is not compiled to WASM yet.
pub fn compile<'db>(
    db: &'db dyn Db,
    program: Program,
    entries: &[Item],
) -> Result<Compiled<'db>, CompileError> {
    finish(moddil_native::backend::lower(
        db,
        program,
        entries,
        WasmModule::new()?,
    )?)
}

/// Compiles a built program's `main` (function `main` of `program`): its module exports
/// `moddil_exit_code` too, as a native build's object does.
///
/// # Errors
///
/// As [`compile`], and if `main` gives something other than `()` or `ExitCode`.
pub fn compile_main(
    db: &dyn Db,
    program: Program,
    main: u32,
) -> Result<Compiled<'_>, CompileError> {
    finish(moddil_native::backend::lower_main(
        db,
        program,
        main,
        WasmModule::new()?,
    )?)
}

fn finish(
    lowered: moddil_native::backend::Lowered<'_, WasmModule>,
) -> Result<Compiled<'_>, CompileError> {
    // Room for any entry's result and any error, after its id.
    let mut layouts = Layouts::new(lowered.items, moddil_layout::WASM32_WORD);
    let mut out = 0;
    let mut err = 0;
    for e in &lowered.entries {
        out = out.max(layouts.of(&e.ret)?.size);
        for t in &e.errors {
            err = err.max(layouts.of(t)?.size);
        }
    }
    let (bytes, layout) = lowered
        .module
        .finish(out, moddil_native::backend::ERROR_VALUE + err)?;
    Ok(Compiled {
        bytes,
        layout,
        entries: lowered
            .entries
            .into_iter()
            .map(|e| (e.ret, e.errors))
            .collect(),
        sites: lowered.sites,
        items: lowered.items,
        dyn_types: lowered.dyn_types,
        kept: false,
    })
}
