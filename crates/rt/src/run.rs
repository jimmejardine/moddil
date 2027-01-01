//! A run: the state its tasks share, and its tasks (`task.sched.1`, `task.runtime.1`).
//!
//! Only the tasks with a turn run ([`crate::turns`]): one under the deterministic runtime, one a
//! core under the parallel one. A task that suspends gives up its turn, the turns free go to the
//! ready tasks as the scheduler says, and it waits for its own again ([`crate::baton`]: a thread
//! per task natively, a JSPI call per task on `wasm32`). With one turn, one task runs at a time,
//! in the interpreter's order. A trap outside an isolated scope aborts the run: each task waiting
//! is woken to return a trapped status, running no more of its code, and each running stops at
//! its next safe point.
//!
//! The statuses these functions return to the code, and the code's shims to them: 0 returned,
//! 1 trapped (the run ends), 2 failed (an error), 3 unwinding (cancelled, or a trap in an
//! isolated scope). The code throws 1 and 3 as exceptions between its own frames: natively
//! through [`crate::unwind`], on WASM as WASM's exceptions.

#![allow(unsafe_code)]

use moddil_sched::Held as _;
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use crate::asked::{Channel, FileAt, FileCtl, FilePath, FilePaths, FileSet};
use crate::baton::{self, Baton, DropFn, TaskFn};
use crate::sched::{Failure, Op, Outcome, Scheduler, Wait};
use crate::turns::Turns;
use crate::{Observer, Trapped};

/// What a run's tasks share to be scheduled, under the run's lock: the scheduler (its tasks,
/// scopes, channels and timers), the turns and the baton. What does not take part in scheduling
/// has a lock of its own: the [`Report`], the OS ([`Ctx::os`]), the ranges allocators own
/// ([`Ctx::ranges`]); and a task's stack of allocators is its own ([`TaskLocals`]).
pub(crate) struct State {
    pub(crate) trap: Option<Trapped>,
    /// For a deadlock that ends the run: what each task waits for.
    pub(crate) waits: Option<String>,
    pub(crate) sched: Scheduler,
    /// Which tasks run now.
    pub(crate) turns: Turns,
    pub(crate) aborted: bool,
    pub(crate) baton: Baton,
    /// Each task's error set's members' `Error` vtables (`err.suppressed.1`), by its number.
    pub(crate) err_tables: std::collections::HashMap<usize, usize>,
    /// The traces of the tasks that ended with an error, by their numbers, until the error is
    /// joined or its scope ends (`err.trace.1`).
    pub(crate) ended_traces: std::collections::HashMap<usize, Trace>,
    /// The parallel runtime's reactor, for a run of `main`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) reactor: Option<crate::reactor::Reactor>,
    /// What ends the file function each task is in on its own thread, by its number
    /// (`crate::files`): asked of the OS when a trap ends the run.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) calls: std::collections::HashMap<usize, moddil_os::interrupt::Interrupter>,
}

// SAFETY: what the baton keeps of a task is used only by the thread running that task.
unsafe impl Send for State {}

/// What a run reports to its host, and what the host gives it: under a lock of its own, which
/// the run's lock may be held while taking, but not the other way round.
pub(crate) struct Report {
    pub(crate) failed: Option<u32>,
    pub(crate) observer: Option<Observer>,
    pub(crate) texts: Vec<Box<str>>,
    /// What the host gives its functions (a pointer it owns for the run).
    pub(crate) host: usize,
    /// The trap of the last isolated scope that failed with one.
    pub(crate) last_trapped: Option<Trapped>,
    /// What gives a `Trapped`'s text.
    pub(crate) trap_text: Option<crate::host::TrapText>,
    /// The tasks each task asked the length of, until it copies them.
    pub(crate) trees: std::collections::HashMap<usize, Vec<u8>>,
}

// SAFETY: the observer's context pointer is the host's, which keeps it for the run and calls
// only through it while the run's tasks may.
unsafe impl Send for Report {}

pub(crate) struct Ctx {
    state: Mutex<State>,
    report: Mutex<Report>,
    /// The OS of a run of `main`, under a lock of its own: a file's or a socket's call does not
    /// hold up the scheduling of the run's other tasks. The scheduler holds it too, to poll it;
    /// it may be taken while the run's lock is held, but not the other way round.
    pub(crate) os: std::sync::OnceLock<crate::sched::SharedOs>,
    /// The sockets of a run of `main`, which need no lock of the OS's: each connection has its
    /// own.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) net: std::sync::OnceLock<crate::os::Net>,
    /// How many allocations are not yet freed, not counting those of `const` items' values:
    /// counted without the state's lock, by whichever thread allocates.
    pub(crate) live: AtomicI64,
    /// The address ranges its allocators own (`alloc.claim.1`).
    pub(crate) ranges: crate::allocs::Ranges,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) turn: Condvar,
    /// The values each task is to drop when it next resumes (`__drop_in`).
    pub(crate) deferred: crate::deferred::Deferred,
    /// Whether the run's tasks run in parallel.
    pub(crate) parallel: AtomicBool,
    /// Whether the run is counted in [`UNDER_WAY`].
    under_way: AtomicBool,
    /// How many workers the parallel runtime has, if the run says (`[[exe]] cores`).
    cores: AtomicUsize,
    /// How many spans the run has begun (`obs.span.1`): the last one's number.
    pub(crate) spans: std::sync::atomic::AtomicU64,
    /// How many halves of a trace's number the run has made (`obs.trace.1`).
    pub(crate) traces: std::sync::atomic::AtomicU64,
}

impl Drop for Ctx {
    /// A run never ended (a library's, of a thread of its host) ends with its thread.
    fn drop(&mut self) {
        self.over();
    }
}

impl Ctx {
    /// Counts the run as under way: if another is, `RUNNING` is no one task's any more.
    fn begun(&self) {
        self.under_way.store(true, Ordering::Relaxed);
        if UNDER_WAY.fetch_add(1, Ordering::AcqRel) > 0 {
            RUNNING.store(NO_TASK, Ordering::Relaxed);
        }
    }

    /// Counts the run as ended, if it was under way.
    fn over(&self) {
        if self.under_way.swap(false, Ordering::Relaxed) {
            UNDER_WAY.fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// The state, locked.
    pub(crate) fn lock(&self) -> MutexGuard<'_, State> {
        #[cfg(not(target_arch = "wasm32"))]
        crate::executors::entered();
        self.state.lock().held()
    }
}

thread_local! {
    static CTX: RefCell<Option<Arc<Ctx>>> = const { RefCell::new(None) };
    /// The task this thread runs.
    static TASK: Cell<usize> = const { Cell::new(0) };
    /// The `const` items' values this thread's task is computing, one inside another, by the
    /// address of each one's state byte: what they allocate lives as long as the program, so it
    /// is not counted; and a trap leaves them not computed (see [`abandon_statics`]).
    static COMPUTING: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    /// The stack of allocators this thread's task installed (`alloc.with.1`), each a
    /// `&dyn Alloc` (its data and vtable words), innermost last ([`crate::allocs`]).
    pub(crate) static ALLOCS: RefCell<Vec<[u64; 2]>> = const { RefCell::new(Vec::new()) };
    /// The stack of loggers this thread's task installed (`obs.log.2`), each a `&dyn Logger`,
    /// innermost last.
    pub(crate) static LOGGERS: RefCell<Vec<[u64; 2]>> = const { RefCell::new(Vec::new()) };
    /// The stack of tracers this thread's task installed (`obs.span.2`), each a `&dyn Tracer`,
    /// innermost last.
    pub(crate) static TRACERS: RefCell<Vec<[u64; 2]>> = const { RefCell::new(Vec::new()) };
    /// The spans this thread's task is in (`obs.span.1`), innermost last: each one's number,
    /// and its name, which the one the task was started in has none of here.
    pub(crate) static SPANS: RefCell<Vec<(u64, Option<Box<str>>)>> = const { RefCell::new(Vec::new()) };
    /// The stack of meters this thread's task installed (`obs.metric.2`), each a `&dyn Meter`,
    /// innermost last.
    pub(crate) static METERS: RefCell<Vec<[u64; 2]>> = const { RefCell::new(Vec::new()) };
    /// The trace this thread's task is in (`obs.trace.1`): its number's two halves, zeros for
    /// none.
    pub(crate) static TRACE_ID: Cell<[u64; 2]> = const { Cell::new([0, 0]) };
    /// The trace of the error this thread's task is raising (`err.trace.1`).
    pub(crate) static TRACE: RefCell<Trace> = const { RefCell::new(Trace::new()) };
    /// The traces `errdefer` blocks set aside while they run, innermost last.
    pub(crate) static TRACES_ASIDE: RefCell<Vec<Trace>> = const { RefCell::new(Vec::new()) };
    /// The suppressed errors of this thread's task's running `catch` arms, innermost last.
    pub(crate) static CAUGHT: RefCell<Vec<Vec<Kept>>> = const { RefCell::new(Vec::new()) };
    /// The suppressed errors of the error that left the run, kept for the host to show until it
    /// lets them go ([`crate::release`]).
    pub(crate) static REPORTED: RefCell<Vec<Kept>> = const { RefCell::new(Vec::new()) };
    /// The notes of this thread's task's running `catch` arms' errors, innermost last.
    pub(crate) static CAUGHT_NOTES: RefCell<Vec<Vec<Box<str>>>> = const { RefCell::new(Vec::new()) };
}

/// The trace of an error being raised (`err.trace.1`): the sites where it was raised and passed
/// on, in order; and the errors suppressed with it (`err.suppressed.1`).
#[derive(Default)]
pub(crate) struct Trace {
    /// Each step's site, and the text of the note after its `?`.
    pub(crate) steps: Vec<(u32, Option<Box<str>>)>,
    pub(crate) suppressed: Vec<Kept>,
}

/// A suppressed error (`err.suppressed.1`), kept until what it is suppressed with is handled: a
/// copy of it, tagged (its type's id, then the value), in memory of its own; what drops it; and
/// the table of its error set's members' `Error` vtables, by id. Dropping it drops the error.
pub(crate) struct Kept {
    data: *mut u8,
    size: u64,
    align: u64,
    glue: Option<DropFn>,
    /// The count, then each member's id and its vtable's address, a word each.
    table: *const usize,
}

impl Kept {
    /// Keeps the tagged error at `data` (`size` bytes aligned to `align`, which it now owns).
    pub(crate) fn new(
        data: *mut u8,
        size: u64,
        align: u64,
        glue: Option<DropFn>,
        table: *const usize,
    ) -> Kept {
        Kept {
            data,
            size,
            align,
            glue,
            table,
        }
    }

    /// Keeps a copy of the tagged error `bytes`.
    pub(crate) fn copy(bytes: &[u8], glue: Option<DropFn>, table: *const usize) -> Kept {
        let size = bytes.len().max(8) as u64;
        let data = crate::alloc(size, 16);
        // SAFETY: `data` has room for `size` bytes, at least as many as `bytes`.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len()) };
        Kept::new(data, size, 16, glue, table)
    }

    /// Its type's id.
    pub(crate) fn adt(&self) -> u32 {
        // SAFETY: a tagged error starts with its type's id, a 64-bit word.
        unsafe { std::ptr::read_unaligned(self.data.cast::<u64>()) as u32 }
    }

    /// Where its value is: after its id.
    pub(crate) fn value(&self) -> *mut u8 {
        // SAFETY: within its memory.
        unsafe { self.data.add(8) }
    }

