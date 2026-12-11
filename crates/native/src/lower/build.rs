//! Compiling what the entry points reach into a module ([`build`]): the runtime's functions
//! imported, the queue of instances and drop glue compiled until it is empty, and each entry's
//! trampoline.

use std::collections::HashMap;

use cranelift_codegen::ir::{self, AbiParam, Signature, types};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{FuncId, Linkage, Module};
use moddil_sema::{Db, Item, Program, Ty};

use super::{Built, Compiler, Entry, Rt, TASK_FNS, Threads};
use crate::layout::Layouts;

/// Compiles what `entries` reach into `module`, each an entry point (a test, or a function
/// whose parameters are root capabilities).
pub(crate) fn build<'db, M: Module>(
    db: &'db dyn Db,
    program: Program,
    entries: &[Item],
    mut module: M,
    lines: bool,
    threads: Threads,
) -> Result<Built<'db, M>, String> {
    let ptr = module.target_config().pointer_type();
    let mut import = |name: &str, params: &[ir::Type], ret: Option<ir::Type>| {
        let mut sig = module.make_signature();
        for &p in params {
            sig.params.push(AbiParam::new(p));
        }
        if let Some(r) = ret {
            sig.returns.push(AbiParam::new(r));
        }
        module
            .declare_function(name, Linkage::Import, &sig)
            .map_err(|e| e.to_string())
    };
    let mut rt = Rt {
        trap: import("moddil_rt_trap", &[types::I32], Some(types::I8))?,
        trap_tracked: import("moddil_rt_trap_tracked", &[types::I32], Some(types::I8))?,
        float_fn: import(
            "moddil_rt_float_fn",
            &[types::I32, types::F64, types::F64],
            Some(types::F64),
        )?,
        float_fn_f32: import(
            "moddil_rt_float_fn_f32",
            &[types::I32, types::F32, types::F32],
            Some(types::F32),
        )?,
        char_at_byte: import(
            "moddil_rt_char_at_byte",
            &[ptr, types::I64, types::I64],
            Some(types::I32),
        )?,
        float_bits: import(
            "moddil_rt_float_bits",
            &[ptr, types::I64, types::I8],
            Some(types::I64),
        )?,
        half_bits: import(
            "moddil_rt_half_bits",
            &[ptr, types::I64, types::I8],
            Some(types::I32),
        )?,
        half_to_f64: import(
            "moddil_rt_half_to_f64",
            &[types::I32, types::I32],
            Some(types::F64),
        )?,
        half_from_f64: import(
            "moddil_rt_half_from_f64",
            &[types::I32, types::F64],
            Some(types::I32),
        )?,
        is_between: import(
            "moddil_rt_is_between",
            &[ptr, types::I64, types::I64, types::I64],
            Some(types::I8),
        )?,
        str_cmp: import(
            "moddil_rt_str_cmp",
            &[ptr, types::I64, ptr, types::I64],
            Some(types::I8),
        )?,
        char_is: import(
            "moddil_rt_char_is",
            &[types::I32, types::I32],
            Some(types::I8),
        )?,
        alloc: import("moddil_rt_alloc", &[types::I64, types::I64], Some(ptr))?,
        free: import("moddil_rt_free", &[ptr, types::I64, types::I64], None)?,
        realloc: import(
            "moddil_rt_realloc",
            &[ptr, types::I64, types::I64, types::I64],
            Some(ptr),
        )?,
        memmove: import("moddil_rt_memmove", &[ptr, ptr, types::I64], None)?,
        fail_at: import("moddil_rt_fail_at", &[types::I32], None)?,
        trace: import(
            "moddil_rt_trace",
            &[types::I32, types::I8, ptr, types::I64],
            None,
        )?,
        suppressed: import(
            "moddil_rt_suppressed",
            &[ptr, types::I64, types::I64, ptr, ptr],
            None,
        )?,
        escape_lock: import("moddil_rt_escape_lock", &[], None)?,
        escape_unlock: import("moddil_rt_escape_unlock", &[], None)?,
        static_begin: import("moddil_rt_static_begin", &[ptr], Some(types::I8))?,
        static_end: import("moddil_rt_static_end", &[ptr], None)?,
        convert: import(
            "moddil_rt_convert",
            &[
                types::I32,
                types::I32,
                types::I64,
                types::I64,
                types::I32,
                ptr,
            ],
            Some(types::I8),
        )?,
        text: import(
            "moddil_rt_text",
            &[types::I32, types::I64, types::I64, ptr, types::I64, ptr],
            Some(ptr),
        )?,
        log: import("moddil_rt_log", &[types::I32, ptr, types::I64], None)?,
        trapped: import("moddil_rt_trapped", &[types::I32, ptr], Some(ptr))?,
        task: {
            let mut m = HashMap::new();
            for (name, params, ret) in TASK_FNS {
                let ty = |c: char| match c {
                    'b' => types::I8,
                    's' => types::I32,
                    'p' => ptr,
                    _ => types::I64,
                };
                let ps: Vec<ir::Type> = params.iter().map(|c| ty(*c)).collect();
                m.insert(
                    *name,
                    import(&format!("moddil_rt_{name}"), &ps, ret.map(ty))?,
                );
            }
            m
        },
        observe: import("moddil_rt_observe", &[types::I32, ptr], None)?,
        enter: import("moddil_rt_enter", &[types::I32, types::I8], Some(types::I8))?,
        leave: import("moddil_rt_leave", &[], None)?,
        fmod: import(
            "moddil_rt_fmod",
            &[types::F64, types::F64],
            Some(types::F64),
        )?,
        fmodf: import(
            "moddil_rt_fmodf",
            &[types::F32, types::F32],
            Some(types::F32),
        )?,
        i128_lo: import(
            "moddil_rt_i128_lo",
            &[types::I32, types::I64, types::I64, types::I64, types::I64],
            Some(types::I64),
        )?,
        i128_hi: import(
            "moddil_rt_i128_hi",
            &[types::I32, types::I64, types::I64, types::I64, types::I64],
            Some(types::I64),
        )?,
        running: None,
        preempt: None,
    };
    if threads == Threads::Many {
        let data = |module: &mut M, name: &str| {
            module
                .declare_data(name, Linkage::Import, false, false)
                .map_err(|e| e.to_string())
        };
        rt.running = Some(data(&mut module, "moddil_rt_task")?);
        let word = data(&mut module, "moddil_rt_preempt")?;
        let sig = module.make_signature();
        let give_way = module
            .declare_function("moddil_rt_safe_point", Linkage::Import, &sig)
            .map_err(|e| e.to_string())?;
        rt.preempt = Some((word, give_way));
    }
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
        layouts: Layouts::new(items, module.target_config().pointer_type()),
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

impl<M: Module> Compiler<'_, M> {
    /// Builds function `id`, of signature `sig`, with `build`, and defines it in the module.
    pub(super) fn define_fn<T>(
        &mut self,
        id: FuncId,
        sig: Signature,
        build: impl FnOnce(&mut Self, &mut FunctionBuilder<'_>) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut ctx = self.module.make_context();
        ctx.func.signature = sig;
        let mut fctx = FunctionBuilderContext::new();
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut fctx);
        let out = build(self, &mut b)?;
        b.seal_all_blocks();
        b.finalize(self.module.target_config());
        self.module
            .define_function(id, &mut ctx)
            .map_err(|e| format!("Cranelift: {e:?}"))?;
        Ok(out)
    }
}
