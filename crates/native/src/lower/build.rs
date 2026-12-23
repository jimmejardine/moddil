//! Compiling what the entry points reach into a module ([`build`]): the runtime's functions
//! imported, the queue of instances and drop glue compiled until it is empty, and each entry's
//! trampoline.

use std::collections::HashMap;

use cranelift_codegen::ir::Signature;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{DataId, FuncId, ModuleError};
use moddil_sema::{Db, Item, Program, Ty};

use super::{Built, Compiler, Entry, Rt, Threads};
use crate::backend::{Returns, Target};
use moddil_layout::{Layouts, TargetSpec};

/// Compiles what `entries` reach into `module`, each an entry point (a test, or a function
/// whose parameters are root capabilities), for target `spec`: its `if const` branches, its
/// word and its C ABI. The module's pointers are `spec`'s word.
pub(crate) fn build<'db, M: Target>(
    db: &'db dyn Db,
    program: Program,
    entries: &[Item],
    mut module: M,
    lines: bool,
    threads: Threads,
    spec: TargetSpec,
) -> Result<Built<'db, M>, String> {
    if super::abi::word_of(module.target_config().pointer_type()) != spec.word() {
        return Err(format!("a module whose pointers are not {}'s", spec.name()));
    }
    let rt = Rt::import(&mut module, threads)?;
    let unwinding = if M::UNWIND_TABLES {
        Some(super::unwind::Unwinding::declare(&mut module)?)
    } else {
        None
    };
    let items = moddil_sema::item_tree(db, program);
    let mut c = Compiler {
        db,
        program,
        spec,
        items,
        mono: moddil_mir::Mono::new(db, program, spec.target),
        layouts: Layouts::new(items, spec.word()),
        module,
        rt,
        instances: moddil_mir::Instances::default(),
        fns: Vec::new(),
        queue: Vec::new(),
        sites: Vec::new(),
        strs: HashMap::new(),
        vtables: HashMap::new(),
        dyn_types: Vec::new(),
        rebias_glues: HashMap::new(),
        rebias_queue: Vec::new(),
        holds_rc: HashMap::new(),
        statics: HashMap::new(),
        blocks: HashMap::new(),
        tramps: HashMap::new(),
        c_drops: HashMap::new(),
        foreigns: HashMap::new(),
        callbacks: HashMap::new(),
        places: Vec::new(),
        place_ids: HashMap::new(),
        lines: lines.then(Vec::new),
        threads,
        uses_alloc: *moddil_sema::installs_alloc(db, program),
        unwinding,
    };
    let mut pending = Vec::new();
    for (k, &item) in entries.iter().enumerate() {
        let (target, params, ret) = match item {
            Item::Test(_) => c.declare(&moddil_mir::Instance::new(item, Vec::new()))?,
            Item::Fn(f) => {
                let (id, params, ret) = c.declare_fn(f, &[])?;
                // `main`'s root capabilities (`main.root.1`): each a struct of a stub mod, made with
                // its handle zero, as the interpreter makes it.
                let roots = params
                    .iter()
                    .all(|p| matches!(p, Ty::Adt(a, ..) if c.items.adts[*a as usize].root));
                if !roots {
                    return Err("an entry point with parameters".to_string());
                }
                (id, params, ret)
            }
            Item::Closure(..) => return Err("a closure as an entry point".to_string()),
        };
        let drop_result = c.drop_result(&ret, k)?;
        let errors = c.errors_of(item)?;
        pending.push((target, params, ret, drop_result, errors));
    }
    c.compile_queued()?;
    let mut entries = Vec::new();
    for (k, (target, params, ret, drop_result, errors)) in pending.into_iter().enumerate() {
        let entry = c.trampoline(target, &params, &ret, k)?;
        entries.push(Entry {
            entry,
            drop_result,
            ret,
            errors,
        });
    }
    Ok(Built { c, entries })
}

impl<M: Target> Compiler<'_, M> {
    /// Compiles what is declared and not yet compiled, and what that declares in turn, until
    /// nothing is left: the functions with a MIR body, and the rebias glue.
    pub(super) fn compile_queued(&mut self) -> Result<(), String> {
        loop {
            if let Some(i) = self.queue.pop() {
                let code = self.instances.code(i).clone();
                let (id, params, ret) = self.fns[i].clone();
                self.body_of(&code, id, &params, &ret)?;
            } else if let Some(ty) = self.rebias_queue.pop() {
                self.rebias_body(&ty)?;
            } else {
                return Ok(());
            }
        }
    }

    /// Builds function `id`, of signature `sig`, with `build`, and defines it in the module:
    /// `returns` is `Status` for a signature [`Compiler::signature`] or
    /// [`Compiler::status_sig`] made, whose first result is one.
    pub(super) fn define_fn<T>(
        &mut self,
        id: FuncId,
        sig: Signature,
        returns: Returns,
        build: impl FnOnce(&mut Self, &mut FunctionBuilder<'_>) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut ctx = self.module.make_context();
        ctx.func.signature = sig;
        let mut fctx = FunctionBuilderContext::new();
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut fctx);
        let out = build(self, &mut b)?;
        b.seal_all_blocks();
        b.finalize(self.module.target_config());
        self.define(id, &mut ctx, returns)?;
        Ok(out)
    }

    /// Defines function `id` in the module as `ctx` has it built, given what it `returns`
    /// first.
    pub(super) fn define(
        &mut self,
        id: FuncId,
        ctx: &mut cranelift_codegen::Context,
        returns: Returns,
    ) -> Result<(), String> {
        self.module.define(id, ctx, returns).map_err(|e| match e {
            // The module's memory has no room for it, and says how much it had.
            ModuleError::Allocation { err } => err.to_string(),
            e => format!("Cranelift: {e:?}"),
        })?;
        if let Some(u) = &mut self.unwinding {
            u.record(id, ctx);
        }
        Ok(())
    }

    /// Where code unwinds by exceptions, defines the table of its handlers, once every
    /// function is: its data.
    pub(super) fn unwind_table(&mut self) -> Result<Option<DataId>, String> {
        let Some(mut u) = self.unwinding.take() else {
            return Ok(None);
        };
        u.define(&mut self.module)?;
        Ok(Some(u.table()))
    }
}
