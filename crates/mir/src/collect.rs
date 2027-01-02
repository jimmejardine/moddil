//! The code a program reaches, for a target ([`Code`]): from its roots, through what each
//! body's calls ([`Mono::call`]), closures, consts, function pointers, `dyn` conversions (the
//! vtable's slots, [`Mono::slots`]), errors and drops run. A drop reaches the type's drop glue
//! ([`Code::Drop`]), whose body ([`Mono::code`]) is walked like any other: its
//! destructor's call, and the drops of its parts. What a runner does for a form no call names
//! is reached too: the prelude's functions it calls itself ([`Helper`]), and the glue the
//! runtime is handed for a value a task is moved or a channel holds.
//!
//! [`Instances`] is the set, in the order its members were first reached, each with the name
//! of its symbol; [`collect`] fills one, with the C functions the program reaches: what a
//! runner of the bodies every instance shares may run. [`collect_for`] is the list for a back
//! end that compiles, which says what it does itself ([`Lowering`]): the functions it
//! compiles, each and no other. A back end that finds what it compiles as it lowers keeps an
//! [`Instances`] of its own, so its functions have the same names, and checks its set
//! against that list.
//!
//! [`call_graph`] is the same walk, kept as a graph for a check of what the program's code may
//! do ([`CallGraph`]): which instance calls which, where, and where each asks for storage.

use moddil_cast::Fit;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use moddil_sema::{
    AdtId, Container, Db, FnId, Home, Item, ItemTree, LangTrait, LangType, ModId, ModuleId,
    Program, Solver, TraitId, Ty,
};

use crate::helper::Helper;
use crate::instance::{Call, Code, FnKind, Instance, Mono, Rebias, Slot};
use crate::intrinsic::{BufOp, Builtin, FfiOp, Handle, Intrinsic, MemOp, PtrOp};
use crate::runtime_op::{AllocOp, RuntimeOp, TaskOp};
use crate::shim::Shim;
use crate::{AggregateKind, Body, Operand, Rvalue, SelectOp, Statement, Terminator};
use moddil_syntax::TextRange;

/// A set of functions to compile (instances, and the glue made for types), in the order they
/// were first reached: each has an index and the name of its symbol, which no other has.
#[derive(Default)]
pub struct Instances {
    list: Vec<(Code, String)>,
    index: HashMap<Code, usize>,
    taken: HashSet<String>,
}

impl Instances {
    /// `code`'s index, and whether this reached it for the first time.
    pub fn reach(&mut self, items: &ItemTree, code: &Code) -> (usize, bool) {
        if let Some(&i) = self.index.get(code) {
            return (i, false);
        }
        let mut name = symbol(items, code);
        // Two items a symbol's letters cannot tell apart (two impls for types shown alike).
        let mut n = 1;
        while self.taken.contains(&name) {
            n += 1;
            name = format!("{}.{n}", symbol(items, code));
        }
        self.taken.insert(name.clone());
        let i = self.list.len();
        self.list.push((code.clone(), name));
        self.index.insert(code.clone(), i);
        (i, true)
    }

    /// `code`'s index here, under the symbol `names` has for it: for a set that is a part
    /// of `names`, compiled apart from the rest (a mod's code, an object of its own), whose
    /// symbols the other parts call by the same names. Its own name, if `names` has none.
    pub fn reach_as(&mut self, items: &ItemTree, code: &Code, names: &Instances) -> usize {
        if let Some(&i) = self.index.get(code) {
            return i;
        }
        let Some(k) = names.index_of(code) else {
            return self.reach(items, code).0;
        };
        let name = names.symbol(k).to_string();
        self.taken.insert(name.clone());
        let i = self.list.len();
        self.list.push((code.clone(), name));
        self.index.insert(code.clone(), i);
        i
    }

    /// The name of the second form of `code`'s function, the one a vtable's slot holds where
    /// its calls expect a status the function does not return: the function's own name with
    /// `$status`, which no other symbol has.
    pub fn in_slot(&mut self, items: &ItemTree, code: &Code) -> String {
        let base = match self.index.get(code) {
            Some(&i) => self.list[i].1.clone(),
            None => symbol(items, code),
        };
        let mut name = format!("{base}$status");
        let mut n = 1;
        while self.taken.contains(&name) {
            n += 1;
            name = format!("{base}$status.{n}");
        }
        self.taken.insert(name.clone());
        name
    }

    /// `code`'s index, if it was reached.
    pub fn index_of(&self, code: &Code) -> Option<usize> {
        self.index.get(code).copied()
    }

    /// The function at index `i`.
    pub fn code(&self, i: usize) -> &Code {
        &self.list[i].0
    }

    /// The name of the symbol of the function at index `i`.
    pub fn symbol(&self, i: usize) -> &str {
        &self.list[i].1
    }

    /// How many were reached.
    pub fn len(&self) -> usize {
        self.list.len()
    }

    /// Whether none was reached.
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// Each function with its symbol's name, in the order reached.
    pub fn iter(&self) -> impl Iterator<Item = (&Code, &str)> {
        self.list.iter().map(|(i, n)| (i, n.as_str()))
    }

    /// Each instance of an item among them with its symbol's name, in the order reached.
    pub fn items(&self) -> impl Iterator<Item = (&Instance, &str)> {
        self.iter().filter_map(|(code, name)| match code {
            Code::Item(i) => Some((i, name)),
            Code::Drop(_)
            | Code::Rebias(_)
            | Code::Shared(_)
            | Code::AnonThunk(..)
            | Code::KeptThunk(..)
            | Code::FromC(_)
            | Code::CallOnce(_) => None,
        })
    }
}

/// The name of `code`'s symbol, in the letters every object format and linker takes (`A`-`Z`,
/// `a`-`z`, digits, `_`, `.`, `$`). An instance's is `_M`, its mod, its module's path, the
/// type or trait it is a method of, its name, and its type arguments; a type's drop glue's is
/// `_M$drop.` and the type. What those letters cannot say (a type argument's punctuation,
/// which closure of a body) is told apart by a hash of the whole, which is the same in every
/// build: the name depends on the function alone, not on what else the program holds or on
/// the order it is compiled in.
pub fn symbol(items: &ItemTree, code: &Code) -> String {
    let instance = match code {
        Code::Item(instance) => instance,
        Code::Drop(ty) => return of_type("drop", ty),
        Code::Rebias(ty) => return of_type("rebias", ty),
        Code::Shared(ty) => return of_type("shared", ty),
        Code::AnonThunk(ty, k) => return of_type(&format!("thunk{k}"), ty),
        // Named after the function, which no two share.
        Code::FromC(f) => {
            let of = Code::Item(Instance::new(Item::Fn(*f), Vec::new()));
            return format!("{}$from_c", symbol(items, &of));
        }
        // Named after the closure's body, which no two closures share: two closures' types
        // can read alike.
        Code::CallOnce(Ty::Closure(c)) => {
            let body = symbol(items, &Code::Item(Instance::closure(c)));
            return format!("{body}$once");
        }
        Code::CallOnce(ty) => return of_type("once", ty),
        Code::KeptThunk(ty, method, args) => {
            let of = Ty::tuple(
                std::iter::once(ty.clone())
                    .chain(args.iter().cloned())
                    .collect(),
            );
            return of_type(&format!("kept{method}"), &of);
        }
    };
    let mut out = String::from("_M");
    let mut exact = String::new();
    let module = match instance.item.owner() {
        Item::Fn(f) => items.fns[f].module,
        Item::Test(t) => items.tests[t].module,
        Item::Closure(..) => unreachable!("an owner"),
    };
    let def = &items.modules[module];
    match def.mod_ {
        ModId::PRELUDE => out.push_str("prelude"),
        m => plain(&items.mods[m].name, &mut out),
    }
    for part in &def.path {
        out.push('.');
        plain(part, &mut out);
    }
    match instance.item.owner() {
        Item::Fn(f) => {
            let sig = &items.fns[f];
            match sig.container {
                Container::Free => {}
                Container::Trait(t) => {
                    out.push('.');
                    plain(&items.traits[t].name, &mut out);
                }
                Container::Impl(i) => {
                    let imp = &items.impls[i];
                    let of = imp.self_ty.to_string();
                    out.push('.');
                    plain(&of, &mut out);
                    exact.push_str(&of);
                    if let Some(tr) = &imp.trait_ref {
                        out.push('.');
                        plain(&tr.name, &mut out);
                        let _ = write!(exact, " as {}", tr.name);
                        for t in tr.args.iter() {
                            let _ = write!(exact, "\u{1f}{}", exactly(t));
                        }
                    }
                }
            }
            out.push('.');
            plain(&sig.name, &mut out);
        }
        Item::Test(t) => {
            let _ = write!(out, ".test{t}.");
            plain(&items.tests[t].name, &mut out);
        }
        Item::Closure(..) => unreachable!("an owner"),
    }
    if let Item::Closure(_, expr) = instance.item {
        let _ = write!(out, ".closure{expr}");
    }
    if !instance.targs.is_empty() {
        out.push('$');
        for (k, t) in instance.targs.iter().enumerate() {
            if k > 0 {
                out.push('.');
            }
            let shown = t.to_string();
            plain(&shown, &mut out);
            let _ = write!(exact, "\u{1f}{}", exactly(t));
        }
    }
    if !exact.is_empty() {
        let _ = write!(out, "${:016x}", hash(&exact));
    }
    out
}

