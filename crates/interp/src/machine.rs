//! The interpreter's loop: it runs the top frame's statements and terminators, using the frame
//! stack for memory, the dispatcher for types and calls, and the natives for built-in functions.

use moddil_cast::{Fit, Low};
use moddil_mir::{
    AggregateKind, Body, CatchOp, FnKind, Intrinsic, MemOp, Operand, Place, Projection, PtrOp,
    Rvalue, Statement, Terminator, TrapClass,
};
use moddil_sema::{Callee, ConstValue, Db, FileId, FnId, Item, LangType, Owner, Program, Ty};
use moddil_syntax::TextRange;

use crate::calls::{CallPlan, plan};
use crate::dispatch::Dispatch;
use crate::natives::Natives;
use crate::ops;
use crate::sched::{Outcome, Scheduler};
use crate::stack::{DropCall, Frame, PendingDrop, Ret, Stack, Static};
use crate::value::{Pointer, Value};
use crate::{MAX_DEPTH, Observer, Stop, Trap};

/// The interpreter's state while it runs one function or test.
struct Machine<'a> {
    db: &'a dyn Db,
    program: Program,
    stack: Stack<'a>,
    dispatch: Dispatch<'a>,
    natives: Natives<'a>,
    /// The kernel instance the running task is in, by its tile's place in the image
    /// (`gpu.trap.2`): a kernel does not suspend, so until it ends, or traps.
    kernel_instance: Option<(i64, i64)>,
    /// For compile-time evaluation: the steps it may still take.
    fuel: Option<u64>,
    /// For a test with a time limit (`moddil test --timeout`): when it runs out, and the steps
    /// until the clock is next read.
    deadline: Option<(std::time::Instant, u32)>,
    /// The tasks and scopes (`task.sched.1`).
    sched: Scheduler,
    /// For each suspended task: the call it is suspended in, and where its result goes.
    pending: std::collections::HashMap<usize, (tasks::Pending, Ret)>,
    /// Whether the run's result is given as it is, its borrows not yet shown: for a const
    /// frozen when compiling (`comptime.static.1`).
    raw_result: bool,
    /// Whether a trap in a callback C made ends the process (`ffi.native.2`).
    callbacks_end: bool,
    /// The run's hash seed (`coll.hash.2`), or `None` until a hash draws one from the OS.
    hash_seed: Option<u64>,
    /// What a test run's properties are told (`test.property.5`).
    settings: &'static [i64],
    /// Whether it read a const whose value is being evaluated: its own, which has none.
    cyclic: bool,
    /// The tasks `os::task_tree_len` kept, until `os::task_tree_copy` (one task runs at a
    /// time).
    tree: Option<Vec<u8>>,
    /// Each task's stack of the allocators installed (`alloc.with.1`), innermost last: `None`
    /// for the default.
    allocs: std::collections::HashMap<usize, Vec<Option<Value>>>,
    /// Each task's trace of the error it is raising (`err.trace.1`), last, after those an
    /// `errdefer` block set aside.
    traces: std::collections::HashMap<usize, Vec<crate::ErrorTrace>>,
    /// Each task's suppressed errors (`err.suppressed.1`), by trace as `traces` has them: each a
    /// value kept on the heap, and its type.
    sup_values: std::collections::HashMap<usize, Vec<Vec<Suppressed>>>,
    /// The destructors of what the running step leaves to nobody, which run as it ends: in the
    /// frame it is in, before that goes on or unwinds.
    left: Vec<DropCall>,
    /// Those of what nobody will take of a task that has ended, which it runs before another
    /// task does, by its number.
    ending: std::collections::HashMap<usize, Vec<DropCall>>,
    /// Each task's running `catch` arms' suppressed errors, innermost last.
    caught: std::collections::HashMap<usize, Vec<Vec<Suppressed>>>,
    /// Each task's running `catch` arms' errors' notes (`err.trace.1`), innermost last.
    caught_notes: std::collections::HashMap<usize, Vec<Vec<String>>>,
    /// Each task's stack of loggers (`obs.log.2`), innermost last.
    loggers: std::collections::HashMap<usize, Vec<Value>>,
    /// Each task's stack of tracers (`obs.span.2`), innermost last.
    tracers: std::collections::HashMap<usize, Vec<Value>>,
    /// The spans each task is in (`obs.span.1`), innermost last: each one's number, and its
    /// name, which the one the task was started in has none of here.
    spans: std::collections::HashMap<usize, Vec<(i64, Option<String>)>>,
    /// How many spans the run has begun: the last one's number.
    spans_begun: i64,
    /// The tasks a tracer was told the beginning of (`obs.span.5`), and is to be told the end.
    told: std::collections::HashSet<usize>,
    /// Each task's stack of meters (`obs.metric.2`), innermost last.
    meters: std::collections::HashMap<usize, Vec<Value>>,
    /// The trace each task is in (`obs.trace.1`): its number's two halves.
    trace_ids: std::collections::HashMap<usize, [i64; 2]>,
    /// How many halves of a trace's number the run has made.
    traces_made: u64,
    /// The bodies run so far: asking the database for one costs more than most calls do.
    bodies: std::cell::RefCell<std::collections::HashMap<Item, &'a Body>>,
    /// For compile-time evaluation: a function reached that not every build was checked for
    /// ([`Stop::PerBuild`]).
    per_build: std::cell::Cell<Option<FnId>>,
    /// The bodies of the anonymous impls' methods called through `dyn` whose trait's method
    /// has contracts ([`Machine::thunk`]).
    thunks: std::cell::RefCell<std::collections::HashMap<moddil_mir::Code, &'a Body>>,
    /// What each call run so far runs ([`moddil_mir::Mono::call`]), by where its callee is in
    /// its body (which lives as long as the machine) and the type arguments of the frame that
    /// made it: resolving one costs more than most calls do.
    calls: std::collections::HashMap<usize, Vec<Resolved>>,
}

/// What a call runs in a frame with these type arguments.
type Resolved = (Vec<Ty>, std::rc::Rc<moddil_mir::Call>);

mod allocs;
mod ffi;
mod os;
mod tasks;