    /// Its type's `Error` vtable, from the table; null if the table has none for it.
    pub(crate) fn vtable(&self) -> usize {
        if self.table.is_null() {
            return 0;
        }
        let adt = self.adt() as usize;
        // SAFETY: the table is static data, as described on `table`.
        unsafe {
            let n = *self.table;
            (0..n)
                .find(|k| *self.table.add(1 + 2 * k) == adt)
                .map_or(0, |k| *self.table.add(2 + 2 * k))
        }
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        if let Some(g) = self.glue {
            baton::call_drop(g, self.data);
        }
        // SAFETY: `data` is the memory `alloc` gave it, of this size and alignment.
        unsafe { crate::free(self.data, self.size, self.align) };
    }
}

impl Trace {
    const fn new() -> Trace {
        Trace {
            steps: Vec::new(),
            suppressed: Vec::new(),
        }
    }
}

/// Error `k` is suppressed with the error the running task raises, the one an `errdefer` block
/// runs for if one is running (`err.suppressed.1`).
pub(crate) fn suppress(k: Kept) {
    let k = TRACES_ASIDE.with(|a| {
        let mut a = a.borrow_mut();
        match a.last_mut() {
            Some(t) => {
                t.suppressed.push(k);
                None
            }
            None => Some(k),
        }
    });
    if let Some(k) = k {
        TRACE.with(|t| t.borrow_mut().suppressed.push(k));
    }
}

/// The running task's error is now one another task's trace goes on with (`err.trace.1`).
pub(crate) fn adopt_trace(trace: Trace) {
    let old = take_trace();
    TRACE.with(|t| *t.borrow_mut() = trace);
    drop(old);
}

/// The trace of the running task's error, left empty: what it held, to drop once the trace is
/// no longer borrowed (dropping an error runs its code).
pub(crate) fn take_trace() -> Trace {
    TRACE.with(|t| std::mem::take(&mut *t.borrow_mut()))
}

/// What a task keeps of its thread's state while another runs on the thread: its frames (how
/// deep its calls are, and where a trap finds their sites), the `const` values it is
/// computing, its allocators in scope, and its error's trace.
#[derive(Default)]
pub(crate) struct TaskLocals {
    frames: crate::frames::Saved,
    computing: Vec<usize>,
    allocs: Vec<[u64; 2]>,
    loggers: Vec<[u64; 2]>,
    tracers: Vec<[u64; 2]>,
    spans: Vec<(u64, Option<Box<str>>)>,
    meters: Vec<[u64; 2]>,
    trace_id: [u64; 2],
    trace: Trace,
    aside: Vec<Trace>,
    caught: Vec<Vec<Kept>>,
    caught_notes: Vec<Vec<Box<str>>>,
}

/// The running task's [`TaskLocals`], taken from its thread.
pub(crate) fn save_locals() -> TaskLocals {
    TaskLocals {
        frames: crate::frames::save(),
        computing: COMPUTING.with(|c| std::mem::take(&mut *c.borrow_mut())),
        allocs: ALLOCS.with(|a| std::mem::take(&mut *a.borrow_mut())),
        loggers: LOGGERS.with(|a| std::mem::take(&mut *a.borrow_mut())),
        tracers: TRACERS.with(|a| std::mem::take(&mut *a.borrow_mut())),
        spans: SPANS.with(|a| std::mem::take(&mut *a.borrow_mut())),
        meters: METERS.with(|a| std::mem::take(&mut *a.borrow_mut())),
        trace_id: TRACE_ID.with(Cell::take),
        trace: TRACE.with(|t| std::mem::take(&mut *t.borrow_mut())),
        aside: TRACES_ASIDE.with(|t| std::mem::take(&mut *t.borrow_mut())),
        caught: CAUGHT.with(|t| std::mem::take(&mut *t.borrow_mut())),
        caught_notes: CAUGHT_NOTES.with(|t| std::mem::take(&mut *t.borrow_mut())),
    }
}

/// Gives the thread the [`TaskLocals`] of the task about to run on it.
pub(crate) fn restore_locals(l: TaskLocals) {
    crate::frames::restore(l.frames);
    COMPUTING.with(|c| *c.borrow_mut() = l.computing);
    ALLOCS.with(|a| *a.borrow_mut() = l.allocs);
    LOGGERS.with(|a| *a.borrow_mut() = l.loggers);
    TRACERS.with(|a| *a.borrow_mut() = l.tracers);
    SPANS.with(|a| *a.borrow_mut() = l.spans);
    METERS.with(|a| *a.borrow_mut() = l.meters);
    TRACE_ID.with(|t| t.set(l.trace_id));
    TRACE.with(|t| *t.borrow_mut() = l.trace);
    TRACES_ASIDE.with(|t| *t.borrow_mut() = l.aside);
    CAUGHT.with(|t| *t.borrow_mut() = l.caught);
    CAUGHT_NOTES.with(|t| *t.borrow_mut() = l.caught_notes);
}

/// Counts `n` more allocations not yet freed (fewer, if negative), unless they are a `const`
/// item's.
pub(crate) fn count_live(n: i64) {
    if COMPUTING.with(|c| c.borrow().is_empty()) {
        CTX.with(|c| {
            c.borrow_mut()
                .get_or_insert_with(new_ctx)
                .live
                .fetch_add(n, Ordering::Relaxed)
        });
    }
}

/// Before a `const` item's value is computed, by this task: its state byte's address.
pub(crate) fn static_begun(state: *mut u8) {
    COMPUTING.with(|c| c.borrow_mut().push(state as usize));
}

/// After the innermost value this task computes is computed.
pub(crate) fn static_ended() {
    COMPUTING.with(|c| c.borrow_mut().pop());
}

/// A trap in this task: the `const` values it was computing are left not computed, their state
/// bytes 0 again, so a task that reads one later computes it itself, rather than wait for a
/// computation that will never end (one trapping in an isolated scope, `task.isolate.1`).
pub(crate) fn abandon_statics() {
    use std::sync::atomic::AtomicU8;
    let computing = COMPUTING.with(|c| std::mem::take(&mut *c.borrow_mut()));
    for p in computing.into_iter().rev() {
        // SAFETY: `static_begin` was given this state byte, in the static data of a `const`,
        // which lives as long as the program; it is read and written only atomically.
        unsafe { AtomicU8::from_ptr(p as *mut u8) }.store(0, Ordering::Release);
    }
}

fn new_ctx() -> Arc<Ctx> {
    Arc::new(Ctx {
        state: Mutex::new(State {
            trap: None,
            waits: None,
            sched: Scheduler::new(),
            turns: Turns::new(),
            aborted: false,
            ended_traces: std::collections::HashMap::new(),
            err_tables: std::collections::HashMap::new(),
            baton: Baton::default(),
            #[cfg(not(target_arch = "wasm32"))]
            reactor: None,
            #[cfg(not(target_arch = "wasm32"))]
            calls: std::collections::HashMap::new(),
        }),
        report: Mutex::new(Report {
            failed: None,
            observer: None,
            texts: Vec::new(),
            host: 0,
            last_trapped: None,
            trap_text: None,
            trees: std::collections::HashMap::new(),
        }),
        os: std::sync::OnceLock::new(),
        #[cfg(not(target_arch = "wasm32"))]
        net: std::sync::OnceLock::new(),
        turn: Condvar::new(),
        live: AtomicI64::new(0),
        ranges: crate::allocs::Ranges::default(),
        deferred: crate::deferred::Deferred::default(),
        parallel: AtomicBool::new(false),
        under_way: AtomicBool::new(false),
        cores: AtomicUsize::new(0),
        spans: std::sync::atomic::AtomicU64::new(0),
        traces: std::sync::atomic::AtomicU64::new(0),
    })
}

/// This thread's run: read afresh after a task's coroutine may have moved threads.
#[inline(never)]
pub(crate) fn ctx() -> Arc<Ctx> {
    CTX.with(|c| c.borrow_mut().get_or_insert_with(new_ctx).clone())
}

/// The run's state, locked. What `f` makes ready gets a turn if one is free.
pub(crate) fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let c = ctx();
    let mut s = c.state.lock().held();
    let r = f(&mut s);
    let s = &mut *s;
    if s.turns.can_hand_out(&s.sched) && s.turns.hand_out(&mut s.sched) {
        baton::pass_on(&c, s);
    }
    r
}

/// The run's [`Report`], locked.
pub(crate) fn report<R>(f: impl FnOnce(&mut Report) -> R) -> R {
    let c = ctx();
    let mut r = c.report.lock().held();
    f(&mut r)
}

/// The run's OS, if it has one (a run of `main`), locked: `f` is given it, or `None`.
pub(crate) fn with_os<R>(f: impl FnOnce(Option<&mut crate::os::Os>) -> R) -> R {
    let c = ctx();
    match c.os.get() {
        Some(os) => f(Some(&mut os.lock().held())),
        None => f(None),
    }
}

/// The run's sockets, if it has the OS: `f` is given them, or the result is `none`. Natively
/// they are apart from the rest of the OS, and take no lock of its.
#[cfg(not(target_arch = "wasm32"))]
fn with_net<R>(none: R, f: impl FnOnce(&crate::os::Net) -> R) -> R {
    let c = ctx();
    c.net.get().map_or(none, f)
}

/// The run's sockets, if it has the OS: the host's.
#[cfg(target_arch = "wasm32")]
fn with_net<R>(none: R, f: impl FnOnce(&mut crate::os::Os) -> R) -> R {
    with_os(|os| os.map_or(none, f))
}

/// The running task's number: read afresh after a task's coroutine may have moved threads.
#[inline(never)]
pub(crate) fn me() -> usize {
    TASK.with(Cell::get)
}

/// Makes run `c` this thread's, for a thread of the runtime's own (the reactor's) that runs no
/// task.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn adopt(c: &Arc<Ctx>) {
    CTX.with(|x| *x.borrow_mut() = Some(c.clone()));
}

/// Makes this thread run task `t` of run `c`.
pub(crate) fn enter_task(c: &Arc<Ctx>, t: usize) {
    CTX.with(|x| *x.borrow_mut() = Some(c.clone()));
    TASK.with(|x| x.set(t));
}

/// The task running now, which compiled code reads with one load where a call of `task_id`
/// would cost a call: what an `Rc`'s counts are biased to, what a lock says its holder is, and
/// the task a span says it ran in. It is the process's, so it holds a number only while one run
/// has run in it at a time, a task at a time. Once two runs are under way at once (`moddil
/// test`'s), or one runs its tasks in parallel, it holds [`NO_TASK`] for good, and compiled code
/// makes the call, which gives its thread's.
#[unsafe(export_name = "moddil_rt_task")]
pub(crate) static RUNNING: AtomicI64 = AtomicI64::new(0);

/// How deep a task's calls may go, which compiled code that may run on several threads compares
/// each call's depth with: [`crate::MAX_DEPTH`], or 0 when the running task is to give way to
/// others at its next safe point, a loop's back-edge or a call (`runtime.md`: a long CPU loop
/// never yields). So a call makes one comparison for both, and calls the runtime
/// ([`crate::at_limit`]) when it fails; a back-edge looks whether the word is 0. Nothing
/// lowers it under `runtime-sim`, whose tasks give way only where they suspend; a parallel
/// runtime's timer thread does.
#[unsafe(export_name = "moddil_rt_limit")]
pub(crate) static LIMIT: AtomicU32 = AtomicU32::new(crate::MAX_DEPTH);

/// Asks each running task to give way at its next safe point (`on`), or stops asking.
fn ask(on: bool) {
    LIMIT.store(if on { 0 } else { crate::MAX_DEPTH }, Ordering::Relaxed);
}

