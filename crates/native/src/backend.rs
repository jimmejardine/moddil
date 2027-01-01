//! The native lowering, for other backends: MIR to Cranelift IR, built into any
//! [`cranelift_module::Module`]. `moddil-wasm` lowers through it and translates each finished
//! function to WebAssembly, so both backends run the same code.

use cranelift_codegen::isa::OwnedTargetIsa;
use cranelift_module::{FuncId, Module, ModuleResult};
use moddil_mir::CompileError;
use moddil_mir::TrapClass;
use moddil_sema::{Db, Item, ItemTree, Program, Ty};
use moddil_syntax::TextRange;

use crate::Native;
pub use crate::lower::{ERROR_VALUE, Entry, Site};
use crate::show::{Memory, Show};

/// What a function the lowering defines returns first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Returns {
    /// What a function of Moddil code does: its result's values, after a status (0, or 2:
    /// it failed) if it is one that can fail. A trap and unwinding are thrown, as exceptions.
    Moddil,
    /// A status, before its result's values, from a function the host or the runtime calls for
    /// one of Moddil code (an entry's trampoline, a task's code, drop glue): 0, or that it
    /// trapped, failed or unwinds, as it catches any exception from the code it calls.
    Caught,
    /// What its signature says and no more: a function in C's convention, whose first result,
    /// if it has one, is its value.
    Value,
}

/// A module the lowering builds into: Cranelift's, told of each function it defines what its
/// IR does not say.
pub trait Target: Module {
    /// Whether the handlers of the exceptions its code unwinds by (a trap that ends the run, and
    /// unwinding) are found through a table the lowering writes (`moddil_unwind_table`, which
    /// native code registers with the runtime, whose `throw` walks the frames by their frame
    /// pointers), or by the engine (WASM's exception handling, which the translation of the
    /// runtime's `throw` and of `try_call` uses).
    const UNWIND_TABLES: bool = false;

    /// Defines function `id` as `ctx` has it built, as [`Module::define_function`] does, given
    /// what the function `returns` first. A module that compiles the IR as it is has no use
    /// for that; one that adds exits of its own to a function (WASM's, where the shadow stack
    /// has no room for a frame) gives them the status only where one is returned.
    ///
    /// # Errors
    ///
    /// As [`Module::define_function`]'s.
    #[allow(clippy::result_large_err)] // Cranelift's own error, as its `Module` gives it.
    fn define(
        &mut self,
        id: FuncId,
        ctx: &mut cranelift_codegen::Context,
        returns: Returns,
    ) -> ModuleResult<()> {
        let _ = returns;
        self.define_function(id, ctx)
    }
}

#[cfg(not(moddil_tsan))]
impl Target for cranelift_jit::JITModule {
    const UNWIND_TABLES: bool = true;
}

/// Built for ThreadSanitizer (`--cfg moddil_tsan`), the JIT's code tells the sanitizer in the
/// process of its accesses to memory (`src/tsan.rs`).
#[cfg(moddil_tsan)]
impl Target for cranelift_jit::JITModule {
    const UNWIND_TABLES: bool = true;

    fn define(
        &mut self,
        id: FuncId,
        ctx: &mut cranelift_codegen::Context,
        returns: Returns,
    ) -> ModuleResult<()> {
        let _ = returns;
        crate::tsan::instrument(self, &mut ctx.func)?;
        self.define_function(id, ctx)
    }
}
impl Target for cranelift_object::ObjectModule {
    const UNWIND_TABLES: bool = true;
}

/// What [`lower`] gives: the module, holding the code, and what running it needs.
pub struct Lowered<'db, M> {
    /// The module.
    pub module: M,
    /// Each entry point, in the order given.
    pub entries: Vec<Entry>,
    /// Every site, by number.
    pub sites: Vec<Site>,
    /// The program's items.
    pub items: &'db ItemTree,
    /// The types `dyn` borrows point to, by the number their vtables start with.
    pub dyn_types: Vec<Ty>,
    /// The program's files: each one's path and text.
    pub files: Vec<(String, String)>,
}

/// Lowers what `items` (each a test, or a function whose parameters are root capabilities)
/// reach into `module`. The first entry's trampoline is exported as `moddil_entry` and its drop
/// as `moddil_drop_result`; the `k`th other one's with `_k` after them. The site tables a trap's
/// text is read from without the compiler are data exported as `moddil_site_count`,
/// `moddil_sites` and `moddil_strings`, as `moddil build`'s objects have them.
///
/// # Errors
///
/// What the program reaches that is not lowered yet.
pub fn lower<'db, M: Target>(
    db: &'db dyn Db,
    program: Program,
    items: &[Item],
    module: M,
) -> Result<Lowered<'db, M>, CompileError> {
    lower_with(db, program, items, module, false)
}

