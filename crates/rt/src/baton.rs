//! The baton (`task.sched.1`): how the one task that runs hands the turn to another and waits
//! for its own, how a task starts, and how the code of a task and the drop glue of a value are
//! called. Everything else about tasks ([`crate::run`], [`crate::sched`]) is the same on every
//! target; this is what is not.
//!
//! - **Workers** (native code): each task but the run's own is a coroutine (`corosensei`), with
//!   a stack of its own, which a worker thread resumes once the task has a turn and which gives
//!   the worker back where it waits for its turn again; there is a worker for each turn. The run's
//!   own task runs on the thread that began the run, waiting on the run's condition variable.
//! - **JSPI** (`wasm32`): each task is a call the host started as a promising one; handing over
//!   calls the host's suspending `moddil_host_switch`, which resumes the next task's call and
//!   returns once this one's turn comes again. The code and the glue are slots in the program's
//!   table, called through the shim module the program is linked with.

#![allow(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use workers::*;

#[cfg(target_arch = "wasm32")]
pub(crate) use jspi::*;

#[cfg(target_arch = "wasm32")]
pub use jspi::{DropFn, TaskFn, task};
#[cfg(not(target_arch = "wasm32"))]
pub use workers::{DropFn, TaskFn};

#[cfg(not(target_arch = "wasm32"))]
mod workers {
    use std::cell::{Cell, UnsafeCell};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

    use corosensei::stack::DefaultStack;
    use corosensei::{Coroutine, CoroutineResult, Yielder};

    use crate::executors::{Group, Queues};
    use crate::sync::{AtomicBool, RwLock};
    use crate::whereabouts::Whereabouts;

    use crate::run::{Ctx, Start, State, TaskLocals, enter_task, me, run_task, running};

    /// How much stack a task reserves: committed as it is used, with a guard page below.
    const TASK_STACK: usize = 256 * 1024 * 1024;

    /// How many stacks of ended tasks the process keeps for tasks to come.
    const SPARE_STACKS: usize = 64;

    /// The run's own task, which runs on the thread that began the run, not on a worker.
    const HOST: usize = 0;

    /// A task's code: its closure's body, given its captures and its argument, writing its
    /// result to `out` and an error to `err`, in the platform's C convention: its status.
    pub type TaskFn = extern "C" fn(*mut u8, u64, *mut u8, *mut u8) -> i8;

    /// A function that drops the value at its argument (the value's drop glue, in the
    /// platform's C convention): 0, or the status of a trap in a destructor.
    pub type DropFn = extern "C" fn(*mut u8) -> i8;

    /// Why a task's coroutine gives its worker back.
    enum Pause {
        /// It waits for its turn.
        Wait,
        /// The run is over and the task runs no more of its code: its coroutine is left.
        Abandon,
        /// It begins a blocking call, to make on a worker of these queues' executor.
        Blocking(Arc<Queues>),
    }

    /// A task's coroutine, and what it keeps of its thread's state while it is not running.
    struct Task {
        co: Coroutine<(), Pause, (), DefaultStack>,
        locals: TaskLocals,
        fiber: fiber::Fiber,
    }

    /// A task's fiber under ThreadSanitizer (`--cfg moddil_tsan`, `ci.py tsan`): what it tells
    /// the sanitizer of the switches between a worker's stack and a task's, which it cannot see
    /// for itself. A switch is told just before it is made: to the task's fiber before its worker
    /// resumes it, to the worker's before the task suspends or ends. The sanitizer keeps no
    /// calls' stack across such switches (`ci.py tsan` builds without its function entries and
    /// exits), so a report gives each access's function alone. Built otherwise, nothing.
    #[cfg(moddil_tsan)]
    mod fiber {
        use std::cell::Cell;
        use std::ffi::c_void;

        unsafe extern "C" {
            fn __tsan_get_current_fiber() -> *mut c_void;
            fn __tsan_create_fiber(flags: u32) -> *mut c_void;
            fn __tsan_destroy_fiber(fiber: *mut c_void);
            fn __tsan_switch_to_fiber(fiber: *mut c_void, flags: u32);
        }

        thread_local! {
            /// On a worker running a task, the worker's own fiber.
            static WORKER: Cell<*mut c_void> = const { Cell::new(std::ptr::null_mut()) };
        }