/// At a safe point, with [`LIMIT`] lowered: gives way.
#[unsafe(export_name = "moddil_rt_safe_point")]
pub(crate) extern "C" fn safe_point() {
    // Most calls, while the word is set: a task within its slice, in no run that is ending.
    // `slice_over` looks once a window, so it is asked once here: asked again, it would say
    // no, and a task whose slice is over would not give way.
    let over = baton::slice_over();
    baton::relend();
    // A task that runs on leaves its worker's reactor unlooked at: once a slice, it is.
    #[cfg(not(target_arch = "wasm32"))]
    if over {
        crate::executors::look();
    }
    if ABORTING.load(Ordering::Relaxed) == 0 && !over {
        return;
    }
    let Some(c) = CTX.with(|c| c.borrow().clone()) else {
        return;
    };
    let mut s = c.lock();
    // A run that ended: the task runs no more of its code.
    if s.aborted {
        drop(s);
        baton::abandon();
        return;
    }
    // A task that has had its slice gives its turn to a ready one, and queues behind it: under
    // the parallel runtime alone. The word is the process's, and the deterministic runtime's
    // tasks give way only where they suspend, whatever other runs set it for.
    if !over || s.turns.slots() == 1 || !s.sched.has_ready() {
        return;
    }
    let me = me();
    s.sched.requeue(me);
    s.turns.give_up(me);
    let st = &mut *s;
    st.turns.hand_out(&mut st.sched);
    drop(baton::wait_turn(&c, s));
}

/// Before a call of a `#[blocking]` C function (`ffi.blocking.1`): under the parallel runtime,
/// the running task gives up its turn for the call's length, and moves to a thread of the run's
/// own for such calls. 0, or 1 if the run is aborted.
#[unsafe(export_name = "moddil_rt_call_begin")]
pub(crate) extern "C" fn call_begin() -> u8 {
    if parallel() == 0 {
        return 0;
    }
    let c = ctx();
    let s = c.lock();
    baton::begin_call(&c, s, me())
}

/// After the call: the task waits for a turn again, on its own executor. 0, or 1 if the run is
/// aborted.
#[unsafe(export_name = "moddil_rt_call_end")]
pub(crate) extern "C" fn call_end() -> u8 {
    if parallel() == 0 {
        return 0;
    }
    let c = ctx();
    let s = c.lock();
    baton::end_call(&c, s, me())
}

/// Sets the preemption word, so that each running task looks at its next safe point at what
/// has changed for it (the priority it is lent): the preempting thread clears it at the end of
/// its next window.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn nudge() {
    ask(true);
}

/// How many runs are ending after a trap: while any is, the preemption word stays set, so that
/// each of their running tasks stops at its next safe point.
static ABORTING: AtomicUsize = AtomicUsize::new(0);

/// How long a task runs before it gives way to a ready one at a safe point, under the parallel
/// runtime. The preemption word is set for the last [`WINDOW`] of each slice: long enough for a
/// running loop to reach a back-edge, short enough that the checks it then makes cost little.
const SLICE: std::time::Duration = std::time::Duration::from_millis(10);
const WINDOW: std::time::Duration = std::time::Duration::from_micros(200);

/// Which window the word is set for: a task that has looked at its slice in this one does not
/// look again.
static WINDOWS: AtomicUsize = AtomicUsize::new(0);

/// The window the preemption word is set for now.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn window() -> usize {
    WINDOWS.load(Ordering::Relaxed)
}

/// [`SLICE`], for the baton.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn slice() -> std::time::Duration {
    SLICE
}

/// Starts, once a process, the thread that sets the preemption word at the end of each slice:
/// the parallel runtime's preemption (`runtime.md`: a long CPU loop never yields). No signal is
/// sent; a task finds the word at its next loop back-edge or call.
fn start_preempting() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        std::thread::Builder::new()
            .name("moddil-preempt".to_string())
            .spawn(|| {
                loop {
                    std::thread::sleep(SLICE - WINDOW);
                    WINDOWS.fetch_add(1, Ordering::Relaxed);
                    ask(true);
                    std::thread::sleep(WINDOW);
                    if ABORTING.load(Ordering::Relaxed) == 0 {
                        ask(false);
                    }
                }
            })
            .expect("the preempting thread");
    });
}

/// What `RUNNING` holds once it can hold no one task's number.
pub const NO_TASK: i64 = -2;

/// How many runs of this process are under way: begun, and not ended.
static UNDER_WAY: AtomicUsize = AtomicUsize::new(0);

/// Records that task `t` is running now: the one task that is, unless `RUNNING` holds no task's
/// number, which it then goes on to hold (so it is exchanged, not stored: another run may begin
/// at any moment).
pub(crate) fn running(t: usize) {
    let mut now = RUNNING.load(Ordering::Relaxed);
    while now != NO_TASK {
        match RUNNING.compare_exchange_weak(now, t as i64, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return,
            Err(other) => now = other,
        }
    }
}

/// Ends the run: each task waiting is woken to return a trapped status, and, under the parallel
/// runtime, each running stops at its next safe point.
fn abort(c: &Ctx, s: &mut State) {
    if !s.aborted && s.turns.slots() > 1 {
        ABORTING.fetch_add(1, Ordering::Relaxed);
        ask(true);
    }
    s.aborted = true;
    // A task in a file function on its own thread is not woken: the OS is asked to end it.
    #[cfg(not(target_arch = "wasm32"))]
    for call in s.calls.values() {
        call.interrupt();
    }
    baton::pass_on(c, s);
}

/// Starts a new run on this thread, as its first task; what earlier runs left is forgotten.
pub fn begin_run() {
    // The run before it on this thread, if it was not ended, is over.
    if let Some(before) = CTX.with(|x| x.borrow_mut().take()) {
        before.over();
    }
    let c = new_ctx();
    c.begun();
    c.deferred.open(0);
    CTX.with(|x| *x.borrow_mut() = Some(c));
    restore_locals(TaskLocals::default());
    TASK.with(|t| t.set(0));
    running(0);
}

/// Ends this thread's run: its workers stop, and it waits for them (a task stopped at a safe
/// point of an aborted run has given its worker back).
pub fn end_run() {
    // The run's own task ends with it: what was queued to it is dropped. (A trap in a
    // destructor there has nothing left to end.)
    ctx().deferred.close(me());
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(r) = with(|s| s.reactor.take()) {
        r.stop();
    }
    let (threads, aborting) = with(|s| (baton::end_run(s), s.aborted && s.turns.slots() > 1));
    ctx().turn.notify_all();
    for t in threads {
        let _ = t.join();
    }
    // What the run wrote to standard output is written, however it ended (`os.stdio.1`).
    crate::os::flush_stdout();
    if aborting && ABORTING.fetch_sub(1, Ordering::Relaxed) == 1 {
        ask(false);
    }
    ctx().over();
}

/// Gives the host's functions `host`, for the run.
pub fn set_host(host: usize) {
    report(|r| r.host = host);
}

/// What the host gave, for the run.
pub fn host() -> usize {
    report(|r| r.host)
}

/// Keeps text `t` until the run ends, and gives its address.
pub fn keep_text(t: Box<str>) -> *const u8 {
    let at = t.as_ptr();
    report(|r| r.texts.push(t));
    at
}

/// Installs what gives a `Trapped`'s text, for the run.
pub fn set_trap_text(f: crate::host::TrapText) {
    report(|r| r.trap_text = Some(f));
}

/// The trap of the last isolated scope that failed with one, as [`Trapped`].
pub fn last_trapped() -> Option<Trapped> {
    report(|r| r.last_trapped.clone())
}

/// Records a trap at `site` in the running task: 3 if an isolated scope takes it (the scope
/// fails with it, and the task unwinds), else 1, the trap ending the run; `waits` is what each
/// task waits for, for a deadlock.
pub(crate) fn record_trap(site: u32, tracked: bool, waits: Option<String>) -> u8 {
    record(site, tracked, waits, true)
}

/// [`record_trap`] of a check compiled code made, whose `site` may say that no isolated scope
/// takes the trap ([`crate::UNCONTAINED`]).
pub(crate) fn record_check(site: u32, tracked: bool) -> u8 {
    let contained = site & crate::UNCONTAINED == 0;
    record(site & !crate::UNCONTAINED, tracked, None, contained)
}

/// [`record_trap`], which an isolated scope takes only if the trap is one it may contain.
fn record(site: u32, tracked: bool, waits: Option<String>, contained: bool) -> u8 {
    let stack = crate::frames::call_sites();
    // The kernel instance it is in, if it is in one: no longer, as the trap leaves it.
    let kernel = INSTANCE.with(Cell::take);
    let note = kernel
        .map(|(x, y)| instance_note(x, y))
        .or_else(crate::allocs::span_note);
    let waits = waits.or_else(|| note.clone());
    // A kernel's instance changes only its own values and its tile: its trap is one the
    // scope takes, whatever its class.
    let contained = contained || kernel.is_some();
    let t = Trapped {
        site,
        tracked,
        stack,
        note: note.map(String::into_boxed_str),
    };
    let me = me();
    with(|s| {
        if contained
            && !s.sched.unwinding(me)
            && let Some(scope) = s.sched.isolating(me)
        {
            s.sched.fail(scope, Failure::Trapped(t));
            s.sched.start_unwinding(me);
            return 3;
        }
        if s.trap.is_none() {
            s.trap = Some(t);
            s.waits = waits;
        }
        1
    })
}

/// Gives up the running task's turn, the turns free going to the ready tasks, and waits for its
/// own again: 0, or 1 if the run is aborted, or, with no task running or ready, the status of a
/// deadlock trap at `site`.
fn suspend<'a>(
    c: &'a Ctx,
    mut s: MutexGuard<'a, State>,
    site: u32,
    tracked: bool,
) -> Result<MutexGuard<'a, State>, u8> {
    let me = me();
    s.turns.give_up(me);
    let st = &mut *s;
    st.turns.hand_out(&mut st.sched);
    if st.turns.idle() && !st.sched.awaits_reactor() {
        let waits = st.sched.deadlock_report();
        drop(s);
        return Err(record_trap(site, tracked, Some(waits)));
    }
    baton::wait_turn(c, s)
}

/// Runs `op` until it gives a status: it is tried, and while it says to wait (`None`, having
/// recorded what it waits for), the task suspends and it is tried again, under the lock it
/// resumes with. What it makes ready gets a turn if one is free.
fn waiting(site: u32, tracked: bool, mut op: impl FnMut(&mut State, usize) -> Option<u8>) -> u8 {
    let c = ctx();
    let me = me();
    let mut s = c.lock();
    loop {
        if s.aborted {
            return 1;
        }
        if let Some(status) = op(&mut s, me) {
            let st = &mut *s;
            if st.turns.can_hand_out(&st.sched) && st.turns.hand_out(&mut st.sched) {
                baton::pass_on(&c, st);
            }
            return status;
        }
        s = match suspend(&c, s, site, tracked) {
            Ok(s) => s,
            Err(status) => return status,
        };
    }
}

/// Drops each value with its glue, running the code outside the lock: 0, or the status of the
/// first destructor that trapped (the rest then left).
fn drop_all(dropped: Vec<(DropFn, Vec<u8>)>) -> u8 {
    for (d, mut v) in dropped {
        let status = baton::call_drop(d, v.as_mut_ptr());
        if status != 0 {
            return status as u8;
        }
    }
    0
}

/// Copies `v` to `to`.
fn put(v: &[u8], to: *mut u8) {
    if !v.is_empty() {
        // SAFETY: the code passes room for a value of the type `v` holds.
        unsafe { std::ptr::copy_nonoverlapping(v.as_ptr(), to, v.len()) };
    }
}

/// `n` bytes from `p`.
pub(crate) fn bytes(p: *const u8, n: u64) -> Vec<u8> {
    if n == 0 {
        return Vec::new();
    }
    // SAFETY: the code passes a value of `n` bytes.
    unsafe { std::slice::from_raw_parts(p, n as usize).to_vec() }
}