/// As [`lower`], for a built program's `main` (function `main`): with `moddil_exit_code` too,
/// `fn(out: *const u8) -> i32`, the process's exit code for `main`'s result (`main.exit.1`).
///
/// # Errors
///
/// As [`lower`], and if `main` gives something other than `()` or `ExitCode`.
pub fn lower_main<M: Target>(
    db: &dyn Db,
    program: Program,
    main: u32,
    module: M,
) -> Result<Lowered<'_, M>, CompileError> {
    lower_with(db, program, &[Item::Fn(main)], module, true)
}

fn lower_with<'db, M: Target>(
    db: &'db dyn Db,
    program: Program,
    items: &[Item],
    module: M,
    exit: bool,
) -> Result<Lowered<'db, M>, CompileError> {
    // The modules this lowers for run one thread (WASM): atomics are plain reads and writes.
    let mut b = crate::lower::build(
        db,
        program,
        items,
        module,
        false,
        crate::lower::Threads::One,
        moddil_layout::TargetSpec::WASM,
    )?;
    let files = crate::lower::files_of(db, program);
    b.c.site_tables(&files)?;
    if exit {
        b.c.exit_code(&b.entries[0].ret)?;
    }
    Ok(Lowered {
        module: b.c.module,
        entries: b.entries,
        sites: b.c.sites,
        items: b.c.items,
        dyn_types: b.c.dyn_types,
        files,
    })
}

/// The host's target (its baseline, so the same on every machine), for a module the code is not
/// compiled for but whose IR is wanted.
///
/// # Errors
///
/// If Cranelift does not support the host.
pub fn isa() -> Result<OwnedTargetIsa, CompileError> {
    crate::lower::isa(&moddil_layout::TargetSpec::host(), false)
}

/// The error of type `adt` (its id) whose value is at `at` in `mem`, shown as Moddil source: a
/// suppressed error's (`err.suppressed.1`).
pub fn show_error(
    items: &ItemTree,
    show: &mut Show<'_>,
    mem: &dyn Memory,
    adt: u32,
    at: usize,
) -> String {
    let Some(def) = items.adts.get(adt as usize) else {
        return "an error".to_string();
    };
    let n = def.generics.params.len();
    let ty = def.ty_with(adt, vec![Ty::Error; n]);
    show.render(mem, &ty, at as u64)
}

/// The steps of an error's trace (`err.trace.1`), from the sites the runtime recorded.
pub fn trace_steps(sites: &[Site], trace: &[(u32, Option<String>)]) -> Vec<crate::TraceStep> {
    trace
        .iter()
        .filter_map(|(s, text)| match sites.get(*s as usize) {
            Some(Site::Trace(file, range, note)) => {
                Some((*file, *range, text.clone().or_else(|| note.clone())))
            }
            _ => None,
        })
        .collect()
}

/// A trap as the interpreter reports it: where it happened, or, in tracked code, at the
/// innermost call untracked code made. A deadlock no site says the place of is reported at the
/// start of the first file, as is a stack overflow no call ran the frame of.
pub fn reported(sites: &[Site], t: &moddil_rt::Trapped) -> Native {
    {
        let Some(site) = sites.get(t.site as usize) else {
            let class = match t.site {
                moddil_rt::Trapped::NO_ROOM => TrapClass::StackOverflow,
                _ => TrapClass::Deadlock,
            };
            return Native::Trap(class, 0, TextRange::default(), Vec::new(), None);
        };
        let (class, file, range) = match site {
            Site::Trap(class, file, range) => (*class, *file, *range),
            Site::Call(file, range, _) => (TrapClass::StackOverflow, *file, *range),
            Site::Observe(..) | Site::Fail(..) | Site::Trace(..) | Site::Part(..) => {
                return Native::Unsupported(CompileError::internal("a trap at an observation"));
            }
        };
        let at = t.reported_at(|s| matches!(sites.get(s as usize), Some(Site::Call(_, _, false))));
        let (file, range) = match sites.get(at as usize) {
            Some(Site::Call(file, range, false)) if at != t.site => (*file, *range),
            _ => (file, range),
        };
        Native::Trap(class, file, range, Vec::new(), None)
    }
}
