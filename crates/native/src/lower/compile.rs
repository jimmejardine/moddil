//! The ways a program is compiled: into memory to run in process ([`compile`]), into an object
//! file with `main` ([`compile_object`]) and into one of its `#[export]` functions
//! ([`compile_library`]); the target they compile for, and what only a built program has: its
//! exit code and the tables a trap is reported from.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{self, AbiParam, InstBuilder, types};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{DataDescription, Linkage};
use moddil_mir::TrapClass;
use moddil_sema::Lang;
use moddil_sema::{Db, Item, Program, Ty};

use super::abi::entry_block;
use super::build::build;
use super::{Compiled, Compiler, Site, Threads};
use crate::arena::Arena;
use crate::backend::{Returns, Target};
use crate::lower::clif;
use moddil_layout::target::Cpu;
use moddil_layout::{Shape, Tag, TargetSpec};

/// Cranelift's target for `spec`, with the flags the code needs: `pic` for code that reaches a
/// symbol through the GOT, as an object to link does. Code run in process ([`compile`]) does
/// not: its module's symbols are in reach of each other, in one arena.
///
/// The processor is the description's: its baseline's features ([`cpu_flag`]), so that an
/// object is the same code whichever machine builds it, or for [`Cpu::Native`] what this machine
/// detects (`cranelift_native`), which code run in process is compiled for.
pub(crate) fn isa(
    spec: &TargetSpec,
    pic: bool,
) -> Result<cranelift_codegen::isa::OwnedTargetIsa, String> {
    let mut flags = settings::builder();
    flags.set("opt_level", "speed").map_err(|e| e.to_string())?;
    // `i128` and `u128` are passed and returned as two registers.
    flags
        .set("enable_llvm_abi_extensions", "true")
        .map_err(|e| e.to_string())?;
    if pic {
        flags.set("is_pic", "true").map_err(|e| e.to_string())?;
    }
    // Unwinding walks the frames by their frame pointers (`moddil_rt::unwind`).
    flags
        .set("preserve_frame_pointers", "true")
        .map_err(|e| e.to_string())?;
    // A frame larger than a page touches each page in order, so it cannot step over the guard
    // page below a stack (a large array local, `[u8; 65536]`).
    flags
        .set("enable_probestack", "true")
        .map_err(|e| e.to_string())?;
    flags
        .set("probestack_strategy", "inline")
        .map_err(|e| e.to_string())?;
    let mut builder = cranelift_codegen::isa::lookup_by_name(&spec.triple())
        .map_err(|_| format!("this moddil has no code generator for {}", spec.name()))?;
    match spec.cpu {
        Cpu::Baseline => {
            for flag in spec.features().iter().filter_map(|f| cpu_flag(f)) {
                builder.enable(flag).map_err(|e| e.to_string())?;
            }
        }
        Cpu::Native => {
            if !spec.is_host() {
                return Err(format!(
                    "`+native` is the processor of this machine ({}), not one of {}",
                    TargetSpec::host().name(),
                    spec.name()
                ));
            }
            cranelift_native::infer_native_flags(&mut builder).map_err(str::to_string)?;
        }
    }
    builder
        .finish(settings::Flags::new(flags))
        .map_err(|e| e.to_string())
}

/// Cranelift's setting for processor feature `feature` (LLVM's name, as
/// [`TargetSpec::features`] lists them), if its code generation has one: it has none for a
/// feature it never chooses instructions by (`sahf`, AArch64's `crc` and `aes`).
fn cpu_flag(feature: &str) -> Option<&'static str> {
    Some(match feature {
        "cx16" => "has_cmpxchg16b",
        "popcnt" => "has_popcnt",
        "sse3" => "has_sse3",
        "ssse3" => "has_ssse3",
        "sse4.1" => "has_sse41",
        "sse4.2" => "has_sse42",
        "lse" => "has_lse",
        "fullfp16" => "has_fp16",
        "dotprod" => "has_dotprod",
        "pauth" => "has_pauth",
        _ => return None,
    })
}