/// The name of the symbol of the function of kind `what` (no mod's name: it follows a `$`)
/// the compiler makes for type `ty`.
fn of_type(what: &str, ty: &Ty) -> String {
    let mut out = format!("_M${what}.");
    plain(&ty.to_string(), &mut out);
    let _ = write!(out, "${:016x}", hash(&exactly(ty)));
    out
}

/// `ty` as text no other type has: as it reads, then where each closure and each anonymous
/// impl in it is written (its owner, its expression and the owner's type arguments), which
/// how it reads leaves out. Two closures of the same parameters and result read alike, and
/// so do two types that hold them.
fn exactly(ty: &Ty) -> String {
    let written = std::cell::RefCell::new(String::new());
    ty.any(&|t| {
        let mut out = written.borrow_mut();
        match t {
            Ty::Closure(c) => {
                let _ = write!(out, "\u{1e}{:?}.{}{:?}", c.owner, c.expr, c.args);
            }
            Ty::Anon(a) => {
                let _ = write!(out, "\u{1e}{:?}.{}", a.owner, a.expr);
            }
            _ => {}
        }
        false
    });
    format!("{ty:?}{}", written.into_inner())
}

/// FNV-1a of `text`, which is the same on every machine and in every build.
fn hash(text: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// `text` in a symbol's letters: each run of the others is one `_`.
fn plain(text: &str, out: &mut String) {
    let mut gap = false;
    for c in text.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            if gap {
                out.push('_');
            }
            gap = false;
            out.push(c);
        } else {
            gap = true;
        }
    }
}

/// What a program reaches from its roots, for a target.
pub struct Reached {
    /// Each function to compile: a function, test or closure with its type arguments, or the
    /// drop glue of a type whose values it drops, in the order first reached (the roots first,
    /// then what each in turn reaches, in its body's order).
    pub instances: Instances,
    /// The C functions it may call, in the order first reached.
    pub foreign: Vec<FnId>,
    /// For each of `instances`, whether it is compiled as itself: something calls it or
    /// names it, or a vtable's slot holds it whose calls agree with it on a status
    /// ([`Mono::returns_status`], [`Mono::slot_fails`]).
    pub own: Vec<bool>,
    /// For each of `instances`, whether it is compiled in a second form, which returns a
    /// status that is always 0: a vtable's slot holds it whose calls expect a status, and
    /// it cannot fail (a closure that cannot, in a `dyn Fn`'s vtable; an impl's method that
    /// declares no errors, of a trait's method that does).
    pub in_slot: Vec<bool>,
    /// The shims its code needs, in the order first reached: each task's code, each drop the
    /// runtime is handed and each function C is given as a pointer. Its entry points' and
    /// its exports' are its roots', which are not listed.
    pub shims: Vec<Shim>,
    /// The calls of a method no impl has for the type it is called for: none, of a program the
    /// checker was right to accept, and an error of moddil's own before a back end runs.
    pub missing: Vec<Missing>,
}

/// A call of a method that no impl has ([`Call::Missing`]).
pub struct Missing {
    /// The instance that calls, by its index in [`Reached::instances`].
    pub at: usize,
    /// The trait's method.
    pub method: FnId,
    /// The type it is called for.
    pub ty: Ty,
    /// Where the call is written, in the caller's file.
    pub range: TextRange,
}

/// Sets flag `i` of `flags`, which is as long as it need be.
fn marked(flags: &mut Vec<bool>, i: usize) {
    if flags.len() <= i {
        flags.resize(i + 1, false);
    }
    flags[i] = true;
}

/// The entry points of `program`: its `main`, its root mod's tests, and its root mod's exports
/// (to C and to Python).
pub fn roots(db: &dyn Db, program: Program) -> Vec<Instance> {
    let items = moddil_sema::item_tree(db, program);
    let root = |module: ModuleId| items.mod_of(module) == ModId::ROOT;
    let mut out = Vec::new();
    if let Some(m) = items.main_fn() {
        out.push(Instance::new(Item::Fn(m), Vec::new()));
    }
    for (t, test) in items.tests.entries() {
        if root(test.module) {
            out.push(Instance::new(Item::Test(t), Vec::new()));
        }
    }
    for (f, sig) in items.fns.entries() {
        if (sig.export.is_some() || sig.py_export) && root(sig.module) {
            out.push(Instance::new(Item::Fn(f), Vec::new()));
        }
    }
    out
}

/// What `mono`'s program reaches from `roots`, each an entry point: its code, and the drop of
/// the result it gives its host. `None` if it reaches more than `cap` instances of its items
/// (a program whose instances have no end: `f::<T>` calling `f::<Box<T>>`).
pub fn collect(mono: &Mono<'_>, roots: &[Instance], cap: usize) -> Option<Reached> {
    collect_with(mono, roots, cap, None, false).map(|c| c.out)
}

/// What a back end that compiles does itself, where a runner of the bodies every instance
/// shares runs a function: so what [`collect_for`] leaves out.
pub trait Lowering {
    /// Whether a call of the function a runner may do itself, `does`, with the type arguments
    /// `targs`, is done in place: no instance of it is called.
    fn inlines(&self, does: Builtin, targs: &[Ty]) -> bool;

    /// If the value of const `f`, for the type arguments `targs`, is computed when compiling
    /// and is data (`comptime.static.1`): the functions the value points to
    /// (`comptime.static.2`). Otherwise the const is an instance, run when it is first used.
    fn frozen_const(&self, f: FnId, targs: &[Ty]) -> Option<Vec<FnId>>;

    /// The functions the value of the `const { }` block `item` points to, for the type
    /// arguments `targs` (`comptime.block.2`): it is always computed when compiling.
    fn frozen_block(&self, item: Item, targs: &[Ty]) -> Vec<FnId>;
}

/// As [`collect`], for a back end that compiles each instance's own body ([`Mono::code`]),
/// which `lowering` speaks for: the functions it compiles, no more. An instance's body is
/// without the calls its types prove away; a call done in place, and a const whose value is
/// data, reach no instance.
pub fn collect_for(
    mono: &Mono<'_>,
    roots: &[Instance],
    cap: usize,
    lowering: &dyn Lowering,
) -> Option<Reached> {
    collect_with(mono, roots, cap, Some(lowering), false).map(|c| c.out)
}

