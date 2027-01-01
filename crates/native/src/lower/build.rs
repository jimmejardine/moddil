//! Compiling what the entry points reach into a module ([`build`]): the runtime's functions
//! imported, the queue of instances and drop glue compiled until it is empty, and each entry's
//! trampoline.

use moddil_mir::CompileError;
use std::collections::HashMap;

use cranelift_codegen::ir::Signature;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{DataId, FuncId, ModuleError};
use moddil_mir::Shim;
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
    module: M,
    lines: bool,
    threads: Threads,
    spec: TargetSpec,
) -> Result<Built<'db, M>, CompileError> {
    let mono = std::rc::Rc::new(moddil_mir::Mono::new(db, program, spec.target));
    let values = std::rc::Rc::default();
    let mut c = Compiler::new(
        db,
        program,
        module,
        How {
            lines,
            threads,
            spec,
            mono,
            values,
            part: None,
        },
    )?;
    let pending = c.declare_roots(entries)?;
    c.declare_listed()?;
    c.compile_queued()?;
    let entries = c.trampolines(pending)?;
    c.reached_all();
    Ok(Built { c, entries })
}

/// An entry point declared, its trampoline still to make: what it calls, its parameters' and
/// its result's types, what drops its result, and the errors it can fail with.
pub(super) type Pending = (FuncId, Vec<Ty>, Ty, FuncId, Vec<Ty>);

/// How a program is compiled into a module.
pub(super) struct How<'db> {
    /// Whether the lines of the code are kept, for a debugger.
    pub(super) lines: bool,
    pub(super) threads: Threads,
    pub(super) spec: TargetSpec,
    /// The program's, which several modules of its code share.
    pub(super) mono: std::rc::Rc<moddil_mir::Mono<'db>>,
    /// As `mono`.
    pub(super) values: std::rc::Rc<super::frozen::Values>,
    /// Which part of the code the module is, if it is one.
    pub(super) part: Option<super::units::Part>,
}

impl<'db, M: Target> Compiler<'db, M> {
    /// A compiler of `program` into `module`, as `how` says, with nothing declared but the
    /// runtime.
    pub(super) fn new(
        db: &'db dyn Db,
        program: Program,
        mut module: M,
        how: How<'db>,
    ) -> Result<Compiler<'db, M>, CompileError> {
        let How {
            lines,
            threads,
            spec,
            mono,
            values,
            part,
        } = how;
        if super::abi::word_of(module.target_config().pointer_type()) != spec.word() {
            return Err(CompileError::unsupported(format!(
                "a module whose pointers are not {}'s",
                spec.name()
            )));
        }
        let rt = Rt::import(&mut module, threads)?;
        let unwinding = if M::UNWIND_TABLES {
            {
                let name = part.as_ref().and_then(super::units::Part::table);
                let name = name.as_deref().unwrap_or(super::unwind::TABLE);
                Some(super::unwind::Unwinding::declare(&mut module, name)?)
            }
        } else {
            None
        };
        let frames =
            super::frames::Frames::declare(&mut module, rt.func(moddil_rt::RtFn::TooDeep))?;
        let items = moddil_sema::item_tree(db, program);
        Ok(Compiler {
            db,
            program,
            spec,
            items,
            mono,
            layouts: Layouts::new(items, spec.word()),
            module,
            rt,
            declared: moddil_lower::Declared::default(),
            roots: Vec::new(),
            sites: Vec::new(),
            strs: HashMap::new(),
            vtables: HashMap::new(),
            dyn_types: Vec::new(),
            statics: HashMap::new(),
            blocks: HashMap::new(),
            tramps: HashMap::new(),
            c_drops: HashMap::new(),
            foreigns: HashMap::new(),
            va_thunks: HashMap::new(),
            callbacks: HashMap::new(),
            places: Vec::new(),
            place_ids: HashMap::new(),
            lines: lines.then(Vec::new),
            threads,
            uses_alloc: *moddil_sema::installs_alloc(db, program),
            unwinding,
            frames,
            counted: HashMap::new(),
            fallible: std::collections::HashSet::new(),
            values,
            listed: None,
            quiet: std::collections::HashSet::new(),
            part,
        })
    }

    /// Declares the entry points `entries`, each with what drops its result.
    pub(super) fn declare_roots(&mut self, entries: &[Item]) -> Result<Vec<Pending>, CompileError> {
        let c = self;
        let mut pending = Vec::new();
        for (k, &item) in entries.iter().enumerate() {
            c.roots.push(moddil_mir::Instance::new(item, Vec::new()));
            let (target, params, ret) = match item {
                Item::Test(_) => c.declare(&moddil_mir::Instance::new(item, Vec::new()))?,
                Item::Fn(f) => {
                    let (id, params, ret) = c.declare_fn(f, &[])?;
                    // `main`'s root capabilities (`main.root.1`): each a struct of a stub mod, made
                    // with its handle zero, as the interpreter makes it.
                    let roots = params
                        .iter()
                        .all(|p| matches!(p, Ty::Adt(a, ..) if c.items.adts[*a as usize].root));
                    if !roots {
                        return Err(CompileError::unsupported("an entry point with parameters"));
                    }
                    (id, params, ret)
                }
                Item::Closure(..) => {
                    return Err(CompileError::unsupported("a closure as an entry point"));
                }
            };
            let drop_result = c.drop_result(&ret, k)?;
            let errors = c.errors_of(item)?;
            pending.push((target, params, ret, drop_result, errors));
        }
        Ok(pending)
    }

    /// Makes the trampoline of each entry point declared ([`Compiler::declare_roots`]).
    pub(super) fn trampolines(
        &mut self,
        pending: Vec<Pending>,
    ) -> Result<Vec<Entry>, CompileError> {
        let mut entries = Vec::new();
        for (k, (target, params, ret, drop_result, errors)) in pending.into_iter().enumerate() {
            let entry = self.trampoline(target, &params, &ret, k)?;
            entries.push(Entry {
                entry,
                drop_result,
                ret,
                errors,
            });
        }
        Ok(entries)
    }
}