        pub(super) struct Fiber(*mut c_void);

        impl Fiber {
            pub(super) fn new() -> Fiber {
                // SAFETY: the sanitizer's own call; 0, no flags.
                Fiber(unsafe { __tsan_create_fiber(0) })
            }

            /// The worker is about to resume the task: its accesses are the task's from now on,
            /// after the worker's (0: the switch orders them).
            pub(super) fn enter(&self) {
                // SAFETY: the sanitizer's own calls, with a fiber it made.
                unsafe {
                    WORKER.with(|w| w.set(__tsan_get_current_fiber()));
                    __tsan_switch_to_fiber(self.0, 0);
                }
            }
        }

        /// The running task is about to suspend or end: the accesses are its worker's again.
        pub(super) fn leave() {
            // SAFETY: the worker's fiber, which `enter` recorded on this thread.
            unsafe { __tsan_switch_to_fiber(WORKER.with(Cell::get), 0) };
        }

        impl Drop for Fiber {
            fn drop(&mut self) {
                // SAFETY: made by `new`; not the running fiber, as its task has ended.
                unsafe { __tsan_destroy_fiber(self.0) };
            }
        }
    }

    #[cfg(not(moddil_tsan))]
    mod fiber {
        pub(super) struct Fiber;

        impl Fiber {
            pub(super) fn new() -> Fiber {
                Fiber
            }

            #[inline(always)]
            pub(super) fn enter(&self) {}
        }

        #[inline(always)]
        pub(super) fn leave() {}
    }

    /// What a task's slot holds of it.
    enum Coro {
        /// Not yet started: what starts it.
        Start(Start),
        /// Suspended.
        Suspended(Task),
        /// Running on a worker, which has it, or ended.
        Gone,
    }

    /// A task's slot: its coroutine, and where it is ([`Whereabouts`]), so that a worker files
    /// and resumes a task without the run's lock.
    pub(crate) struct Slot {
        t: usize,
        at: Whereabouts,
        started: AtomicBool,
        coro: UnsafeCell<Coro>,
        queues: OnceLock<Arc<Queues>>,
        /// The priority it is lent by a more urgent task parked at a sync cell it holds
        /// (`task.park.2`), or -1: what its worker's thread runs at while it runs it.
        lent: AtomicI64,
    }

    // SAFETY: the coroutine is touched only by the worker running the task, which took it from
    // the queues; nothing on its stack refers to a thread's locals across a suspension (the
    // runtime reads them afresh, and compiled code keeps none).
    unsafe impl Send for Slot {}
    // SAFETY: as for `Send`.
    unsafe impl Sync for Slot {}

    impl Slot {
        /// Queues the slot on its executor's queues, as one of the entries the queues hold.
        fn push(self: &Arc<Slot>) {
            let q = self.queues.get().expect("a queued task's executor");
            let raw = Arc::into_raw(self.clone()) as usize;
            // A new task is to run beside the one that spawned it: a worker is woken for
            // it at once. One that waited may be what its waker waits for next.
            if self.started.load(Ordering::Acquire) {
                q.push_woken(raw);
            } else {
                q.push(raw);
            }
        }

        /// Gives the task a turn: queued if it waits, marked to be queued again once it
        /// suspends if it runs.
        fn give_turn(self: &Arc<Slot>) {
            if self.at.give_turn() {
                self.push();
            }
        }
    }

    /// The stacks of tasks that have ended, for tasks to come: reserving one costs far more than
    /// running a short task.
    static STACKS: Mutex<Vec<DefaultStack>> = Mutex::new(Vec::new());

    /// A stack for a task: a spare one, or one reserved.
    fn stack() -> DefaultStack {
        let spare = STACKS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop();
        spare.unwrap_or_else(|| DefaultStack::new(TASK_STACK).expect("a task's stack"))
    }

    /// Keeps the stack of a task that has ended, if fewer than [`SPARE_STACKS`] are kept.
    fn spare(stack: DefaultStack) {
        let mut stacks = STACKS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if stacks.len() < SPARE_STACKS {
            stacks.push(stack);
        }
    }