/// A call an instance makes: of the instance at `to` by the one at `from` (each an index in
/// [`CallGraph::instances`]), written at `range` as `name`. A drop is one, of the type's
/// glue, with no range of its own; so is storage asked of an allocator the program installs,
/// of each of its functions. Those two are named in words (`the drop of a T`), a call as it
/// is written.
pub struct CallEdge {
    /// The instance that calls.
    pub from: usize,
    /// The instance called.
    pub to: usize,
    /// Where the call is written, in the caller's file: empty for a drop.
    pub range: TextRange,
    /// The call as shown: `Vec::push`.
    pub name: String,
}

/// Where an instance asks for storage (`alloc.make.1`): the call of a `Buf`'s function that
/// makes or grows its storage, or of the default allocator itself, in the instance at `at`,
/// written at `range` as `name`. `traps` if it traps where there is no room, and not if it
/// then gives nothing (`alloc.try.1`).
pub struct AllocSite {
    /// The instance that asks.
    pub at: usize,
    /// Where the call is written.
    pub range: TextRange,
    /// The call as shown: `Buf::with_capacity`.
    pub name: String,
    /// Whether it traps where there is no room.
    pub traps: bool,
}

/// What a program's code may call, from some roots: an edge for each call that may run an
/// instance, and the places storage is asked for. A call through a `dyn` value has an edge to
/// the method of each type the program makes a `dyn` of that trait, and a call of a `fn` value
/// one to each function the program takes the address of; a place that asks for storage has
/// one to each allocator's functions (`alloc.with.1`). What a runner does itself for a form no
/// call names (a trap's text, a task's bookkeeping) is not in it.
pub struct CallGraph {
    /// The code reached, each with its index.
    pub instances: Instances,
    /// The calls.
    pub calls: Vec<CallEdge>,
    /// The places storage is asked for.
    pub sites: Vec<AllocSite>,
    /// The places that ask what is no matter of the values they are given ([`observes`]):
    /// each as a place storage is asked for is, `traps` unset.
    pub observes: Vec<AllocSite>,
    /// Whether it calls a method of a `dyn` value (an allocator's apart) or a `fn` value: what
    /// that may run is known only if the roots are all the program's, as the value may have
    /// been made by code they do not reach.
    pub open: bool,
}

/// How an instance comes to ask for storage: the place it does ([`CallGraph::sites`]'s
/// index), or the call that leads there ([`CallGraph::calls`]'s).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Way {
    /// It asks itself, there.
    Site(usize),
    /// It calls what does.
    Call(usize),
}

impl CallGraph {
    /// For each instance, how it may ask for storage, by the fewest calls, or `None` if it
    /// cannot: with `traps`, only by a form that traps where there is no room.
    pub fn allocating(&self, traps: bool) -> Vec<Option<Way>> {
        self.leading(&self.sites, traps)
    }

    /// For each instance, how it may come to ask what is no matter of the values it is given
    /// ([`CallGraph::observes`]), by the fewest calls, or `None` if it cannot.
    pub fn observing(&self) -> Vec<Option<Way>> {
        self.leading(&self.observes, false)
    }

    /// The names of the calls from the instance at `from` to one of [`CallGraph::observes`],
    /// as `way` ([`CallGraph::observing`]) leads.
    pub fn observed(&self, way: &[Option<Way>], from: usize) -> Vec<&str> {
        self.path_to(&self.observes, way, from)
    }

    fn leading(&self, sites: &[AllocSite], traps: bool) -> Vec<Option<Way>> {
        let mut way: Vec<Option<Way>> = vec![None; self.instances.len()];
        let mut callers: Vec<Vec<usize>> = vec![Vec::new(); self.instances.len()];
        for (e, edge) in self.calls.iter().enumerate() {
            callers[edge.to].push(e);
        }
        let mut queue = std::collections::VecDeque::new();
        for (s, site) in sites.iter().enumerate() {
            if (site.traps || !traps) && way[site.at].is_none() {
                way[site.at] = Some(Way::Site(s));
                queue.push_back(site.at);
            }
        }
        while let Some(i) = queue.pop_front() {
            for &e in &callers[i] {
                let from = self.calls[e].from;
                if way[from].is_none() {
                    way[from] = Some(Way::Call(e));
                    queue.push_back(from);
                }
            }
        }
        way
    }

    /// The names of the calls from the instance at `from` to where storage is asked for, as
    /// `way` ([`CallGraph::allocating`]) leads: empty if it does not.
    pub fn path(&self, way: &[Option<Way>], from: usize) -> Vec<&str> {
        self.path_to(&self.sites, way, from)
    }

    fn path_to<'a>(
        &'a self,
        sites: &'a [AllocSite],
        way: &[Option<Way>],
        from: usize,
    ) -> Vec<&'a str> {
        let mut out = Vec::new();
        let mut at = from;
        while let Some(w) = way[at] {
            match w {
                Way::Site(s) => {
                    out.push(sites[s].name.as_str());
                    break;
                }
                Way::Call(e) => {
                    out.push(self.calls[e].name.as_str());
                    at = self.calls[e].to;
                }
            }
        }
        out
    }
}

/// The calls `mono`'s program may make from `roots`, as [`collect`] walks them. `None` past
/// `cap` instances, or where they have no end.
pub fn call_graph(mono: &Mono<'_>, roots: &[Instance], cap: usize) -> Option<CallGraph> {
    let c = walked(mono, roots, cap, true, None).ok()?;
    let mut g = c.graph?;
    let alloc = mono.items().lang(LangTrait::Alloc);
    let open = g.unknown.iter().any(|(_, _, _, what)| match what {
        Unknown::FnValue => true,
        Unknown::Method(key, _) => Some(key.0) != alloc,
    });
    // A call whose function only the value says: every one it may be.
    for (from, range, name, target) in std::mem::take(&mut g.unknown) {
        let to: Vec<usize> = match target {
            Unknown::FnValue => g.named.clone(),
            Unknown::Method(key, slot) => {
                let of = |t: &&Table| t.trait_ == key;
                match slot {
                    Some(k) => (g.tables.iter().filter(of))
                        .filter_map(|t| t.slots.get(k).copied().flatten())
                        .collect(),
                    // A method with no slot of its own there: any of the types' methods.
                    None => {
                        let types: HashSet<&Ty> =
                            g.tables.iter().filter(of).map(|t| &t.ty).collect();
                        (g.tables.iter().filter(|t| types.contains(&t.ty)))
                            .flat_map(|t| t.slots.iter().copied().flatten())
                            .collect()
                    }
                }
            }
        };
        for to in to {
            g.calls.push(CallEdge {
                from,
                to,
                range,
                name: name.clone(),
            });
        }
    }
    Some(CallGraph {
        instances: c.out.instances,
        calls: g.calls,
        sites: g.sites,
        observes: g.observes,
        open,
    })
}

/// Whether what intrinsic `which` gives is no matter of the values it is given alone, so a
/// refinement's predicate may not ask it (`refine.pure.1`): the clock, the OS, a GPU, the
/// scheduler's tasks and channels, whether there is room for storage, how much a buffer has,
/// which a copy of it need not have, where a value is, and what differs from run to run (the
/// hash seed). What an allocator, a `catch` or a task's own bookkeeping asks is not such: code
/// that allocates, or counts an `Rc`'s owners to share it, gives the same values.
///
/// `built_in` says the prelude's or `core`'s code asks. That asks some of these to do its work
/// by, as a `Vec` asks its room to know when to make more, and gives no value by them, but for
/// what [`observer`] names.
pub fn observes(which: Intrinsic, built_in: bool) -> bool {
    match which {
        Intrinsic::Runtime(
            RuntimeOp::Os(_) | RuntimeOp::Gpu(_) | RuntimeOp::Alloc(AllocOp::RawTryAlloc),
        )
        | Intrinsic::Buf(BufOp::TrySetCapacity) => true,
        Intrinsic::Buf(BufOp::Capacity) | Intrinsic::Ptr(PtrOp::AddrEq) => !built_in,
        Intrinsic::Runtime(RuntimeOp::Task(op)) => match op {
            TaskOp::InstallRuntime | TaskOp::DropIn => false,
            TaskOp::Parallel | TaskOp::HashSeed | TaskOp::TestSetting | TaskOp::TaskId => !built_in,
            _ => true,
        },
        _ => false,
    }
}

