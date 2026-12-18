//! Compiling what the entry points reach into a module ([`build`]): the runtime's functions
//! imported, the queue of instances and drop glue compiled until it is empty, and each entry's
//! trampoline.

use std::collections::HashMap;

use cranelift_codegen::ir::{Signature, types};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{DataId, FuncId, ModuleError};
use moddil_sema::{Db, Item, Program, Ty};

use super::{Built, Compiler, Entry, Rt, Threads};
use crate::backend::{Returns, Target};
use moddil_layout::Layouts;

/// Compiles what `entries` reach into `module`, each an entry point (a test, or a function
/// whose parameters are root capabilities).
pub(crate) fn build<'db, M: Target>(
    db: &'db dyn Db,
    program: Program,
    entries: &[Item],
    mut module: M,
    lines: bool,
    threads: Threads,
) -> Result<Built<'db, M>, String> {
    let ptr = module.target_config().pointer_type();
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
        // A release build is not a debug one (`target.debug`).
        target: match (ptr == types::I32, lines) {
            (true, _) => moddil_syntax::target::Target::WASM,
            (false, false) => moddil_syntax::target::Target::host(),
            (false, true) => moddil_syntax::target::Target::host().release(),
        },
        items,
        layouts: Layouts::new(
            items,
            super::abi::word_of(module.target_config().pointer_type()),
        ),
        module,
        rt,
        fns: HashMap::new(),
        queue: Vec::new(),
        sites: Vec::new(),
        strs: HashMap::new(),
        vtables: HashMap::new(),
        dyn_types: Vec::new(),
        glues: HashMap::new(),
        glue_queue: Vec::new(),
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
            Item::Test(_) => {
                let id = c.declare_item("test", &[], &Ty::Unit, false)?;
                c.body_of(item, &[], id, &[], &Ty::Unit)?;
                (id, Vec::new(), Ty::Unit)
            }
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
    loop {
        if let Some(inst) = c.queue.pop() {
            let (id, params, ret) = c.fns[&inst].clone();
            c.body_of(inst.0, &inst.1, id, &params, &ret)?;
        } else if let Some(ty) = c.glue_queue.pop() {
            c.glue_body(&ty)?;
        } else if let Some(ty) = c.rebias_queue.pop() {
            c.rebias_body(&ty)?;
        } else {
            break;
        }
    }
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