    /// What the baton keeps for a run: its tasks' slots, and its executors' workers.
    #[derive(Default)]
    pub(crate) struct Baton {
        /// The tasks not yet ended, but the run's own.
        slots: HashMap<usize, Arc<Slot>>,
        /// Each executor's workers, once a task runs on it: under the deterministic runtime,
        /// the default one's alone, with one worker.
        groups: HashMap<i64, Group>,
        /// How many workers the default executor has: the run's turns when it starts.
        base: usize,
        /// The queues of the executors that lend their idle workers.
        lenders: Arc<RwLock<Vec<Arc<Queues>>>>,
        /// Whether the run has ended, and its workers with it.
        over: Arc<AtomicBool>,
    }

    thread_local! {
        /// On a worker, the running coroutine's yielder: what a task suspends through.
        static YIELDER: Cell<*const Yielder<(), Pause>> = const { Cell::new(std::ptr::null()) };
        /// On a worker, when the running task was last resumed: its slice's start.
        static RESUMED: Cell<Option<std::time::Instant>> = const { Cell::new(None) };
        /// On a worker, the preemption window the running task last looked at its slice in.
        static LOOKED: Cell<usize> = const { Cell::new(usize::MAX) };
        /// On a worker, the running task's slot (null if none), and the lending it last looked
        /// at ([`LENDINGS`]).
        static SLOT: Cell<*const Slot> = const { Cell::new(std::ptr::null()) };
        static LENT_SEEN: Cell<usize> = const { Cell::new(0) };
    }

    /// How many times a running task has been lent a priority: a task that finds it changed, at
    /// a safe point, looks at what its own is lent now.
    static LENDINGS: AtomicUsize = AtomicUsize::new(0);

    /// Task `t` holds a sync cell another has parked at, or has let one go (`task.park.2`): its
    /// worker's thread runs at the priority it is lent now, at once if this thread runs it, at
    /// its next safe point if another does, and else when it is next resumed.
    pub(crate) fn lend(s: &State, t: usize) {
        if !s.sched.has_executors() || s.turns.slots() < 2 {
            return;
        }
        let Some(slot) = s.baton.slots.get(&t) else {
            return;
        };
        let lent = s.sched.lent(t).unwrap_or(-1);
        if slot.lent.swap(lent, Ordering::AcqRel) == lent {
            return;
        }
        if t == me() && on_worker() {
            crate::executors::run_at(lent);
        } else if lent >= 0 {
            LENDINGS.fetch_add(1, Ordering::AcqRel);
            crate::run::nudge();
        }
    }

    /// At a safe point: the running task's thread runs at the priority the task is lent, if a
    /// lending has come since it last looked.
    #[inline(never)]
    pub(crate) fn relend() {
        let now = LENDINGS.load(Ordering::Acquire);
        if LENT_SEEN.with(|s| s.replace(now)) == now {
            return;
        }
        let slot = SLOT.with(Cell::get);
        // SAFETY: the worker running this task holds its slot while the task runs.
        if let Some(slot) = unsafe { slot.as_ref() } {
            crate::executors::run_at(slot.lent.load(Ordering::Acquire));
        }
    }

    /// Whether the running task, on a worker, has run its slice since it was last resumed. It
    /// looks once a preemption window, so its other checks in the window cost no clock.
    #[inline(never)]
    pub(crate) fn slice_over() -> bool {
        let window = crate::run::window();
        if LOOKED.with(|l| l.replace(window)) == window {
            return false;
        }
        RESUMED
            .with(Cell::get)
            .is_some_and(|at| at.elapsed() >= crate::run::slice())
    }

    /// Keeps task `t`, to start when it gets a turn.
    pub(crate) fn start(s: &mut State, _: &Arc<Ctx>, t: usize, spec: Start) {
        let slot = Slot {
            t,
            at: Whereabouts::new(),
            started: AtomicBool::new(false),
            coro: UnsafeCell::new(Coro::Start(spec)),
            queues: OnceLock::new(),
            lent: AtomicI64::new(-1),
        };
        s.baton.slots.insert(t, Arc::new(slot));
    }

    /// Task `t` has ended: its slot goes (its worker keeps it until it has filed the end).
    pub(crate) fn ended(s: &mut State, t: usize) {
        s.baton.slots.remove(&t);
    }

