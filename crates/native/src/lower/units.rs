//! A run's code, kept a mod at a time: what the entries of a program reach is compiled into
//! an object for each mod that has some of it, and the objects are loaded together
//! ([`crate::Image::load_all`]). A mod's object is kept in the cache of what the compiler
//! made (`moddil_interp::checked::made_units`) under a key of all its bytes are made from,
//! so a program that changed generates the code of the mods whose code changed and reads
//! the others'.
//!
//! **Whose a function is.** A function, a test or a closure with its type arguments, and a
//! type's glue, is of the program's own mod if it names anything of that mod (the item, or a
//! type among its arguments): that mod is the one that changes. Otherwise an item's instance
//! is of the mod the item is written in, and a type's glue of the last mod its type names;
//! what names no mod is the prelude's. So the object of a mod the program depends on holds
//! only what is made from the mods beneath the program, and an instance of a generic
//! function of theirs for a type of the program's own is in the program's object. ([`unit`].)
//!
//! **The key** is a hash of what Cranelift is given for the object, which is all its bytes
//! come from: each function's IR in the order compiled, each datum's bytes and the addresses
//! in them, every symbol the object declares (its name, its linkage, its signature), the
//! counted calls' sites, and the target with its flags. Every function is lowered to IR on
//! every run, which is a tenth of what compiling it takes, and nothing is compiled before
//! the object's key is known: an object is read in place of the compiling alone. The MIR,
//! the types' layouts and whatever else the lowering reads need no key of their own: what
//! they change, they change in the IR.
//!
//! **What an object holds of the whole program** is named, not numbered: a function of
//! another mod is a symbol the other's object defines, under the name the program's list of
//! instances gives it ([`moddil_mir::Instances::reach_as`]); a `const` item's slot is a
//! symbol of the object that has the const's function. A site's number and a vtable's type
//! number are the object's own, counted from 0, added to a symbol the loader gives its value:
//! where the object's sites and types begin among those of the objects loaded with it
//! ([`SITE_BASE`], [`DYN_BASE`]). An object's functions are compiled in the order of their
//! names, so the order the program reaches them in changes nothing.
//!
//! What one object of the whole program has once is here once an object that needs it: a
//! text's bytes, a vtable, a value computed when compiling, the shims the runtime calls (a
//! task's code, a type's drop in C's convention). Each is the same in every object that has
//! one, and none is compared by its address.

#![allow(unsafe_code)]

use moddil_mir::CompileError;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use cranelift_codegen::ir::{self, InstBuilder, types};
use cranelift_codegen::isa::{OwnedTargetIsa, TargetIsa};
use cranelift_codegen::{Context, control::ControlPlane};
use cranelift_frontend::FunctionBuilder;
use cranelift_module::{
    DataDescription, DataId, FuncId, Init, Linkage, Module, ModuleDeclarations, ModuleReloc,
    ModuleResult,
};
use cranelift_object::{ObjectBuilder, ObjectModule};
use moddil_layout::TargetSpec;
use moddil_mir::{Code, Instance, Instances, Shim};
use moddil_sema::{Database, Item, ItemTree, Program, ProgramFile, Src, Ty};
use sha2::{Digest, Sha256};

use super::build::LISTED;
use super::frozen::{Does, Values};
use super::{Code as Held, Compiled, Compiler, Ready, Site, Threads, files_of};
use crate::backend::Target;
use crate::{CodePart, Image};

/// The symbol whose value is where an object's sites begin among the program's.
const SITE_BASE: &str = "moddil_site_base";

/// The symbol whose value is where the types of an object's vtables begin among the
/// program's.
const DYN_BASE: &str = "moddil_dyn_base";

/// The unit of the program's own mod: the program's first.
pub(crate) const OWN: u32 = 0;

/// The unit of what names no mod: the prelude's functions, and the glue of types no mod
/// declares.
pub(crate) const PRELUDE: u32 = u32::MAX;

/// Which part of a program's code a module is.
pub(super) struct Part {
    /// Every function the program compiles to, with the name its symbol has in every part.
    names: Rc<Instances>,
    /// The unit of each of them.
    units: Rc<Vec<u32>>,
    /// The unit this module is.
    me: u32,
    site_base: DataId,
    /// Where the parts are loaded together. Linked together, a vtable's type number is
    /// the part's own, which nothing reads ([`build`]).
    dyn_base: Option<DataId>,
    /// Where the parts are linked together: the part's name among them, which its symbols
    /// of the program's tables have.
    linked: Option<String>,
}

