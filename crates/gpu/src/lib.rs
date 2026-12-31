//! Lowers a Moddil kernel (`#[kernel]`, `reference/2027/gpu.md`) to naga's IR, validates it, and
//! writes it as WGSL: a compute entry point `main`, a workgroup of `W` x `H` invocations per tile
//! (`core::gpu::Tile<P, W, H>`, known by its struct).
//!
//! - **One thread per pixel:** a kernel that draws with `Tile::each` runs on every thread of its
//!   tile's workgroup (it is pure, so each computes the same values), and each thread runs the
//!   closure `each` is given for its own pixel. A kernel that only uses `Tile::set` runs on the
//!   workgroup's first thread.
//! - **From the MIR**, specialised: the kernel and each function (and the `each` closure) it
//!   calls, with concrete type arguments, become naga functions. Their control flow is rebuilt as
//!   `if` and `loop` (`structure`); a body whose shape does not fit is a loop over a switch on
//!   its current block, which is structured whatever the MIR's control flow.
//! - **Values:** `int` is 64 bits, as on the CPU: WGSL has no 64-bit integers, so it is
//!   `core::gpu::WideInt`, its two words, and each operation on it a call of that module's
//!   functions for it (`gpu.int.1`); `f32` and `bool` are themselves, `i8` to `i32` an `i32`, `u8`
//!   to `u32` a `u32`; structs and tuples are structs, an enum a struct of its tag and every
//!   variant's fields (read from the parameters' bytes by its tag or its niche); an array an array; a borrow is the value it borrows, a `&mut` one a copy
//!   written back where it was borrowed after each change through it (`gpu.borrow.1`,
//!   `function::borrow`), and the tile (`&mut Tile`) is its position.
//! - **Closures** (`gpu.closure.1`): a closure is what it captured, a tuple, and a call of one is
//!   a call of its body, which its type names, whatever value keeps it. A field with no value (a
//!   closure that captured nothing, a `()`) is no member of its struct.
//! - **Slices:** every array in a kernel is the kernel's own or part of its parameters, so a
//!   slice is the array it is part of (its capacity: found from where the slice is made, and a
//!   function taking slices is lowered for each capacity it is given), where in it the slice
//!   starts, and how long it is.
//! - **Text** (`gpu.text.1`): a `&str` is its bytes, memory a kernel reads as a `Vec<u8>`'s: the
//!   parameters' are a buffer of the host's, and a literal's are constants of the module, an
//!   array of words each thread has (`texts`), which the function that reads a byte reads as
//!   the buffer after the host's four. Comparing, and the check of a part of a text, are
//!   `core::gpu`'s functions for them.
//! - **The CPU's memory:** a `Vec` in the parameters (a `Buf`, its memory, as a `Box`'s is) and
//!   a slice a view of them borrows crosses in one storage
//!   buffer, `@binding(4)`, which the host fills with the memory the program
//!   gives it beside the parameters ([`memory_slots`] says where they keep it). In the kernel
//!   it, and a slice of it, is
//!   which buffer, where it starts and its length (`memory`); an element is read from the
//!   buffer's words in Moddil's own layout, after its bounds check, as on the CPU
//!   (`gpu.memory.1`).
//! - **Traps** are checked as on the CPU (`gpu.trap.1`): a failed check writes its site (one more
//!   than its index in the sites [`wgsl_sites`] gives) to the trap word, `@binding(3)` (the
//!   greatest, if several instances trap), and the instance stops: each call is followed by a
//!   return if the callee trapped. The host reads the word back and traps there, on the CPU. A
//!   check in tracked code (`#[track_caller]`, the prelude's) is where the kernel's own code
//!   called it, as on the CPU: such a function is lowered for each place it is called from, if
//!   it makes a check. So is a function with a `requires`: one that is broken is its caller's
//!   (`contract.requires.1`).
//! - **A function that fails** (`err.fail.1`) leaves its error in a variable of the thread's
//!   own, of the error's type, sets `failed` and returns; its caller takes the call's error
//!   edge, where the error is read: passed on by `?`, caught, or an unexpected error that `?!`
//!   said would not happen, a trap where the `?!` is. What the GPU has itself (a conversion)
//!   does not fail there.
//! - **Bindings:** the parameters (`@binding(0)`, words in Moddil's own layout, which the
//!   generated code reads), the image's pixels (`@binding(1)`, packed RGBA8 row by row), its
//!   width and height (`@binding(2)`), the trap words (`@binding(3)`), and the parameters'
//!   `Vec`s' memory, one after another (`@binding(4)`).
//!
//! This file holds the crate's vocabulary and its entry points; the work is a module a concern:
//!
//! - `types`: each Moddil type's naga type, made once, and how WGSL lays it out.
//! - `bindings`: the buffers the module shares with its host, and each thread's own variables.
//! - `write`: a naga function being written, its expressions emitted where they are made.
//! - `memory`: the CPU's memory a kernel reads, a buffer a `Vec` of its parameters.
//! - `entry`: the entry point, which reads the parameters from their words and calls the kernel.
//! - `function`: one function instance from its MIR (its places, rvalues, calls, `int`s, text,
//!   checks and the tile's pixels, a module each).
//! - `structure`: a body's control flow as `if` and `loop`.

