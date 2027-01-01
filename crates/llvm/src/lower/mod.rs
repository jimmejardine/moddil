//! Instance MIR to LLVM IR.
//!
//! **Values.** Every local with bytes is a slot of its function's frame, laid out as
//! `moddil-layout` says, read and written through its address: LLVM's own passes make
//! registers of the slots nothing takes the address of, and split the aggregates. A scalar is
//! loaded as its LLVM type (a thin borrow or pointer as `ptr`), and an aggregate is moved by
//! `memcpy`.
//!
//! **The ABI** of a Moddil function is the one Cranelift's lowering gives it
//! (`moddil-layout`'s [`Pass`]), with LLVM's types: a value crosses a call as nothing, as a
//! scalar, as up to two integers, or by a pointer to a copy (an argument) or to where the
//! caller wants it (a result); a closure's body takes its captures by pointer. A function
//! that can fail returns a status first (0, or 2 with its error written where its last
//! parameter says). Its first parameter, `swiftself`, is the running task's block of frame
//! words (`moddil_rt::frames`): a callee-saved register the code generator keeps it in across
//! calls, which the shims set.
//!
//! **Calls** count themselves in that block as Cranelift's do, and store their site at their
//! depth: where a trap is reported is read from there (`moddil_rt::frames::KEPT`), so it does
//! not depend on which calls LLVM inlined.
//!
//! **Unwinding** is `invoke` and `landingpad`, with a personality nothing calls: the runtime
//! finds the pads itself, in the table [`crate::eh`] makes of the object
//! (`moddil_rt::landing`). A failed check records its trap with the runtime, then runs the
//! frame's cleanup and raises, or raises a trap that ends the run, which no Moddil frame
//! catches.

mod body;
mod c;
mod call;
mod intrinsic;
mod num;
mod place;
mod runtime;
mod rvalue;
pub(crate) mod shim;
mod simd;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use moddil_layout::{Data, Init, Layouts, Pass, Scalar, TargetSpec, pass_of};
use moddil_mir::{Code, DataRef, FnKind, Instance, Instances, Mono, Site, Slot};
use moddil_native::Threads;
use moddil_rt::{Abi, RtData, RtFn};
use moddil_sema::{ClosureTy, Db, Item, ItemTree, Lang, Program, TraitRef, Ty};

use crate::ffi::{self, Type, Value};
use crate::ir::Ir;

/// How the code reaches what is outside its module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Link {
    /// It is loaded into this process ([`crate::load`]): the runtime's words are at the
    /// addresses they have here.
    Process,
    /// It is an object a linker links with the runtime.
    Object,
}

/// Which part of a program's code a module is, where a release build's code is an object
/// for each mod that has some of it (`crate::parts`, as `moddil_native`'s `lower/units.rs`
/// has a debug build's): every function the program compiles to, with the name its symbol
/// has in every part and the unit it is of, and the unit this module is.
pub(crate) struct Part {
    pub(crate) names: Rc<Instances>,
    pub(crate) units: Rc<Vec<u32>>,
    pub(crate) me: u32,
    /// The part's name among those linked, which its symbols of the program's tables have.
    pub(crate) tag: String,
}

/// Whose a function is, in a part of a program's code.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Whose {
    /// This part's, which the others call by its name.
    Mine,
    /// Another part's.
    Theirs,
    /// One the program's list does not have: this part's alone.
    Local,
}

impl Part {
    fn whose(&self, code: &Code) -> Whose {
        match self.names.index_of(code) {
            Some(i) if self.units[i] == self.me => Whose::Mine,
            Some(_) => Whose::Theirs,
            None => Whose::Local,
        }
    }

    /// The name of `code`'s symbol, in every part.
    fn symbol(&self, items: &ItemTree, code: &Code) -> String {
        match self.names.index_of(code) {
            Some(i) => self.names.symbol(i).to_string(),
            None => {
                let mut own = Instances::default();
                let (i, _) = own.reach(items, code);
                own.symbol(i).to_string()
            }
        }
    }
}

/// How deep the copies of other parts' functions go, each there for LLVM to inline: a
/// function this part calls, and one that calls.
const COPIED_DEEP: u8 = 2;

/// The most statements and terminators a function of another part has to be copied.
const COPIED_SIZE: usize = 48;

/// A function with a MIR body, declared.
#[derive(Clone)]
pub(crate) struct Func {
    pub(crate) f: Value,
    pub(crate) ty: Type,
    pub(crate) params: Vec<Ty>,
    pub(crate) ret: Ty,
    /// Whether it returns a status first, and takes where its error goes last.
    pub(crate) status: bool,
    /// Whether nothing unwinds out of it ([`Mono::effects`]).
    pub(crate) quiet: bool,
}