/// A task to start, as native code writes it: its code, captures (freed once it ends, `size`
/// bytes aligned to `align`), argument, and room for its result and its error.
#[cfg(not(target_arch = "wasm32"))]
#[repr(C)]
pub struct TaskSpec {
    /// Its code.
    pub code: TaskFn,
    /// Its closure's captures, which it owns.
    pub captures: *mut u8,
    /// The captures' size.
    pub size: u64,
    /// The captures' alignment.
    pub align: u64,
    /// Its argument: the scope's borrow, for a scope's body.
    pub arg: u64,
    /// How many bytes its result has.
    pub out: u64,
    /// How many bytes its error may have.
    pub err: u64,
    /// What drops its result, if nobody takes it (null if it needs no dropping).
    pub drop: Option<DropFn>,
    /// What drops its error, if it is suppressed (`err.suppressed.1`; null if it needs none).
    pub err_drop: Option<DropFn>,
    /// Its error set's members' `Error` vtables, by id (`err.suppressed.1`; null if it cannot
    /// fail): the count, then each member's id and its vtable's address, a word each.
    pub err_vtables: *const usize,
}

/// A task to start, as a WASM module writes it: as native code's, but the code and the drop
/// glue slots in the program's table (0 for none), each a 32-bit word as the captures' address
/// is.
#[cfg(target_arch = "wasm32")]
#[repr(C)]
pub struct TaskSpec {
    /// Its code's slot.
    pub code: TaskFn,
    /// Its closure's captures, which it owns.
    pub captures: *mut u8,
    /// The captures' size.
    pub size: u64,
    /// The captures' alignment.
    pub align: u64,
    /// Its argument: the scope's borrow, for a scope's body.
    pub arg: u64,
    /// How many bytes its result has.
    pub out: u64,
    /// How many bytes its error may have.
    pub err: u64,
    /// Its result's drop glue's slot, or 0.
    pub drop: u32,
    /// Its error's drop glue's slot, or 0.
    pub err_drop: u32,
    /// Its error set's members' `Error` vtables, as native code's, or 0.
    pub err_vtables: u32,
}

/// A task as the baton starts it.
#[derive(Clone, Copy)]
pub(crate) struct Start {
    pub(crate) code: TaskFn,
    pub(crate) captures: usize,
    size: u64,
    align: u64,
    pub(crate) arg: u64,
    out: u64,
    err: u64,
    /// The allocator in scope where it was started, or zeros (`alloc.task.1`).
    alloc: [u64; 2],
    /// The logger in scope where it was started, or zeros (`obs.log.2`).
    logger: [u64; 2],
    /// The tracer in scope where it was started, or zeros (`obs.span.2`).
    tracer: [u64; 2],
    /// The span it was started in, or 0 (`obs.span.1`).
    span: u64,
    /// The meter in scope where it was started, or zeros (`obs.metric.2`).
    meter: [u64; 2],
    /// The trace it was started in, or zeros (`obs.trace.1`).
    trace_id: [u64; 2],
}

/// Task `t`'s code, run in its turn, to its end; then the turn is given on (or the run aborted).
pub(crate) fn run_task(c: &Arc<Ctx>, t: usize, spec: Start) {
    let mut out = vec![0u128; (spec.out as usize).div_ceil(16).max(1)];
    let mut err = vec![0u128; (spec.err as usize).div_ceil(16).max(1)];
    crate::allocs::begin(spec.alloc);
    crate::allocs::begin_logger(spec.logger);
    crate::allocs::begin_spans(spec.tracer, spec.span);
    crate::allocs::begin_meter(spec.meter, spec.trace_id);
    c.deferred.open(t);
    let mut status = baton::call_code(&spec, out.as_mut_ptr().cast(), err.as_mut_ptr().cast());
    // What other tasks queued to it is dropped as it ends: a trap there ends the run.
    let dropped = c.deferred.close(t);
    if dropped != 0 && status != 1 {
        status = 1;
    }
    // SAFETY: the captures are the task's, given by `alloc`; it has ended.
    unsafe { crate::free(spec.captures as *mut u8, spec.size, spec.align) };
    // Its error's trace goes on with the error (`err.trace.1`).
    let trace = (status == 2).then(take_trace);
    let mut s = c.lock();
    if s.aborted {
        return;
    }
    if let Some(trace) = trace {
        s.ended_traces.insert(t, trace);
    }
    let outcome = match status {
        0 => Outcome::Value(bytes(out.as_ptr().cast(), spec.out)),
        2 => Outcome::Error(bytes(err.as_ptr().cast(), spec.err)),
        3 => Outcome::Cancelled,
        // A trap: the run ends.
        _ => {
            abort(c, &mut s);
            return;
        }
    };
    baton::ended(&mut s, t);
    let dropped = s.sched.end(t, outcome);
    if !dropped.is_empty() {
        drop(s);
        let status = drop_all(dropped);
        s = c.lock();
        if status != 0 {
            abort(c, &mut s);
            return;
        }
    }
    s.turns.give_up(t);
    let st = &mut *s;
    st.turns.hand_out(&mut st.sched);
    if st.turns.idle() && !st.sched.awaits_reactor() {
        // Every other task waits: a deadlock, where nothing says.
        if s.trap.is_none() {
            s.trap = Some(Trapped {
                site: Trapped::NOWHERE,
                tracked: false,
                stack: Vec::new(),
                note: None,
            });
            s.waits = Some(s.sched.deadlock_report());
        }
        abort(c, &mut s);
        return;
    }
    baton::pass_on_ended(c, &mut s);
}

fn spec_of(spec: &TaskSpec) -> Start {
    Start {
        code: spec.code,
        captures: spec.captures as usize,
        size: spec.size,
        align: spec.align,
        arg: spec.arg,
        out: spec.out,
        err: spec.err,
        alloc: crate::allocs::top(),
        logger: crate::allocs::logger_top_words(),
        tracer: crate::allocs::tracer_top_words(),
        span: crate::allocs::span_top(),
        meter: crate::allocs::meter_top_words(),
        trace_id: TRACE_ID.with(Cell::get),
    }
}

/// `__scope_open`: a scope for the running task's `scope` call.
#[unsafe(export_name = "moddil_rt_scope_open")]
pub extern "C" fn scope_open(isolated: u8, on: i64) -> u64 {
    let me = me();
    with(|s| s.sched.open_scope(me, isolated != 0, on) as u64)
}

/// `__executor_of_task`: the executor the running task runs on (`task.executor.1`).
#[unsafe(export_name = "moddil_rt_executor_of_task")]
pub(crate) extern "C" fn executor_of_task() -> i64 {
    let me = me();
    with(|s| s.sched.executor(me))
}

/// `__executor_workers`: how many of executor `e`'s tasks run at once (`task.executor.1`).
#[unsafe(export_name = "moddil_rt_executor_workers")]
pub(crate) extern "C" fn executor_workers(e: i64) -> i64 {
    with(|s| baton::workers_of(s, e) as i64)
}

/// `__executor_new`: keeps a new executor, giving its number.
#[unsafe(export_name = "moddil_rt_executor_new")]
pub(crate) extern "C" fn executor_new(
    kind: i64,
    first: i64,
    end: i64,
    node: i64,
    priority: i64,
    busy_poll: u8,
    threads: i64,
) -> i64 {
    with(|s| {
        s.sched.new_executor(moddil_sched::Executor {
            kind,
            cores: (first, end),
            node,
            priority,
            busy_poll: busy_poll != 0,
            threads,
        })
    })
}

/// `Scope::spawn`: starts task `spec` in scope `scope`, queued; its number.
///
/// # Safety
///
/// `spec` points to a task to start.
#[unsafe(export_name = "moddil_rt_spawn")]
pub unsafe extern "C" fn spawn(scope: u64, spec: *const TaskSpec, on: i64) -> u64 {
    // SAFETY: as the caller says.
    let spec = unsafe { &*spec };
    let c = ctx();
    let me = me();
    let mut s = c.state.lock().held();
    let t = s
        .sched
        .spawn(scope as usize, false, baton::drop_of(spec.drop));
    s.err_tables.insert(t, spec.err_vtables as usize);
    s.sched.set_error_drop(t, baton::drop_of(spec.err_drop));
    s.sched.place(t, on, me);
    baton::start(&mut s, &c, t, spec_of(spec));
    t as u64
}

/// `__scope_run`: runs `spec` as the scope's body, at once, then waits for every task of the
/// scope: its body's value at `out` (0), its error at `err` (2), 3 to unwind, 1 for a trap, or
/// 4 if it failed with a trap ([`last_trapped`]).
///
/// # Safety
///
/// `spec` points to a task to start; `out` and `err` have room for its result and error.
#[unsafe(export_name = "moddil_rt_scope_run")]
pub unsafe extern "C" fn scope_run(
    scope: u64,
    spec: *const TaskSpec,
    out: *mut u8,
    err: *mut u8,
    site: u32,
    tracked: u8,
) -> u8 {
    // SAFETY: as the caller says.
    let spec = unsafe { &*spec };
    let c = ctx();
    let me = me();
    let s_id = scope as usize;
    {
        let mut s = c.lock();
        let t = s.sched.spawn(s_id, true, baton::drop_of(spec.drop));
        s.sched.set_error_drop(t, baton::drop_of(spec.err_drop));
        s.err_tables.insert(t, spec.err_vtables as usize);
        s.sched.place(t, -1, me);
        baton::start(&mut s, &c, t, spec_of(spec));
        s.sched.block(me, Wait::Scope(s_id));
        // The body runs at once, in its owner's turn.
        s.turns.give_up(me);
        s.turns.take(t);
        if baton::wait_turn(&c, s).is_err() {
            return 1;
        }
    }
    let mut dropped = Vec::new();
    let mut trapped = None;
    let mut suppressed = Vec::new();
    let mut winner = None;
    let mut others = Vec::new();
    let status = waiting(site, tracked != 0, |s, me| {
        if !s.sched.scope_done(s_id) {
            s.sched.block(me, Wait::Scope(s_id));
            return None;
        }
        let (r, d) = s.sched.scope_result(s_id);
        dropped = d;
        // The trace the scope's error goes on with: its task's; the others' go.
        winner = s
            .sched
            .failure_task(s_id)
            .and_then(|t| s.ended_traces.remove(&t));
        for t in s.sched.scope_tasks(s_id).to_vec() {
            if let Some(tr) = s.ended_traces.remove(&t) {
                others.push(tr);
            }
        }
        // The failures after the first, kept with the error the scope fails with.
        for (f, glue, t) in s.sched.take_suppressed(s_id) {
            if let Failure::Error(e) = f {
                let table = s.err_tables.get(&t).copied().unwrap_or(0) as *const usize;
                suppressed.push(Kept::copy(&e, glue, table));
            }
        }
        if s.sched.cancelled(me) {
            s.sched.start_unwinding(me);
            return Some(3);
        }
        Some(match r {
            Ok(v) => {
                if let Some(v) = v {
                    put(&v, out);
                }
                0
            }
            Err(Failure::Error(e)) => {
                put(&e, err);
                2
            }
            Err(Failure::Trapped(t)) => {
                trapped = Some(t);
                4
            }
            // A task `escape`d to a function outside the scope: the caller unwinds to it, not
            // cancelled (`expr.escape.3`).
            Err(Failure::Escape) => 3,
        })
    });
    if let Some(t) = trapped {
        report(|r| r.last_trapped = Some(t));
    }
    // The scope's error goes on with them; a new one starts its own trace. (Otherwise they go.)
    if status == 2 {
        let mut trace = winner.unwrap_or_default();
        trace.suppressed.extend(suppressed);
        adopt_trace(trace);
    } else {
        drop(suppressed);
        drop(winner);
    }
    drop(others);
    let dropped = drop_all(dropped);
    if dropped != 0 { dropped } else { status }
}

/// `Scope::stop`.
#[unsafe(export_name = "moddil_rt_stop")]
pub extern "C" fn stop(scope: u64) {
    with(|s| s.sched.stop(scope as usize));
}