thread_local! {
    /// Whether this thread runs bodies without errors of a program that has some
    /// ([`with_sound_bodies`]).
    static SOUND_BODIES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `f`, run where the interpreter runs the bodies without errors of a program that has some: a
/// tag of the mod its literal is in, whose other code may use its fields before they are found
/// (`comptime.tag.fields.2`).
pub(crate) fn with_sound_bodies<R>(f: impl FnOnce() -> R) -> R {
    SOUND_BODIES.set(true);
    let r = f();
    SOUND_BODIES.set(false);
    r
}

/// The MIR of a function, test or closure of a checked program.
fn body<'db>(db: &'db dyn Db, owner: Owner<'db>) -> &'db Body {
    if SOUND_BODIES.get() {
        // Code with errors cannot run: what runs it is given up, without the panic hook's
        // report (a tag's or a length's code reaching it fails, `comptime.tag.fields.2`).
        return moddil_mir::mir_of_sound_body(db, owner)
            .as_ref()
            .unwrap_or_else(|| std::panic::resume_unwind(Box::new("code with errors")));
    }
    moddil_mir::mir_for(db, owner, *owner.program(db).target(db))
        .as_ref()
        .expect("the interpreter only runs files without errors")
}

/// The function `item` is, or is a closure of, if it is not compile-time code: no `const fn` or
/// const item, nor in a `const { }` block. Compile-time code reaches one through a trait.
fn runtime_fn(db: &dyn Db, program: Program, item: Item) -> Option<FnId> {
    let Item::Fn(f) = item.owner() else {
        return None;
    };
    let sig = &moddil_sema::item_tree(db, program).fns[f];
    // (The check of a struct's invariants is made from their text, which is read for its
    // conditions.)
    if sig.is_const || sig.name == "__holds" {
        return None;
    }
    if let Item::Closure(_, e) = item {
        let body = &moddil_sema::body(db, Owner::new(db, program, Item::Fn(f))).body;
        let e = moddil_sema::hir::ExprId::from_raw(la_arena::RawIdx::from_u32(e));
        let at = body.exprs[e].range;
        let compiled = body.exprs.iter().any(|(_, x)| {
            matches!(x.kind, moddil_sema::hir::ExprKind::ConstBlock(_))
                && x.range.start <= at.start
                && at.end <= x.range.end
        });
        if compiled {
            return None;
        }
    }
    Some(f)
}

/// How a run goes, beyond what it runs. The default is a test's or a const's: no type arguments,
/// no limit of steps, no OS, tasks first in, first out, and hash seed 0.
pub(crate) struct Run {
    /// The type arguments of what runs, for a generic item: a generic refinement's `holds`
    /// checking a literal (`refine.lit.1`).
    pub(crate) type_args: Vec<Ty>,
    /// For compile-time evaluation: the steps it may take.
    pub(crate) fuel: Option<u64>,
    /// For a test with a time limit: when it runs out.
    pub(crate) deadline: Option<std::time::Instant>,
    /// For a run with the OS, as `main`'s (`os.1`): the program's arguments.
    pub(crate) os: Option<Vec<String>>,
    /// The seed that picks the order its tasks run in (`task.runtime.1`): with 0, first in,
    /// first out.
    pub(crate) seed: u64,
    /// The hash seed that orders its maps (`coll.hash.2`): drawn from the OS if `None`.
    pub(crate) hash_seed: Option<u64>,
    /// What its properties are told, for a test (`test.property.5`).
    pub(crate) settings: &'static [i64],
    /// Whether its result is given as it is, its borrows not yet shown: for a const frozen
    /// when compiling (`comptime.static.1`).
    pub(crate) raw_result: bool,
    /// Whether a trap in a Moddil function C calls ends the process where it happens, as in
    /// native code (`ffi.native.2`): for a program's or a test's run. Otherwise C goes on,
    /// given zeros, and the trap is raised when the C call returns.
    pub(crate) callbacks_end: bool,
}

impl Default for Run {
    fn default() -> Self {
        Self {
            type_args: Vec::new(),
            fuel: None,
            deadline: None,
            os: None,
            seed: 0,
            hash_seed: Some(0),
            settings: &[],
            raw_result: false,
            callbacks_end: false,
        }
    }
}

/// Runs `item` of `program` with `args`, as `how` says, until it returns, fails or traps.
pub(crate) fn run(
    db: &dyn Db,
    program: Program,
    item: Item,
    args: &[Value],
    observer: Observer<'_>,
    how: Run,
) -> Result<Value, Stop> {
    let _word = crate::num::Word::of(program.target(db));
    Machine::new(db, program, item, args.to_vec(), how).run_to_end(observer)
}

/// Runs const item `item` (or a `const { }` block's item) as compiling does, for the instance
/// of type arguments `type_args`, and freezes its value (`comptime.static.1`): `Err` inside
/// names what in it cannot be static data.
pub(crate) fn run_frozen(
    db: &dyn Db,
    program: Program,
    item: Item,
    type_args: Vec<Ty>,
    fuel: Option<u64>,
) -> Result<Result<moddil_mir::FrozenValue, String>, Stop> {
    let how = Run {
        type_args,
        fuel,
        raw_result: true,
        ..Run::default()
    };
    let _in = Evaluating::enter(item, &how.type_args);
    let _word = crate::num::Word::of(program.target(db));
    let mut m = Machine::new(db, program, item, Vec::new(), how);
    let v = m.run_to_end(&mut |_, _, _| {})?;
    Ok(crate::frozen::freeze(&m.stack, &v))
}

thread_local! {
    /// The consts and `const { }` blocks being evaluated, each inside the one before it.
    static EVALUATING: std::cell::RefCell<Vec<(Item, Vec<Ty>)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// A const or a `const { }` block being evaluated, until this is dropped: one whose value
/// needs its own value has none, and evaluating it would not end.
struct Evaluating;

impl Evaluating {
    fn enter(item: Item, targs: &[Ty]) -> Evaluating {
        EVALUATING.with(|e| e.borrow_mut().push((item, targs.to_vec())));
        Evaluating
    }

    /// Whether `item` of type arguments `targs` is being evaluated.
    fn is(item: Item, targs: &[Ty]) -> bool {
        EVALUATING.with(|e| e.borrow().iter().any(|(i, t)| *i == item && t == targs))
    }
}

impl Drop for Evaluating {
    fn drop(&mut self) {
        EVALUATING.with(|e| {
            e.borrow_mut().pop();
        });
    }
}

impl<'a> Machine<'a> {
    /// A machine about to run `item` of `program` with `args`, as `how` says.
    fn new(db: &'a dyn Db, program: Program, item: Item, args: Vec<Value>, how: Run) -> Self {
        let Run {
            type_args,
            fuel,
            deadline,
            os,
            seed,
            hash_seed,
            settings,
            raw_result,
            callbacks_end,
        } = how;
        let items = moddil_sema::item_tree(db, program);
        let first = Frame::new(
            body(db, Owner::new(db, program, item)),
            args,
            type_args,
            Ret::Top,
        );
        let mut sched = Scheduler::new();
        if let Some(args) = os {
            sched.set_os(crate::sched::RunOs::new(args));
        }
        sched.set_seed(seed);
        Machine {
            db,
            program,
            stack: Stack::new(first, db, program),
            dispatch: Dispatch::new(db, program),
            natives: Natives::new(items),
            kernel_instance: None,
            fuel,
            deadline: deadline.map(|d| (d, 0)),
            sched,
            pending: std::collections::HashMap::new(),
            raw_result,
            callbacks_end,
            hash_seed,
            settings,
            cyclic: false,
            tree: None,
            allocs: std::collections::HashMap::new(),
            traces: std::collections::HashMap::new(),
            sup_values: std::collections::HashMap::new(),
            left: Vec::new(),
            ending: std::collections::HashMap::new(),
            caught: std::collections::HashMap::new(),
            caught_notes: std::collections::HashMap::new(),
            loggers: std::collections::HashMap::new(),
            tracers: std::collections::HashMap::new(),
            spans: std::collections::HashMap::new(),
            spans_begun: 0,
            told: std::collections::HashSet::new(),
            meters: std::collections::HashMap::new(),
            trace_ids: std::collections::HashMap::new(),
            traces_made: 0,
            bodies: std::cell::RefCell::default(),
            per_build: std::cell::Cell::new(None),
            thunks: std::cell::RefCell::default(),
            calls: std::collections::HashMap::new(),
        }
    }

    /// Error value `v` of type `of`, kept on the heap to be suppressed: its name, and what keeps
    /// it.
    fn keep_suppressed(&mut self, v: Value, of: Ty) -> (String, Suppressed) {
        let items = moddil_sema::item_tree(self.db, self.program);
        // Shown in full, as Moddil source, under an error that leaves a test.
        let name = self.stack.shown(v.clone()).render(items);
        let ty = match &v {
            Value::Adt { adt, .. } => {
                let n = items.adts[*adt].generics.params.len();
                items.adts[*adt].ty_with(*adt, vec![Ty::Error; n])
            }
            _ => Ty::Error,
        };
        let Value::Ref(ptr, _) = self.stack.alloc(v, None) else {
            unreachable!("the heap gives a pointer")
        };
        (name, Suppressed { ptr, ty, of })
    }

    /// The running task's traces and their suppressed values, a frame for each, made if none.
    fn frames(&mut self) -> (&mut Vec<crate::ErrorTrace>, &mut Vec<Vec<Suppressed>>) {
        let me = self.stack.current();
        let traces = self.traces.entry(me).or_default();
        if traces.is_empty() {
            traces.push(crate::ErrorTrace::default());
        }
        let values = self.sup_values.entry(me).or_default();
        while values.len() < traces.len() {
            values.push(Vec::new());
        }
        (traces, values)
    }

    /// Value `v` of type `t` is left to nobody: its destructors run as the running step ends.
    fn leave(&mut self, v: Value, t: &Ty) {
        self.left.extend(self.dispatch.drop_glue(v, t, true));
    }

    /// Frees the suppressed errors `gone`, left to nobody.
    fn drop_suppressed(&mut self, gone: Vec<Suppressed>) {
        for s in gone {
            let (v, ..) = self.stack.free(&s.ptr);
            self.leave(v, &s.of);
        }
    }

    /// Errors `kept` are suppressed with the error the running task raises: the one an
    /// `errdefer` block runs for, if one is running (`err.suppressed.1`).
    pub(crate) fn suppress(&mut self, kept: Vec<(String, Suppressed)>) {
        let (traces, values) = self.frames();
        let n = traces.len();
        let at = if n > 1 { n - 2 } else { 0 };
        for (name, s) in kept {
            traces[at].suppressed.push(name);
            values[at].push(s);
        }
    }

    /// A scope's error comes back to the running task: a trace of its own begins, with the
    /// errors suppressed with it (`err.suppressed.1`).
    fn scope_error(&mut self, kept: Vec<(String, Suppressed)>) {
        let (traces, values) = self.frames();
        let (names, kept): (Vec<String>, Vec<Suppressed>) = kept.into_iter().unzip();
        *traces.last_mut().expect("a trace") = crate::ErrorTrace {
            steps: Vec::new(),
            suppressed: names,
        };
        let gone = std::mem::replace(values.last_mut().expect("a frame"), kept);
        self.drop_suppressed(gone);
    }

    /// The error task `t` ended with goes on in the running task: with its trace and suppressed
    /// errors (`err.trace.1`).
    pub(crate) fn adopt_trace(&mut self, t: usize) {
        let traces = self
            .traces
            .remove(&t)
            .and_then(|mut f| f.pop())
            .unwrap_or_default();
        let values = self
            .sup_values
            .remove(&t)
            .and_then(|mut f| f.pop())
            .unwrap_or_default();
        let (mine, kept) = self.frames();
        *mine.last_mut().expect("a trace") = traces;
        let gone = std::mem::replace(kept.last_mut().expect("a frame"), values);
        self.drop_suppressed(gone);
    }

    /// Errors `kept` are suppressed with the running task's error itself (not an `errdefer`'s).
    fn suppress_here(&mut self, kept: Vec<(String, Suppressed)>) {
        let (traces, values) = self.frames();
        for (name, s) in kept {
            traces.last_mut().expect("a trace").suppressed.push(name);
            values.last_mut().expect("a frame").push(s);
        }
    }

    /// Task `t`'s trace, if it is left, goes.
    fn forget_trace(&mut self, t: usize) {
        self.traces.remove(&t);
        let gone: Vec<Suppressed> = self
            .sup_values
            .remove(&t)
            .into_iter()
            .flatten()
            .flatten()
            .collect();
        self.drop_suppressed(gone);
    }

    /// The `catch` arms' operation `op` (`err.suppressed.1`).
    pub(crate) fn catch_op(&mut self, op: CatchOp, values: &[Value]) -> Value {
        let me = self.stack.current();
        match op {
            // The arm takes the error's suppressed errors.
            CatchOp::Begin => {
                let (traces, frames) = self.frames();
                let notes: Vec<String> = traces
                    .last()
                    .expect("a trace")
                    .steps
                    .iter()
                    .filter_map(|s| s.note.clone())
                    .collect();
                let taken = std::mem::take(frames.last_mut().expect("a frame"));
                self.caught.entry(me).or_default().push(taken);
                self.caught_notes.entry(me).or_default().push(notes);
                Value::Unit
            }
            CatchOp::End => {
                let gone = self
                    .caught
                    .get_mut(&me)
                    .and_then(Vec::pop)
                    .unwrap_or_default();
                self.caught_notes.get_mut(&me).and_then(Vec::pop);
                self.drop_suppressed(gone);
                Value::Unit
            }
            CatchOp::NoteCount => {
                let of = match &values[0] {
                    Value::Ref(p, _) | Value::Dyn(p, ..) => Some(p),
                    _ => None,
                };
                let kept = of.is_some_and(|p| {
                    self.caught
                        .get(&me)
                        .is_some_and(|f| f.iter().flatten().any(|s| s.ptr == *p))
                });
                let n = if kept {
                    0
                } else {
                    self.caught_notes
                        .get(&me)
                        .and_then(|c| c.last())
                        .map_or(0, Vec::len)
                };
                Value::Int(n.fit::<i64>())
            }
            CatchOp::NoteAt => {
                let i = values[0].as_int().low::<usize>();
                let n = &self.caught_notes[&me].last().expect("a `catch` arm")[i];
                Value::Str(n.as_str().into())
            }
            CatchOp::SuppressedCount => {
                let frames = self.caught.get(&me);
                // A suppressed error itself has none.
                let of = match &values[0] {
                    Value::Ref(p, _) | Value::Dyn(p, ..) => Some(p),
                    _ => None,
                };
                let kept = of.is_some_and(|p| {
                    frames.is_some_and(|f| f.iter().flatten().any(|s| s.ptr == *p))
                });
                let n = if kept {
                    0
                } else {
                    frames.and_then(|c| c.last()).map_or(0, Vec::len)
                };
                Value::Int(n.fit::<i64>())
            }
            CatchOp::SuppressedAt => {
                let i = values[0].as_int().low::<usize>();
                let s = &self.caught[&me].last().expect("a `catch` arm")[i];
                Value::Dyn(s.ptr.clone(), false, Box::new(s.ty.clone()))
            }
        }
    }

    /// Steps until the run (or the callback C made, `ffi.native.2`) ends, or the fuel or the
    /// time runs out.
    fn run_to_end(&mut self, observer: Observer<'_>) -> Result<Value, Stop> {
        loop {
            // The clock is read every so many steps: reading it costs more than a step.
            if let Some((at, until_read)) = &mut self.deadline {
                if *until_read == 0 {
                    if std::time::Instant::now() >= *at {
                        return Err(Stop::TimedOut);
                    }
                    *until_read = 4096;
                }
                *until_read -= 1;
            }
            if let Some(f) = &mut self.fuel {
                if *f == 0 {
                    let trap = self.trap(TrapClass::OutOfFuel, None, Vec::new());
                    return Err(Stop::Trap(trap));
                }
                *f -= 1;
                if let Some(f) = self.per_build.get() {
                    let name = moddil_sema::item_tree(self.db, self.program).fns[f]
                        .name
                        .clone();
                    return Err(Stop::PerBuild(name));
                }
            }
            if let Some(done) = self.step(observer) {
                return done;
            }
        }
    }

    /// The MIR of `item` of the program.
    fn body(&self, item: Item) -> &'a Body {
        if let Some(found) = self.bodies.borrow().get(&item) {
            return found;
        }
        let found = body(self.db, Owner::new(self.db, self.program, item));
        if self.fuel.is_some()
            && !found.targets.is_empty()
            && let Some(f) = runtime_fn(self.db, self.program, item)
        {
            self.per_build.set(Some(f));
        }
        self.bodies.borrow_mut().insert(item, found);
        found
    }

    /// The body a vtable calls for method `k` of the anonymous impl type `ty`
    /// ([`moddil_mir::Code::AnonThunk`]). It is kept for as long as the process runs: a frame
    /// borrows its body, and there is one for each such method of the program.
    fn thunk(&self, ty: Ty, k: usize) -> &'a Body {
        self.vtable_body(moddil_mir::Code::AnonThunk(ty, k))
    }

    /// The body a vtable holds as `code`, which is no item's: an anonymous impl's method's
    /// ([`moddil_mir::Code::AnonThunk`]) or a refinement's ([`moddil_mir::Code::KeptThunk`]);
    /// or what C calls a function through ([`moddil_mir::Code::FromC`]).
    fn vtable_body(&self, code: moddil_mir::Code) -> &'a Body {
        if let Some(found) = self.thunks.borrow().get(&code) {
            return found;
        }
        let made = (self.dispatch.mono().code(&code)).expect("a program with no errors");
        let found: &'a Body = Box::leak(Box::new((*made).clone()));
        self.thunks.borrow_mut().insert(code, found);
        found
    }

    /// Runs one statement, terminator or destructor call; the result once the run has ended.
    fn step(&mut self, observer: Observer<'_>) -> Option<Result<Value, Stop>> {
        if self.stack.depth() == 0 {
            return self.ending();
        }
        // Running the destructors of a `Drop` terminator, one call at a time.
        match self.stack.pending_drop() {
            PendingDrop::None => {}
            PendingDrop::Finished => return None,
            PendingDrop::Call(call) => return self.destroy(call),
        }
        match self.stack.next_statement() {
            Some(s) => match self.statement(s, observer) {
                Some(Stop::Trap(t)) => self.isolate(t, false).map(Err),
                other => other.map(Err),
            },
            None => match self.terminator(self.stack.terminator()) {
                Some(Err(Stop::Trap(t))) => self.isolate(t, true).map(Err),
                other => other,
            },
        }
    }

    /// Calls a destructor, from the running task's top frame, or from none once it has ended.
    fn destroy(&mut self, (f, type_args, v): DropCall) -> Option<Result<Value, Stop>> {
        if let FnKind::Intrinsic(which) = self.dispatch.mono().kind(f) {
            self.native_drop(which, &type_args, &v);
            return None;
        }
        if self.stack.depth() >= MAX_DEPTH {
            let trap = self.trap(TrapClass::StackOverflow, None, Vec::new());
            return Some(Err(Stop::Trap(trap)));
        }
        let code = self.body(Item::Fn(f));
        self.stack
            .push(Frame::new(code, vec![v], type_args, Ret::Drop));
        None
    }

    fn statement(&mut self, s: &Statement, observer: Observer<'_>) -> Option<Stop> {
        match s {
            Statement::Suppressed(e) => {
                let v = self.stack.operand(e);
                let of = match e {
                    Operand::Copy(p) | Operand::Move(p) => {
                        let items = self.dispatch.items();
                        self.concrete(&self.stack.body().place_ty(items, p))
                    }
                    Operand::Const(_) => Ty::Unit,
                };
                let kept = self.keep_suppressed(v, of);
                self.suppress(vec![kept]);
            }
            Statement::Trace { step, range, note } => {
                use moddil_mir::TraceStep as S;
                let file = self.stack.body().src.file().unwrap_or(FileId::new(0));
                // The note's text: a `&str`, shown as Moddil source, without its quotes.
                let text = note.as_ref().map(|n| {
                    let v = self.stack.operand(n);
                    let shown = self
                        .stack
                        .shown(v)
                        .render(moddil_sema::item_tree(self.db, self.program));
                    shown
                        .strip_prefix('"')
                        .and_then(|s| s.strip_suffix('"'))
                        .unwrap_or(&shown)
                        .to_string()
                });
                // The task's traces: the one of its error last, those set aside before it; and
                // their suppressed errors, which go with them.
                let (traces, values) = self.frames();
                let mut gone = Vec::new();
                match step {
                    S::Enter => {
                        traces.push(crate::ErrorTrace::default());
                        values.push(Vec::new());
                    }
                    S::Leave => {
                        if traces.len() > 1 {
                            traces.pop();
                            gone = values.pop().unwrap_or_default();
                        }
                    }
                    S::Clear => {
                        *traces.last_mut().expect("a trace") = Default::default();
                        gone = std::mem::take(values.last_mut().expect("a frame"));
                    }
                    S::Raise | S::Pass => {
                        let trace = traces.last_mut().expect("a trace");
                        if *step == S::Raise {
                            *trace = Default::default();
                            gone = std::mem::take(values.last_mut().expect("a frame"));
                        }
                        trace.steps.push(crate::TraceStep {
                            file,
                            range: *range,
                            note: text,
                        });
                    }
                }
                self.drop_suppressed(gone);
                let left = std::mem::take(&mut self.left);
                self.stack.drops_here(left);
            }
            Statement::Assign(place, r) => {
                let v = self.rvalue(r);
                // A const whose value needs its own: evaluating it would not end.
                if self.cyclic {
                    let t = self.trap(TrapClass::StackOverflow, None, Vec::new());
                    return Some(Stop::Trap(t));
                }
                self.stack.write(place, v);
            }
            Statement::Assert {
                cond,
                expected,
                trap,
                range,
                parts,
            } => {
                if self.stack.operand(cond) != Value::Bool(*expected) {
                    let parts = parts
                        .iter()
                        .map(|p| {
                            let evaluated = *self.stack.local(p.evaluated) == Value::Bool(true);
                            let value =
                                evaluated.then(|| self.stack.shown(self.stack.read(&p.value)));
                            (p.range, value)
                        })
                        .collect();
                    return Some(Stop::Trap(self.trap(*trap, Some(*range), parts)));
                }
            }
            Statement::Observe { range, value } => {
                let v = self.stack.shown(self.stack.operand(value));
                observer(
                    self.stack.body().src.file().unwrap_or(FileId::new(0)),
                    *range,
                    v,
                );
            }
            // A mark runs nothing: its call was not run (`Machine::terminator`). Where the
            // proven checks are kept to be checked, it is one of them.
            Statement::Assume { cond, range, .. } => {
                if moddil_mir::verifying() && self.stack.operand(cond) != Value::Bool(true) {
                    let trap = self.trap(TrapClass::Proven, Some(*range), Vec::new());
                    return Some(Stop::Trap(trap));
                }
            }
            Statement::Read(_)
            | Statement::StorageDead(_)
            | Statement::AllocTaint { .. }
            | Statement::Destructure(_) => {}
        }
        None
    }

    fn terminator(&mut self, t: &'a Terminator) -> Option<Result<Value, Stop>> {
        match t {
            Terminator::Goto(to) => self.stack.goto(to.index()),
            Terminator::SwitchBool { cond, then, else_ } => {
                let to = if self.stack.operand(cond) == Value::Bool(true) {
                    then
                } else {
                    else_
                };
                self.stack.goto(to.index());
            }
            Terminator::Call {
                callee,
                args,
                dest,
                target,
                on_error,
                range,
                ..
            } => {
                // A mark's call is made for the mark alone, which runs nothing
                // (`moddil_mir`: marks).
                if !moddil_mir::verifying() && self.stack.body().mark_reads(dest, *target) {
                    self.stack.goto(target.index());
                    return None;
                }
                if self.stack.depth() >= MAX_DEPTH {
                    let trap = self.trap(TrapClass::StackOverflow, Some(*range), Vec::new());
                    return Some(Err(Stop::Trap(trap)));
                }
                let values: Vec<Value> = args.iter().map(|a| self.stack.take(a)).collect();
                let dest = self.stack.resolve(dest);
                let on_error = on_error
                    .as_ref()
                    .map(|(p, b)| (self.stack.resolve(p), b.index()));
                let ret = Ret::To(dest.clone(), target.index(), on_error);
                return self
                    .call(callee, values, &dest, target.index(), ret, *range)
                    .map(Err);
            }
            Terminator::Select {
                arms,
                chosen,
                target,
                range,
            } => {
                return self.select(arms, chosen, target.index(), *range).map(Err);
            }
            Terminator::Drop {
                place,
                target,
                glue_only,
            } => {
                // The place holds a value: the body's drops are elaborated.
                let ptr = self.stack.resolve(place);
                let v = self.stack.load(&ptr);
                self.stack.store(&ptr, Value::Empty);
                debug_assert!(
                    !matches!(v, Value::Empty) || place.is_indirect(),
                    "a drop of {place:?}, which holds no value, in `{}`",
                    self.stack.body().name
                );
                // A value holding nothing to drop (a number, a borrow) needs no type.
                let calls = if v.holds_nothing_to_drop() || self.dispatch.drops_nothing(&v) {
                    Vec::new()
                } else {
                    let items = self.dispatch.items();
                    let ty = self.concrete(&self.stack.body().place_ty(items, place));
                    self.dispatch.drop_glue(v, &ty, !glue_only)
                };
                self.stack.start_drops(calls, target.index());
            }
            Terminator::Return => {
                let value = self.stack.result();
                // A callback's result goes back to C (`ffi.native.2`).
                if self.stack.at_callback() {
                    self.stack.pop();
                    return Some(Ok(value));
                }
                if self.stack.at_root() {
                    // As it is, for freezing what it points to (`comptime.static.1`).
                    if self.raw_result {
                        return Some(Ok(value));
                    }
                    // Show borrows while what they point to still exists.
                    return Some(Ok(self.stack.shown(value)));
                }
                match self.stack.pop() {
                    Ret::To(dest, target, _) => {
                        self.stack.store(&dest, value);
                        self.stack.goto(target);
                    }
                    Ret::Buf(at, target, owner, size, align) => {
                        self.buf_allocated(&at, *owner, (size, align), value);
                        self.stack.goto(target);
                    }
                    Ret::TryBuf(at, target, owner, layout, n, dest) => {
                        let made = !matches!(value, Value::Foreign(0));
                        if made {
                            self.buf_allocated(&at, *owner, layout, value);
                            self.buf_room(&at, n);
                        }
                        self.stack.store(&dest, Value::Bool(made));
                        self.stack.goto(target);
                    }
                    Ret::Task => {
                        return self.task_ends(Outcome::Value(value)).map(Err);
                    }
                    // The tracer was told: the task ends as it was to.
                    Ret::Ended(outcome) => {
                        return self.task_ended(*outcome).map(Err);
                    }
                    Ret::Drop | Ret::Top | Ret::Callback => {}
                }
            }
            Terminator::Fail(e) => {
                let error = self.stack.operand(e);
                if self.stack.at_root() {
                    return Some(Err(Stop::Failed {
                        file: self.stack.body().src.file().unwrap_or(FileId::new(0)),
                        range: self.stack.terminator_span(),
                        error: self.stack.shown(error),
                        trace: self
                            .traces
                            .remove(&self.stack.current())
                            .and_then(|mut t| t.pop())
                            .unwrap_or_default()
                            .into(),
                    }));
                }
                match self.stack.pop() {
                    Ret::To(_, _, Some((err, target))) => {
                        self.stack.store(&err, error);
                        self.stack.goto(target);
                    }
                    Ret::Task => {
                        return self.task_ends(Outcome::Error(error)).map(Err);
                    }
                    _ => unreachable!("a checked program handles every error"),
                }
            }
            Terminator::Trap(class, reason) => {
                let mut t = self.trap(*class, None, Vec::new());
                t.reason = Some(reason.clone());
                return Some(Err(Stop::Trap(t)));
            }
            Terminator::Resume => return self.resume().map(Err),
            // `escape v` (`expr.escape.1`): the value into the function's slot, and this frame
            // unwinds; the function's last cleanup finds it there and returns it.
            Terminator::Escape { slot, value } => {
                let v = self.stack.operand(value);
                let ptr = self.stack.resolve(slot);
                // The first `escape` of a scope's tasks wins (`expr.escape.3`).
                if !matches!(self.stack.load(&ptr), Value::Adt { variant: 1, .. }) {
                    self.stack.store(&ptr, v);
                }
                self.stack.unwind_top(true);
            }
            Terminator::Unreachable => unreachable!("MIR reached an unreachable block"),
        }
        None
    }

    /// What a call of `callee`, of the running frame's body, runs: found once for the frame's
    /// type arguments.
    fn resolved(&mut self, callee: &'a Callee) -> std::rc::Rc<moddil_mir::Call> {
        let targs = self.stack.type_args();
        let known = self
            .calls
            .entry(std::ptr::from_ref(callee) as usize)
            .or_default();
        if let Some((_, call)) = known.iter().find(|(of, _)| of == targs) {
            return call.clone();
        }
        let call = self.dispatch.mono().call(callee, targs);
        known.push((targs.to_vec(), call.clone()));
        call
    }

    /// Calls `callee` with `values`: pushes the frame it runs in, or, for a built-in function or
    /// a copy, stores the result at `dest` and continues at `target`.
    fn call(
        &mut self,
        callee: &'a Callee,
        values: Vec<Value>,
        dest: &Pointer,
        target: usize,
        ret: Ret,
        range: TextRange,
    ) -> Option<Stop> {
        let what = self.resolved(callee);
        let result = match plan(&what, values, &self.stack, self.dispatch.mono()) {
            CallPlan::Closure {
                instance,
                args,
                back,
            } => {
                let code = self.body(instance.item);
                let mut frame = Frame::new(code, args, instance.targs, ret);
                frame.write_back = back;
                self.stack.push(frame);
                return None;
            }
            CallPlan::Foreign(f, values) => {
                // A C function (`ffi.extern.1`).
                match self.c_call(f, &values) {
                    Ok(v) => v,
                    // A callback C made trapped (`ffi.native.2`).
                    Err(ffi::CallStop::Stopped(stop)) => return Some(stop),
                    Err(ffi::CallStop::Failed(why)) => {
                        eprintln!("moddil: calling C: {why}");
                        let t = self.trap(TrapClass::Unimplemented, Some(range), Vec::new());
                        return Some(Stop::Trap(t));
                    }
                }
            }
            // A stub mod's function without a body (`mod.stub.1`).
            CallPlan::Stub => {
                let t = self.trap(TrapClass::Unimplemented, Some(range), Vec::new());
                return Some(Stop::Trap(t));
            }
            CallPlan::Fn(instance, values) => {
                let code = self.body(instance.item);
                self.stack
                    .push(Frame::new(code, values, instance.targs, ret));
                return None;
            }
            CallPlan::Thunk(ty, k, values) => {
                let code = self.thunk(ty, k);
                self.stack.push(Frame::new(code, values, Vec::new(), ret));
                return None;
            }
            CallPlan::Kept(code, values) => {
                let code = self.vtable_body(code);
                self.stack.push(Frame::new(code, values, Vec::new(), ret));
                return None;
            }
            CallPlan::Intrinsic(which, values, type_args) => {
                // Compile-time code's error (`comptime.error.1`): a trap that says where.
                if which == Intrinsic::Mem(MemOp::CompileError) {
                    let mut t = self.trap(TrapClass::Unreachable, Some(range), Vec::new());
                    t.reason = match self.stack.deref(&values[0]) {
                        Value::Str(s) => Some(s.to_string()),
                        _ => None,
                    };
                    t.at = Some((values[1].as_int(), values[2].as_int()));
                    return Some(Stop::Trap(t));
                }
                // The prelude's tasks, scopes and channels (`task.scope.1`), which the
                // scheduler runs, and the runtime's other operations.
                if let Intrinsic::Runtime(op) = which {
                    return self.task_call(op, &type_args, &values, ret, range);
                }
                // A value dropped where it is (`core.ptr.1`): its destructors run, then the
                // call returns.
                if which == Intrinsic::Ptr(PtrOp::DropInPlace) {
                    let Value::Ref(p, _) = &values[0] else {
                        unreachable!("a pointer")
                    };
                    // An `Rc<dyn Trait>`'s value is dropped as its own type.
                    let (v, t) = match self.stack.peek(p) {
                        Value::Typed(o) => *o,
                        v => (v, type_args[0].clone()),
                    };
                    self.stack.store(p, Value::Empty);
                    let calls = self.dispatch.drop_glue(v, &t, true);
                    self.stack.store(dest, Value::Unit);
                    self.stack.start_drops(calls, target);
                    return None;
                }
                // Memory an installed allocator gave, freed: it goes back to that allocator
                // (`alloc.keep.1`), then the call returns.
                if which == Intrinsic::Ffi(moddil_mir::FfiOp::FreeRaw)
                    && let Value::Ref(p, _) = &values[0]
                    && self.stack.heap_owner(p).is_some()
                {
                    let (_, owner, _) = self.stack.free(p);
                    let rec = owner.expect("its allocator's record");
                    let items = self.dispatch.items();
                    let free = (moddil_mir::Helper::FreeBy.func(items))
                        .expect("the prelude's `__free_by`");
                    self.stack.store(dest, Value::Unit);
                    self.stack
                        .start_drops(vec![(free, Vec::new(), *rec)], target);
                    return None;
                }
                match self
                    .natives
                    .call(which, &values, &type_args, &mut self.stack)
                {
                    Ok(v) if self.buf_allocs(which, &values, &type_args, &v, (dest, target)) => {
                        return None;
                    }
                    Ok(v) => v,
                    Err(class) => {
                        return Some(Stop::Trap(self.trap(class, Some(range), Vec::new())));
                    }
                }
            }
            CallPlan::Copy(v) => v,
            // A C function through a `fn` value (`type.fnptr.1`).
            CallPlan::CFn(addr, params, ret, values) => {
                match self.c_call_at(addr as *const u8, &params, &ret, &values, None) {
                    Ok(v) => v,
                    Err(ffi::CallStop::Stopped(stop)) => return Some(stop),
                    Err(ffi::CallStop::Failed(why)) => {
                        eprintln!("moddil: calling C: {why}");
                        let t = self.trap(TrapClass::Unimplemented, Some(range), Vec::new());
                        return Some(Stop::Trap(t));
                    }
                }
            }
        };
        self.stack.store(dest, result);
        self.stack.goto(target);
        None
    }

    /// The run's hash seed (`coll.hash.2`): drawn from the OS the first time it is asked for,
    /// for a run given none.
    fn run_hash_seed(&mut self) -> u64 {
        *self
            .hash_seed
            .get_or_insert_with(|| moddil_host::random().cast_unsigned() & !(1 << 63))
    }

    /// The value of const item `f` for the instance of type arguments `targs`, computed in the
    /// run, where it is used (`comptime.static.1`): under the run's hash seed. It was checked
    /// when compiling, so it does not fail, unless it is one whose value needs its own.
    fn const_value(&mut self, f: FnId, targs: Vec<Ty>) -> Value {
        let _in = Evaluating::enter(Item::Fn(f), &targs);
        let how = Run {
            type_args: targs,
            hash_seed: Some(self.run_hash_seed()),
            ..Run::default()
        };
        run(
            self.db,
            self.program,
            Item::Fn(f),
            &[],
            &mut |_, _, _| {},
            how,
        )
        .unwrap_or_else(|_| {
            self.cyclic = true;
            Value::Unit
        })
    }

    /// `ty` as the top frame runs it.
    fn concrete(&self, ty: &Ty) -> Ty {
        self.dispatch.mono().concrete(ty, self.stack.type_args())
    }

    fn rvalue(&mut self, r: &Rvalue) -> Value {
        match r {
            // A function's address as a C function pointer (`type.fnptr.1`).
            Rvalue::FnPtr(f) => self.fn_ptr(*f),
            // A const's value, computed once (it was checked when compiling).
            // A `const { }` block's value, computed when compiling (`comptime.block.2`).
            // One for each instance of a generic function: its type arguments, the frame's.
            Rvalue::StaticBlock(item) => {
                let targs = self.stack.type_args().to_vec();
                let n = self.stack.block_static(*item, targs.clone());
                if let Some(r) = self.stack.static_ref(n) {
                    return r;
                }
                if Evaluating::is(*item, &targs) {
                    self.cyclic = true;
                    return Value::Unit;
                }
                let fv = crate::frozen_instance(self.db, self.program, *item, targs)
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or_else(|| unreachable!("a block evaluated when compiling"));
                let v = crate::frozen::thaw(&mut self.stack, &fv);
                self.stack.set_static(n, v);
                self.stack.static_ref(n).expect("just set")
            }
            // A generic or trait's const: one for each instance, its type arguments made
            // concrete and a trait's const found for its type (`comptime.static.1`).
            Rvalue::StaticRef(callee) if !matches!(callee, Callee::Fn { args, .. } if args.is_empty()) =>
            {
                let (f, targs) = self
                    .dispatch
                    .mono()
                    .constant(callee, self.stack.type_args())
                    .expect("a const of the type");
                let n = self.stack.block_static(Item::Fn(f), targs.clone());
                if let Some(r) = self.stack.static_ref(n) {
                    return r;
                }
                if Evaluating::is(Item::Fn(f), &targs) {
                    self.cyclic = true;
                    return Value::Unit;
                }
                let v =
                    match crate::frozen_instance(self.db, self.program, Item::Fn(f), targs.clone())
                    {
                        Ok(Ok(fv)) => crate::frozen::thaw(&mut self.stack, &fv),
                        // A value static data cannot hold: computed here, once.
                        _ => self.const_value(f, targs),
                    };
                self.stack.set_static(n, v);
                self.stack.static_ref(n).expect("just set")
            }
            Rvalue::StaticRef(callee) => {
                let f = &callee.func();
                if let Some(r) = self.stack.static_ref(Static::of(*f)) {
                    return r;
                }
                if Evaluating::is(Item::Fn(*f), &[]) {
                    self.cyclic = true;
                    return Value::Unit;
                }
                // Frozen when compiling (`comptime.static.1`): the same value, and what it
                // points to on the heap.
                if self.dispatch.items().is_frozen_const(*f)
                    && let Ok(Ok(fv)) = crate::frozen(self.db, self.program, *f)
                {
                    let v = crate::frozen::thaw(&mut self.stack, &fv);
                    self.stack.set_static(Static::of(*f), v);
                    return self.stack.static_ref(Static::of(*f)).expect("set");
                }
                let v = self.const_value(*f, Vec::new());
                self.stack.set_static(Static::of(*f), v);
                self.stack.static_ref(Static::of(*f)).expect("just set")
            }
            Rvalue::Use(a) => self.stack.take(a),
            Rvalue::Unary(op, a) => ops::unary(*op, self.stack.operand(a)),
            Rvalue::NegOverflows(a) => Value::Bool(ops::neg_overflows(&self.stack.operand(a))),
            Rvalue::Overflows(op, a, b) => Value::Bool(ops::overflows(
                *op,
                &self.stack.operand(a),
                &self.stack.operand(b),
            )),
            Rvalue::Binary(op, a, b) => {
                ops::binary(*op, self.stack.operand(a), self.stack.operand(b))
            }
            Rvalue::Aggregate(kind, ops) => {
                let fields: Vec<Value> = ops.iter().map(|o| self.stack.take(o)).collect();
                match kind {
                    AggregateKind::Tuple => Value::Tuple(fields),
                    AggregateKind::Array => Value::Array(fields),
                    AggregateKind::Adt { adt, variant, .. } => Value::Adt {
                        adt: *adt,
                        variant: *variant,
                        fields,
                    },
                    AggregateKind::Closure(_) => Value::Closure(fields),
                }
            }
            // The tag, and the lengths below, read in place: copying the value to read them
            // would make each index of a `Vec` cost its length.
            Rvalue::ErrorIs(p, of) => {
                let items = self.dispatch.items();
                let of = self.concrete(of);
                Value::Bool(match self.concrete(&self.stack.body().place_ty(items, p)) {
                    Ty::Errors(members) => {
                        let k = self.stack.read(p).member(items, members.iter());
                        k.is_some_and(|k| members[k] == of)
                    }
                    one => one == of,
                })
            }
            Rvalue::Discriminant(p) => match self.stack.tag_of(p) {
                Some((_, variant)) => Value::Int(i64::from(variant)),
                None => unreachable!("the discriminant of {:?}", self.stack.read(p)),
            },
            Rvalue::Ref(m, p) => {
                let base = match p.projection.last() {
                    Some(Projection::Deref) => Some(Place {
                        local: p.local,
                        projection: p.projection[..p.projection.len() - 1].to_vec(),
                    }),
                    _ => None,
                };
                let Some(base) = base else {
                    return Value::Ref(self.stack.resolve(p), *m);
                };
                match self.stack.read(&base) {
                    // A text borrow is a value of its own, so a reborrow of it (`&*r`, reached
                    // through a borrow of a borrow) is the same value.
                    s @ Value::Str(_) => s,
                    // A borrow of what a `dyn` borrow points to is one too.
                    Value::Dyn(_, _, t) => Value::Dyn(self.stack.resolve(p), *m, t),
                    _ => Value::Ref(self.stack.resolve(p), *m),
                }
            }
            Rvalue::Repeat(a, n) => {
                let v = self.stack.take(a);
                Value::Array(vec![v; self.dispatch.length(n, self.stack.type_args())])
            }
            // A const parameter's value (`generic.const.5`).
            Rvalue::ConstArg(n) => match self.dispatch.mono().concrete(n, self.stack.type_args()) {
                Ty::Value(v) => const_value(&v),
                _ => Value::Int(self.dispatch.length(n, self.stack.type_args()).fit::<i64>()),
            },
            Rvalue::Len(p) => Value::Int(self.stack.len_of(p).fit::<i64>()),
            Rvalue::Holds(_) => unreachable!("a `Holds` drop elaboration left"),
            Rvalue::SpanOk(a, b, p) => {
                let (a, b) = (
                    self.stack.operand(a).as_int(),
                    self.stack.operand(b).as_int(),
                );
                let n = self.stack.len_of(p).fit::<i64>();
                Value::Bool(0 <= a && a <= b && b <= n)
            }
            Rvalue::InBounds(i, p) => {
                let i = self.stack.operand(i).as_int();
                Value::Bool(i >= 0 && i.low::<usize>() < self.stack.len_of(p))
            }
            // A number as a wider type (`num.widen.1`): exact, so `checked_to` gives it.
            Rvalue::Widen(a, to) => {
                let v = self.stack.operand(a);
                crate::num::convert(moddil_mir::ConvertOp::CheckedTo, &v, to)
                    .expect("a widening is exact")
            }
            // An array borrow is a slice borrow as it is.
            Rvalue::Unsize(a, from) if matches!(self.concrete(from), Ty::Array(..)) => {
                self.stack.take(a)
            }
            // `Box<T>` as `Box<dyn Trait>`: its value keeps its type (`type.box.dyn.1`).
            Rvalue::Unsize(a, from) if matches!(self.concrete(from), Ty::Adt(b, ..) if Some(b) == self.dispatch.items().lang(LangType::Box)) =>
            {
                let Ty::Adt(_, _, args) = self.concrete(from) else {
                    unreachable!()
                };
                let inner = args[0].clone();
                match self.stack.take(a) {
                    Value::Adt {
                        adt,
                        variant,
                        mut fields,
                    } => {
                        if let Some(Value::Buf(_, xs)) = fields.first_mut() {
                            for x in xs.iter_mut() {
                                if !matches!(x, Value::Owned(..)) {
                                    let v = std::mem::replace(x, Value::Empty);
                                    *x = Value::Owned(Box::new((v, inner.clone())));
                                }
                            }
                        }
                        Value::Adt {
                            adt,
                            variant,
                            fields,
                        }
                    }
                    other => unreachable!("a box: {other:?}"),
                }
            }
            // `Rc<T>` or `Weak<T>` as one of a `dyn Trait` (`rc.dyn.1`): the shared value keeps
            // its type where it is, as a box's does, for every owner.
            Rvalue::Unsize(a, from)
                if matches!(self.concrete(from), Ty::Adt(b, ..)
                    if [LangType::Rc, LangType::Weak].iter().any(|&n| Some(b) == self.dispatch.items().lang(n))) =>
            {
                let Ty::Adt(_, _, args) = self.concrete(from) else {
                    unreachable!()
                };
                let inner = args[0].clone();
                let v = self.stack.take(a);
                if let Value::Adt { fields, .. } = &v
                    && let Some(Value::Ref(p, _)) = fields.first()
                    && let Value::Adt {
                        adt,
                        variant,
                        mut fields,
                    } = self.stack.load(p)
                    && let Some(last) = fields.last_mut()
                    && !matches!(last, Value::Typed(..) | Value::Empty)
                {
                    let x = std::mem::replace(last, Value::Empty);
                    *last = Value::Typed(Box::new((x, inner)));
                    self.stack.store(
                        p,
                        Value::Adt {
                            adt,
                            variant,
                            fields,
                        },
                    );
                }
                v
            }
            Rvalue::Unsize(a, from) => {
                let from = self.concrete(from);
                match self.stack.take(a) {
                    Value::Ref(ptr, m) => Value::Dyn(ptr, m, Box::new(from)),
                    v @ Value::Dyn(..) => v,
                    other => unreachable!("a `dyn` borrow of {other:?}"),
                }
            }
        }
    }

    /// A trap of `class` at `range` (or at the current terminator). A trap in a
    /// `#[track_caller]` function, or in the prelude's or derived code, is reported where the
    /// nearest caller that is neither called it.
    fn trap(
        &self,
        class: TrapClass,
        range: Option<TextRange>,
        parts: Vec<(TextRange, Option<Value>)>,
    ) -> Trap {
        let (file, range, here) = self
            .stack
            .trap_site_from(range, class == TrapClass::Precondition);
        Trap {
            class,
            file,
            range,
            parts: if here { parts } else { Vec::new() },
            reason: None,
            at: None,
            waits: None,
        }
    }
}

/// A suppressed error (`err.suppressed.1`): its value, kept on the heap, the type it is shown as,
/// and the one it is dropped as.
#[derive(Clone)]
pub(crate) struct Suppressed {
    ptr: Pointer,
    ty: Ty,
    of: Ty,
}

/// A const argument's value (`generic.const.5`).
fn const_value(v: &ConstValue) -> Value {
    match v {
        ConstValue::Int(n) => Value::Int(*n),
        ConstValue::Bool(b) => Value::Bool(*b),
        ConstValue::Char(c) => Value::Char(*c),
        ConstValue::Str(s) => Value::Str(s.clone()),
        ConstValue::Adt(a) => Value::Adt {
            adt: a.adt,
            variant: a.variant,
            fields: a.fields.iter().map(|(_, v)| const_value(v)).collect(),
        },
    }
}