mod bindings;
mod entry;
mod function;
mod memory;
mod structure;
mod types;
mod write;

use std::collections::{HashMap, HashSet};

use moddil_layout::{Layouts, Scalar, Shape, Tag};
use moddil_mir::{Body, Mono, Terminator, TrapClass};
use moddil_sema::{Callee, Code, Db, Diagnostic, Item, ItemTree, Owner, Program, Src, Ty};
use moddil_syntax::TextRange;
use naga::valid::{Capabilities, ModuleInfo, ValidationFlags, Validator};
use naga::{Function, GlobalVariable, Handle, Module, Span, Type};

use bindings::Bindings;
use function::Cap;
use memory::Memory;
pub use memory::Slot;
use types::Types;

/// How an enum tells its variants apart, and each variant's fields: where each is, and its type.
pub type Variants = (Tag, Vec<Vec<(u64, Ty)>>);

/// Moddil's own layout of the types a kernel's parameters are of: what their bytes are read
/// by. `moddil_layout::Layouts` is one, for the target the program is built for.
pub trait Layout {
    /// The byte offsets of a struct's or tuple's fields, in field order; of an array, its
    /// elements'; of a `Buf<T>` or a borrowed slice (`[T]`), its address' and its length's,
    /// then how many bytes its memory has from one element to the next
    /// (`moddil_layout::Layouts::parts`). `None` for a type it does not know.
    fn parts(&mut self, t: &Ty) -> Option<Vec<u64>>;

    /// How enum `t` tells its variants apart, and where each variant's fields are, with their
    /// types. `None` for another type.
    fn variants(&mut self, t: &Ty) -> Option<Variants>;
}

impl Layout for Layouts<'_> {
    fn parts(&mut self, t: &Ty) -> Option<Vec<u64>> {
        Layouts::parts(self, t)
    }

    fn variants(&mut self, t: &Ty) -> Option<Variants> {
        match &self.of(t).ok()?.shape {
            Shape::Enum { tag, variants } => Some((
                tag.clone(),
                (variants.iter())
                    .map(|fs| fs.iter().map(|(o, t)| (u64::from(*o), t.clone())).collect())
                    .collect(),
            )),
            _ => None,
        }
    }
}

/// The layouts a kernel's parameters are read by.
pub type Offsets<'a> = &'a mut dyn Layout;

/// A check the kernel makes on the GPU: its kind, and its source.
pub type Site = (TrapClass, Src, TextRange);

/// Where an error is: a statement's source and range, if it is in one.
type At = Option<(Src, TextRange)>;

/// Where tracked code (`#[track_caller]`, the prelude's) was called from: where its checks are
/// reported, as on the CPU. `None` for other code, and for tracked code that makes no check.
type Tracked = Option<(Src, TextRange)>;

/// A function instance: the function, its type arguments, what each of its slice arguments is
/// a slice of, and where it is called from, if its checks are reported there.
type Instance = (Item, Vec<Ty>, Vec<Option<Cap>>, Tracked);

/// Nothing in a kernel's module says where in a source it is from.
const U: Span = Span::UNDEFINED;