/// `Task::join`: its value at `out` (0), its error at `err` (2), or 3 to unwind.
#[unsafe(export_name = "moddil_rt_join")]
pub extern "C" fn join(t: u64, out: *mut u8, err: *mut u8, site: u32, tracked: u8) -> u8 {
    let mut trace = None;
    let status = waiting(site, tracked != 0, |s, me| {
        if s.sched.cancelled(me) {
            s.sched.start_unwinding(me);
            return Some(3);
        }
        match s.sched.take(t as usize) {
            Some(Outcome::Value(v)) => {
                s.sched.joined(me, t as usize);
                put(&v, out);
                Some(0)
            }
            Some(Outcome::Error(e)) => {
                put(&e, err);
                trace = s.ended_traces.remove(&(t as usize));
                Some(2)
            }
            Some(Outcome::Cancelled) => {
                s.sched.start_unwinding(me);
                Some(3)
            }
            None => {
                s.sched.block(me, Wait::Join(t as usize));
                None
            }
        }
    });
    // The joined task's error goes on with its trace (`err.trace.1`).
    if let Some(trace) = trace {
        adopt_trace(trace);
    }
    status
}

/// A `Task` dropped without a `join`: 0, or the status of a trap dropping its value.
#[unsafe(export_name = "moddil_rt_detach")]
pub extern "C" fn detach(t: u64) -> u8 {
    let dropped = with(|s| s.sched.detach(t as usize));
    drop_all(dropped.into_iter().collect())
}

/// `with Runtime = …` (`task.runtime.1`): the deterministic runtime with seed `seed`, which is
/// its hash seed too (`coll.hash.2`).
#[unsafe(export_name = "moddil_rt_install_runtime")]
pub(crate) extern "C" fn install_runtime(seed: i64, workers: i64) {
    with(|s| s.sched.set_seed(seed as u64));
    if workers == 0 {
        crate::set_hash_seed(Some(seed as u64));
    }
    if workers != 0 {
        set_workers(usize::try_from(workers).ok());
    }
}

/// Gives the run's parallel runtime `n` workers, if it starts one (`[[exe]] cores`), rather than
/// one a core.
pub fn set_cores(n: usize) {
    ctx().cores.store(n, Ordering::Relaxed);
}

/// Runs the run's tasks in parallel from now on, up to `workers` at once (by default, as many as
/// [`set_cores`] said, or one a core): the parallel runtime (`task.runtime.1`). The running
/// task's number is then not one word of the process: compiled code, finding no task's number
/// there, asks for its thread's.
pub fn set_workers(workers: Option<usize>) {
    let n = workers
        .or_else(|| Some(ctx().cores.load(Ordering::Relaxed)).filter(|&n| n > 0))
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, usize::from));
    RUNNING.store(NO_TASK, Ordering::Relaxed);
    ctx().parallel.store(true, Ordering::Relaxed);
    with(|s| s.turns.set_slots(n.max(2)));
    start_preempting();
    start_reactor();
}

/// Whether the run's tasks run in parallel (`__parallel`).
#[unsafe(export_name = "moddil_rt_parallel")]
pub(crate) extern "C" fn parallel() -> u8 {
    u8::from(CTX.with(|c| {
        c.borrow()
            .as_ref()
            .is_some_and(|c| c.parallel.load(Ordering::Relaxed))
    }))
}

/// Runs the tasks of the run on this thread in the order seed `seed` picks (`moddil test
/// --seed`), before its entry is called.
pub fn set_seed(seed: u64) {
    with(|s| s.sched.set_seed(seed));
}

/// The running task's number (`__task_id`), which an `Rc` is biased to.
#[unsafe(export_name = "moddil_rt_task_id")]
pub extern "C" fn task_id() -> i64 {
    me() as i64
}

/// `__drop_in`: drops the value of `n` bytes at `v`, with glue `drop`, in task `owner`: when
/// `owner` next resumes or ends, if it may be running at once with this task (under the
/// parallel runtime, another task that has not ended); else now. 0, or the status of a trap in
/// its destructor.
#[unsafe(export_name = "moddil_rt_drop_in")]
pub extern "C" fn drop_in(owner: i64, v: *mut u8, n: u64, drop: Option<DropFn>) -> u8 {
    let Some(d) = drop else { return 0 };
    if parallel() != 0
        && let Ok(owner) = usize::try_from(owner)
        && owner != me()
        && ctx().deferred.queue(owner, v, n, d)
    {
        return 0;
    }
    baton::call_drop(d, v) as u8
}

/// Drops what other tasks queued to the running task, which has just resumed: 0, or 1 once a
/// trap in a destructor has ended the run.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn drain(c: &Ctx) -> u8 {
    if c.deferred.drain(me()) == 0 {
        return 0;
    }
    abort(c, &mut c.lock());
    1
}

/// `__park`: waits for an `unpark` of `p` if `p` holds `expected` (`task.park.1`), lending its
/// urgency to task `holder` meanwhile (`task.park.2`): 0, or the status of a cancellation or
/// deadlock.
#[unsafe(export_name = "moddil_rt_park")]
pub extern "C" fn park(p: *const i64, expected: i64, holder: i64, site: u32, tracked: u8) -> u8 {
    let mut parked = false;
    waiting(site, tracked != 0, |s, me| {
        if s.sched.cancelled(me) {
            s.sched.start_unwinding(me);
            return Some(3);
        }
        // SAFETY: the code passes a sync cell's word, which lives while the cell is borrowed.
        let now = unsafe { AtomicI64::from_ptr(p.cast_mut()) }.load(Ordering::Acquire);
        if parked || now != expected {
            return Some(0);
        }
        parked = true;
        s.sched.park_held(me, p as u64, holder);
        // Its holder's thread runs at this task's priority meanwhile, if that is more.
        if let Ok(h) = usize::try_from(holder) {
            baton::lend(s, h);
        }
        None
    })
}

/// `__unpark`: makes ready up to `n` of the tasks parked on `p`: how many.
#[unsafe(export_name = "moddil_rt_unpark")]
pub extern "C" fn unpark(p: *const i64, n: i64) -> i64 {
    let me = me();
    with(|s| {
        let n = s.sched.unpark(p as u64, n.max(0) as usize) as i64;
        // What the running task let go, it is lent nothing for.
        baton::lend(s, me);
        n
    })
}

/// `yield_now`.
#[unsafe(export_name = "moddil_rt_yield_now")]
pub extern "C" fn yield_now(site: u32, tracked: u8) -> u8 {
    let mut yielded = false;
    waiting(site, tracked != 0, |s, me| {
        if s.sched.cancelled(me) {
            s.sched.start_unwinding(me);
            return Some(3);
        }
        if yielded {
            return Some(0);
        }
        yielded = true;
        s.sched.requeue(me);
        None
    })
}

/// `stop_requested`.
#[unsafe(export_name = "moddil_rt_stop_requested")]
pub extern "C" fn stop_requested(site: u32, tracked: u8) -> u8 {
    waiting(site, tracked != 0, |s, me| {
        if s.sched.cancelled(me) {
            s.sched.start_unwinding(me);
            return Some(3);
        }
        if s.sched.stop_reached(me) {
            return Some(0);
        }
        s.sched.block(me, Wait::Stop);
        None
    })
}

/// `channel`: a channel holding up to `capacity` values.
#[unsafe(export_name = "moddil_rt_channel")]
pub extern "C" fn channel(capacity: u64) -> u64 {
    let me = me();
    with(|s| {
        let c = s.sched.channel(capacity as usize);
        // Both ends are their maker's, until it moves them.
        s.sched.holds(c, me, true, None);
        s.sched.holds(c, me, false, None);
        c as u64
    })
}

/// The running task was moved a value that owns an end of channel `c`, a sender (`sends`) or
/// its receiver: its captures as it starts, a value it received, the result of a task it
/// joined. Or it is `lent` the end, a borrow among its captures. What a deadlock's report
/// follows ([`moddil_sched::Scheduler::holds`]).
#[unsafe(export_name = "moddil_rt_chan_held")]
pub extern "C" fn chan_held(c: u64, sends: u8, lent: u8) {
    let me = me();
    with(|s| {
        // Moved, it was the task's that had the value: its spawner's, the message's
        // sender's, the joined task's.
        let from = if lent == 0 { s.sched.mover(me) } else { None };
        s.sched.holds(c as usize, me, sends != 0, from);
    });
}

/// `__timer`: a timer's channel, whose one value arrives `nanos` from now (`task.timer.1`).
#[unsafe(export_name = "moddil_rt_timer")]
pub extern "C" fn timer(nanos: i64) -> u64 {
    with(|s| {
        let t = s.sched.timer(nanos) as u64;
        // The reactor waits for the earliest timer it knew of: this one may be sooner.
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(r) = &s.reactor {
            r.sooner(nanos);
        }
        t
    })
}

/// `__elapsed`: the nanoseconds of the run's time that have passed (`task.timer.2`).
#[unsafe(export_name = "moddil_rt_elapsed")]
pub extern "C" fn elapsed() -> i64 {
    with(|s| s.sched.clock())
}

/// For a run of `main`: the OS, with the program's arguments `args` (`os.1`).
pub fn set_os(args: Vec<String>) {
    let os = crate::sched::RunOs::new(args);
    let c = ctx();
    // A run has one OS: its first.
    if c.os.set(os.shared()).is_ok() {
        #[cfg(not(target_arch = "wasm32"))]
        let _ = c.net.set(os.net());
        with(|s| s.sched.set_os(os));
    }
    start_reactor();
}

/// Starts the run's reactor, if it has the OS and its tasks run in parallel.
fn start_reactor() {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let c = ctx();
        let mut s = c.lock();
        crate::reactor::Reactor::start(&c, &mut s);
    }
}

/// `core::os::arg_count`.
#[unsafe(export_name = "moddil_rt_os_arg_count")]
pub extern "C" fn os_arg_count() -> u64 {
    with_os(|os| os.map_or(0, |os| os.arg_count()) as u64)
}

/// `core::os::task_tree_len`: the length of the run's tasks as words, kept for the running task.
#[unsafe(export_name = "moddil_rt_os_task_tree_len")]
pub(crate) extern "C" fn os_task_tree_len() -> u64 {
    let me = me();
    let tree = with(|s| s.sched.task_words());
    let n = tree.len() as u64;
    report(|r| r.trees.insert(me, tree));
    n
}

/// `core::os::task_tree_copy`: the tasks kept, into the `n` bytes at `out`.
///
/// # Safety
///
/// `out` points to `n` writable bytes.
#[unsafe(export_name = "moddil_rt_os_task_tree_copy")]
pub(crate) unsafe extern "C" fn os_task_tree_copy(out: *mut u8, n: u64) {
    let me = me();
    let tree = report(|r| r.trees.remove(&me)).unwrap_or_default();
    let k = tree.len().min(n as usize);
    // SAFETY: the caller gives `n` bytes at `out`.
    unsafe { std::ptr::copy_nonoverlapping(tree.as_ptr(), out, k) };
}

/// `core::os::arg_len`.
#[unsafe(export_name = "moddil_rt_os_arg_len")]
pub extern "C" fn os_arg_len(i: u64) -> u64 {
    with_os(|os| os.map_or(0, |os| os.arg(i as usize).len()) as u64)
}

/// `core::os::arg_copy`: argument `i` into the `n` bytes at `out`.
///
/// # Safety
///
/// `out` points to `n` writable bytes.
#[unsafe(export_name = "moddil_rt_os_arg_copy")]
pub unsafe extern "C" fn os_arg_copy(i: u64, out: *mut u8, n: u64) {
    let arg = with_os(|os| os.map(|os| os.arg(i as usize)).unwrap_or_default());
    let k = arg.len().min(n as usize);
    // SAFETY: the caller gives `n` bytes at `out`.
    unsafe { std::ptr::copy_nonoverlapping(arg.as_ptr(), out, k) };
}