impl Part {
    /// The program's functions, by name.
    pub(super) fn names(&self) -> &Instances {
        &self.names
    }

    /// Whether this part defines `code`'s function. One the program's list does not have is
    /// defined where it is named.
    pub(super) fn has(&self, code: &Code) -> bool {
        (self.names.index_of(code)).is_none_or(|i| self.units[i] == self.me)
    }

    /// The name of `code`'s symbol.
    pub(super) fn symbol(&self, items: &ItemTree, code: &Code) -> String {
        match self.names.index_of(code) {
            Some(i) => self.names.symbol(i).to_string(),
            None => {
                let mut own = Instances::default();
                let (i, _) = own.reach(items, code);
                own.symbol(i).to_string()
            }
        }
    }

    /// The name of the second form of `code`'s function, which a vtable's slot holds
    /// ([`Compiler::declare_for_slot`]).
    pub(super) fn in_slot(&self, items: &ItemTree, code: &Code) -> String {
        format!("{}$status", self.symbol(items, code))
    }

    /// How `code`'s function is declared here: defined for the others, another's, or,
    /// one the program's list does not have, this part's alone.
    pub(super) fn linkage(&self, code: &Code) -> Linkage {
        match self.names.index_of(code) {
            Some(i) if self.units[i] == self.me => Linkage::Export,
            Some(_) => Linkage::Import,
            None => Linkage::Local,
        }
    }

    /// What a site's number is counted from: a symbol whose value it is, where the parts
    /// are loaded, or a word that holds it, where they are linked.
    pub(super) fn site_base(&self) -> (DataId, bool) {
        (self.site_base, self.linked.is_some())
    }

    /// The symbol a vtable's type number is counted from, where it is.
    pub(super) fn dyn_base(&self) -> Option<DataId> {
        self.dyn_base
    }

    /// The name of the part's unwinding table, where it has one of its own.
    pub(super) fn table(&self) -> Option<String> {
        (self.linked.as_ref()).map(|tag| format!("{}${tag}", super::unwind::TABLE))
    }
}

/// Site `n`'s number, as code passes it to the runtime: the number itself, or in a part of a
/// program's code, whose sites are counted from `base`, that symbol's value and `n`.
pub(super) fn site_value<M: Module>(
    module: &mut M,
    b: &mut FunctionBuilder<'_>,
    base: Option<(DataId, bool)>,
    n: u32,
) -> ir::Value {
    let Some((base, word)) = base else {
        return b.ins().iconst(types::I32, i64::from(n));
    };
    let gv = module.declare_data_in_func(base, b.func);
    let ptr = module.target_config().pointer_type();
    let from = b.ins().symbol_value(ptr, gv);
    if word {
        // Linked: the word is another object's of the same program.
        let from = b
            .ins()
            .load(types::I32, ir::MemFlagsData::trusted(), from, 0);
        return b.ins().iadd_imm_s(from, i64::from(n));
    }
    let site = b.ins().iadd_imm_s(from, i64::from(n));
    b.ins().ireduce(types::I32, site)
}

impl<M: Target> Compiler<'_, M> {
    /// Site `n`'s number as a value ([`site_value`]).
    pub(super) fn site_value(&mut self, b: &mut FunctionBuilder<'_>, n: u32) -> ir::Value {
        let base = self.part.as_ref().map(Part::site_base);
        site_value(&mut self.module, b, base, n)
    }
}

/// The mod a thing from `src` is written in, which a derived one has from where its
/// `derive` is: `None` for the prelude's.
fn mod_of(files: &[ProgramFile], src: Src, origin: Option<u32>) -> Option<u32> {
    let file = match src {
        Src::File(f) => Some(f),
        Src::Derived => origin,
        Src::Prelude => None,
    };
    files.get(file? as usize).map(|f| f.mod_)
}

/// The mod a function, a test or a closure is written in.
fn mod_of_item(items: &ItemTree, files: &[ProgramFile], item: Item) -> Option<u32> {
    match item.owner() {
        Item::Fn(f) => {
            let sig = items.fns.get(f as usize)?;
            mod_of(files, sig.src, sig.origin.map(|o| o.file))
        }
        Item::Test(t) => mod_of(files, Src::File(items.tests.get(t as usize)?.file), None),
        Item::Closure(..) => None,
    }
}