    /// The queues of executor `e` (task `t`'s, under the parallel runtime; the default one's
    /// under the deterministic runtime), its workers started the first time: their number added
    /// to the run's turns, for any but the default executor.
    fn queues_of(s: &mut State, t: usize) -> Arc<Queues> {
        s.baton.base = base(s);
        let e = if s.baton.base > 1 {
            s.sched.executor(t)
        } else {
            0
        };
        if let Some(g) = s.baton.groups.get(&e) {
            return g.queues.clone();
        }
        let spec = spec_of(s, e);
        let n = crate::executors::workers(&spec, s.baton.base);
        if e != 0 {
            s.turns.set_slots(s.turns.slots() + n);
        }
        let c = crate::run::ctx();
        let grows = crate::executors::grows(&spec);
        // In a run that has a reactor, each worker has one, but one for blocking calls: the
        // default executor's, which new connections are spread over, and any other's, which
        // a connection comes to with a task that reads it.
        let reactors = match c.net.get() {
            Some(net) if s.reactor.is_some() && !grows => {
                if e == 0 {
                    net.split(n)
                } else {
                    net.more(n)
                }
            }
            _ => 0,
        };
        let g = if grows {
            // One for blocking calls: its threads start as its tasks need them.
            crate::executors::start_growing(e, n, &s.baton.over, move |q| work(&c, q, 0))
        } else {
            crate::executors::start(e, &spec, n, &s.baton.lenders, &s.baton.over, move |q| {
                work(&c, q, reactors);
            })
        };
        let q = g.queues.clone();
        s.baton.groups.insert(e, g);
        q
    }

    /// How many workers the default executor has: the run's turns when its first executor
    /// starts.
    fn base(s: &State) -> usize {
        if s.baton.groups.is_empty() {
            s.turns.slots()
        } else {
            s.baton.base
        }
    }

    /// What executor `e` is: the default one, a pool on every core, if it is none made.
    fn spec_of(s: &State, e: i64) -> moddil_sched::Executor {
        s.sched.executor_spec(e).unwrap_or(moddil_sched::Executor {
            kind: 0,
            cores: (0, 0),
            node: -1,
            priority: 1,
            busy_poll: false,
            threads: 0,
        })
    }

    /// How many of executor `e`'s tasks run at once: its workers under the parallel runtime, and
    /// one under the deterministic runtime, whose tasks all run on the default executor's one.
    pub(crate) fn workers_of(s: &State, e: i64) -> usize {
        match base(s) {
            0 | 1 => 1,
            base => crate::executors::workers(&spec_of(s, e), base),
        }
    }

    /// A worker: runs the tasks given turns until the run ends. It takes the run's lock for
    /// none of it: a task's slot says where the task is. Its executor's workers' reactors are
    /// numbered from `reactors`, if that is not 0.
    fn work(c: &Arc<Ctx>, q: &Queues, reactors: usize) {
        if let Some(net) = c.net.get()
            && reactors > 0
            && let Some((_, i)) = crate::executors::worker()
            && reactors + i < net.reactors()
        {
            crate::executors::set_idle(crate::reactor::idle(c, net, reactors + i));
        }
        loop {
            let Some(raw) = q.next() else { return };
            // SAFETY: the queues hold slots as `Arc::into_raw` gave them, each taken once.
            let slot = unsafe { Arc::from_raw(raw as *const Slot) };
            slot.at.taken();
            let t = slot.t;
            // SAFETY: taken from the queues: this worker alone touches the coroutine.
            let coro = std::mem::replace(unsafe { &mut *slot.coro.get() }, Coro::Gone);
            let mut task = match coro {
                Coro::Start(spec) => {
                    slot.started.store(true, Ordering::Release);
                    let c = c.clone();
                    let co = Coroutine::with_stack(stack(), move |y: &Yielder<(), Pause>, ()| {
                        set_yielder(y);
                        run_task(&c, t, spec);
                        fiber::leave();
                    });
                    Task {
                        co,
                        locals: TaskLocals::default(),
                        fiber: fiber::Fiber::new(),
                    }
                }
                Coro::Suspended(task) => task,
                Coro::Gone => unreachable!("a task queued once it has ended"),
            };
            enter_task(c, t);
            running(t);
            RESUMED.with(|r| r.set(Some(std::time::Instant::now())));
            LOOKED.with(|l| l.set(usize::MAX));
            crate::run::restore_locals(std::mem::take(&mut task.locals));
            SLOT.with(|s| s.set(Arc::as_ptr(&slot)));
            LENT_SEEN.with(|s| s.set(LENDINGS.load(Ordering::Acquire)));
            crate::executors::run_at(slot.lent.load(Ordering::Acquire));
            task.fiber.enter();
            let r = task.co.resume(());
            set_yielder(std::ptr::null());
            SLOT.with(|s| s.set(std::ptr::null()));
            task.locals = crate::run::save_locals();
            match r {
                CoroutineResult::Return(()) => spare(task.co.into_stack()),
                // Left, not dropped: its stack holds frames that must not be unwound.
                CoroutineResult::Yield(Pause::Abandon) => std::mem::forget(task),
                CoroutineResult::Yield(Pause::Blocking(q)) => {
                    // SAFETY: not yet filed: this worker alone touches the coroutine.
                    unsafe { *slot.coro.get() = Coro::Suspended(task) };
                    slot.at.moved();
                    q.push(Arc::into_raw(slot.clone()) as usize);
                }
                CoroutineResult::Yield(Pause::Wait) => {
                    // SAFETY: not yet filed: this worker alone touches the coroutine.
                    unsafe { *slot.coro.get() = Coro::Suspended(task) };
                    // Given a turn again while it suspended, or to unwind an aborted run.
                    if slot.at.suspended() {
                        slot.push();
                    }
                }
            }
        }
    }