/// `core::os::env_len`: the length of the value of the variable named by the `n` bytes of
/// text at `p`, or -1.
///
/// # Safety
///
/// `p` points to `n` bytes of UTF-8.
#[unsafe(export_name = "moddil_rt_os_env_len")]
pub unsafe extern "C" fn os_env_len(p: *const u8, n: u64) -> i64 {
    // SAFETY: the caller gives `n` bytes of text at `p`.
    let name = unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(p, n as usize)) };
    with_os(|os| os.and_then(|os| os.env(name))).map_or(-1, |v| v.len() as i64)
}

/// `core::os::env_copy`: that value into the `m` bytes at `out`.
///
/// # Safety
///
/// `p` points to `n` bytes of UTF-8, and `out` to `m` writable bytes.
#[unsafe(export_name = "moddil_rt_os_env_copy")]
pub unsafe extern "C" fn os_env_copy(p: *const u8, n: u64, out: *mut u8, m: u64) {
    // SAFETY: the caller gives `n` bytes of text at `p`.
    let name = unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(p, n as usize)) };
    let value = with_os(|os| os.and_then(|os| os.env(name))).unwrap_or_default();
    let k = value.len().min(m as usize);
    // SAFETY: the caller gives `m` bytes at `out`.
    unsafe { std::ptr::copy_nonoverlapping(value.as_ptr(), out, k) };
}

/// `core::os::write_stderr`: the `n` bytes of text at `p`.
///
/// # Safety
///
/// `p` points to `n` bytes of UTF-8.
#[unsafe(export_name = "moddil_rt_os_write_stderr")]
pub unsafe extern "C" fn os_write_stderr(p: *const u8, n: u64) {
    // SAFETY: the caller gives `n` bytes of text at `p`.
    let text = unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(p, n as usize)) };
    crate::os::write_stderr(text);
}

/// `core::os::write_stdout` (`os.stdio.1`): the `n` bytes of text at `p`.
///
/// # Safety
///
/// `p` points to `n` bytes of UTF-8.
#[unsafe(export_name = "moddil_rt_os_write_stdout")]
pub unsafe extern "C" fn os_write_stdout(p: *const u8, n: u64) {
    // SAFETY: the caller gives `n` bytes of text at `p`.
    let text = unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(p, n as usize)) };
    crate::os::write_stdout(text);
}

/// `core::os::flush_stdout` (`os.stdio.1`).
#[unsafe(export_name = "moddil_rt_os_flush_stdout")]
pub extern "C" fn os_flush_stdout() {
    crate::os::flush_stdout();
}

/// `core::os::stdin_open`: standard input's handle, a connection's, or -1 (`os.stdio.3`).
#[unsafe(export_name = "moddil_rt_os_stdin_open")]
pub extern "C" fn os_stdin_open() -> u64 {
    with_os(|os| os.map_or(-1, |os| os.stdin())) as u64
}

/// `core::os::wall_clock`: under a test, the epoch, so a run replays.
#[unsafe(export_name = "moddil_rt_os_wall_clock")]
pub extern "C" fn os_wall_clock() -> u64 {
    let real = with_os(|os| os.is_some());
    if real {
        crate::os::wall_clock() as u64
    } else {
        0
    }
}

/// `core::os::random`: under a test, a fixed number, so a run replays.
#[unsafe(export_name = "moddil_rt_os_random")]
pub extern "C" fn os_random() -> u64 {
    let real = with_os(|os| os.is_some());
    if real {
        crate::os::random().max(1) as u64
    } else {
        4
    }
}

/// `core::gpu::start` (`gpu.launch.1`): starts kernel `source` (`sn` bytes at `sp`) with the
/// `pn` bytes of parameters at `pp` and the memory they hold (`gpu.memory.2`: the `mn` slices
/// at `mp`, each a `&[u8]` as Moddil lays one out), over a `width` by `height` image, as `mode`
/// says (1 show it, 2 read it back), without waiting for it: the launch's number, or 0 if none
/// started. Only a run of `main` has a GPU, and only in a browser: a test's never does, so it
/// replays.
///
/// # Safety
///
/// Each pointer points to as many bytes, or slices, as its length says, and each slice to as
/// many bytes as it says.
#[allow(unsafe_code, clippy::too_many_arguments)]
#[unsafe(export_name = "moddil_rt_gpu_start")]
pub unsafe extern "C" fn gpu_start(
    sp: *const u8,
    sn: u64,
    pp: *const u8,
    pn: u64,
    mp: *const u8,
    mn: u64,
    width: u64,
    height: u64,
    tile_width: u64,
    tile_height: u64,
    mode: u64,
) -> u64 {
    if !with_os(|os| os.is_some()) {
        return 0;
    }
    // SAFETY: as the caller promises.
    let (source, params, memory) = unsafe {
        (
            std::str::from_utf8_unchecked(std::slice::from_raw_parts(sp, sn as usize)),
            std::slice::from_raw_parts(pp, pn as usize),
            std::slice::from_raw_parts(mp.cast::<crate::os::Bytes>(), mn as usize),
        )
    };
    u64::from(crate::os::gpu_start(
        source,
        params,
        memory,
        width as i64,
        height as i64,
        (tile_width as u32, tile_height as u32),
        mode as u32,
    ))
}

/// `core::gpu::collect` (`gpu.launch.1`): the pixels launch `launch` read back, into the `on`
/// words at `op`: how many.
///
/// # Safety
///
/// `op` points to `on` writable words.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_gpu_collect")]
pub unsafe extern "C" fn gpu_collect(launch: u64, op: *mut u32, on: u64) -> u64 {
    if !with_os(|os| os.is_some()) {
        return 0;
    }
    // SAFETY: as the caller promises.
    let out = unsafe { std::slice::from_raw_parts_mut(op, on as usize) };
    u64::from(crate::os::gpu_collect(launch as u32, out))
}

/// `core::gpu::trap_tile` (`gpu.trap.2`): which tile's instance launch `launch` trapped in,
/// counted row by row, or -1.
#[unsafe(export_name = "moddil_rt_gpu_trap_tile")]
pub extern "C" fn gpu_trap_tile(launch: u64) -> u64 {
    if !with_os(|os| os.is_some()) {
        return -1i64 as u64;
    }
    i64::from(crate::os::gpu_trap_tile(launch as u32)) as u64
}

thread_local! {
    /// The kernel instance this thread runs, by its tile's place in the image (`gpu.trap.2`):
    /// a kernel does not suspend, so the thread is in it until it ends, or traps.
    static INSTANCE: Cell<Option<(i64, i64)>> = const { Cell::new(None) };
}

/// What a trap in the kernel instance for the tile at (`x`, `y`) says of it (`gpu.trap.2`), as
/// the interpreter says it.
fn instance_note(x: i64, y: i64) -> String {
    format!("in the kernel instance of the tile at ({x}, {y})")
}

/// `core::gpu::instance` (`gpu.trap.2`): the code that follows, until `instance_end`, is the
/// kernel instance for the tile at (`x`, `y`), which a trap in it names.
#[unsafe(export_name = "moddil_rt_gpu_instance")]
pub extern "C" fn gpu_instance(x: u64, y: u64) {
    INSTANCE.with(|i| i.set(Some((x as i64, y as i64))));
}

/// `core::gpu::instance_end` (`gpu.trap.2`): the kernel instance has ended.
#[unsafe(export_name = "moddil_rt_gpu_instance_end")]
pub extern "C" fn gpu_instance_end() {
    INSTANCE.with(|i| i.set(None));
}

/// `core::gpu::release` (`gpu.launch.1`): launch `launch` is given up.
#[unsafe(export_name = "moddil_rt_gpu_release")]
pub extern "C" fn gpu_release(launch: u64) {
    if with_os(|os| os.is_some()) {
        crate::os::gpu_release(launch as u32);
    }
}

/// `core::gpu::show` (`gpu.1`): shows the `n` pixels at `p`, a `width` by `height` image drawn
/// on the CPU, in the page. Only a run of `main` in a browser has a page.
///
/// # Safety
///
/// `p` points to `n` words.
#[unsafe(export_name = "moddil_rt_gpu_show")]
pub unsafe extern "C" fn gpu_show(p: *const u32, n: u64, width: u64, height: u64) {
    if !with_os(|os| os.is_some()) {
        return;
    }
    // SAFETY: as the caller promises.
    let pixels = unsafe { std::slice::from_raw_parts(p, n as usize) };
    crate::os::gpu_show(pixels, width as i64, height as i64);
}

thread_local! {
    /// Whether the last call from C into an `#[export]` function on this thread trapped
    /// (`ffi.export.3`).
    static EXPORT_TRAPPED: Cell<bool> = const { Cell::new(false) };
}

/// Starts the runtime for a Moddil function called from C (`ffi.export.1`): on each thread's
/// first call into the library (the runtime's context is the thread's). It clears what
/// [`trapped`] says, which is about the call it starts.
#[unsafe(export_name = "moddil_rt_export_begin")]
pub extern "C" fn export_begin() {
    if CTX.with(|c| c.borrow().is_none()) {
        begin_run();
    }
    EXPORT_TRAPPED.with(|t| t.set(false));
}

/// A trap in an `#[export]` function called from C (`ffi.export.3`): the library does not end
/// its host. The call gives C a value (the result type's zero, or its `on_trap`), and
/// [`trapped`] says it trapped.
#[unsafe(export_name = "moddil_rt_export_trapped")]
pub extern "C" fn export_trapped() {
    eprintln!("moddil: a trap in a Moddil function called from C; `moddil_trapped()` says so");
    EXPORT_TRAPPED.with(|t| t.set(true));
}

/// `moddil_trapped()`, for C (`ffi.export.3`): 1 if the last call into an `#[export]` function
/// on this thread trapped, else 0.
#[unsafe(export_name = "moddil_trapped")]
pub extern "C" fn trapped() -> i32 {
    EXPORT_TRAPPED.with(|t| t.get()).into()
}

/// A trap in a Moddil function C calls through a function pointer (`type.fnptr.1`): it has no
/// value to give C, so the process ends, as a built program's does (`EX_SOFTWARE`).
#[unsafe(export_name = "moddil_rt_callback_trapped")]
pub extern "C" fn callback_trapped() {
    crate::os::flush_stdout();
    eprintln!("moddil: a trap in a Moddil function called from C; the process ends");
    std::process::exit(crate::TRAPPED.into());
}

/// `core::gpu::frame` (`gpu.1`): the next frame's 8 words into `out`. Outside a run of `main`
/// (a test) there is no window, so the frame asks to stop.
///
/// # Safety
///
/// `out` points to 8 writable words.
#[unsafe(export_name = "moddil_rt_gpu_frame")]
pub unsafe extern "C" fn gpu_frame(out: *mut i64) {
    let mut words = [0, 0, 0, 0, 0, 0, 0, 1];
    if with_os(|os| os.is_some()) {
        crate::os::gpu_frame(&mut words);
    }
    // SAFETY: as the caller promises.
    unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), out, 8) };
}

/// `core::os::term_open`: the terminal's handle, a connection's, or -1 (`os.term.1`).
#[unsafe(export_name = "moddil_rt_os_term_open")]
pub extern "C" fn os_term_open() -> u64 {
    with_os(|os| os.map_or(-1, |os| os.terminal())) as u64
}

/// `core::os::term_size`: the terminal's columns times 65536 plus its rows, or 0.
#[unsafe(export_name = "moddil_rt_os_term_size")]
pub extern "C" fn os_term_size() -> u64 {
    with_os(|os| os.map_or(0, |os| os.term_size())) as u64
}

/// `core::os::term_raw`: raw mode on (`on` not 0) or off; 0, or -1 with no terminal.
#[unsafe(export_name = "moddil_rt_os_term_raw")]
pub extern "C" fn os_term_raw(on: u64) -> u64 {
    with_os(|os| os.map_or(-1, |os| os.term_raw(on != 0))) as u64
}