/// Whether the prelude's or `core`'s function `f` gives what is no matter of the values it is
/// given alone (`refine.pure.1`): how many owners or weak handles an `Rc`'s value has, whether
/// a `Weak`'s value is still there, how much storage a `Vec` or a `String` has, the order a
/// `HashMap` or a `HashSet` is in, and the way into a cell, which is changed through a shared
/// borrow. Called by other code than theirs (`built_in` unset), a hash too, which the run's
/// seed is in.
pub fn observer(items: &ItemTree, f: FnId, built_in: bool) -> bool {
    let sig = &items.fns[f];
    let core = |module: &str, name: &str| items.core_item(module, name);
    let Container::Impl(k) = sig.container else {
        return !built_in && core("collections", "hash_of") == Some(moddil_sema::Def::Fn(f));
    };
    let of = &items.impls[k];
    if of.trait_ref.is_some() {
        return false;
    }
    let Some(a) = of.self_ty.adt() else {
        return false;
    };
    let lang = |l: LangType| items.lang(l) == Some(a);
    let is = |module: &str, name: &str| core(module, name) == Some(moddil_sema::Def::Adt(a));
    match sig.name.as_str() {
        "strong_count" | "weak_count" => lang(LangType::Rc),
        "upgrade" => lang(LangType::Weak),
        "capacity" => lang(LangType::Vec) || lang(LangType::String),
        "iter" => is("collections", "HashMap") || is("collections", "HashSet"),
        "get" => is("cell", "UnsafeCell"),
        "new" => !built_in && is("collections", "SipHasher"),
        _ => false,
    }
}

/// A vtable walked: of `ty`, for `trait_` with its arguments, and the instance each slot
/// holds.
struct Table {
    ty: Ty,
    trait_: (TraitId, Vec<Ty>),
    slots: Vec<Option<usize>>,
}

/// What a call whose function only the value says may run.
enum Unknown {
    /// A `fn` value's: a function whose address the program takes.
    FnValue,
    /// A `dyn` value's method: the trait, and the method's slot, if it has one.
    Method((TraitId, Vec<Ty>), Option<usize>),
}

/// The calls walked so far, for [`call_graph`].
#[derive(Default)]
struct Graph {
    /// The instance whose body is walked: `None` for the roots themselves.
    from: Option<usize>,
    /// The call walked: where it is written, and its name.
    at: (TextRange, String),
    calls: Vec<CallEdge>,
    sites: Vec<AllocSite>,
    observes: Vec<AllocSite>,
    unknown: Vec<(usize, TextRange, String, Unknown)>,
    tables: Vec<Table>,
    /// The functions named and not called.
    named: Vec<usize>,
}

fn collect_with<'a, 'db>(
    mono: &'a Mono<'db>,
    roots: &[Instance],
    cap: usize,
    lowering: Option<&'a dyn Lowering>,
    graph: bool,
) -> Option<Collector<'a, 'db>> {
    collect_until(mono, roots, cap, lowering, graph, None, Order::First).ok()
}

/// What a walk takes next, of what it has reached.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Order {
    /// What was reached first.
    First,
    /// What was reached last. A function whose type arguments grow is followed to where they
    /// are seen to grow before what else it reaches is walked, however many times each
    /// instance of it reaches others: the other way, `f::<T>` that calls `f::<(T, int)>` and
    /// `f::<(T, bool)>` is at 2^n instances when its type arguments are n deep.
    Last,
}

/// How many instances are walked in the order they are reached in, where a walk may go on to
/// more: past it, the walk starts again, and takes what it reached last ([`Order::Last`]).
const FIRST: usize = 10_000;

/// [`collect_until`] of the bodies every instance shares, for a check of a program of up to
/// `cap` instances.
fn walked<'a, 'db>(
    mono: &'a Mono<'db>,
    roots: &[Instance],
    cap: usize,
    graph: bool,
    settled: Option<Settled<'_>>,
) -> Result<Collector<'a, 'db>, Option<Instance>> {
    let few = collect_until(
        mono,
        roots,
        cap.min(FIRST),
        None,
        graph,
        settled,
        Order::First,
    );
    match few {
        Err(None) if cap > FIRST => {
            collect_until(mono, roots, cap, None, graph, settled, Order::Last)
        }
        done => done,
    }
}

/// Whether an item's code, which has no type parameters, was walked before, in a program it
/// and all it reaches were the same in: [`collect_above`] does not walk it again.
pub type Settled<'a> = &'a dyn Fn(Item) -> bool;

/// As [`collect`], but for the code `settled` names, which is reached and not walked: what it
/// reaches in turn is no matter of the code that reached it, as it has no type parameters,
/// and was walked where it was checked. So what is given is the instances of the code walked
/// and of what it calls, not all the program holds: enough to check each of those, and no
/// list of what a program is made of.
///
/// Past `cap` instances it is `Err(None)`. Where they have no end (`generic.grow.1`), it is an
/// `Err` with the instance [`grows`] gives.
pub fn collect_above(
    mono: &Mono<'_>,
    roots: &[Instance],
    cap: usize,
    settled: Settled<'_>,
) -> Result<Reached, Option<Instance>> {
    walked(mono, roots, cap, false, Some(settled)).map(|c| c.out)
}

/// How deep the type arguments of an instance nest before the instances are taken to have
/// no end, where they nest deeper than those of the instance of the same function it was
/// reached from: `f::<T>` calling `f::<Option<T>>` makes each one deeper than the last, and
/// the walk stops long before a type is too deep to work with. A type a program writes that
/// deep is reached from no shallower one.
const DEPTH: u32 = 64;

/// How deep the types `ty` holds nest.
fn depth(ty: &Ty) -> u32 {
    let mut deepest = 0;
    let _ = ty.map(&mut |t| {
        deepest = deepest.max(depth(t));
        t.clone()
    });
    deepest + 1
}

/// Whether `ty` holds types nested more than `depth` deep.
fn nests(ty: &Ty, depth: u32) -> bool {
    if depth == 0 {
        return true;
    }
    let mut deep = false;
    let _ = ty.map(&mut |t| {
        deep = deep || nests(t, depth - 1);
        t.clone()
    });
    deep
}

/// The most types the type arguments of an instance hold, written out, before the instances
/// are taken to have no end: what a value's type may hold (`type.size.2`). Type arguments
/// that double at each call (`f::<T>` calling `f::<(T, T)>`, or a closure that captures the
/// one it was given) get there long before they nest [`DEPTH`] deep.
const TYPES: usize = 16_384;

/// The most instances of one function that reach each other in a row, each the first to
/// reach the next, before its instances are taken to have no end: `f::<N>` calling
/// `f::<{ N + 1 }>` makes none larger than the last.
const CHAIN: usize = 4096;

/// Whether `targs`, written out, hold more than [`TYPES`] types.
fn heavy(targs: &[Ty]) -> bool {
    let n = std::cell::Cell::new(0usize);
    targs.iter().any(|t| {
        t.any(&|_| {
            n.set(n.get() + 1);
            n.get() > TYPES
        })
    })
}