/// Compiles what `entries` (tests, or functions without parameters) reach into one module, to
/// run in process.
pub(crate) fn compile<'db>(
    db: &'db dyn Db,
    program: Program,
    entries: &[Item],
    threads: Threads,
) -> Result<Compiled<'db>, String> {
    let memory = Arena::reserve(crate::arena::PART).map_err(|e| e.to_string())?;
    compile_in(db, program, entries, threads, memory)
}

/// As [`compile`], the module's code and data in `memory`. A function takes the address of
/// another of the module's symbols (a string's bytes, a vtable, a task's code) relative to its
/// own, which reaches anywhere in an arena; the runtime and C libraries, which may be anywhere,
/// it reaches by an absolute address, and calls through a veneer after its own code where a
/// call's displacement does not reach. A program with more code or data than `memory` has room
/// for is refused.
pub(crate) fn compile_in<'db>(
    db: &'db dyn Db,
    program: Program,
    entries: &[Item],
    threads: Threads,
    memory: Arena,
) -> Result<Compiled<'db>, String> {
    // It runs here: for this machine's own processor.
    let spec = TargetSpec::host().native();
    let mut builder = JITBuilder::with_isa(
        isa(&spec, false)?,
        cranelift_module::default_libcall_names(),
    );
    builder.memory_provider(Box::new(memory));
    // The runtime's functions, by the names the code calls them by.
    for (name, at) in moddil_rt::symbols() {
        builder.symbol(name, at);
    }
    // C functions (`ffi.extern.1`): in the C libraries loaded for the run, then the C runtime.
    builder.symbol_lookup_fn(Box::new(moddil_ffi::lookup));
    let b = build(
        db,
        program,
        entries,
        JITModule::new(builder),
        false,
        threads,
        spec,
    )?;
    let mut c = b.c;
    let table = c.unwind_table()?.ok_or("the JIT's code unwinds")?;
    let mut module = c.module;
    module.finalize_definitions().map_err(|e| e.to_string())?;
    let unwinding = crate::jit::register_unwinding(&module, table);
    Ok(Compiled {
        module,
        entries: b.entries,
        sites: c.sites,
        items: c.items,
        dyn_types: c.dyn_types,
        files: files_of(db, program),
        _unwinding: unwinding,
    })
}

/// Compiles `main` (function `item`) into an object file to link with `moddil-rt-main`. It
/// exports `moddil_entry` and `moddil_drop_result` (as the JIT's), `moddil_exit_code` (the
/// process's exit code for `main`'s result), and the tables a trap is reported from:
/// `moddil_site_count`, `moddil_sites` (eight words a site: its kind, whether it is tracked, its
/// class's and its file's text in `moddil_strings`, and its line and column). In a release build,
/// its functions' line tables too ([`crate::dwarf`]); and `moddil_run_options`, two words: whether
/// its tasks run under the parallel runtime, and how many workers it has (0 for one a core).
pub(crate) fn compile_object(
    db: &dyn Db,
    program: Program,
    item: Item,
    how: crate::Build,
) -> Result<Vec<u8>, String> {
    let (lines, threads) = (how.release, how.threads);
    // A release build is not a debug one (`target.debug`).
    let spec = if how.release {
        how.target.release()
    } else {
        how.target
    };
    let builder = cranelift_object::ObjectBuilder::new(
        isa(&spec, true)?,
        "moddil",
        cranelift_module::default_libcall_names(),
    )
    .map_err(|e| e.to_string())?;
    let b = build(
        db,
        program,
        &[item],
        cranelift_object::ObjectModule::new(builder),
        lines,
        threads,
        spec,
    )?;
    let mut c = b.c;
    let files = files_of(db, program);
    c.exit_code(&b.entries[0].ret)?;
    c.site_tables(&files)?;
    c.run_options(how.parallel, how.workers)?;
    c.unwind_table()?;
    let fns = c.lines.take().unwrap_or_default();
    let places = std::mem::take(&mut c.places);
    let mut product = c.module.finish();
    let symbols = product.functions.clone();
    crate::dwarf::write(
        &mut product.object,
        &fns,
        |f| symbols[f].expect("a function compiled").0,
        &places,
        &files,
    )?;
    product.emit().map_err(|e| e.to_string())
}