/// The mods `ty` names, added to `mods`: those its structs, enums, refinements, traits and
/// closures are written in.
fn mods_of(items: &ItemTree, files: &[ProgramFile], ty: &Ty, mods: &mut Vec<u32>) {
    let found = std::cell::RefCell::new(Vec::new());
    ty.any(&|t| {
        let of = match t {
            Ty::Adt(a, ..) => {
                (items.adts.get(*a as usize)).and_then(|d| mod_of(files, d.src, None))
            }
            Ty::Refined(r, ..) => {
                (items.types.get(*r as usize)).and_then(|d| mod_of(files, d.src, None))
            }
            Ty::Dyn(tr, _) => {
                (items.traits.get(tr.trait_ as usize)).and_then(|d| mod_of(files, d.src, None))
            }
            Ty::Closure(c) => mod_of_item(items, files, c.owner),
            Ty::Anon(a) => mod_of_item(items, files, a.owner),
            Ty::Opaque(o) => mod_of_item(items, files, Item::Fn(o.func)),
            _ => None,
        };
        found.borrow_mut().extend(of);
        false
    });
    mods.append(&mut found.into_inner());
}

/// The unit `code`'s function is compiled in: the program's own mod's if it names anything
/// of that mod; or else the mod its item is written in, or the last its type names; the
/// prelude's if it names none.
pub(crate) fn unit(items: &ItemTree, files: &[ProgramFile], code: &Code) -> u32 {
    let mut named = Vec::new();
    let mut tys = |tys: &[Ty]| {
        for ty in tys {
            mods_of(items, files, ty, &mut named);
        }
    };
    let home = match code {
        Code::Item(Instance { item, targs }) => {
            tys(targs);
            mod_of_item(items, files, *item)
        }
        Code::Drop(ty)
        | Code::Rebias(ty)
        | Code::Shared(ty)
        | Code::AnonThunk(ty, _)
        | Code::CallOnce(ty) => {
            tys(std::slice::from_ref(ty));
            None
        }
        Code::KeptThunk(ty, _, args) => {
            tys(std::slice::from_ref(ty));
            tys(args);
            None
        }
    };
    if home == Some(OWN) || named.contains(&OWN) {
        return OWN;
    }
    home.or_else(|| named.into_iter().max()).unwrap_or(PRELUDE)
}

/// A hasher that is a key's: what is hashed into it is hashed into the key.
struct Keyed<'a>(&'a mut Sha256);

impl Hasher for Keyed<'_> {
    fn write(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    fn finish(&self) -> u64 {
        0
    }
}

/// The module of one part of a program's code: an object's, which compiles nothing until
/// it is asked to ([`Unit::compile`]). Each function it is given and each datum is hashed
/// into its key; a call of another part's function is one of a symbol in reach, as the
/// parts are loaded together.
pub(super) struct Unit {
    object: ObjectModule,
    key: Sha256,
    /// The functions to compile, each with its IR.
    deferred: Vec<(FuncId, ir::Function)>,
}

impl Unit {
    fn new(isa: OwnedTargetIsa, made: &str) -> Result<Unit, CompileError> {
        let mut key = Sha256::new();
        key.update(made.as_bytes());
        // The processor the code is for, with each of its features.
        key.update(format!("{} {}", isa.triple(), isa.flags()).as_bytes());
        for flag in isa.isa_flags() {
            key.update(format!(" {flag}").as_bytes());
        }
        let builder = ObjectBuilder::new(isa, "moddil", cranelift_module::default_libcall_names())
            .map_err(CompileError::internal)?;
        Ok(Unit {
            object: ObjectModule::new(builder),
            key,
            deferred: Vec::new(),
        })
    }

    /// The key of the object: of all that was given it, and of what it declares.
    fn key(&self, counted: &HashMap<u32, u32>) -> String {
        let mut key = self.key.clone();
        let mut h = Keyed(&mut key);
        let decls = self.object.declarations();
        for (id, f) in decls.get_functions() {
            (0u8, id.as_u32(), &f.name).hash(&mut h);
            (f.linkage as u8, f.signature.to_string()).hash(&mut h);
        }
        for (id, d) in decls.get_data_objects() {
            (1u8, id.as_u32(), &d.name).hash(&mut h);
            (d.linkage as u8, d.writable, d.tls).hash(&mut h);
        }
        // Which calls are counted, and as which sites: what the unwinding table is made
        // from, with the code.
        let mut counted: Vec<(u32, u32)> = counted.iter().map(|(a, b)| (*a, *b)).collect();
        counted.sort_unstable();
        counted.hash(&mut h);
        let key = key.finalize();
        key.iter().map(|b| format!("{b:02x}")).collect()
    }
}