/// The most instances a program is listed to ([`Compiler::declare_listed`]).
pub(super) const LISTED: usize = 100_000;

impl<M: Target> Compiler<'_, M> {
    /// Compiles what is declared and not yet compiled, and what that declares in turn, until
    /// nothing is left: the instances and the glue, each a MIR body.
    pub(super) fn compile_queued(&mut self) -> Result<(), CompileError> {
        while let Some((code, (id, params, ret), _)) = self.declared.take_next() {
            self.body_of(&code, id, &params, &ret)?;
        }
        Ok(())
    }

    /// Declares what the program compiles to, in the order [`moddil_mir::collect_for`] lists
    /// it from the entry points: each function as itself and in the form a vtable's slot
    /// calls, and each shim its code needs. Lowering a body then finds each thing it names
    /// declared. (It would declare one that is not, as it does everything of a program too
    /// large to list; [`Compiler::reached_all`] checks that there is none.)
    pub(super) fn declare_listed(&mut self) -> Result<(), CompileError> {
        let does = super::frozen::Does {
            db: self.db,
            program: self.program,
            threads: self.threads,
            word: self.module.target_config().pointer_type(),
            values: &self.values,
        };
        let Some(reached) = moddil_mir::collect_for(&self.mono, &self.roots, LISTED, &does) else {
            return Ok(());
        };
        let flag = |flags: &[bool], i: usize| flags.get(i).copied().unwrap_or(false);
        for (i, (code, _)) in reached.instances.iter().enumerate() {
            if flag(&reached.own, i) {
                self.declare_body(code)?;
            }
            if flag(&reached.in_slot, i) {
                self.declare_for_slot(code, true)?;
            }
        }
        for shim in &reached.shims {
            match shim {
                Shim::Task(Ty::Closure(c)) => {
                    self.task_tramp(c)?;
                }
                Shim::Drop(ty) => {
                    self.c_drop(ty)?;
                }
                Shim::Callback(f) => {
                    self.callback_fn(*f)?;
                }
                // The entries' and the exports' are the roots', made with them.
                Shim::Task(_) | Shim::Entry(..) | Shim::EntryDrop(..) | Shim::Export(_) => {}
            }
        }
        self.listed = Some(reached);
        Ok(())
    }

    /// A debug build's check that the functions declared are those
    /// [`moddil_mir::collect_for`] reaches from the entry points, each of them and no other: so
    /// what a program compiles to is that list, which another lowering can go by.
    pub(super) fn reached_all(&self) {
        if !cfg!(debug_assertions) {
            return;
        }
        let Some(reached) = &self.listed else {
            return;
        };
        // Each as itself, and each in the second form a vtable's slot calls
        // ([`Compiler::declare_for_slot`]), where the list says so and nowhere else.
        let flag = |flags: &[bool], i: usize| flags.get(i).copied().unwrap_or(false);
        let listed = |code: &moddil_mir::Code, flags: &[bool]| {
            (reached.instances.index_of(code)).is_some_and(|i| flag(flags, i))
        };
        let mut wrong = Vec::new();
        for (i, (code, name)) in reached.instances.iter().enumerate() {
            if flag(&reached.own, i) != self.declared.own(code).is_some() {
                wrong.push(format!("{name}, as itself"));
            }
            if flag(&reached.in_slot, i) != self.declared.in_slot(code).is_some() {
                wrong.push(format!("{name}, in a slot's form"));
            }
        }
        assert!(
            wrong.is_empty(),
            "`moddil_mir::collect_for` and the lowering differ on what is compiled: {wrong:?}"
        );
        let outside: Vec<&str> = (self.declared.names().iter())
            .filter(|(code, _)| !listed(code, &reached.own))
            .map(|(_, name)| name)
            .chain(
                (self.declared.slots())
                    .filter(|code| !listed(code, &reached.in_slot))
                    .map(|_| "a slot's form"),
            )
            .collect();
        assert!(
            outside.is_empty(),
            "the lowering declared what `moddil_mir::collect_for` does not reach: {outside:?}"
        );
        // And the shims made are those it lists: each task's code, each drop the runtime
        // is handed, each function C is given.
        let listed: std::collections::HashSet<&Shim> = reached.shims.iter().collect();
        let made: std::collections::HashSet<Shim> = (self.tramps.keys().cloned().map(Shim::Task))
            .chain(self.c_drops.keys().cloned().map(Shim::Drop))
            .chain(self.callbacks.keys().copied().map(Shim::Callback))
            .collect();
        let name = |s: &Shim| s.symbol(self.items, self.declared.names());
        let unused: Vec<String> = (listed.iter().filter(|s| !made.contains(s)))
            .map(|s| name(s))
            .collect();
        assert!(
            unused.is_empty(),
            "`moddil_mir::collect_for` lists shims the lowering does not make: {unused:?}"
        );
        let outside: Vec<String> = (made.iter().filter(|s| !listed.contains(s)))
            .map(name)
            .collect();
        assert!(
            outside.is_empty(),
            "the lowering made shims `moddil_mir::collect_for` does not list: {outside:?}"
        );
    }

    /// Builds function `id`, of signature `sig`, with `build`, and defines it in the module:
    /// `returns` is `Moddil` for a signature [`Compiler::signature`] made, and `Caught` for
    /// one [`Compiler::status_sig`] made, whose first result is a status.
    pub(super) fn define_fn<T>(
        &mut self,
        id: FuncId,
        sig: Signature,
        returns: Returns,
        build: impl FnOnce(&mut Self, &mut FunctionBuilder<'_>) -> Result<T, CompileError>,
    ) -> Result<T, CompileError> {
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
    ) -> Result<(), CompileError> {
        self.module.define(id, ctx, returns).map_err(|e| match e {
            // The module's memory has no room for it, and says how much it had.
            ModuleError::Allocation { err } => err.to_string(),
            e => format!("Cranelift: {e:?}"),
        })?;
        if let Some(u) = &mut self.unwinding {
            let counted = &self.counted;
            u.record(id, ctx, |loc| counted.get(&loc).copied());
        }
        Ok(())
    }

    /// Where code unwinds by exceptions, defines the table of its handlers, once every
    /// function is: its data.
    pub(super) fn unwind_table(&mut self) -> Result<Option<DataId>, CompileError> {
        let Some(mut u) = self.unwinding.take() else {
            return Ok(None);
        };
        u.define(&mut self.module)?;
        Ok(Some(u.table()))
    }
}