/// The kernel a value of type `k` runs: a function marked `#[kernel]`, named as a value, is a
/// closure that calls it.
pub fn kernel_of(db: &dyn Db, program: Program, k: &Ty) -> Option<u32> {
    let items = moddil_sema::item_tree(db, program);
    let Ty::Closure(c) = k else {
        return None;
    };
    let body = body_of(db, program, Item::closure(c.owner, c.expr)).ok()?;
    body.blocks.iter().find_map(|b| match &b.terminator {
        Terminator::Call {
            callee: Callee::Fn { func, .. },
            ..
        } if items.fns[*func as usize].kernel => Some(*func),
        _ => None,
    })
}

/// The WGSL of kernel `kernel` (a function of `program`'s item tree marked `#[kernel]`).
///
/// # Errors
///
/// What the kernel does that lowering does not support yet, or why naga refuses the result.
pub fn wgsl(
    db: &dyn Db,
    program: Program,
    kernel: u32,
    offsets: Offsets<'_>,
) -> Result<String, String> {
    wgsl_sites(db, program, kernel, offsets).map(|(text, _)| text)
}

/// As [`wgsl`], with the checks the kernel makes: a trap word of `k + 1` is check `k`'s.
///
/// # Errors
///
/// As [`wgsl`].
pub fn wgsl_sites(
    db: &dyn Db,
    program: Program,
    kernel: u32,
    offsets: Offsets<'_>,
) -> Result<(String, Vec<Site>), String> {
    let lowered = lower(db, program, kernel, offsets).map_err(|(why, _)| why)?;
    let module = &lowered.module;
    let info = validate(module).map_err(|e| format!("the kernel's WGSL does not validate: {e}"))?;
    let text =
        naga::back::wgsl::write_string(module, &info, naga::back::wgsl::WriterFlags::empty())
            .map_err(|e| format!("writing the kernel's WGSL: {e}"))?;
    Ok((text, lowered.sites))
}

/// Where a value of type `params`, a kernel's parameters, keeps the memory a kernel reads
/// beside them (`gpu.memory.2`): a [`Slot`] each `Vec`, borrowed slice and `Box` in it, in the
/// order the kernel's buffer of them holds them in (`@binding(4)`). Of any type: one a kernel's parameters
/// cannot be has the slots that are found the same way.
///
/// # Errors
///
/// A type in `params` whose layout `offsets` does not know.
pub fn memory_slots(
    db: &dyn Db,
    program: Program,
    params: &Ty,
    offsets: Offsets<'_>,
) -> Result<Vec<Slot>, String> {
    let types = Types::new(moddil_sema::item_tree(db, program));
    let mut found = Vec::new();
    memory::find(&types, offsets, params, 0, &mut found)?;
    Ok(found.into_iter().map(|(slot, _)| slot).collect())
}

/// Which of the `size` bytes of a value of type `params`, a kernel's parameters, a kernel
/// reads (`gpu.memory.2`): its numbers', `bool`s' and `char`s', and each memory's length (a
/// word of `word` bytes). Not an address, a `Vec`'s capacity, or the bytes between fields: so
/// the parameters cross with zeros there, the same on every run.
pub fn bytes_read(
    db: &dyn Db,
    program: Program,
    params: &Ty,
    offsets: Offsets<'_>,
    size: u64,
    word: u64,
) -> Vec<bool> {
    let types = Types::new(moddil_sema::item_tree(db, program));
    let mut read = vec![false; size as usize];
    memory::mark_read(&types, offsets, params, 0, word, &mut read);
    read
}