/// `core::os::listen`: a listener's handle, or -1.
#[unsafe(export_name = "moddil_rt_os_listen")]
pub extern "C" fn os_listen(port: u64) -> u64 {
    let port = u16::try_from(port).unwrap_or(0);
    with_os(|os| os.map_or(-1, |os| os.listen(port))) as u64
}

/// `core::os::connect`: to `port` at the host named by the `n` bytes at `p`; a connection's
/// handle, or -1.
///
/// # Safety
///
/// `p` points to `n` bytes of UTF-8.
#[unsafe(export_name = "moddil_rt_os_connect")]
pub unsafe extern "C" fn os_connect(p: *const u8, n: u64, port: u64) -> u64 {
    // SAFETY: the caller gives `n` bytes of text at `p`.
    let host = unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(p, n as usize)) }
        .to_string();
    let port = u16::try_from(port).unwrap_or(0);
    #[cfg(not(target_arch = "wasm32"))]
    let id = with_net(-1, |n| {
        n.connect(&host, port, crate::executors::reactor_here())
    });
    #[cfg(target_arch = "wasm32")]
    let id = with_net(-1, |n| n.connect(&host, port));
    id as u64
}

/// `core::os::fetch` (`os.web.2`): request `method` (the `mn` bytes at `mp`) of the `bn` bytes
/// at `bp` to the URL in the `un` bytes at `up`, with the header lines in the `hn` bytes at
/// `hp`, through the host's `fetch`; the handle of the
/// connection its answer arrives on, or -1 where there is none (natively).
///
/// # Safety
///
/// `mp`, `up` and `hp` point to `mn`, `un` and `hn` bytes of UTF-8, and `bp` to `bn` bytes.
#[unsafe(export_name = "moddil_rt_os_fetch")]
pub unsafe extern "C" fn os_fetch(
    mp: *const u8,
    mn: u64,
    up: *const u8,
    un: u64,
    hp: *const u8,
    hn: u64,
    bp: *const u8,
    bn: u64,
) -> u64 {
    #[cfg(not(target_arch = "wasm32"))]
    let id: i64 = {
        let _ = (mp, mn, up, un, hp, hn, bp, bn);
        -1
    };
    #[cfg(target_arch = "wasm32")]
    let id = {
        // SAFETY: the caller gives the bytes at each pointer, the first three text.
        let (method, url, headers, body) = unsafe {
            (
                std::str::from_utf8_unchecked(std::slice::from_raw_parts(mp, mn as usize)),
                std::str::from_utf8_unchecked(std::slice::from_raw_parts(up, un as usize)),
                std::str::from_utf8_unchecked(std::slice::from_raw_parts(hp, hn as usize)),
                std::slice::from_raw_parts(bp, bn as usize),
            )
        };
        with_net(-1, |n| n.fetch(method, url, headers, body))
    };
    id as u64
}

/// The channel the OS feeds for `id`, of the kind [`Channel`] numbers.
#[unsafe(export_name = "moddil_rt_os_channel")]
pub extern "C" fn os_channel(kind: u64, id: u64) -> u64 {
    use crate::sched::OsSource;
    let kind = match Channel::of(kind) {
        Channel::Incoming => OsSource::Incoming,
        Channel::Arrivals => OsSource::Arrivals,
        Channel::Signals => OsSource::Signals,
        Channel::Room => OsSource::Room,
        Channel::Launch => OsSource::Launch,
    };
    // A connection is served from the reactor of the worker whose task asks for its bytes.
    #[cfg(not(target_arch = "wasm32"))]
    if matches!(kind, OsSource::Arrivals) {
        follow(id as usize);
    }
    with(|s| s.sched.os_channel(kind, id as usize) as u64)
}

/// Has connection `conn` follow the running task to its worker's reactor
/// ([`crate::os::Net::follow`]), without the run's lock.
#[cfg(not(target_arch = "wasm32"))]
fn follow(conn: usize) {
    let c = ctx();
    if let Some(n) = c.net.get() {
        n.follow(conn, |events| brought(&c, events));
    }
}

/// What a turn of a reactor taken by a task's thread brought.
#[cfg(not(target_arch = "wasm32"))]
fn brought(c: &Arc<Ctx>, events: Vec<crate::os::Event>) {
    if !events.is_empty() {
        crate::reactor::deliver(c, events);
    }
}

/// `core::os::take`: connection `conn`'s bytes into the `n` at `out`; how many.
///
/// # Safety
///
/// `out` points to `n` writable bytes.
#[unsafe(export_name = "moddil_rt_os_take")]
pub unsafe extern "C" fn os_take(conn: u64, out: *mut u8, n: u64) -> u64 {
    // SAFETY: the caller gives `n` bytes at `out`.
    let buf = unsafe { std::slice::from_raw_parts_mut(out, n as usize) };
    #[cfg(not(target_arch = "wasm32"))]
    let n = {
        let c = ctx();
        c.net.get().map_or(0, |n| {
            n.take(conn as usize, buf, |events| brought(&c, events))
        })
    };
    #[cfg(target_arch = "wasm32")]
    let n = with_net(0, |n| n.take(conn as usize, buf));
    n as u64
}

/// `core::os::take_line`: what standard input, handle `id`, has, as far as its first line
/// feed, into the `n` at `out`; how many.
///
/// # Safety
///
/// `out` points to `n` writable bytes.
#[unsafe(export_name = "moddil_rt_os_take_line")]
pub unsafe extern "C" fn os_take_line(id: u64, out: *mut u8, n: u64) -> u64 {
    // SAFETY: the caller gives `n` bytes at `out`.
    let buf = unsafe { std::slice::from_raw_parts_mut(out, n as usize) };
    #[cfg(not(target_arch = "wasm32"))]
    let n = ctx().net.get().map_or(0, |n| n.take_line(id as usize, buf));
    #[cfg(target_arch = "wasm32")]
    let n = with_net(0, |n| n.take_line(id as usize, buf));
    n as u64
}

/// `core::os::send`: the `n` bytes at `p` on connection `conn`; 1 if they went.
///
/// # Safety
///
/// `p` points to `n` bytes.
#[unsafe(export_name = "moddil_rt_os_send")]
pub unsafe extern "C" fn os_send(conn: u64, p: *const u8, n: u64) -> u8 {
    // SAFETY: the caller gives `n` bytes at `p`.
    let bytes = unsafe { std::slice::from_raw_parts(p, n as usize) };
    u8::from(with_net(false, |n| n.write(conn as usize, bytes)))
}

/// `core::os::unsent`: how many bytes written to connection `conn` its socket has not taken.
#[unsafe(export_name = "moddil_rt_os_unsent")]
pub extern "C" fn os_unsent(conn: u64) -> u64 {
    with_net(0, |n| n.unsent(conn as usize)) as u64
}

/// `core::os::web_crypto` (`os.web.1`): Web Crypto's operation `op` on the `an`, `bn` and `cn`
/// bytes at `ap`, `bp` and `cp`, its result written to the `on` bytes at `out`; how many it
/// wrote, -1 if it refused, -2 where there is none. Not only for a run of `main`: a test's runs
/// too, as it computes and keeps no state.
///
/// # Safety
///
/// Each pointer points to as many bytes as its length says.
#[allow(unsafe_code, clippy::too_many_arguments)]
#[unsafe(export_name = "moddil_rt_os_web_crypto")]
pub unsafe extern "C" fn os_web_crypto(
    op: u64,
    ap: *const u8,
    an: u64,
    bp: *const u8,
    bn: u64,
    cp: *const u8,
    cn: u64,
    out: *mut u8,
    on: u64,
) -> u64 {
    // SAFETY: the caller gives the bytes at each pointer.
    let (a, b, c, out) = unsafe {
        (
            std::slice::from_raw_parts(ap, an as usize),
            std::slice::from_raw_parts(bp, bn as usize),
            std::slice::from_raw_parts(cp, cn as usize),
            std::slice::from_raw_parts_mut(out, on as usize),
        )
    };
    crate::os::web_crypto(op as i64, a, b, c, out) as u64
}

/// The `n` bytes of text at `p`.
///
/// # Safety
///
/// `p` points to `n` bytes of UTF-8.
unsafe fn text_at(p: *const u8, n: u64) -> String {
    // SAFETY: as the caller says.
    unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(p, n as usize)) }.to_string()
}

/// `core::os::file_open` (`os.file.1`): the file at the `n` bytes of text at `p`, resolved at
/// root `at`, in `mode`. Each file function gives way while it is done (`crate::files`).
///
/// # Safety
///
/// `p` points to `n` bytes of UTF-8.
#[unsafe(export_name = "moddil_rt_os_file_open")]
pub unsafe extern "C" fn os_file_open(at: u64, p: *const u8, n: u64, mode: u64) -> u64 {
    // SAFETY: as the caller says.
    let path = unsafe { text_at(p, n) };
    crate::files::open(at as i64, &path, mode as i64) as u64
}

/// `core::os::file_read`: into the `n` bytes at `out`, from file `id`.
///
/// # Safety
///
/// `out` points to `n` bytes.
#[unsafe(export_name = "moddil_rt_os_file_read")]
pub unsafe extern "C" fn os_file_read(id: u64, out: *mut u8, n: u64) -> u64 {
    // SAFETY: as the caller says.
    let buf = unsafe { std::slice::from_raw_parts_mut(out, n as usize) };
    crate::files::read(id as i64, None, buf) as u64
}

/// `core::os::file_write`: the `n` bytes at `p`, to file `id`.
///
/// # Safety
///
/// `p` points to `n` bytes.
#[unsafe(export_name = "moddil_rt_os_file_write")]
pub unsafe extern "C" fn os_file_write(id: u64, p: *const u8, n: u64) -> u64 {
    // SAFETY: as the caller says.
    let bytes = unsafe { std::slice::from_raw_parts(p, n as usize) };
    crate::files::write(id as i64, None, bytes) as u64
}

/// `core::os::file_close`.
#[unsafe(export_name = "moddil_rt_os_file_close")]
pub extern "C" fn os_file_close(id: u64) -> u64 {
    crate::files::close(id as i64) as u64
}

/// What [`FileCtl`] numbers, of file `id`: a seek to `a` from `b`.
#[unsafe(export_name = "moddil_rt_os_file_ctl")]
pub extern "C" fn os_file_ctl(what: u64, id: u64, a: u64, b: u64) -> u64 {
    let id = id as i64;
    (match FileCtl::of(what) {
        FileCtl::Seek => crate::files::seek(id, a as i64, b as i64),
        FileCtl::Sync => crate::files::sync(id, false),
        FileCtl::SyncData => crate::files::sync(id, true),
    }) as u64
}

/// What [`FileAt`] numbers: file `id` at `offset`, and the `n` bytes at `p`.
///
/// # Safety
///
/// `p` points to `n` bytes.
#[unsafe(export_name = "moddil_rt_os_file_at")]
pub unsafe extern "C" fn os_file_at(what: u64, id: u64, offset: u64, p: *mut u8, n: u64) -> u64 {
    // SAFETY: as the caller says.
    let buf = unsafe { std::slice::from_raw_parts_mut(p, n as usize) };
    let (id, offset) = (id as i64, Some(offset as i64));
    (match FileAt::of(what) {
        FileAt::Read => crate::files::read(id, offset, buf),
        FileAt::Write => crate::files::write(id, offset, buf),
        FileAt::Stat => crate::files::stat_open(id, buf),
    }) as u64
}