/// The first instance `mono`'s program reaches from `roots` whose type arguments nest deeper
/// or hold more than any written type does, or that a row of more than `CHAIN` instances
/// of its own function led to: the program's instances have no end (`generic.grow.1`). It is the
/// function of the program's own that reached it, where the instance itself is the prelude's (the
/// destructor of a `Vec<Vec<…>>` is reached before the function that makes it is).
pub fn grows(mono: &Mono<'_>, roots: &[Instance], cap: usize) -> Option<Instance> {
    walked(mono, roots, cap, false, None).err().flatten()
}

/// [`collect_with`]; past `cap` instances, `Err`, with the instance whose type arguments
/// nest too deep, if that is why.
fn collect_until<'a, 'db>(
    mono: &'a Mono<'db>,
    roots: &[Instance],
    cap: usize,
    lowering: Option<&'a dyn Lowering>,
    graph: bool,
    settled: Option<Settled<'_>>,
    order: Order,
) -> Result<Collector<'a, 'db>, Option<Instance>> {
    let mut c = Collector {
        mono,
        lowering,
        out: Reached {
            instances: Instances::default(),
            foreign: Vec::new(),
            own: Vec::new(),
            in_slot: Vec::new(),
            shims: Vec::new(),
            missing: Vec::new(),
        },
        foreign: HashSet::new(),
        shims: HashSet::new(),
        vtables: HashSet::new(),
        graph: graph.then(Graph::default),
        at: None,
        parents: HashMap::new(),
    };
    for r in roots {
        c.instance(r);
        // What C calls an export through (`ffi.refine.1`).
        if let Item::Fn(f) = r.item
            && mono.items().fns[f].export.is_some()
        {
            c.called(&mono.from_c(f));
        }
    }
    for r in roots {
        if let Some(body) = mono.code(&Code::Item(r.clone())) {
            c.drop(&body.locals[0].ty);
        }
    }
    let (mut next, mut walked) = (0, 0);
    // What was reached and not walked, with the last of it at the end ([`Order::Last`]).
    let mut left: Vec<usize> = Vec::new();
    let mut seen = 0;
    loop {
        if order == Order::Last {
            left.extend((seen..c.out.instances.len()).rev());
            seen = c.out.instances.len();
            let Some(last) = left.pop() else { break };
            next = last;
        } else if next == c.out.instances.len() {
            break;
        }
        let code = c.out.instances.code(next).clone();
        if let Some(g) = &mut c.graph {
            g.from = Some(next);
            g.at = (TextRange::default(), String::new());
        }
        next += 1;
        c.at = Some(next - 1);
        match code {
            Code::Item(instance) => {
                // Walked where it was checked, with all it reaches.
                if instance.targs.is_empty() && settled.is_some_and(|s| s(instance.item)) {
                    continue;
                }
                if walked >= cap {
                    return Err(None);
                }
                let many = !instance.targs.is_empty() && c.chain(next - 1, instance.item) > CHAIN;
                let deep = instance.targs.iter().any(|t| nests(t, DEPTH))
                    && c.deepens(next - 1, &instance);
                if many || heavy(&instance.targs) || deep {
                    return Err(Some(c.blamed(next - 1, instance)));
                }
                walked += 1;
                if lowering.is_some() {
                    // Its own body, in its own types.
                    if let Some(body) = mono.code(&Code::Item(instance.clone())) {
                        c.body(&body, &instance.targs);
                    }
                } else if let Some(body) = mono.body(instance.item) {
                    c.body(body, &instance.targs);
                }
            }
            // Its glue's body, like any other: the destructor it calls, the parts it drops.
            glue @ (Code::Drop(_)
            | Code::Rebias(_)
            | Code::Shared(_)
            | Code::AnonThunk(..)
            | Code::KeptThunk(..)
            | Code::FromC(_)
            | Code::CallOnce(_)) => {
                if let Some(body) = mono.code(&glue) {
                    c.body(&body, &[]);
                }
            }
        }
    }
    Ok(c)
}

/// The most instances walked for the C a program reaches: past it (a program whose instances
/// have no end), every C function it declares counts as reached.
const C_CAP: usize = 100_000;

/// Every C function `program`, compiled for `target`, may call from its entry points
/// ([`roots`]), in the order found (`ffi.native.1`, `ffi.c.1`): those its instances reach, so
/// only the `if const` branches for `target` count (`comptime.target.1`), and of a trait's
/// method only the impls of the types it is called on, made a `dyn` of or dropped as.
pub fn reached_c(
    db: &dyn Db,
    program: Program,
    target: moddil_syntax::target::Target,
) -> Vec<FnId> {
    let items = moddil_sema::item_tree(db, program);
    if !items.fns.iter().any(|f| f.is_c()) {
        return Vec::new();
    }
    let mono = Mono::new(db, program, target);
    match collect(&mono, &roots(db, program), C_CAP) {
        Some(reached) => reached.foreign,
        None => items.fns.ids().filter(|&f| items.fns[f].is_c()).collect(),
    }
}

/// The name of a C function `program`, compiled for `target`, may call from its entry points,
/// if there is one: of those it reaches, the one found last.
pub fn reaches_c(
    db: &dyn Db,
    program: Program,
    target: moddil_syntax::target::Target,
) -> Option<String> {
    let items = moddil_sema::item_tree(db, program);
    reached_c(db, program, target)
        .last()
        .map(|&f| items.fns[f].name.clone())
}

/// A walk of what a program reaches.
struct Collector<'a, 'db> {
    mono: &'a Mono<'db>,
    /// The back end collected for, if it is one that compiles instances.
    lowering: Option<&'a dyn Lowering>,
    out: Reached,
    foreign: HashSet<FnId>,
    shims: HashSet<Shim>,
    /// The vtables walked: a type's, for a trait.
    vtables: HashSet<(Ty, TraitId, Vec<Ty>)>,
    /// The calls walked, if they are kept ([`call_graph`]).
    graph: Option<Graph>,
    /// The instance being walked, by its index.
    at: Option<usize>,
    /// Of each instance reached while another was walked: that other.
    parents: HashMap<usize, usize>,
}

impl Collector<'_, '_> {
    /// `instance`, which the code walked calls.
    fn instance(&mut self, instance: &Instance) {
        self.called(&Code::Item(instance.clone()));
    }

    /// `code`, which the code walked calls: a function, or a type's glue.
    fn called(&mut self, code: &Code) {
        if let Code::Item(Instance {
            item: Item::Fn(f), ..
        }) = code
            && observer(self.mono.items(), *f, self.in_built_in())
        {
            self.observes();
        }
        let to = self.held(code);
        if let Some(g) = &mut self.graph
            && let Some(from) = g.from
        {
            g.calls.push(CallEdge {
                from,
                to,
                range: g.at.0,
                name: g.at.1.clone(),
            });
        }
    }

    /// `code`, which the code walked holds and does not call there (a vtable's method, a
    /// function's address, a closure made): its index.
    fn held(&mut self, code: &Code) -> usize {
        let (i, new) = self.out.instances.reach(self.mono.items(), code);
        if new && let Some(at) = self.at {
            self.parents.insert(i, at);
        }
        marked(&mut self.out.own, i);
        i
    }

    /// How many instances of `item` are on the way the instance at index `i` was reached,
    /// itself among them.
    fn chain(&self, mut i: usize, item: Item) -> usize {
        let mut n = 1;
        while let Some(&up) = self.parents.get(&i) {
            i = up;
            if matches!(self.out.instances.code(i), Code::Item(inst) if inst.item == item) {
                n += 1;
            }
        }
        n
    }

    /// Whether the type arguments of `instance`, at index `i`, nest deeper than those of the
    /// nearest instance of the same item on the way it was reached.
    fn deepens(&self, mut i: usize, instance: &Instance) -> bool {
        let deepest = |inst: &Instance| inst.targs.iter().map(depth).max().unwrap_or(0);
        while let Some(&up) = self.parents.get(&i) {
            i = up;
            if let Code::Item(inst) = self.out.instances.code(i)
                && inst.item == instance.item
            {
                return deepest(inst) < deepest(instance);
            }
        }
        false
    }