/// Every kernel of `program`'s files that cannot run on a GPU, with why: what in it lowering
/// does not support, at the statement it is in, or why its WGSL does not validate, at the
/// kernel (E0221, `gpu.kernel.2`).
pub fn check(db: &dyn Db, program: Program) -> Vec<Diagnostic> {
    let items = moddil_sema::item_tree(db, program);
    let mut out = Vec::new();
    for (k, sig) in items.fns.iter().enumerate() {
        let Src::File(file) = sig.src else { continue };
        if !sig.kernel || !sig.has_body {
            continue;
        }
        // Not one of a mod the program trusts: a check before found it sound.
        if !moddil_sema::checks_file(db, program, file) {
            continue;
        }
        // The parameters' layout does not matter here, only that they can be read: a native
        // target's.
        let mut layouts = Layouts::new(items, Scalar::I64);
        let Err((why, at)) = lower(db, program, k as u32, &mut layouts).and_then(|lowered| {
            validate(&lowered.module)
                .map_err(|e| (format!("its WGSL does not validate: {e}"), None))
        }) else {
            continue;
        };
        let (range, file) = match at {
            Some((Src::File(f), r)) => (r, f),
            _ => (sig.name_range, file),
        };
        out.push(
            Diagnostic::error(
                Code::E0221,
                range,
                format!("`{}` cannot run on a GPU: {why}", sig.name),
            )
            .in_file(file),
        );
    }
    out
}

/// Kernel `kernel` of `program` as naga's IR.
///
/// # Errors
///
/// As [`wgsl`], before validation.
pub fn module(
    db: &dyn Db,
    program: Program,
    kernel: u32,
    offsets: Offsets<'_>,
) -> Result<Module, String> {
    lower(db, program, kernel, offsets)
        .map(|lowered| lowered.module)
        .map_err(|(why, _)| why)
}

/// What naga's validator finds of `module`, or why it refuses it.
fn validate(module: &Module) -> Result<ModuleInfo, String> {
    Validator::new(ValidationFlags::all(), Capabilities::empty())
        .validate(module)
        .map_err(|e| format!("{:?}", e.as_inner()))
}

/// A kernel, lowered.
struct Lowered {
    module: Module,
    /// The checks it makes.
    sites: Vec<Site>,
}

/// As [`module`], with the checks the kernel makes; an error also says where in the program it
/// is, if it is in a statement.
fn lower(
    db: &dyn Db,
    program: Program,
    kernel: u32,
    offsets: Offsets<'_>,
) -> Result<Lowered, (String, At)> {
    let items = moddil_sema::item_tree(db, program);
    let mut module = Module::default();
    let mut types = Types::new(items);
    let bindings = Bindings::declare(&mut module, &mut types);
    let mut l = Lowering {
        // Each function is a function of the module: a check's site is its function's.
        mono: Mono::new(db, program, moddil_syntax::target::Target::host()).with_calls_kept(),
        items,
        offsets,
        module,
        types,
        bindings,
        memory: Memory::default(),
        in_variant: false,
        fns: HashMap::new(),
        sited: HashSet::new(),
        results: HashMap::new(),
        outs: HashMap::new(),
        failures: Failures::default(),
        at: None,
        sites: Vec::new(),
    };
    match l.entry(kernel).and_then(|()| l.finish_texts()) {
        Ok(()) => {
            l.module.types = l.types.finish();
            Ok(Lowered {
                module: l.module,
                sites: l.sites,
            })
        }
        Err(why) => Err((why, l.at)),
    }
}

/// The MIR of `item`'s body.
fn body_of(db: &dyn Db, program: Program, item: Item) -> Result<&Body, String> {
    let owner = Owner::new(db, program, item);
    moddil_mir::mir_for(db, owner, moddil_syntax::target::Target::host())
        .as_ref()
        .ok_or_else(|| "a program with errors".to_string())
}

/// How a function that fails tells its caller (`err.fail.1`): each thread's own variables,
/// made the first time the kernel has a failure to pass. WGSL's functions give one value, so
/// the error is left in a variable of its type and `failed` says there is one: the call's
/// error edge is taken, where it is read, and the instance goes on from there.
#[derive(Default)]
struct Failures {
    /// Whether the function that returned failed.
    failed: Option<Handle<GlobalVariable>>,
    /// The error it failed with, by its type.
    errors: HashMap<Handle<Type>, Handle<GlobalVariable>>,
    /// Which type that error is of: the number of its struct or enum.
    which: Option<Handle<GlobalVariable>>,
}