impl Module for Unit {
    fn isa(&self) -> &dyn TargetIsa {
        self.object.isa()
    }

    fn declarations(&self) -> &ModuleDeclarations {
        self.object.declarations()
    }

    fn declare_function(
        &mut self,
        name: &str,
        linkage: Linkage,
        signature: &ir::Signature,
    ) -> ModuleResult<FuncId> {
        self.object.declare_function(name, linkage, signature)
    }

    fn declare_anonymous_function(&mut self, signature: &ir::Signature) -> ModuleResult<FuncId> {
        self.object.declare_anonymous_function(signature)
    }

    fn declare_data(
        &mut self,
        name: &str,
        linkage: Linkage,
        writable: bool,
        tls: bool,
    ) -> ModuleResult<DataId> {
        self.object.declare_data(name, linkage, writable, tls)
    }

    fn declare_anonymous_data(&mut self, writable: bool, tls: bool) -> ModuleResult<DataId> {
        self.object.declare_anonymous_data(writable, tls)
    }

    fn declare_func_in_func(&mut self, id: FuncId, func: &mut ir::Function) -> ir::FuncRef {
        let r = self.object.declare_func_in_func(id, func);
        // Another part's function is in reach of this one's code, where they are loaded.
        let decl = self.object.declarations().get_function_decl(id);
        let moddil = decl.name.as_deref().is_some_and(|n| n.starts_with("_M"));
        if decl.linkage == Linkage::Import && moddil {
            func.stencil.dfg.ext_funcs[r].colocated = true;
        }
        r
    }

    fn define_function_with_control_plane(
        &mut self,
        id: FuncId,
        ctx: &mut Context,
        _: &mut ControlPlane,
    ) -> ModuleResult<()> {
        let mut h = Keyed(&mut self.key);
        (2u8, id.as_u32()).hash(&mut h);
        ctx.func.stencil.hash(&mut h);
        ctx.func.params.base_srcloc().bits().hash(&mut h);
        // What each name in the function is: the symbol's number in the module, whose name
        // the key has with the declarations.
        for (r, name) in ctx.func.params.user_named_funcs() {
            (r.as_u32(), name.namespace, name.index).hash(&mut h);
        }
        let func = std::mem::replace(&mut ctx.func, ir::Function::new());
        self.deferred.push((id, func));
        Ok(())
    }

    fn define_function_bytes(
        &mut self,
        id: FuncId,
        alignment: u64,
        bytes: &[u8],
        relocs: &[ModuleReloc],
    ) -> ModuleResult<()> {
        let mut h = Keyed(&mut self.key);
        (3u8, id.as_u32(), alignment, bytes).hash(&mut h);
        for r in relocs {
            (r.offset, format!("{:?} {:?}", r.kind, r.name), r.addend).hash(&mut h);
        }
        self.object
            .define_function_bytes(id, alignment, bytes, relocs)
    }

    fn define_data(&mut self, id: DataId, data: &DataDescription) -> ModuleResult<()> {
        let mut h = Keyed(&mut self.key);
        (4u8, id.as_u32(), data.align, data.used).hash(&mut h);
        data.custom_section.hash(&mut h);
        match &data.init {
            Init::Uninitialized => 0u8.hash(&mut h),
            Init::Zeros { size } => (1u8, size).hash(&mut h),
            Init::Bytes { contents } => (2u8, contents).hash(&mut h),
        }
        for (r, of) in &data.function_decls {
            (r.as_u32(), format!("{of:?}")).hash(&mut h);
        }
        for (r, of) in &data.data_decls {
            (r.as_u32(), format!("{of:?}")).hash(&mut h);
        }
        for (at, r) in &data.function_relocs {
            (at, r.as_u32()).hash(&mut h);
        }
        for (at, r, by) in &data.data_relocs {
            (at, r.as_u32(), by).hash(&mut h);
        }
        self.object.define_data(id, data)
    }
}