/// An entry point compiled: the symbols of its trampoline
/// (`fn(out: *mut u8, err: *mut u8) -> i8`) and of what drops its result
/// (`fn(out: *mut u8) -> i8`), its result's type and the errors it can fail with.
#[derive(Clone, Debug)]
pub(crate) struct Entry {
    pub(crate) entry: String,
    pub(crate) drop_result: String,
    pub(crate) ret: Ty,
    pub(crate) errors: Vec<Ty>,
}

pub(crate) struct Compiler<'db> {
    pub(crate) db: &'db dyn Db,
    pub(crate) program: Program,
    pub(crate) spec: TargetSpec,
    pub(crate) items: &'db ItemTree,
    pub(crate) mono: Mono<'db>,
    pub(crate) layouts: Layouts<'db>,
    pub(crate) ir: Ir,
    link: Link,
    pub(crate) threads: Threads,
    /// The functions with a MIR body declared, in the order first named, each with its
    /// symbol's name.
    instances: Instances,
    fns: Vec<Func>,
    /// Those declared and not yet compiled.
    queue: Vec<usize>,
    /// The functions compiled a second time as a vtable's slot calls them.
    in_slots: HashMap<Code, Func>,
    slot_queue: Vec<(Code, Func)>,
    pub(crate) roots: Vec<Instance>,
    pub(crate) sites: Vec<Site>,
    strs: HashMap<String, Value>,
    vtables: HashMap<(Ty, TraitRef), Value>,
    pub(crate) dyn_types: Vec<Ty>,
    /// Each `const` item's slot: its state, then its value.
    statics: HashMap<(u32, Vec<Ty>), Value>,
    /// Each value computed when compiling, written as data: a const item's, or a
    /// `const { }` block's.
    frozen: HashMap<(Item, Vec<Ty>), Value>,
    tramps: HashMap<Ty, Value>,
    c_drops: HashMap<Ty, Value>,
    /// The C functions declared, and the wrappers C calls Moddil functions through.
    foreigns: HashMap<u32, (Value, c::CSig)>,
    callbacks: HashMap<u32, Value>,
    /// In an object a linker links: its frames' table, and what registers it.
    frames_table: Option<Value>,
    register: Option<Value>,
    rt: HashMap<RtFn, (Value, Type)>,
    words: HashMap<RtData, Value>,
    raise: Option<(Value, Type)>,
    personality: Option<Value>,
    intrinsics: HashMap<String, (Value, Type)>,
    /// Whether the program installs an allocator (`alloc.with.1`).
    pub(crate) uses_alloc: bool,
    /// The symbols in use, so that no two functions made here share one.
    names: HashSet<String>,
    /// Where the module is one part of the program's code, which part.
    pub(crate) part: Option<Part>,
    /// In a part: the word that holds where its sites begin among the program's.
    site_base: Option<Value>,
    /// In a part: how far from the part's own code each copy of another part's function
    /// is, and the function being compiled.
    copies: HashMap<usize, u8>,
    copy_depth: u8,
}

/// The LLVM type of a scalar that is not a pointer.
pub(crate) fn scalar_type(ir: &Ir, s: Scalar) -> Type {
    match s {
        Scalar::I8 => ir.i8,
        Scalar::I16 => ir.i16,
        Scalar::I32 => ir.i32,
        Scalar::I64 => ir.i64,
        Scalar::I128 => ir.i128,
        Scalar::F32 => ir.f32,
        Scalar::F64 => ir.f64,
    }
}