/// Compiles the `#[export]` functions `exports` (`ffi.export.1`) into an object: each one's code,
/// and a wrapper under its own name in the platform's C convention, which starts the runtime
/// (once), calls it, and ends the process if it traps. With the tables traps are reported from.
/// For target `spec`.
pub(crate) fn compile_library(
    db: &dyn Db,
    program: Program,
    exports: &[u32],
    spec: TargetSpec,
) -> Result<Vec<u8>, String> {
    let builder = cranelift_object::ObjectBuilder::new(
        isa(&spec, true)?,
        "moddil",
        cranelift_module::default_libcall_names(),
    )
    .map_err(|e| e.to_string())?;
    let b = build(
        db,
        program,
        &[],
        cranelift_object::ObjectModule::new(builder),
        false,
        Threads::Many,
        spec,
    )?;
    let mut c = b.c;
    let mut targets = Vec::new();
    for &f in exports {
        let (id, params, ret) = c.declare_fn(f, &[])?;
        targets.push((f, id, params, ret));
    }
    loop {
        if let Some(i) = c.queue.pop() {
            let inst = c.instances.instance(i).clone();
            let (id, params, ret) = c.fns[i].clone();
            c.body_of(inst.item, &inst.targs, id, &params, &ret)?;
        } else if let Some(ty) = c.glue_queue.pop() {
            c.glue_body(&ty)?;
        } else if let Some(ty) = c.rebias_queue.pop() {
            c.rebias_body(&ty)?;
        } else {
            break;
        }
    }
    for (f, id, params, ret) in targets {
        c.export_wrapper(f, id, &params, &ret)?;
    }
    let files = files_of(db, program);
    c.site_tables(&files)?;
    c.unwind_table()?;
    c.module.finish().emit().map_err(|e| e.to_string())
}

/// The program's files: each one's path and text.
pub(crate) fn files_of(db: &dyn Db, program: Program) -> Vec<(String, String)> {
    program
        .files(db)
        .iter()
        .map(|f| (f.source.path(db).to_string(), f.source.text(db).to_string()))
        .collect()
}