impl Target for Unit {
    const UNWIND_TABLES: bool = true;
}

impl Compiler<'_, Unit> {
    /// Compiles the functions the module was given, writes the unwinding table and gives
    /// the object's bytes.
    fn object(mut self) -> Result<Vec<u8>, CompileError> {
        let mut ctx = self.module.make_context();
        for (id, func) in std::mem::take(&mut self.module.deferred) {
            ctx.func = func;
            (self.module.object)
                .define_function(id, &mut ctx)
                .map_err(|e| CompileError::internal(format!("Cranelift: {e:?}")))?;
            if let Some(u) = &mut self.unwinding {
                let counted = &self.counted;
                u.record(id, &ctx, |loc| counted.get(&loc).copied());
            }
            self.module.clear_context(&mut ctx);
        }
        self.unwind_table()?.ok_or("the code unwinds")?;
        let object = self.module.object.finish();
        object.emit().map_err(CompileError::internal)
    }
}

/// An entry as a run finds it: its trampoline's symbol, the symbol of what drops its result,
/// its result's type and the errors it can fail with.
type Entered = (String, String, Ty, Vec<Ty>);

/// What is kept of a program whose code is loaded from parts, under the key of the program
/// whole: the parts, and what a run reads beside the code, so the next run of the program as
/// it is lowers nothing.
#[derive(serde::Serialize, serde::Deserialize)]
struct Whole {
    /// Each part, in the order loaded: its key, its name, how many functions it has, and
    /// how many sites and vtable types are its own.
    parts: Vec<(String, String, usize, usize, usize)>,
    /// The entries, which the first part has.
    entries: Vec<Entered>,
    sites: Vec<Site>,
    dyn_types: Vec<Ty>,
}

/// The parts' objects loaded together, the `k`th's sites and vtable types counted from the
/// sum of those before it, and each one's unwinding table registered.
fn load<'db>(
    db: &'db Database,
    program: Program,
    whole: Whole,
    objects: &[Vec<u8>],
    kept: &[bool],
) -> Result<Compiled<'db>, CompileError> {
    let mut bases = Vec::with_capacity(whole.parts.len());
    let (mut sites, mut tys) = (0usize, 0usize);
    for (_, _, _, s, t) in &whole.parts {
        bases.push((sites, tys));
        sites += s;
        tys += t;
    }
    // A site's number has a bit of its own above these (`moddil_rt::UNCONTAINED`).
    if sites >= moddil_rt::UNCONTAINED as usize {
        return Err(CompileError::limit(
            "a program with more sites than a number holds",
        ));
    }
    let given = |k: usize, name: &str| match name {
        SITE_BASE => Some(bases[k].0),
        DYN_BASE => Some(bases[k].1),
        _ => None,
    };
    let objects: Vec<&[u8]> = objects.iter().map(Vec::as_slice).collect();
    let image = Image::load_all(&objects, &given)?;
    let mut unwinding = Vec::with_capacity(objects.len());
    for (k, (from, _)) in bases.iter().enumerate() {
        let table = image.symbol_of(k, super::unwind::TABLE)?;
        // SAFETY: the lowering wrote the table as the runtime reads it, its functions'
        // addresses relocated as the image was loaded; the image, and so its code, lives as
        // long as the registration, which is dropped first.
        unwinding
            .push(unsafe { moddil_rt::unwind::register_from(table as *const u8, *from as u32) });
    }
    let entries = (whole.entries.into_iter())
        .map(|(entry, drop_result, ret, errors)| {
            Ok(Ready {
                entry: image.symbol_of(0, &entry)?,
                drop_result: image.symbol_of(0, &drop_result)?,
                ret,
                errors,
            })
        })
        .collect::<Result<_, CompileError>>()?;
    let parts = (whole.parts.into_iter().zip(kept))
        .map(|((_, name, functions, ..), kept)| CodePart {
            name,
            functions,
            kept: *kept,
        })
        .collect();
    Ok(Compiled {
        _unwinding: unwinding,
        _code: Held::Loaded(image),
        entries,
        sites: whole.sites,
        items: moddil_sema::item_tree(db, program),
        dyn_types: whole.dyn_types,
        files: files_of(db, program),
        kept: kept.iter().all(|k| *k),
        parts,
    })
}