    /// The instance to name for `instance`, at index `i`, whose type arguments show the
    /// program's instances have no end: itself, or, if it is the prelude's or `core`'s, the
    /// nearest function of the program's own on the way it was reached.
    fn blamed(&self, mut i: usize, instance: Instance) -> Instance {
        let items = self.mono.items();
        let own = |inst: &Instance| match inst.item {
            Item::Fn(f) | Item::Closure(Home::Fn(f), _) => !items.built_in(items.fns[f].module),
            _ => false,
        };
        if own(&instance) {
            return instance;
        }
        for _ in 0..self.out.instances.len() {
            let Some(&up) = self.parents.get(&i) else {
                break;
            };
            i = up;
            if let Code::Item(inst) = self.out.instances.code(i)
                && own(inst)
            {
                return inst.clone();
            }
        }
        instance
    }

    /// `code`, which a vtable's slot for trait method `method` holds: as itself where the
    /// slot's calls agree with it on a status, and in its second form where they expect one
    /// it does not give.
    fn in_slot(&mut self, code: &Code, method: FnId) -> usize {
        if self.mono.returns_status(code) == self.mono.slot_fails(method) {
            return self.held(code);
        }
        let i = self.out.instances.reach(self.mono.items(), code).0;
        marked(&mut self.out.in_slot, i);
        i
    }

    /// The code walked asks for storage, by a form that traps where there is none if `traps`:
    /// from the allocator in scope, whose functions it so calls, unless it asks the default
    /// allocator itself (`own`).
    fn asks(&mut self, traps: bool, own: bool) {
        let alloc = self.mono.items().lang(LangTrait::Alloc).filter(|_| !own);
        if let Some(g) = &mut self.graph
            && let Some(at) = g.from
        {
            g.sites.push(AllocSite {
                at,
                range: g.at.0,
                name: g.at.1.clone(),
                traps,
            });
            if let Some(alloc) = alloc {
                let method = Unknown::Method((alloc, Vec::new()), None);
                let by = "an allocator the program installs".to_string();
                g.unknown.push((at, g.at.0, by, method));
            }
        }
    }

    /// The code walked asks what is no matter of the values it is given ([`observes`]).
    fn observes(&mut self) {
        if let Some(g) = &mut self.graph
            && let Some(at) = g.from
        {
            g.observes.push(AllocSite {
                at,
                range: g.at.0,
                name: g.at.1.clone(),
                traps: false,
            });
        }
    }

    /// Whether the code walked is the prelude's or `core`'s.
    fn in_built_in(&self) -> bool {
        let items = self.mono.items();
        self.at.is_some_and(|i| match self.out.instances.code(i) {
            Code::Item(instance) => match instance.item.owner() {
                Item::Fn(f) => items.built_in(items.fns[f].module),
                _ => false,
            },
            _ => false,
        })
    }

    fn c(&mut self, f: FnId) {
        if self.foreign.insert(f) {
            self.out.foreign.push(f);
        }
    }

    /// A function of the prelude a runner calls itself.
    /// The prelude's `helper`, one of those a `Buf`'s storage is made, grown and freed
    /// through where the program installs an allocator; the runtime's are called where it
    /// installs none.
    fn heap(&mut self, helper: Helper) {
        if self.mono.installs_alloc() && self.graph.is_none() {
            self.helper(helper);
        }
    }

    fn helper(&mut self, helper: Helper) {
        // A runner's own doing, not the code's.
        if self.graph.is_some() {
            return;
        }
        if let Some(f) = helper.func(self.mono.items()) {
            self.function(f, Vec::new());
        }
    }

    /// A value of `ty` a task is moved, which takes the bias of the `Rc`s it owns
    /// (`rc.task.2`): `__rc_claim` for an `Rc`, the type's rebias glue otherwise.
    fn moved(&mut self, ty: &Ty) {
        match self.mono.rebias(ty) {
            Some(Rebias::Claim(claim)) => self.instance(&claim),
            Some(Rebias::Glue(code)) => self.called(&code),
            // In its vtable, reached where the value was made a `dyn` one.
            Some(Rebias::Dyn) | None => {}
        }
    }

    /// A closure of type `ty` run as a task: the runtime is handed the drop of its result,
    /// and of an error it fails with, which may be suppressed (`err.suppressed.1`).
    fn task(&mut self, ty: &Ty) {
        let Ty::Closure(c) = ty else { return };
        self.shim(Shim::Task(ty.clone()));
        // A spawned task (its closure takes nothing; a scope's body takes the scope) tells a
        // tracer of its beginning and its end (`obs.span.5`).
        if c.params.is_empty() {
            self.helper(Helper::TaskBegin);
            self.helper(Helper::TaskEnd);
        }
        // Run by value: its body, or what drops its captures after it.
        let body = self.mono.once(c);
        self.called(&body);
        if let Some(body) = self.mono.code(&body) {
            self.kept(&body.locals[0].ty);
        }
        let fails = self.mono.concrete(&c.fails, &[]);
        self.raised(&fails);
    }

    /// An error of type `ty` (or of an error set) the runtime keeps: it is handed the drop
    /// of an error set, whatever the type, and the members' `Error` vtables.
    fn raised(&mut self, ty: &Ty) {
        let set = match ty {
            Ty::Never => return,
            t @ Ty::Errors(_) => t.clone(),
            t => Ty::Errors(std::sync::Arc::from([t.clone()])),
        };
        self.kept(&set);
        self.error(&set);
    }

    /// The code walked needs `shim`.
    fn shim(&mut self, shim: Shim) {
        if self.shims.insert(shim.clone()) {
            self.out.shims.push(shim);
        }
    }

    /// A value of type `ty` the runtime may be left holding: it is handed the type's drop,
    /// if a value of it needs dropping.
    fn kept(&mut self, ty: &Ty) {
        if self.mono.needs_drop(ty) {
            self.shim(Shim::Drop(ty.clone()));
        }
        self.drop(ty);
    }

    /// Function `f`, named with type arguments `targs` and not called: a C function, or one
    /// with a body.
    fn function(&mut self, f: FnId, targs: Vec<Ty>) {
        match self.mono.kind(f) {
            FnKind::Foreign => self.c(f),
            FnKind::Body(_) => {
                let i = self.held(&Code::Item(Instance::new(Item::Fn(f), targs)));
                if let Some(g) = &mut self.graph {
                    g.named.push(i);
                }
            }
            FnKind::Intrinsic(_) | FnKind::Stub => {}
        }
    }

    /// The functions a value computed when compiling points to (`comptime.static.2`).
    fn pointed_to(&mut self, fns: &[FnId]) {
        for &f in fns {
            self.pointer(f);
        }
    }

    /// Function `f`'s address as C takes one (`type.fnptr.1`): a C function's own, or the
    /// wrapper of one with a body.
    fn pointer(&mut self, f: FnId) {
        if !matches!(self.mono.kind(f), FnKind::Body(_)) {
            return self.function(f, Vec::new());
        }
        self.shim(Shim::Callback(f));
        let i = self.held(&self.mono.from_c(f));
        if let Some(g) = &mut self.graph {
            g.named.push(i);
        }
    }