/// What [`FilePath`] numbers, of the path in the `n` bytes of text at `p`, resolved at root `at`.
///
/// # Safety
///
/// `p` points to `n` bytes of UTF-8.
#[unsafe(export_name = "moddil_rt_os_file_path")]
pub unsafe extern "C" fn os_file_path(what: u64, at: u64, p: *const u8, n: u64) -> u64 {
    // SAFETY: as the caller says.
    let path = unsafe { text_at(p, n) };
    let at = at as i64;
    let paths = |io: fn(&crate::files::Fs, i64, &str) -> i64| {
        crate::files::on_paths(|fs| io(fs, at, &path))
    };
    (match FilePath::of(what) {
        FilePath::Size => {
            // What is at the path, as `file_stat` asks: a directory has no size.
            let mut st = [0u8; 56];
            match crate::files::stat(at, &path, true, &mut st) {
                0 => {
                    let field = |k: usize| {
                        i64::from_le_bytes(st[k * 8..k * 8 + 8].try_into().expect("8 bytes"))
                    };
                    // A directory's kind (`KIND_DIR`), and its error (`IS_DIR`).
                    if field(0) == 1 { -4 } else { field(1) }
                }
                c => c,
            }
        }
        FilePath::Remove => paths(|fs, at, p| fs.remove(at, p)),
        FilePath::CreateDir => paths(|fs, at, p| fs.create_dir(at, p)),
        FilePath::Root => crate::files::root(at, &path),
    }) as u64
}

/// What [`FilePaths`] numbers, at root `at`: of the path in the `n` bytes of text at `p`, and the `m`
/// bytes at `q`, the second path's text (the link's, for `symlink`, whose target is the first)
/// or where the result goes.
///
/// # Safety
///
/// `p` points to `n` bytes of UTF-8, and `q` to `m` bytes, of UTF-8 for a path.
#[unsafe(export_name = "moddil_rt_os_file_paths")]
pub unsafe extern "C" fn os_file_paths(
    what: u64,
    at: u64,
    p: *const u8,
    n: u64,
    q: *mut u8,
    m: u64,
) -> u64 {
    // SAFETY: as the caller says.
    let path = unsafe { text_at(p, n) };
    // SAFETY: as the caller says.
    let out = unsafe { std::slice::from_raw_parts_mut(q, m as usize) };
    let second = || String::from_utf8_lossy(out).into_owned();
    let at = at as i64;
    (match FilePaths::of(what) {
        FilePaths::Rename => crate::files::on_paths(|fs| fs.rename(at, &path, &second())),
        FilePaths::List => crate::files::on_paths(|fs| fs.list(at, &path, out)),
        FilePaths::Stat => crate::files::stat(at, &path, true, out),
        FilePaths::LinkStat => crate::files::stat(at, &path, false, out),
        FilePaths::Symlink => crate::files::on_paths(|fs| fs.symlink(at, &path, &second())),
        FilePaths::ReadLink => crate::files::on_paths(|fs| fs.read_link(at, &path, out)),
        FilePaths::HardLink => crate::files::on_paths(|fs| fs.hard_link(at, &path, &second())),
    }) as u64
}

/// What [`FileSet`] numbers, of the path in the `n` bytes of text at `p`, resolved at root `at`:
/// the times modified and accessed `a` and `b`, whether it is read-only `a`, or the mode `a`. Of
/// an open file `at` is its number, and there is no path.
///
/// # Safety
///
/// `p` points to `n` bytes of UTF-8.
#[unsafe(export_name = "moddil_rt_os_file_set")]
pub unsafe extern "C" fn os_file_set(
    what: u64,
    at: u64,
    p: *const u8,
    n: u64,
    a: u64,
    b: u64,
) -> u64 {
    let (at, a, b) = (at as i64, a as i64, b as i64);
    let what = FileSet::of(what);
    if matches!(
        what,
        FileSet::TimesOpen | FileSet::ReadOnlyOpen | FileSet::ModeOpen
    ) {
        return crate::files::set_open(what, at, a, b) as u64;
    }
    // SAFETY: as the caller says.
    let path = unsafe { text_at(p, n) };
    crate::files::on_paths(|fs| match what {
        FileSet::Times | FileSet::TimesOpen => fs.set_times(at, &path, a, b),
        FileSet::ReadOnly | FileSet::ReadOnlyOpen => fs.set_read_only(at, &path, a != 0),
        FileSet::Mode | FileSet::ModeOpen => fs.set_mode(at, &path, a),
    }) as u64
}

/// `core::os::close`.
#[unsafe(export_name = "moddil_rt_os_close")]
pub extern "C" fn os_close(id: u64) {
    with_net((), |n| n.close(id as usize));
}

/// `Sender::clone`.
#[unsafe(export_name = "moddil_rt_clone_sender")]
pub extern "C" fn clone_sender(c: u64) {
    let me = me();
    with(|s| {
        s.sched.clone_sender(c as usize);
        s.sched.holds(c as usize, me, true, None);
    });
}

/// A `Sender` dropped.
#[unsafe(export_name = "moddil_rt_drop_sender")]
pub extern "C" fn drop_sender(c: u64) {
    let me = me();
    with(|s| {
        s.sched.lets_go(c as usize, me);
        s.sched.drop_sender(c as usize);
    });
}

/// The receiver of channel `c` is gone: what it holds is dropped with `drop`. 0, or the status
/// of a destructor's trap.
#[unsafe(export_name = "moddil_rt_drop_receiver")]
pub extern "C" fn drop_receiver(c: u64, drop: Option<DropFn>) -> u8 {
    let left = with(|s| s.sched.drop_receiver(c as usize));
    match drop {
        Some(d) => drop_all(left.into_iter().map(|v| (d, v)).collect()),
        None => 0,
    }
}

/// `Sender::send` of the `n` bytes at `v`: 0, or 2 if the receiver is gone (the value then
/// dropped with `drop`), or 3 to unwind.
#[unsafe(export_name = "moddil_rt_send")]
pub extern "C" fn send(
    c: u64,
    v: *const u8,
    n: u64,
    drop: Option<DropFn>,
    site: u32,
    tracked: u8,
) -> u8 {
    let c = c as usize;
    let value = bytes(v, n);
    let mut pending = Some(value);
    let mut sent: Option<u64> = None;
    let mut closed = None;
    let status = waiting(site, tracked != 0, |s, me| {
        if s.sched.cancelled(me) {
            s.sched.start_unwinding(me);
            return Some(3);
        }
        if let Some(k) = sent {
            if !s.sched.taken(c, k) {
                s.sched.block(me, Wait::Taken(c, k));
                return None;
            }
            return Some(if s.sched.receiver_alive(c) { 0 } else { 2 });
        }
        if !s.sched.receiver_alive(c) {
            closed = pending.take();
            return Some(2);
        }
        if !s.sched.can_send(c) {
            s.sched.block(me, Wait::Send(c));
            return None;
        }
        s.sched.used(c, me, true);
        let (k, rendezvous) = s.sched.push(c, pending.take().expect("a value to send"));
        if rendezvous {
            sent = Some(k);
            s.sched.block(me, Wait::Taken(c, k));
            return None;
        }
        Some(0)
    });
    if let (Some(v), Some(d)) = (closed.or(if status == 3 { pending } else { None }), drop) {
        let dropped = drop_all(vec![(d, v)]);
        if dropped != 0 {
            return dropped;
        }
    }
    status
}

/// `Receiver::recv`: 0 and the value at `out`, 5 for `None` (no senders left), or 3 to
/// unwind.
#[unsafe(export_name = "moddil_rt_recv")]
pub extern "C" fn recv(c: u64, out: *mut u8, site: u32, tracked: u8) -> u8 {
    let c = c as usize;
    waiting(site, tracked != 0, |s, me| {
        if s.sched.cancelled(me) {
            s.sched.start_unwinding(me);
            return Some(3);
        }
        if !s.sched.can_recv(c) {
            s.sched.block(me, Wait::Recv(c));
            return None;
        }
        s.sched.used(c, me, false);
        Some(match s.sched.pop(c) {
            Some(v) => {
                put(&v, out);
                0
            }
            None => 5,
        })
    })
}

/// `__select`'s wait: the first of the `n` operations (each a kind and a handle: 0 receive,
/// 1 send, 2 join, 3 stop) that is ready, by its index; or -1 for a trap, -3 to unwind.
///
/// # Safety
///
/// `ops` points to `n` pairs of words.
#[unsafe(export_name = "moddil_rt_select")]
pub unsafe extern "C" fn select(n: u64, ops: *const u64, site: u32, tracked: u8) -> i64 {
    // SAFETY: as the caller says.
    let raw = unsafe { std::slice::from_raw_parts(ops, 2 * n as usize) };
    let ops: Vec<Op> = raw
        .chunks(2)
        .map(|p| match p[0] {
            0 => Op::Recv(p[1] as usize),
            1 => Op::Send(p[1] as usize),
            2 => Op::Join(p[1] as usize),
            _ => Op::Stop,
        })
        .collect();
    let mut chosen = 0;
    let status = waiting(site, tracked != 0, |s, me| {
        if s.sched.cancelled(me) {
            s.sched.start_unwinding(me);
            return Some(3);
        }
        match ops.iter().position(|o| s.sched.op_ready(me, o)) {
            Some(i) => {
                chosen = i;
                Some(0)
            }
            None => {
                s.sched.block(me, Wait::Select(ops.clone()));
                None
            }
        }
    });
    match status {
        0 => chosen as i64,
        3 => -3,
        _ => -1,
    }
}

/// A `select` arm's receive, which is ready: as [`recv`].
#[unsafe(export_name = "moddil_rt_recv_now")]
pub extern "C" fn recv_now(c: u64, out: *mut u8) -> u8 {
    let me = me();
    with(|s| {
        s.sched.used(c as usize, me, false);
        popped(s.sched.pop(c as usize), out)
    })
}

/// A value received, written to `out`: 0, or 5 for none.
fn popped(v: Option<Vec<u8>>, out: *mut u8) -> u8 {
    match v {
        Some(v) => {
            put(&v, out);
            0
        }
        None => 5,
    }
}

/// A `select` arm's send, which is ready: 0, or 2 if the receiver is gone (the value dropped).
/// On a rendezvous channel the arm is done once the value is received (`task.select.1`): it
/// waits for that, giving 2 if the receiver goes first, or 1 or 3 to trap or unwind.
#[unsafe(export_name = "moddil_rt_send_now")]
pub extern "C" fn send_now(
    c: u64,
    v: *const u8,
    n: u64,
    drop: Option<DropFn>,
    site: u32,
    tracked: u8,
) -> u8 {
    let c = c as usize;
    let value = bytes(v, n);
    let (closed, sent) = with(|s| {
        if s.sched.receiver_alive(c) {
            s.sched.used(c, me(), true);
            let (k, rendezvous) = s.sched.push(c, value);
            (None, rendezvous.then_some(k))
        } else {
            (Some(value), None)
        }
    });
    if let Some(k) = sent {
        return waiting(site, tracked != 0, |s, me| {
            if s.sched.cancelled(me) {
                s.sched.start_unwinding(me);
                return Some(3);
            }
            if !s.sched.taken(c, k) {
                s.sched.block(me, Wait::Taken(c, k));
                return None;
            }
            Some(if s.sched.receiver_alive(c) { 0 } else { 2 })
        });
    }
    match (closed, drop) {
        (Some(v), Some(d)) => match drop_all(vec![(d, v)]) {
            0 => 2,
            trapped => trapped,
        },
        (Some(_), None) => 2,
        (None, _) => 0,
    }
}

/// A `select` arm's join, which is ready: as [`join`].
#[unsafe(export_name = "moddil_rt_join_now")]
pub extern "C" fn join_now(t: u64, out: *mut u8, err: *mut u8) -> u8 {
    let me = me();
    let mut joined = None;
    let status = with(|s| match s.sched.take(t as usize) {
        Some(Outcome::Value(v)) => {
            s.sched.joined(me, t as usize);
            put(&v, out);
            0
        }
        Some(Outcome::Error(e)) => {
            put(&e, err);
            if let Some(trace) = s.ended_traces.remove(&(t as usize)) {
                joined = Some(trace);
            }
            2
        }
        _ => {
            s.sched.start_unwinding(me);
            3
        }
    });
    if let Some(trace) = joined {
        adopt_trace(trace);
    }
    status
}