/// What [`lower`] made of a program: its parts, each an object read or compiled.
struct Lowered<'db> {
    whole: Whole,
    objects: Vec<Vec<u8>>,
    kept: Vec<bool>,
    /// Each entry's result.
    rets: Vec<Ty>,
    mono: Rc<moddil_mir::Mono<'db>>,
    values: Rc<Values>,
}

/// The name of unit `unit`'s part: its mod's, or the prelude's.
pub(crate) fn name_of(items: &ItemTree, unit: u32) -> String {
    match unit {
        PRELUDE => "the prelude".to_string(),
        m => (items.mods.get(m as usize)).map_or_else(|| format!("mod {m}"), |d| d.name.clone()),
    }
}

/// A part's name among those linked together: the mod's, as a symbol has it.
pub(crate) fn tag(name: &str) -> String {
    let plain: String = (name.chars())
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let sum = Sha256::digest(name.as_bytes());
    format!(
        "{plain}_{:02x}{:02x}{:02x}{:02x}",
        sum[0], sum[1], sum[2], sum[3]
    )
}

/// The code `entries` reach, an object for each mod that has some of it: read from the
/// cache where this compiler made the same object before, compiled and kept where not.
/// `linked` if the objects are to link together, not to load. `None` for a program too
/// large to list, whose code is one object.
fn lower<'db>(
    db: &'db Database,
    program: Program,
    entries: &[Item],
    threads: Threads,
    spec: TargetSpec,
    isa: &OwnedTargetIsa,
    linked: bool,
) -> Result<Option<Lowered<'db>>, CompileError> {
    let mono = Rc::new(moddil_mir::Mono::new(db, program, spec.target));
    let values: Rc<Values> = Rc::default();
    let roots: Vec<Instance> = (entries.iter())
        .map(|&item| Instance::new(item, Vec::new()))
        .collect();
    let reached = {
        let does = Does {
            db,
            program,
            threads,
            word: isa.pointer_type(),
            values: &values,
        };
        moddil_mir::collect_for(&mono, &roots, LISTED, &does)
    };
    let Some(reached) = reached else {
        return Ok(None);
    };
    let items = moddil_sema::item_tree(db, program);
    let files = program.files(db);
    let units: Vec<u32> = (reached.instances.iter())
        .map(|(code, _)| unit(items, files, code))
        .collect();
    let units = Rc::new(units);
    let names = Rc::new(reached.instances);
    let flag = |flags: &[bool], i: usize| flags.get(i).copied().unwrap_or(false);
    // The program's own first, which has the entries; then the others, in their order.
    let mut order: Vec<u32> = units.iter().copied().filter(|u| *u != OWN).collect();
    order.sort_unstable();
    order.dedup();
    order.insert(0, OWN);
    let made = format!(
        "a part {threads:?} {} linked {linked}",
        moddil_env::VERIFY_ELIDED.is_set()
    );
    let mut lowered = Vec::with_capacity(order.len());
    let mut entered = Vec::new();
    let mut rets = Vec::new();
    for &me in &order {
        let name = name_of(items, me);
        let linked = linked.then(|| tag(&name));
        let mut module = Unit::new(isa.clone(), &made)?;
        let mut import = |name: &str| {
            module
                .declare_data(name, Linkage::Import, false, false)
                .map_err(CompileError::internal)
        };
        let part = Part {
            names: names.clone(),
            units: units.clone(),
            me,
            site_base: match &linked {
                Some(tag) => import(&format!("{SITE_BASE}${tag}"))?,
                None => import(SITE_BASE)?,
            },
            dyn_base: match &linked {
                Some(_) => None,
                None => Some(import(DYN_BASE)?),
            },
            linked,
        };
        let (mono, values) = (mono.clone(), values.clone());
        let mut c = Compiler::new(
            db,
            program,
            module,
            false,
            threads,
            spec,
            mono,
            values,
            Some(part),
        )?;
        let pending = if me == OWN {
            Some(c.declare_roots(entries)?)
        } else {
            None
        };
        // Its functions, in the order of their names: the same object whatever order the
        // program reaches them in.
        let mut mine: Vec<usize> = (0..names.len()).filter(|&i| units[i] == me).collect();
        mine.sort_unstable_by_key(|&i| names.symbol(i));
        let mut functions = 0;
        for i in mine {
            let code = names.code(i);
            if flag(&reached.own, i) {
                let (_, _, ret) = c.declare_body(code)?;
                functions += 1;
                // A const's slot is here, whichever parts read it.
                if let Code::Item(Instance {
                    item: Item::Fn(f),
                    targs,
                }) = code
                    && items.fns[*f as usize].is_const_item()
                {
                    let layout = c.layouts.of(&ret)?;
                    c.static_slot(*f, targs, &layout)?;
                }
            }
            if flag(&reached.in_slot, i) {
                c.declare_for_slot(code, true)?;
                functions += 1;
            }
        }
        // And the wrapper C calls each of its functions through, where C is given one.
        for shim in &reached.shims {
            if let Shim::Callback(f) = shim {
                let code = Code::Item(Instance::new(Item::Fn(*f), Vec::new()));
                if unit(items, files, &code) == me {
                    c.callback_fn(*f)?;
                }
            }
        }
        c.compile_queued()?;
        if let Some(pending) = pending {
            let name = |c: &Compiler<'_, Unit>, id| {
                let decl = c.module.declarations().get_function_decl(id);
                decl.linkage_name(id).into_owned()
            };
            for e in c.trampolines(pending)? {
                rets.push(e.ret.clone());
                entered.push((name(&c, e.entry), name(&c, e.drop_result), e.ret, e.errors));
            }
        }
        let key = c.module.key(&c.counted);
        lowered.push((key, name, functions, c));
    }
    let keys: Vec<String> = lowered.iter().map(|l| l.0.clone()).collect();
    let before = moddil_interp::checked::made_units(&keys);
    let mut whole = Whole {
        parts: Vec::new(),
        entries: entered,
        sites: Vec::new(),
        dyn_types: Vec::new(),
    };
    let (mut objects, mut kept) = (Vec::new(), Vec::new());
    for ((key, name, functions, mut c), before) in lowered.into_iter().zip(before) {
        let sites = std::mem::take(&mut c.sites);
        let dyn_types = std::mem::take(&mut c.dyn_types);
        whole.parts.push((
            key.clone(),
            name.clone(),
            functions,
            sites.len(),
            dyn_types.len(),
        ));
        whole.sites.extend(sites);
        whole.dyn_types.extend(dyn_types);
        let before = before.and_then(|mut parts| parts.pop());
        kept.push(before.is_some());
        objects.push(match before {
            Some(object) => object,
            None => {
                let object = c.object()?;
                moddil_interp::checked::keep_unit(&key, &name, std::slice::from_ref(&object));
                object
            }
        });
    }
    // A site's number has a bit of its own above these (`moddil_rt::UNCONTAINED`).
    if whole.sites.len() >= moddil_rt::UNCONTAINED as usize {
        return Err(CompileError::limit(
            "a program with more sites than a number holds",
        ));
    }
    Ok(Some(Lowered {
        whole,
        objects,
        kept,
        rets,
        mono,
        values,
    }))
}