    /// Suspends the running task's coroutine for `why`, giving its worker back. It may resume
    /// on another worker: what it reads of its thread's locals after that, it reads afresh, in
    /// functions of their own, as the compiler may keep a thread local's address within one.
    fn pause(why: Pause) {
        let y = yielder();
        fiber::leave();
        // SAFETY: the yielder is the running coroutine's, which lives while it runs.
        unsafe { (*y).suspend(why) };
        set_yielder(y);
    }

    /// This thread's running coroutine's yielder (null if none).
    #[inline(never)]
    fn yielder() -> *const Yielder<(), Pause> {
        YIELDER.with(Cell::get)
    }

    /// Makes `y` this thread's running coroutine's yielder.
    #[inline(never)]
    fn set_yielder(y: *const Yielder<(), Pause>) {
        YIELDER.with(|x| x.set(y));
    }

    /// Whether the running code is a task's coroutine on a worker.
    fn on_worker() -> bool {
        !yielder().is_null()
    }

    /// Wakes the tasks given turns, and waits for this one's: the run's state, locked again
    /// once it has its turn, or 1 if the run is aborted.
    pub(crate) fn wait_turn<'a>(
        c: &'a Ctx,
        mut s: MutexGuard<'a, State>,
    ) -> Result<MutexGuard<'a, State>, u8> {
        let me = me();
        // A task that gives its worker back: the worker takes the first task it queues here.
        crate::executors::taking_next(on_worker() && !s.turns.has(me) && !s.aborted);
        pass_on(c, &mut s);
        crate::executors::taking_next(false);
        if !on_worker() {
            while !s.turns.has(me) && !s.aborted {
                s = c
                    .turn
                    .wait(s)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            running(me);
            if s.aborted {
                return Err(1);
            }
            if !c.deferred.waiting() {
                return Ok(s);
            }
            drop(s);
            return resumed(c);
        }
        if s.turns.has(me) || s.aborted {
            // It runs on: a turn given it again is not one to queue it for.
            if let Some(slot) = s.baton.slots.get(&me) {
                slot.at.runs_on();
            }
            return if s.aborted { Err(1) } else { Ok(s) };
        }
        drop(s);
        pause(Pause::Wait);
        resumed(c)
    }

    /// The running task has its turn again: what other tasks queued to it is dropped, and the
    /// run's state is locked again.
    fn resumed(c: &Ctx) -> Result<MutexGuard<'_, State>, u8> {
        if crate::run::drain(c) != 0 {
            return Err(1);
        }
        let s = c.lock();
        if s.aborted { Err(1) } else { Ok(s) }
    }

    /// Hands the tasks given turns to the workers (the run's own task waits on its thread), and
    /// wakes whoever goes on; in an aborted run, every task waiting, to unwind.
    pub(crate) fn pass_on(c: &Ctx, s: &mut State) {
        let fresh = s.turns.take_fresh();
        let mut go: Vec<usize> = if s.aborted {
            s.baton
                .slots
                .iter()
                .filter(|(_, slot)| slot.started.load(Ordering::Acquire))
                .map(|(&t, _)| t)
                .collect()
        } else {
            fresh.into_iter().filter(|&t| t != HOST).collect()
        };
        go.sort_unstable();
        for t in go {
            let Some(slot) = s.baton.slots.get(&t).cloned() else {
                continue;
            };
            if slot.queues.get().is_none() {
                let q = queues_of(s, t);
                let _ = slot.queues.set(q);
            }
            slot.give_turn();
        }
        // The run's own task waits on its thread.
        c.turn.notify_all();
    }

    /// As [`pass_on`], for a task that has ended: its worker, if it ran on one, takes the first
    /// task it queues here.
    pub(crate) fn pass_on_ended(c: &Ctx, s: &mut State) {
        crate::executors::taking_next(on_worker() && !s.aborted);
        pass_on(c, s);
        crate::executors::taking_next(false);
    }

    /// The executor of the run's blocking calls: its number, which no executor of the program's
    /// has, and how many threads it may start (tokio's default).
    const CALLS: i64 = i64::MIN;
    const CALL_THREADS: usize = 512;

    /// Task `me` begins a blocking call (`#[blocking]`, `ffi.blocking.1`): it gives up its turn,
    /// and, on a worker, moves to a thread of the run's executor for blocking calls, started if
    /// it needs one, so that its own executor's worker runs other tasks meanwhile. One on an
    /// affine executor stays where it is, with its turn; the run's own task stays on its thread.
    /// 0, or 1 if the run is aborted.
    pub(crate) fn begin_call(c: &Arc<Ctx>, mut s: MutexGuard<'_, State>, me: usize) -> u8 {
        if s.aborted {
            return 1;
        }
        let affine = s
            .sched
            .executor_spec(s.sched.executor(me))
            .is_some_and(|e| e.kind == 3);
        if affine {
            return 0;
        }
        s.turns.call(me);
        let st = &mut *s;
        st.turns.hand_out(&mut st.sched);
        pass_on(c, st);
        if !on_worker() {
            return 0;
        }
        let over = s.baton.over.clone();
        let q = s
            .baton
            .groups
            .entry(CALLS)
            .or_insert_with(|| {
                let c = c.clone();
                crate::executors::start_growing(CALLS, CALL_THREADS, &over, move |q| work(&c, q, 0))
            })
            .queues
            .clone();
        drop(s);
        pause(Pause::Blocking(q));
        u8::from(resumed(c).is_err())
    }

    /// Task `me`'s blocking call has returned: it waits for a turn, which, on a worker, moves it
    /// back to its own executor's. 0, or 1 if the run is aborted.
    pub(crate) fn end_call(c: &Arc<Ctx>, mut s: MutexGuard<'_, State>, me: usize) -> u8 {
        if s.turns.has(me) {
            // On an affine executor: it kept its turn.
            return 0;
        }
        s.turns.called();
        s.sched.requeue(me);
        let st = &mut *s;
        st.turns.hand_out(&mut st.sched);
        if !on_worker() {
            return u8::from(wait_turn(c, s).is_err());
        }
        pass_on(c, &mut s);
        drop(s);
        // Given its turn already, or not yet: either way it is queued on its own executor once
        // it has suspended here.
        pause(Pause::Wait);
        u8::from(resumed(c).is_err())
    }

    /// How a task's wait for the OS to do a file operation began ([`begin_wait`]).
    pub(crate) enum Began {
        /// It gave up its turn: the caller submits the operation, then [`wait_woken`].
        Given,
        /// It kept its turn (the run's own task, on its thread, or one on an affine executor):
        /// the caller does the operation some other way.
        Kept,
        /// The run is aborted.
        Aborted,
    }

    /// Task `me` begins to wait for the OS to do a file operation (`os.file.1`): on a worker,
    /// and not on an affine executor, it gives up its turn, holding none, as in a blocking call
    /// (so the run is not idle meanwhile), until [`woken`] gives it one again.
    pub(crate) fn begin_wait(c: &Arc<Ctx>, mut s: MutexGuard<'_, State>, me: usize) -> Began {
        if s.aborted {
            return Began::Aborted;
        }
        let affine = s
            .sched
            .executor_spec(s.sched.executor(me))
            .is_some_and(|e| e.kind == 3);
        if !on_worker() || affine {
            return Began::Kept;
        }
        s.turns.call(me);
        let st = &mut *s;
        st.turns.hand_out(&mut st.sched);
        pass_on(c, st);
        Began::Given
    }

    /// The task that [`begin_wait`] began waits until [`woken`], which may have come already:
    /// 0, or 1 if the run is aborted (and the task woken to end, the operation not done).
    pub(crate) fn wait_woken(c: &Ctx) -> u8 {
        pause(Pause::Wait);
        u8::from(resumed(c).is_err())
    }

    /// The OS has done task `me`'s file operation, on a thread of its own: the task waits for
    /// a turn again, queued on its executor.
    pub(crate) fn woken(c: &Arc<Ctx>, me: usize) {
        let mut s = c.lock();
        s.turns.called();
        if s.aborted {
            return;
        }
        s.sched.requeue(me);
        let st = &mut *s;
        st.turns.hand_out(&mut st.sched);
        pass_on(c, st);
    }

    /// At a safe point of an aborted run: a task on a worker runs no more of its code. The
    /// run's own task, on the thread that began the run, goes on to its next call of the
    /// runtime, which gives it the trapped status.
    pub(crate) fn abandon() {
        if on_worker() {
            pause(Pause::Abandon);
        }
    }

    /// Ends the run's workers: the threads to wait for.
    pub(crate) fn end_run(s: &mut State) -> Vec<std::thread::JoinHandle<()>> {
        s.baton.over.store(true, Ordering::Release);
        s.baton.slots.clear();
        // Each lending executor's queues hold the list of them: emptied, they go.
        s.baton
            .lenders
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        let mut workers = Vec::new();
        for (_, g) in s.baton.groups.drain() {
            g.queues.wake_all();
            workers.extend(g.workers);
            workers.extend(g.queues.grown());
        }
        workers
    }

    /// Runs a task's code.
    pub(crate) fn call_code(spec: &Start, out: *mut u8, err: *mut u8) -> i8 {
        (spec.code)(spec.captures as *mut u8, spec.arg, out, err)
    }

    /// Drops the value at `p` with glue `d`.
    pub(crate) fn call_drop(d: DropFn, p: *mut u8) -> i8 {
        d(p)
    }

    /// `drop`, the `TaskSpec` word naming a task's drop glue, as the glue.
    pub(crate) fn drop_of(d: Option<DropFn>) -> Option<DropFn> {
        d
    }
}