    /// What `body` reaches as an instance with type arguments `targs`.
    fn body(&mut self, body: &Body, targs: &[Ty]) {
        let items = self.mono.items();
        for block in &body.blocks {
            for s in &block.statements {
                // An error suppressed is the runtime's to keep, and to drop
                // (`err.suppressed.1`).
                if let Statement::Suppressed(Operand::Move(p) | Operand::Copy(p)) = s {
                    let ty = self.mono.concrete(&body.place_ty(items, p), targs);
                    self.raised(&ty);
                }
                let Statement::Assign(place, r) = s else {
                    continue;
                };
                match r {
                    // A function's address (`type.fnptr.1`).
                    Rvalue::FnPtr(f) => self.pointer(*f),
                    // A const's value, for its instance (`comptime.static.1`).
                    Rvalue::StaticRef(callee) => {
                        if let Some((f, args)) = self.mono.constant(callee, targs) {
                            match self.lowering.and_then(|l| l.frozen_const(f, &args)) {
                                Some(fns) => self.pointed_to(&fns),
                                None => self.function(f, args),
                            }
                        }
                    }
                    // A `const { }` block's, for this instance (`comptime.block.2`).
                    Rvalue::StaticBlock(b) => match self.lowering {
                        Some(l) => self.pointed_to(&l.frozen_block(*b, targs)),
                        None => self.instance(&Instance::new(*b, targs.to_vec())),
                    },
                    // A closure made here runs with this instance's type arguments.
                    // A lowering compiles it where it is called, put in a vtable or run as
                    // a task: one made and never run is no code.
                    Rvalue::Aggregate(AggregateKind::Closure(t), _) if self.lowering.is_none() => {
                        if let Ty::Closure(c) = self.mono.concrete(t, targs) {
                            self.held(&Code::Item(Instance::closure(&c)));
                        }
                    }
                    // A value made a `dyn`: its vtable, for the trait.
                    Rvalue::Unsize(_, from) => {
                        let to = self.mono.concrete(&body.place_ty(items, place), targs);
                        let from = self.mono.concrete(from, targs);
                        if let Some((inner, Ty::Dyn(tr, _))) = unsized_as(items, &from, &to) {
                            self.vtable(inner, tr);
                        }
                    }
                    _ => {}
                }
            }
            match &block.terminator {
                // A mark's call is made for the mark alone, and is no call of the program's
                // (`crate::marks`): no runner runs it.
                Terminator::Call { dest, target, .. } if body.mark_reads(dest, *target) => {}
                Terminator::Call {
                    callee,
                    dest,
                    name,
                    range,
                    ..
                } => {
                    if let Some(g) = &mut self.graph {
                        g.at = (*range, name.clone());
                    }
                    let what = self.mono.call(callee, targs);
                    self.missing(&what, *range);
                    let handed = match &*what {
                        Call::Intrinsic(which, of) if self.lowering.is_some() => {
                            let to = self.mono.concrete(&body.place_ty(items, dest), targs);
                            self.handed(*which, of, &to)
                        }
                        _ => false,
                    };
                    if !handed {
                        self.call(&what);
                    }
                }
                Terminator::Drop {
                    place, glue_only, ..
                } => {
                    let ty = self.mono.concrete(&body.place_ty(items, place), targs);
                    if let Some(g) = &mut self.graph {
                        g.at = (TextRange::default(), format!("the drop of a {ty}"));
                    }
                    if *glue_only {
                        self.drop_fields(&ty);
                    } else {
                        self.drop(&ty);
                    }
                }
                // What an arm is moved from another task: a received value, a joined task's
                // result.
                Terminator::Select { arms, .. } => {
                    for arm in arms {
                        let ty = self
                            .mono
                            .concrete(&body.place_ty(items, &arm.result), targs);
                        match (arm.op, &ty) {
                            (SelectOp::Recv, Ty::Adt(_, _, args)) => {
                                if let Some(t) = args.first() {
                                    self.moved(t);
                                }
                            }
                            (SelectOp::Join, _) => self.moved(&ty),
                            _ => {}
                        }
                        // A value not sent is dropped by the runtime.
                        if let Some(p) = &arm.send {
                            let held = body.place_ty(items, &p.clone().downcast(1).field(0));
                            self.kept(&self.mono.concrete(&held, targs));
                        }
                    }
                }
                // An error raised is written where its caller reads it: what shows and drops
                // it is reached where it is kept (a `suppressed` note, a task's errors) or
                // made a `dyn`.
                _ => {}
            }
        }
    }

    /// Notes `what`, a call at `range` of the code walked, if no impl has the method called.
    fn missing(&mut self, what: &Call, range: TextRange) {
        match what {
            Call::Missing { method, ty } => {
                if let Some(at) = self.at {
                    self.out.missing.push(Missing {
                        at,
                        method: *method,
                        ty: ty.clone(),
                        range,
                    });
                }
            }
            Call::ErrorSet(members) => {
                for (_, of) in members {
                    self.missing(of, range);
                }
            }
            Call::Borrowed(inner) => self.missing(inner, range),
            _ => {}
        }
    }

    /// What a lowering hands the runtime for a call of the built-in `which`, with the type
    /// arguments `targs`, whose result is a `to`: the glue of the values the runtime may drop
    /// or a task is moved, where a runner of the shared bodies takes every type argument's.
    /// Whether `which` is one of those it knows.
    fn handed(&mut self, which: Intrinsic, targs: &[Ty], to: &Ty) -> bool {
        let first = targs.first();
        match which {
            // What a channel still holds is dropped with its receiver (`task.channel.2`).
            Intrinsic::DropHandle(handle) => {
                if let (Handle::Receiver, Some(t)) = (handle, first) {
                    self.kept(t);
                }
            }
            Intrinsic::Runtime(op) => {
                match op {
                    // A value the runtime may be left holding.
                    RuntimeOp::Task(TaskOp::Send | TaskOp::DropIn) => {
                        if let Some(t) = first {
                            self.kept(t);
                        }
                    }
                    // A result moved from another task takes its `Rc`s' bias (`rc.task.2`).
                    RuntimeOp::Task(TaskOp::Join) => self.moved(to),
                    RuntimeOp::Task(TaskOp::ScopeRun) => {
                        self.moved(to);
                        // An isolated scope that trapped fails with a `Trapped`, whose
                        // texts are made (`task.isolate.1`).
                        self.helper(Helper::StringFromStr);
                    }
                    // So does a value received: the `Option`'s.
                    RuntimeOp::Task(TaskOp::Recv) => {
                        if let Ty::Adt(_, _, args) = to
                            && let Some(t) = args.first()
                        {
                            self.moved(t);
                        }
                    }
                    _ => {}
                }
                // A closure run as a task, which takes its captures' bias. (A kernel named
                // for its source is not run.)
                if matches!(op, RuntimeOp::Task(_)) {
                    for t in targs {
                        if matches!(t, Ty::Closure(_)) {
                            self.moved(t);
                        }
                        self.task(t);
                    }
                }
            }
            _ => return false,
        }
        true
    }