/// The code `entries` reach, loaded from an object for each mod that has some of it
/// ([`lower`]). `how` is what the code depends on beside the program (the entries, the
/// threads, the processor), which the program's whole key is made with. `None` for a program
/// too large to list, whose code is one object.
pub(super) fn compile<'db>(
    db: &'db Database,
    program: Program,
    entries: &[Item],
    threads: Threads,
    spec: TargetSpec,
    isa: &OwnedTargetIsa,
    how: &str,
) -> Result<Option<Compiled<'db>>, CompileError> {
    let how = format!("parts {how}");
    // The program as it was run before: its parts, each by its key.
    let keys = |whole: &[u8]| {
        let whole = postcard::from_bytes::<Whole>(whole).ok()?;
        Some(whole.parts.into_iter().map(|p| p.0).collect())
    };
    if let Some((whole, objects)) = moddil_interp::checked::made_of_units(db, program, &how, &keys)
        && let Ok(whole) = postcard::from_bytes::<Whole>(&whole)
        && let Ok(mut compiled) = load(db, program, whole, &objects, &vec![true; objects.len()])
    {
        // Read whole: of no part is there anything to say.
        compiled.parts.clear();
        return Ok(Some(compiled));
    }
    let Some(l) = lower(db, program, entries, threads, spec, isa, false)? else {
        return Ok(None);
    };
    let written = postcard::to_stdvec(&l.whole).map_err(CompileError::internal)?;
    let compiled = load(db, program, l.whole, &l.objects, &l.kept)?;
    moddil_interp::checked::keep_made(db, program, &how, &[written]);
    Ok(Some(compiled))
}