#[cfg(target_arch = "wasm32")]
mod jspi {
    use std::collections::HashMap;
    use std::num::NonZeroU32;
    use std::sync::{Arc, MutexGuard};

    use crate::run::{Ctx, Start, State, ctx, enter_task, me, run_task};

    /// A task's code: its slot in the program's table.
    pub type TaskFn = u32;

    /// A value's drop glue: its slot in the program's table.
    pub type DropFn = NonZeroU32;

    #[link(wasm_import_module = "host")]
    unsafe extern "C" {
        /// Resumes task `next` (starting it, if it has not run), and returns once this task's
        /// turn comes again: 0, or 1 if the run is aborted. It suspends this task's call.
        fn moddil_host_switch(next: u32) -> u32;
        /// Resumes task `next` once the running task's call has returned.
        fn moddil_host_resume(next: u32);
        /// Resumes every task waiting, to unwind: the run is aborted.
        fn moddil_host_abort();
    }

    #[link(wasm_import_module = "shim")]
    unsafe extern "C" {
        /// Calls the task code in slot `code`.
        fn moddil_call_task(
            code: u32,
            captures: *mut u8,
            arg: u64,
            out: *mut u8,
            err: *mut u8,
        ) -> i32;
        /// Calls the drop glue in slot `f`.
        fn moddil_call_drop(f: u32, p: *mut u8) -> i32;
    }