impl<'db> Compiler<'db> {
    /// A compiler of `program` for `spec`, into `ir`.
    pub(crate) fn new(
        db: &'db dyn Db,
        program: Program,
        spec: TargetSpec,
        ir: Ir,
        link: Link,
        threads: Threads,
        part: Option<Part>,
    ) -> Result<Compiler<'db>, String> {
        if spec.word() != Scalar::I64 {
            return Err(format!("LLVM's lowering for {}", spec.name()));
        }
        let items = moddil_sema::item_tree(db, program);
        Ok(Compiler {
            db,
            program,
            spec,
            items,
            mono: Mono::new(db, program, spec.target),
            layouts: Layouts::new(items, spec.word()),
            ir,
            link,
            threads,
            instances: Instances::default(),
            fns: Vec::new(),
            queue: Vec::new(),
            in_slots: HashMap::new(),
            slot_queue: Vec::new(),
            roots: Vec::new(),
            sites: Vec::new(),
            strs: HashMap::new(),
            vtables: HashMap::new(),
            dyn_types: Vec::new(),
            statics: HashMap::new(),
            frozen: HashMap::new(),
            tramps: HashMap::new(),
            c_drops: HashMap::new(),
            foreigns: HashMap::new(),
            callbacks: HashMap::new(),
            frames_table: None,
            register: None,
            rt: HashMap::new(),
            words: HashMap::new(),
            raise: None,
            personality: None,
            intrinsics: HashMap::new(),
            uses_alloc: *moddil_sema::installs_alloc(db, program),
            names: HashSet::new(),
            part,
            site_base: None,
            copies: HashMap::new(),
            copy_depth: 0,
        })
    }

    // ----- types -----------------------------------------------------------------------------

    /// Whether a scalar of type `ty` is an address.
    pub(crate) fn is_pointer(&self, ty: &Ty) -> bool {
        let mut ty = ty.clone();
        while matches!(ty, Ty::Refined(..)) {
            ty = self.items.base(&ty);
        }
        matches!(ty, Ty::Ref(..) | Ty::Ptr(..) | Ty::FnPtr(..))
    }

    /// The LLVM type of a scalar `s` that a value of type `ty` is.
    pub(crate) fn scalar(&self, ty: &Ty, s: Scalar) -> Type {
        if s == Scalar::I64 && self.is_pointer(ty) {
            self.ir.ptr
        } else {
            scalar_type(&self.ir, s)
        }
    }

    pub(crate) fn pass(&mut self, ty: &Ty) -> Result<Pass, String> {
        Ok(pass_of(&*self.layouts.of(ty)?))
    }

    /// What a function whose result is a `ret` returns, with a status first if `status`.
    pub(crate) fn result_type(&mut self, ret: &Ty, status: bool) -> Result<Type, String> {
        let mut parts = Vec::new();
        if status {
            parts.push(self.ir.i8);
        }
        match self.pass(ret)? {
            Pass::Nothing | Pass::Indirect => {}
            Pass::Scalar(s) => parts.push(self.scalar(ret, s)),
            Pass::Words(ts) => parts.extend(ts.into_iter().map(|t| scalar_type(&self.ir, t))),
        }
        Ok(match parts.len() {
            0 => self.ir.void,
            1 => parts[0],
            _ => self.ir.tuple(&parts),
        })
    }

    /// The type of a Moddil function with these parameters and result: its task's block
    /// first; a closure's body takes its captures (its first parameter) by pointer; a result
    /// returned through a pointer takes it after the parameters; one that returns a
    /// `status` takes where its error goes last.
    pub(crate) fn signature(
        &mut self,
        params: &[Ty],
        ret: &Ty,
        closure: bool,
        status: bool,
    ) -> Result<Type, String> {
        let mut types = vec![self.ir.ptr];
        for (i, p) in params.iter().enumerate() {
            if closure && i == 0 {
                types.push(self.ir.ptr);
                continue;
            }
            match self.pass(p)? {
                Pass::Nothing => {}
                Pass::Scalar(s) => types.push(self.scalar(p, s)),
                Pass::Words(ts) => types.extend(ts.into_iter().map(|t| scalar_type(&self.ir, t))),
                Pass::Indirect => types.push(self.ir.ptr),
            }
        }
        if self.pass(ret)? == Pass::Indirect {
            types.push(self.ir.ptr);
        }
        if status {
            types.push(self.ir.ptr);
        }
        let result = self.result_type(ret, status)?;
        Ok(self.ir.fn_type(result, &types))
    }

    // ----- functions -------------------------------------------------------------------------

    /// What every function made here is: it keeps its frame pointer and says how its frame
    /// unwinds, as the runtime's table of frames needs ([`crate::eh`]); and a symbol of the
    /// object, which that table names it by.
    fn made(&self, f: Value) {
        let ir = &self.ir;
        ir.attribute_fn(f, ffi::FUNCTION, ir.text_attribute("frame-pointer", "all"));
        ir.attribute_fn(f, ffi::FUNCTION, ir.attribute("uwtable", 2));
        // A frame larger than a page touches each page in order, so it cannot step over
        // the guard page below a stack: Windows' code calls its probe by itself.
        if self.spec.target.os != moddil_layout::target::Os::Windows {
            ir.attribute_fn(
                f,
                ffi::FUNCTION,
                ir.text_attribute("probe-stack", "inline-asm"),
            );
        }
        ir.set_personality(f, self.personality_fn());
    }

    /// A function of Moddil code, `name`, of type `ty`: its first parameter is its task's
    /// block.
    fn moddil_fn(&mut self, name: &str, ty: Type) -> Value {
        let f = self.ir.function(name, ty);
        self.names.insert(name.to_string());
        self.made(f);
        self.ir
            .attribute_fn(f, 1, self.ir.attribute("swiftself", 0));
        self.ir.set_hidden(f);
        f
    }

    /// A function in the platform's C convention, `name`, of type `ty`: one the host, the
    /// runtime or C calls.
    pub(crate) fn c_fn(&mut self, name: &str, ty: Type, export: bool) -> Value {
        // The wrapper C calls a function through is the program's; any other that is not
        // exported, the module's alone.
        let name = &if export || name.starts_with("moddil_callback_") {
            name.to_string()
        } else {
            self.alone(name)
        };
        let f = self.ir.function(name, ty);
        self.names.insert(name.to_string());
        self.made(f);
        if !export {
            self.ir.set_hidden(f);
        }
        f
    }

    /// The name of a function that is this module's alone, `name`: in a part of the
    /// program's code, with the part's name after it, as each part may have one and a
    /// function with a frame is a symbol of its object ([`crate::eh`]).
    pub(crate) fn alone(&self, name: &str) -> String {
        match &self.part {
            Some(part) => format!("{name}${}", part.tag),
            None => name.to_string(),
        }
    }

    /// The personality of every function here: one nothing calls, since the runtime finds
    /// the landing pads itself. It is what makes LLVM write their tables.
    fn personality_fn(&self) -> Value {
        self.personality.expect("declared as compiling begins")
    }

    /// Declares what every module has: the personality.
    pub(crate) fn begin(&mut self) {
        if self.personality.is_some() {
            return;
        }
        let ir = &self.ir;
        let ty = ir.variadic(ir.i32, &[]);
        let f = ir.function(&self.alone("moddil_personality"), ty);
        ir.attribute_fn(f, ffi::FUNCTION, ir.text_attribute("frame-pointer", "all"));
        ir.set_hidden(f);
        ir.at(ir.block(f));
        ir.ret(Some(ir.i32(0)));
        self.personality = Some(f);
    }

    /// The LLVM type of a value that crosses a call of the runtime as `a`.
    pub(crate) fn abi_type(&self, a: Abi) -> Type {
        let ir = &self.ir;
        match a {
            Abi::I8 => ir.i8,
            Abi::I32 => ir.i32,
            Abi::I64 => ir.i64,
            Abi::F32 => ir.f32,
            Abi::F64 => ir.f64,
            Abi::Ptr => ir.ptr,
        }
    }

    /// The runtime's function `f`, to call: its address and its type.
    pub(crate) fn rt_fn(&mut self, f: RtFn) -> (Value, Type) {
        if let Some(&known) = self.rt.get(&f) {
            return known;
        }
        let ir = &self.ir;
        let params: Vec<Type> = f.params().iter().map(|a| self.abi_type(*a)).collect();
        let result = f.result().map_or(ir.void, |a| self.abi_type(a));
        let fty = ir.fn_type(result, &params);
        let value = ir.function(f.symbol(), fty);
        // A byte crosses a C call extended, as the platform's compilers pass one.
        for (k, p) in f.params().iter().enumerate() {
            if *p == Abi::I8 {
                ir.attribute_fn(value, k as u32 + 1, ir.attribute("zeroext", 0));
            }
        }
        if f.result() == Some(Abi::I8) {
            ir.attribute_fn(value, 0, ir.attribute("zeroext", 0));
        }
        self.rt.insert(f, (value, fty));
        (value, fty)
    }

    /// The runtime's `raise` (`moddil_rt::landing`), which throws from code LLVM made.
    pub(crate) fn raise_fn(&mut self) -> (Value, Type) {
        if let Some(known) = self.raise {
            return known;
        }
        let ir = &self.ir;
        let fty = ir.fn_type(ir.void, &[ir.i8]);
        let f = ir.function("moddil_rt_raise", fty);
        ir.attribute_fn(f, ffi::FUNCTION, ir.attribute("noreturn", 0));
        ir.attribute_fn(f, ffi::FUNCTION, ir.attribute("cold", 0));
        ir.attribute_fn(f, 1, ir.attribute("zeroext", 0));
        self.raise = Some((f, fty));
        (f, fty)
    }

    /// The address of the runtime's word `d`.
    pub(crate) fn rt_word(&mut self, d: RtData) -> Value {
        if let Some(&known) = self.words.get(&d) {
            return known;
        }
        let at = match self.link {
            Link::Process => self.ir.address(d.address() as usize),
            Link::Object => self.ir.extern_global(d.symbol()),
        };
        self.words.insert(d, at);
        at
    }

    /// LLVM's intrinsic `name`, for the types `over`.
    pub(crate) fn llvm_fn(&mut self, name: &str, over: &[Type]) -> (Value, Type) {
        let key = format!("{name}{over:?}");
        if let Some(&known) = self.intrinsics.get(&key) {
            return known;
        }
        let made = self.ir.intrinsic(name, over);
        self.intrinsics.insert(key, made);
        made
    }

    /// A symbol no function made here has yet, `name` or `name` with a number after it.
    pub(crate) fn fresh(&mut self, name: &str) -> String {
        if !self.names.contains(name) {
            return name.to_string();
        }
        (1..)
            .map(|k| format!("{name}.{k}"))
            .find(|n| !self.names.contains(n))
            .expect("a number not used")
    }

    /// Function `f` with type arguments `targs`: declared (and queued to be compiled) the
    /// first time it is named.
    pub(crate) fn declare_fn(&mut self, f: u32, targs: &[Ty]) -> Result<Func, String> {
        if !matches!(self.mono.kind(f), FnKind::Body(_)) {
            return Err(format!(
                "the built-in function `{}`",
                self.items.fns[f as usize].name
            ));
        }
        self.declare(&Instance::new(Item::Fn(f), targs.to_vec()))
    }

    pub(crate) fn declare_closure(&mut self, c: &ClosureTy) -> Result<Func, String> {
        self.declare(&Instance::closure(c))
    }

    /// What a call by value of a closure of type `c` runs ([`moddil_mir::Mono::once`]).
    pub(crate) fn declare_once(&mut self, c: &ClosureTy) -> Result<Func, String> {
        let code = self.mono.once(c);
        self.declare_body(&code)
    }

    pub(crate) fn declare(&mut self, inst: &Instance) -> Result<Func, String> {
        self.declare_body(&Code::Item(inst.clone()))
    }

    /// `code`'s function, with the parameters' and the result's types its body has: declared
    /// (and queued to be compiled) the first time it is named.
    pub(crate) fn declare_body(&mut self, code: &Code) -> Result<Func, String> {
        if let Some(i) = self.instances.index_of(code) {
            return Ok(self.fns[i].clone());
        }
        let body = self.mono.code(code).ok_or("a program with errors")?;
        let params: Vec<Ty> = body.locals[1..=body.arg_count]
            .iter()
            .map(|l| l.ty.clone())
            .collect();
        let ret = body.locals[0].ty.clone();
        let status = self.mono.returns_status(code);
        self.declare_code(code, params, ret, status)
    }

    fn is_closure(code: &Code) -> bool {
        match code {
            Code::Item(inst) => matches!(inst.item, Item::Closure(..)),
            Code::CallOnce(_) => true,
            _ => false,
        }
    }

    fn declare_code(
        &mut self,
        code: &Code,
        params: Vec<Ty>,
        ret: Ty,
        status: bool,
    ) -> Result<Func, String> {
        let ty = self.signature(&params, &ret, Self::is_closure(code), status)?;
        // In a part of the program's code it is the part's if the part has it, and
        // another's to define if not, under the name every part calls it by.
        let (i, whose) = match &self.part {
            Some(part) => (
                (self.instances).reach_as(self.items, code, &part.names),
                part.whose(code),
            ),
            None => (self.instances.reach(self.items, code).0, Whose::Mine),
        };
        let name = match whose {
            Whose::Local => self.alone(self.instances.symbol(i)),
            _ => self.instances.symbol(i).to_string(),
        };
        let f = self.moddil_fn(&name, ty);
        let func = Func {
            f,
            ty,
            params,
            ret,
            status,
            quiet: !self.mono.effects(code).unwinds,
        };
        self.fns.push(func.clone());
        match whose {
            Whose::Mine | Whose::Local => self.queue.push(i),
            // A small one's body is here too, for LLVM to inline and not to emit: what
            // the part's object is made from has it, so its key does.
            Whose::Theirs if self.copied(code) => {
                self.ir.set_linkage(f, ffi::AVAILABLE_EXTERNALLY);
                self.copies.insert(i, self.copy_depth + 1);
                self.queue.push(i);
            }
            Whose::Theirs => self.ir.no_personality(f),
        }
        Ok(func)
    }

    /// Whether another part's function `code`, named by the function being compiled, has
    /// its body here too: a small one, near enough the part's own code.
    fn copied(&self, code: &Code) -> bool {
        self.copy_depth < COPIED_DEEP
            && self.mono.code(code).is_some_and(|body| {
                let size: usize = body.blocks.iter().map(|b| b.statements.len() + 1).sum();
                size <= COPIED_SIZE
            })
    }

    /// `code`'s function as a vtable's slot calls it, one whose calls expect a status if
    /// `fails`: its own function where the two agree, and the body compiled a second time,
    /// returning a status that is always 0, where its own returns none.
    pub(crate) fn declare_for_slot(&mut self, code: &Code, fails: bool) -> Result<Func, String> {
        let body = self.mono.code(code).ok_or("a program with errors")?;
        if self.mono.returns_status(code) == fails {
            return self.declare_body(code);
        }
        if !fails {
            return Err(format!(
                "`{}`, which can fail, in a vtable's slot for a method that cannot",
                body.name
            ));
        }
        if let Some(f) = self.in_slots.get(code) {
            return Ok(f.clone());
        }
        let params: Vec<Ty> = body.locals[1..=body.arg_count]
            .iter()
            .map(|l| l.ty.clone())
            .collect();
        let ret = body.locals[0].ty.clone();
        let ty = self.signature(&params, &ret, Self::is_closure(code), true)?;
        let (name, whose) = match &self.part {
            Some(part) => (
                format!("{}$status", part.symbol(self.items, code)),
                part.whose(code),
            ),
            None => (self.instances.in_slot(self.items, code), Whose::Mine),
        };
        let name = match whose {
            Whose::Local => self.alone(&name),
            _ => name,
        };
        let f = self.moddil_fn(&name, ty);
        let func = Func {
            f,
            ty,
            params,
            ret,
            status: true,
            quiet: !self.mono.effects(code).unwinds,
        };
        self.in_slots.insert(code.clone(), func.clone());
        match whose {
            Whose::Mine | Whose::Local => self.slot_queue.push((code.clone(), func.clone())),
            Whose::Theirs => self.ir.no_personality(f),
        }
        Ok(func)
    }

    /// `ty`'s drop glue, `fn(*mut T)`.
    pub(crate) fn glue(&mut self, ty: &Ty) -> Result<Func, String> {
        if matches!(ty, Ty::Dyn(..) | Ty::Slice(_) | Ty::Str) || self.layouts.unsized_adt(ty) {
            return Err(format!("dropping a `{ty}` as a whole"));
        }
        self.glue_fn(&Code::Drop(ty.clone()))
    }

    /// The function of `code`, a type's glue, `fn(*mut T)`.
    pub(crate) fn glue_fn(&mut self, code: &Code) -> Result<Func, String> {
        if let Some(i) = self.instances.index_of(code) {
            return Ok(self.fns[i].clone());
        }
        self.declare_code(code, vec![Ty::reference(true, Ty::Unit)], Ty::Unit, false)
    }

    /// Compiles what is declared and not yet compiled, and what that declares in turn, until
    /// nothing is left.
    pub(crate) fn compile_queued(&mut self) -> Result<(), String> {
        loop {
            if let Some(i) = self.queue.pop() {
                let code = self.instances.code(i).clone();
                let func = self.fns[i].clone();
                self.copy_depth = self.copies.get(&i).copied().unwrap_or(0);
                self.body_of(&code, &func)?;
                self.copy_depth = 0;
            } else if let Some((code, func)) = self.slot_queue.pop() {
                self.body_of(&code, &func)?;
            } else {
                return Ok(());
            }
        }
    }

    // ----- data ------------------------------------------------------------------------------

    /// The parts of datum `data` as constants, each address `at` gives in its place: a
    /// struct with no padding, of its bytes between the addresses.
    fn datum(&self, data: &Data<Value>) -> Value {
        let ir = &self.ir;
        let bytes: Vec<u8> = match data.init() {
            Init::Bytes(b) => b.clone(),
            Init::Zero(n) => vec![0; *n],
        };
        let mut relocs: Vec<(u32, Value)> = data.relocs().to_vec();
        relocs.sort_by_key(|r| r.0);
        let mut parts = Vec::new();
        let mut at = 0usize;
        for (off, of) in relocs {
            let off = off as usize;
            if off > at {
                parts.push(ir.const_bytes(&bytes[at..off]));
            }
            parts.push(of);
            at = off + 8;
        }
        if at < bytes.len() {
            parts.push(ir.const_bytes(&bytes[at..]));
        }
        ir.const_packed(&parts)
    }

    /// The type [`Compiler::datum`] gives `data`'s constant, whatever its addresses are of.
    fn datum_type<R>(&self, data: &Data<R>) -> Type {
        let ir = &self.ir;
        let len = match data.init() {
            Init::Bytes(b) => b.len(),
            Init::Zero(n) => *n,
        };
        let mut offsets: Vec<usize> = data.relocs().iter().map(|r| r.0 as usize).collect();
        offsets.sort_unstable();
        let mut parts = Vec::new();
        let mut at = 0usize;
        for off in offsets {
            if off > at {
                parts.push(ir.bytes((off - at) as u64));
            }
            parts.push(ir.ptr);
            at = off + 8;
        }
        if at < len {
            parts.push(ir.bytes((len - at) as u64));
        }
        ir.packed(&parts)
    }

    /// Writes `data` into the module: its address.
    pub(crate) fn emit(&mut self, data: &Data<Value>) -> Value {
        let init = self.datum(data);
        let name = data.name().map(str::to_string);
        self.ir.global(
            name.as_deref().unwrap_or(""),
            init,
            data.align(),
            data.is_writable(),
            name.is_some(),
        )
    }

    /// The data holding text `t`'s bytes.
    pub(crate) fn text_data(&mut self, t: &str) -> Value {
        if let Some(d) = self.strs.get(t) {
            return *d;
        }
        // At least a byte, so that the text has an address of its own.
        let mut bytes = t.as_bytes().to_vec();
        bytes.push(0);
        let g = self.emit(&Data::new(bytes, 1));
        self.strs.insert(t.to_string(), g);
        g
    }

    /// The slot of `const` item `f` for `targs`, whose value is laid out as `ty`'s.
    pub(crate) fn static_slot(&mut self, f: u32, targs: &[Ty], ty: &Ty) -> Result<Value, String> {
        let key = (f, targs.to_vec());
        if let Some(g) = self.statics.get(&key) {
            return Ok(*g);
        }
        let l = self.layouts.of(ty)?;
        let slot = moddil_layout::statics::slot(&l);
        // One for the whole program: in a part of its code, the slot is of the part that
        // has the const's function, under its name with `$slot`, and the others name it.
        let code = Code::Item(Instance::new(Item::Fn(f), targs.to_vec()));
        let g = match (self.part.as_ref()).map(|p| (p.whose(&code), p.symbol(self.items, &code))) {
            None | Some((Whose::Local, _)) => self.emit(&slot),
            Some((Whose::Mine, name)) => {
                let g = self.emit(&slot.named(&format!("{name}$slot")));
                self.ir.set_hidden(g);
                g
            }
            Some((Whose::Theirs, name)) => {
                let g = self.ir.extern_global(&format!("{name}$slot"));
                self.ir.set_hidden(g);
                g
            }
        };
        self.statics.insert(key, g);
        Ok(g)
    }

    /// The methods of `tr` and its supertraits, in vtable order.
    pub(crate) fn dyn_methods(&self, self_ty: &Ty, tr: &TraitRef) -> Vec<(u32, TraitRef)> {
        moddil_layout::vtable::methods(self.items, self_ty, tr)
    }

    pub(crate) fn dyn_supertraits(&self, self_ty: &Ty, tr: &TraitRef) -> Vec<TraitRef> {
        moddil_layout::vtable::supertraits(self.items, self_ty, tr)
    }

    /// The `Error` vtables of the members of error set (or error type) `errors`.
    pub(crate) fn error_vtables(&mut self, errors: &Ty) -> Result<Value, String> {
        let table = self
            .mono
            .error_vtables(errors, self.layouts.word_bytes())
            .ok_or("the prelude's `Error`")?;
        let table = table.map(|of| self.addr_of(of))?;
        Ok(self.emit(&table))
    }

    /// The vtable of `ty` for `tr` ([`Mono::vtable`]): declared the first time it is asked
    /// for. Its number is its place in [`Compiler::dyn_types`].
    pub(crate) fn vtable(&mut self, ty: &Ty, tr: &TraitRef) -> Result<Value, String> {
        let key = (ty.clone(), tr.clone());
        if let Some(d) = self.vtables.get(&key) {
            return Ok(*d);
        }
        let n = self.dyn_types.len() as u64;
        self.dyn_types.push(ty.clone());
        let l = self.layouts.of(ty)?;
        let described = self.mono.vtable(ty, tr, n, &l, self.layouts.word_bytes());
        // Declared (and kept) before it is filled, so that a supertrait's vtable naming it
        // cannot loop: its words are addresses or integers, all of one size.
        let g = self
            .ir
            .declare_global(self.datum_type(&described), 8, false);
        self.vtables.insert(key, g);
        let mut slots = HashMap::new();
        let methods = self.dyn_methods(ty, tr);
        for ((m, _), slot) in methods.iter().zip(self.mono.slots(ty, tr)) {
            let code = match slot {
                Slot::Method(instance) => Some(Code::Item(instance)),
                Slot::Closure(code) => Some(code),
                _ => None,
            };
            if let Some(code) = code {
                let f = self.declare_for_slot(&code, self.mono.slot_fails(*m))?;
                slots.insert(code, f.f);
            }
        }
        let table = described.map(|of| match of {
            DataRef::Code(code) if slots.contains_key(&code) => Ok(slots[&code]),
            of => self.addr_of(of),
        })?;
        self.ir.set_initializer(g, self.datum(&table));
        Ok(g)
    }

    /// What a datum's word is the address of, declared in the module.
    fn addr_of(&mut self, of: DataRef) -> Result<Value, String> {
        Ok(match of {
            DataRef::Vtable(ty, tr) => self.vtable(&ty, &tr)?,
            DataRef::Code(Code::Item(instance)) => self.declare(&instance)?.f,
            DataRef::Code(Code::Drop(ty)) => self.glue(&ty)?.f,
            DataRef::Code(code @ (Code::Rebias(_) | Code::Shared(_))) => self.glue_fn(&code)?.f,
            DataRef::Code(
                code @ (Code::AnonThunk(..) | Code::KeptThunk(..) | Code::CallOnce(_)),
            ) => self.declare_body(&code)?.f,
        })
    }

    /// The prelude's struct or enum `key`, as a type without arguments.
    pub(crate) fn prelude_ty(&self, key: Lang) -> Result<Ty, String> {
        let name = key.name();
        let a = self
            .items
            .lang(key)
            .ok_or_else(|| format!("the prelude's `{name}`"))?;
        Ok(Ty::Adt(a, name.into(), std::sync::Arc::from([])))
    }

    /// The types of the errors entry point `item` can fail with.
    pub(crate) fn errors_of(&self, item: Item) -> Result<Vec<Ty>, String> {
        let code = Code::Item(Instance::new(item, Vec::new()));
        let body = self.mono.code(&code).ok_or("a program with errors")?;
        Ok(body.fails.members())
    }

    /// A new site: its number.
    pub(crate) fn site(&mut self, s: Site) -> u32 {
        self.sites.push(s);
        (self.sites.len() - 1) as u32
    }

    /// Site `n`'s number as code passes it to the runtime, an `i32` made where the code
    /// is: the number itself (`n` may have `moddil_rt::UNCONTAINED` set), or in a part of
    /// the program's code, whose sites are counted from where the part's begin, that and
    /// the number.
    pub(crate) fn site_value(&mut self, n: u32) -> Value {
        let Some(part) = &self.part else {
            return self.ir.i32(n);
        };
        let ir = &self.ir;
        let base = *self.site_base.get_or_insert_with(|| {
            let g = ir.extern_global(&format!("{}${}", crate::parts::SITE_BASE, part.tag));
            ir.set_hidden(g);
            ir.set_constant(g);
            g
        });
        let flag = n & moddil_rt::UNCONTAINED;
        let site = ir.add(
            ir.load(ir.i32, base, 4),
            ir.i32(n & !moddil_rt::UNCONTAINED),
        );
        if flag == 0 {
            site
        } else {
            ir.or(site, ir.i32(flag))
        }
    }

    /// The names of the functions compiled, each with its code, and of those compiled a
    /// second time for a vtable's slot, and the functions C calls through a wrapper.
    pub(crate) fn listed(self) -> (Instances, Vec<Code>, Vec<u32>) {
        let mut in_slots: Vec<Code> = self.in_slots.into_keys().collect();
        in_slots.sort_by_cached_key(|c| moddil_mir::symbol(self.items, c));
        let mut callbacks: Vec<u32> = self.callbacks.into_keys().collect();
        callbacks.sort_unstable();
        (self.instances, in_slots, callbacks)
    }
}