impl Lowering<'_> {
    /// The variable that says whether the function that returned failed.
    fn failed(&mut self) -> Handle<GlobalVariable> {
        if let Some(g) = self.failures.failed {
            return g;
        }
        let ty = self.types.scalar(naga::Scalar::BOOL);
        let g = bindings::private(&mut self.module, "failed", ty);
        self.failures.failed = Some(g);
        g
    }

    /// The variable that says which type the error a function failed with is of, by the number
    /// of its struct or enum: what a caller that catches several types reads (`err.set.1`).
    fn error_type(&mut self) -> Handle<GlobalVariable> {
        if let Some(g) = self.failures.which {
            return g;
        }
        let ty = self.types.scalar(naga::Scalar::U32);
        let g = bindings::private(&mut self.module, "error_type", ty);
        self.failures.which = Some(g);
        g
    }

    /// The variable an error of type `ty` is passed in.
    fn error(&mut self, ty: Handle<Type>) -> Handle<GlobalVariable> {
        if let Some(g) = self.failures.errors.get(&ty) {
            return *g;
        }
        let name = format!("error{}", self.failures.errors.len());
        let g = bindings::private(&mut self.module, &name, ty);
        self.failures.errors.insert(ty, g);
        g
    }
}

/// A kernel's module being built.
struct Lowering<'a> {
    /// The program's instances: types made concrete and calls resolved.
    mono: Mono<'a>,
    items: &'a ItemTree,
    offsets: Offsets<'a>,
    module: Module,
    types: Types<'a>,
    bindings: Bindings,
    /// The CPU's memory the kernel reads.
    memory: Memory,
    /// Whether what is being read of the parameters is in a variant of an enum, where there
    /// is no memory to read.
    in_variant: bool,
    /// Each function instance lowered so far.
    fns: HashMap<Instance, Handle<Function>>,
    /// The functions that report a check where they were called from, theirs or one of what
    /// they call: lowered for each such place, where the others serve every call.
    sited: HashSet<Handle<Function>>,
    /// What the slice each instance gives is a slice of, once worked out (`None` meanwhile, and
    /// for one that gives none).
    results: HashMap<Instance, Option<Cap>>,
    /// For each function with parameters that hold a `&mut` borrow, the variables it leaves
    /// them in as it returns (`function::borrow`).
    outs: HashMap<Handle<Function>, function::Outs>,
    /// The variables a failure is passed in, from the function that fails to its caller.
    failures: Failures,
    /// The statement being lowered: where an error is.
    at: At,
    /// The checks the kernel makes, by their trap word less one.
    sites: Vec<Site>,
}

impl Lowering<'_> {
    /// Function `item` with type arguments `targs` and what its slice arguments are slices of,
    /// `caps` (by argument), lowered (with what it calls) the first time. `from` is where the
    /// call is, as a check in tracked code called there is reported: the call's place in code
    /// that is not tracked, or where that code was called from in turn.
    fn function(
        &mut self,
        item: Item,
        targs: &[Ty],
        caps: &[Option<Cap>],
        from: Tracked,
    ) -> Result<Handle<Function>, String> {
        // The instance's own body, in its own types, its drops elaborated for them: a
        // kernel's values have nothing to drop, so there are no drops and no drop flags in it.
        let instance = moddil_mir::Instance::new(item, targs.to_vec());
        let body = self
            .mono
            .code(&instance.into())
            .ok_or("a program with errors")?;
        // Where its checks are reported, if not where they are: tracked code's, and a broken
        // `requires`, which is its caller's (`contract.requires.1`).
        let from = from.filter(|_| function::tracked(&body) || function::requires(&body));
        // No slice among its arguments, however many it has.
        let caps = if caps.iter().all(Option::is_none) {
            &[]
        } else {
            caps
        };
        // One lowered for no place serves every call, unless it reports a check where it was
        // called from.
        let anywhere = (item, targs.to_vec(), caps.to_vec(), None);
        let key = (item, targs.to_vec(), caps.to_vec(), from);
        for k in [&key, &anywhere] {
            if let Some(h) = self.fns.get(k) {
                return Ok(*h);
            }
        }
        let (f, sited, outs) = function::lower(self, &body, caps, from)?;
        let h = self.module.functions.append(f, U);
        if !outs.is_empty() {
            self.outs.insert(h, outs);
        }
        if sited {
            self.sited.insert(h);
        } else {
            self.fns.insert(anywhere, h);
        }
        self.fns.insert(key, h);
        Ok(h)
    }
}