    /// What the baton keeps for a run: the tasks not yet started, and what those waiting keep
    /// of the thread's state.
    #[derive(Default)]
    pub(crate) struct Baton {
        pending: HashMap<usize, Start>,
        locals: HashMap<usize, crate::run::TaskLocals>,
    }

    /// Queues task `t`: the host starts its call when it first gets the turn.
    pub(crate) fn start(s: &mut State, _: &Arc<Ctx>, t: usize, spec: Start) {
        s.baton.pending.insert(t, spec);
    }

    /// Goes on with the task holding the one turn, and waits for this one's: 0, or 1 if the
    /// run is aborted.
    pub(crate) fn wait_turn<'a>(
        c: &'a Ctx,
        mut s: MutexGuard<'a, State>,
    ) -> Result<MutexGuard<'a, State>, u8> {
        let me = me();
        s.turns.take_fresh();
        let next = s.turns.first().unwrap_or(me);
        if next == me {
            return if s.aborted { Err(1) } else { Ok(s) };
        }
        s.baton.locals.insert(me, crate::run::save_locals());
        drop(s);
        // SAFETY: the host's function takes a task's number.
        let r = unsafe { moddil_host_switch(next as u32) };
        enter_task(&ctx(), me);
        let mut s = c.lock();
        crate::run::restore_locals(s.baton.locals.remove(&me).unwrap_or_default());
        if r != 0 || s.aborted { Err(1) } else { Ok(s) }
    }

    /// Task `t` has ended.
    pub(crate) fn ended(_: &mut State, _: usize) {}

    /// WASM's one thread has one priority.
    pub(crate) fn lend(_: &State, _: usize) {}

    pub(crate) fn relend() {}

    /// How many of executor `e`'s tasks run at once: one, as every task does here.
    pub(crate) fn workers_of(_: &State, _: i64) -> usize {
        1
    }

    /// Asks the host to go on with whoever the state says: the task holding the turn, or, in
    /// an aborted run, every one waiting.
    pub(crate) fn pass_on(_: &Ctx, s: &mut State) {
        s.turns.take_fresh();
        // SAFETY: the host's functions take a task's number, or nothing.
        unsafe {
            if s.aborted {
                moddil_host_abort();
            } else {
                moddil_host_resume(s.turns.first().unwrap_or(0) as u32);
            }
        }
    }

    /// As [`pass_on`], for a task that has ended.
    pub(crate) fn pass_on_ended(c: &Ctx, s: &mut State) {
        pass_on(c, s);
    }

    /// Nothing waits for a run's end: its tasks are calls the host has.
    pub(crate) fn end_run(_: &mut State) -> Vec<std::thread::JoinHandle<()>> {
        Vec::new()
    }

    /// At a safe point of an aborted run (WASM has none: its code checks for none).
    pub(crate) fn abandon() {}

    /// WASM's one thread has no blocking calls to move: its runtime is never parallel.
    pub(crate) fn begin_call(_: &Arc<Ctx>, _: MutexGuard<'_, State>, _: usize) -> u8 {
        0
    }

    pub(crate) fn end_call(_: &Arc<Ctx>, _: MutexGuard<'_, State>, _: usize) -> u8 {
        0
    }

    /// WASM's one thread runs a task until it suspends.
    pub(crate) fn slice_over() -> bool {
        false
    }

    /// Runs a task's code.
    pub(crate) fn call_code(spec: &Start, out: *mut u8, err: *mut u8) -> i8 {
        // SAFETY: the shim calls the program's code in the slot the program gave.
        unsafe { moddil_call_task(spec.code, spec.captures as *mut u8, spec.arg, out, err) as i8 }
    }

    /// Drops the value at `p` with glue `d`.
    pub(crate) fn call_drop(d: DropFn, p: *mut u8) -> i8 {
        // SAFETY: the shim calls the program's glue in the slot the program gave.
        unsafe { moddil_call_drop(d.get(), p) as i8 }
    }

    /// `drop`, the `TaskSpec` word naming a task's drop glue, as the glue.
    pub(crate) fn drop_of(d: u32) -> Option<DropFn> {
        NonZeroU32::new(d)
    }

    /// Task `t`'s call, which the host starts the first time `t` gets the turn: its code, run
    /// to its end.
    pub fn task(t: usize) {
        let c = ctx();
        enter_task(&c, t);
        crate::run::restore_locals(crate::run::TaskLocals::default());
        let Some(spec) = c.lock().baton.pending.remove(&t) else {
            return;
        };
        run_task(&c, t, spec);
    }
}