    /// What call `what` may run.
    fn call(&mut self, what: &Call) {
        match what {
            // A `fn` value is C's as often as not, and nothing says which.
            Call::Foreign(_) | Call::FnPtr(..) => self.observes(),
            Call::Intrinsic(which, _) if observes(*which, self.in_built_in()) => self.observes(),
            _ => {}
        }
        match what {
            Call::Direct(i, Some(does))
                if self.lowering.is_some_and(|l| l.inlines(*does, &i.targs)) => {}
            Call::Direct(i, _) | Call::AnonMethod(i) => self.instance(i),
            Call::Closure(code) => self.called(code),
            Call::Foreign(f) => self.c(*f),
            Call::ErrorSet(members) => {
                for (_, of) in members {
                    self.call(of);
                }
            }
            Call::Borrowed(inner) => self.call(inner),
            Call::Intrinsic(which, targs) => match which {
                // What the type arguments' values hold is dropped: in place, or by the
                // runtime (a channel's values, a task's result and its errors).
                Intrinsic::Ptr(PtrOp::DropInPlace) | Intrinsic::DropHandle(_) => {
                    for t in targs {
                        self.drop(t);
                    }
                }
                // And what a task is moved takes its `Rc`s' bias: a task's closure, a
                // received value, a joined task's result.
                Intrinsic::Runtime(op) => {
                    for t in targs {
                        self.drop(t);
                        self.error(t);
                        self.moved(t);
                        self.task(t);
                    }
                    // An isolated scope that trapped fails with a `Trapped`, whose texts
                    // are made (`task.isolate.1`).
                    if *op == RuntimeOp::Task(TaskOp::ScopeRun) {
                        self.helper(Helper::StringFromStr);
                    }
                    // The default allocator, asked itself.
                    match op {
                        RuntimeOp::Alloc(AllocOp::RawAlloc) => self.asks(true, true),
                        RuntimeOp::Alloc(AllocOp::RawTryAlloc) => self.asks(false, true),
                        _ => {}
                    }
                }
                // A `Buf`'s storage, where the program installs an allocator
                // (`alloc.with.1`): made, grown and freed through the prelude.
                Intrinsic::Buf(op) => match op {
                    BufOp::WithCapacity | BufOp::FromArray => {
                        self.asks(true, false);
                        self.heap(Helper::HeapAlloc);
                    }
                    BufOp::SetCapacity => {
                        self.asks(true, false);
                        self.heap(Helper::HeapRealloc);
                    }
                    BufOp::TrySetCapacity => {
                        self.asks(false, false);
                        self.heap(Helper::HeapTryRealloc);
                    }
                    BufOp::Free | BufOp::IntoArray => self.heap(Helper::HeapFree),
                    _ => {}
                },
                Intrinsic::Ffi(FfiOp::FreeRaw) => self.heap(Helper::HeapFree),
                // A message logged is written as text (`obs.log.1`).
                Intrinsic::Log(_) => self.helper(Helper::StringAsStr),
                // Rebias glue's: `__rc_claim` for an `Rc`, the type's rebias glue otherwise.
                Intrinsic::Mem(MemOp::Rebias) => {
                    if let Some(t) = targs.first() {
                        self.moved(t);
                    }
                }
                // `__rc_claim`'s, on the value its `Rc` shares: what tells of its ends.
                Intrinsic::Mem(MemOp::Shared) => match targs.first().map(|t| self.mono.shared(t)) {
                    Some(Some(Rebias::Claim(held))) => self.instance(&held),
                    Some(Some(Rebias::Glue(code))) => {
                        self.called(&code);
                    }
                    _ => {}
                },
                _ => {}
            },
            // What a `dyn` value's method runs is in its vtable, reached where a value was
            // made a `dyn`; a `Box<dyn FnOnce>` called is given up, and its storage freed.
            Call::Dyn { trait_, slot, .. } => {
                self.unknown(Unknown::Method(
                    (trait_.trait_, trait_.args.to_vec()),
                    *slot,
                ));
                self.heap(Helper::HeapFree);
            }
            // A `fn` value's function is reached where its address was taken.
            Call::FnPtr(..) => self.unknown(Unknown::FnValue),
            Call::Stub(_) | Call::Copy | Call::Never | Call::Missing { .. } => {}
        }
    }

    /// The vtable of `ty` for trait `tr`, and those of the trait's supertraits: each slot's
    /// method, and the drop of a `ty`.
    fn vtable(&mut self, ty: &Ty, tr: &moddil_sema::TraitRef) {
        if !self
            .vtables
            .insert((ty.clone(), tr.trait_, tr.args.to_vec()))
        {
            return;
        }
        for sup in moddil_layout::vtable::supertraits(self.mono.items(), ty, tr) {
            self.vtable(ty, &sup);
        }
        let mut slots = Vec::new();
        let methods = moddil_layout::vtable::methods(self.mono.items(), ty, tr);
        for ((method, _), slot) in methods.into_iter().zip(self.mono.slots(ty, tr)) {
            slots.push(match slot {
                Slot::Method(i) => Some(self.in_slot(&Code::Item(i), method)),
                Slot::Closure(code) => Some(self.in_slot(&code, method)),
                // The method's closure, and the thunk the vtable calls it through.
                Slot::AnonMethod(k, i) => {
                    let method = self.held(&Code::Item(i));
                    self.held(&Code::AnonThunk(ty.clone(), k));
                    Some(method)
                }
                // The thunk that asks a refinement's predicate, which calls the method.
                Slot::Kept(thunk) => Some(self.held(&thunk)),
                Slot::None => None,
            });
        }
        if let Some(g) = &mut self.graph {
            g.tables.push(Table {
                ty: ty.clone(),
                trait_: (tr.trait_, tr.args.to_vec()),
                slots,
            });
        }
        // The vtable holds the type's glue, whether or not a value needs any.
        self.held(&Code::Drop(ty.clone()));
        // And what a task runs on a value of the type it is moved, if anything.
        if self.mono.holds_rc(ty) {
            self.held(&Code::Rebias(ty.clone()));
        }
    }

    /// A call the code walked makes of a function only the value says.
    fn unknown(&mut self, what: Unknown) {
        if let Some(g) = &mut self.graph
            && let Some(from) = g.from
        {
            g.unknown.push((from, g.at.0, g.at.1.clone(), what));
        }
    }

    /// An error of type `ty` (a set's members, each), which the one that catches it shows and
    /// drops through its `Error` vtable.
    fn error(&mut self, ty: &Ty) {
        let items = self.mono.items();
        let Some(error) = items.lang(LangTrait::Error) else {
            return;
        };
        let members: Vec<Ty> = match ty {
            Ty::Errors(ms) => ms.to_vec(),
            t => vec![t.clone()],
        };
        let tr = moddil_sema::TraitRef {
            trait_: error,
            name: "Error".into(),
            args: std::sync::Arc::from([]),
        };
        for m in members.iter().filter(|m| m.adt().is_some()) {
            if matches!(
                Solver::new(items, &[]).implements(m, &tr),
                moddil_sema::Answer::Yes(_)
            ) {
                self.vtable(m, &tr);
            }
        }
    }

    /// The fields of a value of `ty` dropped, as its destructor ends by doing: each one's
    /// glue, of whichever variant an enum holds (an instance's body drops them one by one,
    /// [`Mono::code`]).
    fn drop_fields(&mut self, ty: &Ty) {
        let items = self.mono.items();
        let ty = &items.plain(ty);
        let Ty::Adt(a, ..) = ty else { return };
        for v in 0..items.adts[*a].variants.len().max(1) {
            for field in items.field_types(ty, v.fit::<u32>()) {
                self.drop(&self.mono.concrete(&field, &[]));
            }
        }
    }

    /// A value of `ty` dropped: its type's drop glue, if it needs any. A `dyn` value is
    /// dropped by its vtable's glue, reached where it was made one.
    fn drop(&mut self, ty: &Ty) {
        if matches!(ty, Ty::Dyn(..)) || !self.mono.needs_drop(ty) {
            return;
        }
        self.called(&Code::Drop(ty.clone()));
    }
}

/// For a value whose type is given as `from` made a `to` (`Rvalue::Unsize`): the type the
/// `dyn` value holds, and the `dyn` type. `from` is the `Box`, `Rc` or `Weak` of the value
/// (`type.box.dyn.1`, `rc.dyn.1`), or the type a borrow made a `dyn` borrow points to. `None`
/// for what takes no vtable: an array as a slice, a `dyn` borrow as one of a supertrait.
fn unsized_as<'t>(items: &ItemTree, from: &'t Ty, to: &'t Ty) -> Option<(&'t Ty, &'t Ty)> {
    let owner = |a: AdtId| {
        [LangType::Box, LangType::Rc, LangType::Weak]
            .iter()
            .any(|&l| items.lang(l) == Some(a))
    };
    let (inner, of) = match (from, to) {
        (Ty::Adt(a, _, args), Ty::Adt(_, _, to)) if owner(*a) => (args.first()?, to.first()?),
        (from, Ty::Ref(_, to)) => (from, &**to),
        _ => return None,
    };
    (matches!(of, Ty::Dyn(..)) && !matches!(inner, Ty::Dyn(..))).then_some((inner, of))
}