impl<M: Target> Compiler<'_, M> {
    /// `moddil_exit_code(out) -> i32`, for a built program: `main`'s result at `out` as the
    /// process's exit code (`main.exit.1`): 0 for `()`, an `ExitCode`'s `sysexits.h` number, or
    /// `Other(n)`'s `n`, and 0 for any other result, which the program prints as `moddil run`
    /// does: the data `moddil_result_size` (its size) and `moddil_result_types` (the length of
    /// a `moddil_show::Types` table, the result's index in it, and the table; a length of 0 for
    /// `()` and `ExitCode`, which are not printed).
    pub(crate) fn exit_code(&mut self, ret: &Ty) -> Result<(), String> {
        let exit = self.prelude_ty(Lang::ExitCode)?;
        let shown = *ret != Ty::Unit && ret.adt() != exit.adt();
        let size = self.layouts.of(ret).map_or(0, |l| u64::from(l.size));
        let mut types = Vec::new();
        if shown {
            let (table, root) =
                crate::show::Show::new(self.items, &self.dyn_types, self.layouts.word()).table(ret);
            let bytes = table.encode();
            types.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
            types.extend_from_slice(&u64::from(root).to_le_bytes());
            types.extend_from_slice(&bytes);
        } else {
            types.extend_from_slice(&0u64.to_le_bytes());
        }
        for (name, bytes) in [
            ("moddil_result_size", size.to_le_bytes().to_vec()),
            ("moddil_result_types", types),
        ] {
            let id = self
                .module
                .declare_data(name, Linkage::Export, false, false)
                .map_err(|e| e.to_string())?;
            let mut desc = DataDescription::new();
            desc.define(bytes.into_boxed_slice());
            desc.set_align(8);
            self.module
                .define_data(id, &desc)
                .map_err(|e| e.to_string())?;
        }
        let ptr = self.module.target_config().pointer_type();
        let mut sig = self.module.make_signature();
        sig.params.push(AbiParam::new(ptr));
        sig.returns.push(AbiParam::new(types::I32));
        let id = self
            .module
            .declare_function("moddil_exit_code", Linkage::Export, &sig)
            .map_err(|e| e.to_string())?;
        let l = self.layouts.of(&exit)?;
        self.define_fn(id, sig, Returns::Value, |_, b| {
            let out = entry_block(b)[0];
            let code = if *ret == Ty::Unit || shown {
                b.ins().iconst(types::I32, 0)
            } else {
                let Shape::Enum {
                    tag: Tag::Direct { offset, ty },
                    variants,
                } = &l.shape
                else {
                    return Err("the prelude's `ExitCode`".to_string());
                };
                let flags = ir::MemFlagsData::trusted();
                let ty = clif(*ty);
                let t = b.ins().load(ty, flags, out, *offset as i32);
                let d = if ty == types::I32 {
                    t
                } else {
                    b.ins().uextend(types::I32, t)
                };
                // The code each variant names; `Other(n)` its `n`.
                let other = variants.len() - 1;
                let at = variants[other].first().map_or(0, |f| f.0);
                let n = b.ins().load(types::I64, flags, out, at as i32);
                let mut code = b.ins().ireduce(types::I32, n);
                for (k, c) in moddil_sema::EXIT_CODES.iter().enumerate() {
                    let is = b.ins().icmp_imm_s(IntCC::Equal, d, k as i64);
                    let v = b.ins().iconst(types::I32, i64::from(*c));
                    code = b.ins().select(is, v, code);
                }
                code
            };
            b.ins().return_(&[code]);
            Ok(())
        })
    }

    /// The tables a built program reports a trap from (see [`compile_object`]).
    pub(crate) fn site_tables(&mut self, files: &[(String, String)]) -> Result<(), String> {
        let mut strings: Vec<u8> = Vec::new();
        let mut intern = |s: &str| -> (u32, u32) {
            let at = strings.len() as u32;
            strings.extend_from_slice(s.as_bytes());
            (at, s.len() as u32)
        };
        let mut table: Vec<u8> = Vec::new();
        for site in &self.sites {
            let (kind, tracked, class, file, range) = match site {
                Site::Trap(class, file, range) => (0u32, false, class.to_string(), *file, *range),
                Site::Call(file, range, tracked) => (
                    1,
                    *tracked,
                    TrapClass::StackOverflow.to_string(),
                    *file,
                    *range,
                ),
                Site::Observe(file, range, _) => (2, false, String::new(), *file, *range),
                Site::Part(range, ..) => (2, false, String::new(), 0, *range),
                Site::Fail(file, range) => (3, false, String::new(), *file, *range),
                // A trace's step: its note where a trap's class is.
                Site::Trace(file, range, note) => {
                    (4, false, note.clone().unwrap_or_default(), *file, *range)
                }
            };
            let (path, text) = files
                .get(file as usize)
                .map_or(("", ""), |(p, t)| (p.as_str(), t.as_str()));
            let (line, col) = moddil_syntax::line_col(text, range.start);
            let (co, cl) = intern(&class);
            let (po, pl) = intern(path);
            for w in [kind, u32::from(tracked), co, cl, po, pl, line, col] {
                table.extend_from_slice(&w.to_le_bytes());
            }
        }
        let count = (self.sites.len() as u64).to_le_bytes().to_vec();
        self.export_bytes([
            ("moddil_site_count", count),
            ("moddil_sites", table),
            ("moddil_strings", strings),
        ])
    }

    /// `moddil_run_options`: whether a built `main`'s tasks run under the parallel runtime, and
    /// its workers (0 for one a core).
    pub(crate) fn run_options(
        &mut self,
        parallel: bool,
        workers: Option<usize>,
    ) -> Result<(), String> {
        let mut words = u64::from(parallel).to_le_bytes().to_vec();
        words.extend_from_slice(&(workers.unwrap_or(0) as u64).to_le_bytes());
        self.export_bytes([("moddil_run_options", words)])
    }

    /// Exports each of `data`'s bytes under its name, aligned to 8, with a 0 after.
    fn export_bytes<const N: usize>(&mut self, data: [(&str, Vec<u8>); N]) -> Result<(), String> {
        for (name, bytes) in data {
            let id = self
                .module
                .declare_data(name, Linkage::Export, false, false)
                .map_err(|e| e.to_string())?;
            let mut desc = DataDescription::new();
            let mut bytes = bytes;
            bytes.push(0);
            desc.define(bytes.into_boxed_slice());
            desc.set_align(8);
            self.module
                .define_data(id, &desc)
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}