/// What is kept of a built program whose objects are a mod's code each, under the key of
/// the program whole: the parts (each one's key, its name and how many functions it has),
/// and the object of what is the program's alone ([`build`]).
#[derive(serde::Serialize, serde::Deserialize)]
struct Linked {
    parts: Vec<(String, String, usize)>,
    tables: Vec<u8>,
}

/// The objects a debug build of `main` links, a mod's code each ([`lower`], for target
/// `how.target`, position independent), and last the object of what is the program's alone,
/// made on every build that is not of the program as it was: the tables a trap is reported
/// from, `moddil_exit_code`, the run's options, and for each part where its sites begin
/// (`moddil_site_base$…`, a word its code reads) and its unwinding table
/// (`moddil_unwind_tables`). With whether all was read from the cache, and what each part
/// was. `made_as` is what the objects depend on beside the program.
///
/// `None` for a program too large to list, and for one whose `main` gives a value with a
/// `dyn` value in it, which the program shows: what shows it reads the types of the
/// program's vtables by their numbers, which the parts do not have. Such a program is one
/// object.
pub(crate) fn build(
    db: &Database,
    program: Program,
    main: Item,
    how: crate::Build,
    made_as: &str,
) -> Result<Option<crate::BuiltParts>, CompileError> {
    let made_as = format!("parts {made_as}");
    let keys = |whole: &[u8]| {
        let whole = postcard::from_bytes::<Linked>(whole).ok()?;
        Some(whole.parts.into_iter().map(|p| p.0).collect())
    };
    if let Some((whole, mut objects)) =
        moddil_interp::checked::made_of_units(db, program, &made_as, &keys)
        && let Ok(whole) = postcard::from_bytes::<Linked>(&whole)
    {
        objects.push(whole.tables);
        return Ok(Some(crate::BuiltParts {
            objects,
            kept: true,
            parts: Vec::new(),
        }));
    }
    let spec = how.target;
    let isa = super::isa(&spec, true)?;
    let Some(l) = lower(db, program, &[main], how.threads, spec, &isa, true)? else {
        return Ok(None);
    };
    let builder = ObjectBuilder::new(isa, "moddil", cranelift_module::default_libcall_names())
        .map_err(CompileError::internal)?;
    let mut c = Compiler::new(
        db,
        program,
        ObjectModule::new(builder),
        false,
        how.threads,
        spec,
        l.mono,
        l.values,
        None,
    )?;
    let ret = &l.rets[0];
    c.dyn_types = l.whole.dyn_types;
    if c.shows_dyn(ret)? {
        return Ok(None);
    }
    c.sites = l.whole.sites;
    c.exit_code(ret)?;
    c.site_tables(&files_of(db, program))?;
    c.run_options(how.parallel, how.workers)?;
    let mut tables = Vec::new();
    let mut from = 0u64;
    for (_, name, _, sites, _) in &l.whole.parts {
        let tag = tag(name);
        let base = moddil_layout::Data::new(from.to_le_bytes().to_vec(), 8);
        super::data::emit(&mut c.module, &base.named(&format!("{SITE_BASE}${tag}")))?;
        let table = (c.module)
            .declare_data(
                &format!("{}${tag}", super::unwind::TABLE),
                Linkage::Import,
                true,
                false,
            )
            .map_err(CompileError::internal)?;
        tables.push((table, from));
        from += *sites as u64;
    }
    c.unwind_tables(&tables)?;
    c.unwind_table()?;
    let tables = c.module.finish().emit().map_err(CompileError::internal)?;
    let parts: Vec<CodePart> = (l.whole.parts.iter().zip(&l.kept))
        .map(|((_, name, functions, ..), kept)| CodePart {
            name: name.clone(),
            functions: *functions,
            kept: *kept,
        })
        .collect();
    let linked = Linked {
        parts: (l.whole.parts.into_iter())
            .map(|(key, name, functions, ..)| (key, name, functions))
            .collect(),
        tables,
    };
    let written = postcard::to_stdvec(&linked).map_err(CompileError::internal)?;
    moddil_interp::checked::keep_made(db, program, &made_as, &[written]);
    let mut objects = l.objects;
    objects.push(linked.tables);
    Ok(Some(crate::BuiltParts {
        kept: l.kept.iter().all(|k| *k),
        objects,
        parts,
    }))
}
