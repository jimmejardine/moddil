//! The parallel runtime's executors (`task.executor.1`): each a group of worker threads and the
//! queues its tasks with a turn wait in (`crossbeam-deque`). A worker takes from its own queue,
//! then from its executor's shared one, then steals from its executor's other workers; one of an
//! executor that lends (the default one and the pools) then takes from the other lenders, so an
//! idle pool's threads run another pool's tasks. A pinned executor's workers are each pinned to
//! one of its cores (`core_affinity`), never lend, and may poll for work rather than sleep; each
//! executor's workers have the OS's priority for its own (`thread-priority`), or, running a task
//! that holds a sync cell a more urgent one is parked at, that task's ([`run_at`], `task.park.2`). An executor that
//! names a NUMA node and no cores has that node's ([`crate::numa`]). An executor for blocking
//! calls, the run's own or one the program makes ([`start_growing`]), starts its workers as its
//! tasks need them.
//!
//! What its workers share (the queues, the run's end, the lenders and the workers asleep) is
//! [`crate::sync`]'s, so the `model` tests below check how tasks are queued, taken, stolen and
//! lent, and how workers are woken, under `loom` and `shuttle` (`ci.py loom`), with
//! `crossbeam-deque`'s deques swapped for locked ones ([`crate::sync::deque`]).

use std::cell::{Cell, RefCell};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, Weak};
use std::thread::JoinHandle;

use moddil_sched::Executor;

use crate::sleepers::Sleepers;
use crate::sync::deque::{Injector, Steal, Stealer, Worker};
use crate::sync::{AtomicBool, RwLock};

/// What an executor is: 0 a pool, 1 pinned, 2 for blocking calls, 3 affine (`moddil/runtime`).
const POOL: i64 = 0;
const PINNED: i64 = 1;
const BLOCKING: i64 = 2;
const AFFINE: i64 = 3;

/// The queues of an executor's tasks with a turn, and its workers asleep.
pub(crate) struct Queues {
    /// The executor's number.
    id: i64,
    shared: Injector<usize>,
    stealers: Vec<Stealer<usize>>,
    asleep: Sleepers,
    /// Whether its workers poll for a task rather than sleep.
    busy_poll: bool,
    /// Whether its workers take other executors' tasks when idle, and its tasks may be taken.
    lends: bool,
    /// The queues of every executor that lends, its own among them if it does.
    lenders: Arc<RwLock<Vec<Arc<Queues>>>>,
    /// Whether the run has ended, and its workers with it.
    over: Arc<AtomicBool>,
    /// For an executor whose workers start as they are needed: how.
    grow: Option<Grow>,
}

/// What a worker runs, with its executor's queues.
type Work = Arc<dyn Fn(&Arc<Queues>) + Send + Sync>;

/// How an executor starts a worker when a task is queued and none is asleep, up to `max`.
struct Grow {
    max: usize,
    /// What a worker runs.
    work: Work,
    /// The executor's own queues, for its new workers.
    me: Weak<Queues>,
    /// The workers started, for the run's end to wait for.
    started: Mutex<Vec<JoinHandle<()>>>,
}

/// A worker's own: its executor's number, its queue, and its executor's queues.
type Own = (i64, Worker<usize>, Arc<Queues>);

crate::sync::thread_local! {
    /// On a worker, what is its own.
    static LOCAL: RefCell<Option<Own>> = const { RefCell::new(None) };
}

// The model's, so that each of its runs begins with none owed.
crate::sync::thread_local! {
    /// On a worker: whether a task its running task woke is on its own queue with no worker
    /// woken for it yet ([`Queues::push_woken`]): [`FRESH`] as it is queued, [`STALE`] once
    /// the running task has entered the runtime again.
    static OWED: Cell<u8> = const { Cell::new(0) };
}

crate::sync::thread_local! {
    /// On a worker: how many of the next tasks its running tasks wake have a worker woken at
    /// once, and how many the last wake that was put off for nothing cost ([`put_off_for_nothing`]).
    static AT_ONCE: Cell<(u32, u32)> = const { Cell::new((0, 0)) };
}

/// The most wakes in a row that are not put off, after ones put off for nothing.
const MOST_AT_ONCE: u32 = 64;

/// A wake was put off and the running task ran on: its next wakes are not put off, twice as
/// many as the last time, up to [`MOST_AT_ONCE`]. So tasks that wake each other and run on
/// beside each other (a producer and a consumer) have their workers woken as before, and a
/// wake is put off for those that wake and then wait (a call and its answer).
fn put_off_for_nothing() {
    AT_ONCE.with(|a| {
        let n = (a.get().1 * 2).clamp(1, MOST_AT_ONCE);
        a.set((n, n));
    });
}

const FRESH: u8 = 1;
const STALE: u8 = 2;

/// The running task enters the runtime (it takes the run's lock). A task it woke before its
/// last entry, which no worker was woken for, now has one woken: the running task did not
/// suspend at that entry, so its worker is not about to take the woken one itself.
pub(crate) fn entered() {
    match OWED.with(Cell::get) {
        0 => {}
        FRESH => OWED.with(|o| o.set(STALE)),
        _ => {
            OWED.with(|o| o.set(0));
            put_off_for_nothing();
            LOCAL.with(|l| {
                if let Ok(l) = l.try_borrow()
                    && let Some((_, w, q)) = l.as_ref()
                    && !w.is_empty()
                {
                    q.wake();
                }
            });
        }
    }
}

std::thread_local! {
    /// On a worker: its executor's priority, and the one its thread runs at now.
    static PRIORITY: Cell<(i64, i64)> = const { Cell::new((1, 1)) };
}

/// Makes this thread a worker of an executor of priority `p`.
fn enter_priority(p: i64) {
    PRIORITY.with(|x| x.set((p, p)));
    // The OS's own for a normal one: left as the thread began.
    if p != 1 {
        set_priority(p);
    }
}

/// Runs this worker at priority `lent`, which the task it is about to run is lent by a more
/// urgent one parked at a cell it holds (`task.park.2`), or at its executor's own if that is no
/// less (-1 for none lent). The OS is asked only when the priority changes.
pub(crate) fn run_at(lent: i64) {
    let (own, now) = PRIORITY.with(Cell::get);
    let want = lent.max(own);
    if want != now {
        set_priority(want);
        PRIORITY.with(|x| x.set((own, want)));
    }
}

std::thread_local! {
    /// On a worker: whether the next task it queues on its own queue wakes no other worker,
    /// as this one is about to look for a task ([`taking_next`]).
    static TAKING_NEXT: Cell<bool> = const { Cell::new(false) };
}

/// What a worker with a reactor does when it has no task, and between tasks: set by what
/// starts the workers ([`set_idle`]), for the default executor's, in a run of `main`.
pub(crate) struct Idle {
    /// Which of the run's reactors is this worker's.
    pub(crate) reactor: usize,
    /// Ends the wait, under way or the next.
    pub(crate) wake: crate::sleepers::Wake,
    /// Waits in the reactor for its sockets, and brings what came: whether that queued this
    /// worker a task that woke no other.
    pub(crate) wait: Box<dyn Fn() -> bool>,
    /// Brings what has come, waiting for nothing.
    pub(crate) look: Box<dyn Fn()>,
}

/// How many tasks a worker takes between looks at its reactor, while it has tasks to run.
const LOOK_EVERY: u32 = 61;

std::thread_local! {
    /// On a worker with a reactor: what it does when idle.
    static IDLE: RefCell<Option<Idle>> = const { RefCell::new(None) };
    /// On a worker: which of its executor's workers it is.
    static INDEX: Cell<Option<usize>> = const { Cell::new(None) };
    /// On a worker: how many tasks it has taken since it last looked at its reactor.
    static TAKEN: Cell<u32> = const { Cell::new(0) };
}

/// Gives this worker its reactor.
pub(crate) fn set_idle(idle: Idle) {
    IDLE.with(|i| *i.borrow_mut() = Some(idle));
}

/// On a worker: its executor's number, and which of its workers it is.
pub(crate) fn worker() -> Option<(i64, usize)> {
    let e = LOCAL.with(|l| l.borrow().as_ref().map(|(e, ..)| *e))?;
    Some((e, INDEX.with(Cell::get)?))
}

/// This worker's reactor, if it has one: where a connection its task makes goes.
pub(crate) fn reactor_here() -> Option<usize> {
    IDLE.with(|i| i.try_borrow().ok()?.as_ref().map(|i| i.reactor))
}

/// Has this worker look at its reactor, if it has one, waiting for nothing: what a task that
/// runs on without suspending is given a slice for.
pub(crate) fn look() {
    IDLE.with(|i| {
        if let Ok(i) = i.try_borrow()
            && let Some(i) = i.as_ref()
        {
            TAKEN.with(|t| t.set(0));
            (i.look)();
        }
    });
}

/// Says whether this worker is about to look for a task, its own having suspended or ended: the
/// next one it queues on its own queue then wakes no other worker, as this one takes it (or one
/// queued before it, whose wake then finds this one). A task that wakes another and waits for
/// it, a `send` and a `recv` in turn, so runs on one worker with no thread woken.
pub(crate) fn taking_next(yes: bool) {
    TAKING_NEXT.with(|x| x.set(yes));
}

/// Ends [`taking_next`]: whether a task was queued so, waking no other worker.
pub(crate) fn took_next() -> bool {
    !TAKING_NEXT.with(|x| x.replace(false))
}

/// Queues task `t` on this thread's worker's queue if it is a worker of executor `id`: whether
/// it is.
#[inline(never)]
fn push_local(id: i64, t: usize) -> bool {
    LOCAL.with(|l| match &*l.borrow() {
        Some((e, w, _)) if *e == id => {
            w.push(t);
            true
        }
        _ => false,
    })
}

impl Queues {
    /// The queues of executor `id`, with a queue for each of its workers, `n` of them, polling
    /// for a task rather than sleeping if `busy_poll`; if it `lends`, joining the run's
    /// `lenders`. With its workers' queues, for them to [`Queues::enter`].
    fn new(
        id: i64,
        n: usize,
        busy_poll: bool,
        lends: bool,
        lenders: &Arc<RwLock<Vec<Arc<Queues>>>>,
        over: &Arc<AtomicBool>,
    ) -> (Arc<Queues>, Vec<Worker<usize>>) {
        let locals: Vec<Worker<usize>> = (0..n).map(|_| Worker::new_fifo()).collect();
        let queues = Arc::new(Queues {
            id,
            shared: Injector::new(),
            stealers: locals.iter().map(Worker::stealer).collect(),
            asleep: Sleepers::default(),
            busy_poll,
            lends,
            lenders: lenders.clone(),
            over: over.clone(),
            grow: None,
        });
        if lends {
            lenders
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(queues.clone());
        }
        (queues, locals)
    }

    /// Makes this thread a worker of the executor, with its own queue `local`.
    fn enter(self: &Arc<Queues>, local: Worker<usize>) {
        LOCAL.with(|l| *l.borrow_mut() = Some((self.id, local, self.clone())));
    }

    /// Queues task `t`: on this thread's worker's queue if it is one of this executor's, or on
    /// the shared one; and wakes a worker asleep, of this executor or one that lends to it.
    pub(crate) fn push(&self, t: usize) {
        self.queue(t, false);
    }

    /// As [`Queues::push`], for a task that waited and was given a turn. Queued on this
    /// worker's own queue by its running task, it wakes no worker yet: a task that wakes
    /// another most often waits for it next (a `send`, then a `recv`), and its worker then
    /// takes the woken one itself, with no thread woken. A worker is woken for it when the
    /// running task wakes a second, when it enters the runtime a second time without having
    /// suspended ([`entered`]), or when its worker takes another task and leaves it queued;
    /// and a worker that looks for a task meanwhile steals it. One that computes on and
    /// calls nothing is looked at once a slice, at its safe point.
    pub(crate) fn push_woken(&self, t: usize) {
        self.queue(t, true);
    }

    fn queue(&self, t: usize, woken: bool) {
        // One that grows keeps every task on the shared queue: a worker's own would wait for
        // the blocking call its worker is in.
        if self.grow.is_some() || !push_local(self.id, t) {
            self.shared.push(t);
        } else if TAKING_NEXT.with(|x| x.replace(false)) {
            return;
        } else if woken {
            let (left, last) = AT_ONCE.with(Cell::get);
            if left > 0 {
                AT_ONCE.with(|a| a.set((left - 1, last)));
            } else if OWED.with(|o| o.replace(FRESH)) == 0 {
                return;
            } else {
                // A second one woken: a worker is woken for the first.
                put_off_for_nothing();
            }
        }
        self.wake();
    }

    /// Wakes a worker for a task queued.
    fn wake(&self) {
        // None of its own asleep: one started, if it grows, or else one of an idle executor
        // that lends its workers woken.
        if self.wake_one() {
            return;
        }
        if self.grow.is_some() {
            self.start_one();
        } else if self.lends {
            for q in self
                .lenders
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
            {
                if q.wake_one() {
                    break;
                }
            }
        }
    }

    /// A task from this executor's queues, stolen into `local` or taken from it.
    fn take(&self, local: &Worker<usize>, own: bool) -> Steal<usize> {
        if own && let Some(t) = local.pop() {
            return Steal::Success(t);
        }
        // A worker for blocking calls takes one task: those it took with it would wait for its
        // call to return.
        if self.grow.is_some() {
            return self.shared.steal();
        }
        let mut s = self.shared.steal_batch_and_pop(local);
        for w in &self.stealers {
            if s.is_success() {
                break;
            }
            s = s.or_else(|| w.steal());
        }
        s
    }

    /// The next task for the worker whose queue is `local`: its executor's, or, if it lends, a
    /// lender's.
    fn find(&self, local: &Worker<usize>) -> Option<usize> {
        loop {
            let mut s = self.take(local, true);
            if !s.is_success() && self.lends {
                for q in self
                    .lenders
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .iter()
                {
                    if q.id != self.id {
                        s = s.or_else(|| q.take(local, false));
                        if s.is_success() {
                            break;
                        }
                    }
                }
            }
            match s {
                Steal::Success(t) => return Some(t),
                Steal::Empty => return None,
                Steal::Retry => {}
            }
        }
    }

    /// Whether a task waits in its queues, or, if it lends, in a lender's.
    fn queued(&self) -> bool {
        let here = |q: &Queues| !q.shared.is_empty() || q.stealers.iter().any(|s| !s.is_empty());
        here(self)
            || self.lends
                && self
                    .lenders
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .iter()
                    .any(|q| here(q))
    }

    /// Wakes one of its workers asleep: whether one was.
    fn wake_one(&self) -> bool {
        self.asleep.wake_one()
    }

    /// Starts a worker of an executor that grows, if it has fewer than its most: one that has
    /// started may be about to look for a task, so the task queued may find one more worker
    /// than it needed, which sleeps.
    fn start_one(&self) {
        let Some(g) = &self.grow else { return };
        let mut started = g
            .started
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(q) = g.me.upgrade() else { return };
        if started.len() >= g.max || self.over.load(Ordering::Acquire) {
            return;
        }
        let work = g.work.clone();
        let kept = moddil_os::kept();
        let w = std::thread::Builder::new()
            .name("moddil-blocking".to_string())
            .spawn(move || {
                moddil_os::keep(kept);
                q.enter(Worker::new_fifo());
                work(&q);
            })
            .expect("a worker thread");
        started.push(w);
    }

    /// The workers it started as they were needed, for the run's end to wait for.
    pub(crate) fn grown(&self) -> Vec<JoinHandle<()>> {
        self.grow.as_ref().map_or_else(Vec::new, |g| {
            std::mem::take(
                &mut *g
                    .started
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            )
        })
    }

    /// Wakes every worker asleep: the run has ended.
    pub(crate) fn wake_all(&self) {
        self.asleep.wake_all();
    }

    /// The next task for this thread's worker, waiting (asleep, or polling) while there is none:
    /// `None` once the run has ended.
    pub(crate) fn next(&self) -> Option<usize> {
        let find = || {
            LOCAL.with(|l| {
                let l = l.borrow();
                let (_, w, _) = l.as_ref().expect("a worker's queue");
                let t = self.find(w);
                // A task its last one woke, left queued behind the one it takes: a worker
                // is woken for it now.
                if t.is_some() && OWED.with(|o| o.replace(0)) != 0 {
                    // Its last task woke one and gave its worker back: put off to good end.
                    AT_ONCE.with(|a| a.set((0, 0)));
                    if !w.is_empty() {
                        self.wake();
                    }
                }
                t
            })
        };
        loop {
            if self.over.load(Ordering::Acquire) {
                return None;
            }
            // A worker that always has a task still looks at its reactor, now and then.
            if TAKEN.with(|t| t.replace(t.get() + 1)) >= LOOK_EVERY {
                look();
            }
            if let Some(t) = find() {
                return Some(t);
            }
            if self.busy_poll {
                std::hint::spin_loop();
                std::thread::yield_now();
                continue;
            }
            // Asleep: a task queued, or the run's end, after this looks again is seen by that
            // look, or wakes this worker.
            let seen = IDLE.with(|i| {
                let i = i.borrow();
                self.asleep.sleep(
                    || {
                        if self.over.load(Ordering::Acquire) {
                            Some(None)
                        } else {
                            find().map(Some)
                        }
                    },
                    || self.queued(),
                    i.as_ref().map(|i| (&i.wake, &*i.wait)),
                )
            });
            if let Some(t) = seen {
                return t;
            }
        }
    }
}

/// An executor's workers and queues, for a run.
pub(crate) struct Group {
    pub(crate) queues: Arc<Queues>,
    pub(crate) workers: Vec<JoinHandle<()>>,
}

/// How many workers executor `e` has: one a core it names, or `n` for the default one (no
/// cores named); one for an affine one; its thread count for one for blocking calls.
pub(crate) fn workers(e: &Executor, n: usize) -> usize {
    match e.kind {
        AFFINE => 1,
        BLOCKING => usize::try_from(e.threads).unwrap_or(1).max(1),
        _ => cores(e).map_or(n, |c| c.len().max(1)),
    }
}

/// Whether executor `e`'s workers start as its tasks need them: one for blocking calls.
pub(crate) fn grows(e: &Executor) -> bool {
    e.kind == BLOCKING
}

/// The cores executor `e` names: its range, or, with none, those of its NUMA node, if it names
/// one (`crate::numa`).
fn cores(e: &Executor) -> Option<Vec<usize>> {
    if e.cores.1 > e.cores.0 {
        let (a, b) = (
            usize::try_from(e.cores.0).ok()?,
            usize::try_from(e.cores.1).ok()?,
        );
        return Some((a..b).collect());
    }
    let node = usize::try_from(e.node).ok()?;
    crate::numa::cores_of(node).map(<[usize]>::to_vec)
}

/// Starts executor `id` (`e`): its workers, `n` of them, each running `work` with the queues;
/// `lenders` are the run's lending executors' queues, which a lending one joins.
pub(crate) fn start(
    id: i64,
    e: &Executor,
    n: usize,
    lenders: &Arc<RwLock<Vec<Arc<Queues>>>>,
    over: &Arc<AtomicBool>,
    work: impl Fn(&Arc<Queues>) + Clone + Send + 'static,
) -> Group {
    let (queues, locals) = Queues::new(
        id,
        n,
        e.kind == PINNED && e.busy_poll,
        matches!(e.kind, POOL),
        lenders,
        over,
    );
    let ids = core_affinity::get_core_ids().unwrap_or_default();
    // A pinned or pool executor naming cores, or a NUMA node: one of them a worker.
    let named = matches!(e.kind, PINNED | POOL).then(|| cores(e)).flatten();
    let mut workers = Vec::new();
    for (i, local) in locals.into_iter().enumerate() {
        let q = queues.clone();
        let work = work.clone();
        let core = named
            .as_ref()
            .and_then(|c| c.get(i))
            .and_then(|&c| ids.iter().find(|id| id.id == c).copied());
        let priority = e.priority;
        let kept = moddil_os::kept();
        let w = std::thread::Builder::new()
            .name(format!("moddil-executor-{id}"))
            .spawn(move || {
                moddil_os::keep(kept);
                if let Some(core) = core {
                    core_affinity::set_for_current(core);
                }
                enter_priority(priority);
                q.enter(local);
                INDEX.with(|x| x.set(Some(i)));
                work(&q);
            })
            .expect("a worker thread");
        workers.push(w);
    }
    Group { queues, workers }
}

/// Starts executor `id`, for blocking calls (the run's, or one the program made): no worker yet, one started as a task is queued and
/// none is asleep, up to `max`, each running `work` with the queues. They take only from its
/// shared queue: a task in a blocking call holds its worker until the call returns.
pub(crate) fn start_growing(
    id: i64,
    max: usize,
    over: &Arc<AtomicBool>,
    work: impl Fn(&Arc<Queues>) + Send + Sync + 'static,
) -> Group {
    let work: Work = Arc::new(work);
    let queues = Arc::new_cyclic(|me| Queues {
        id,
        shared: Injector::new(),
        stealers: Vec::new(),
        asleep: Sleepers::default(),
        busy_poll: false,
        lends: false,
        lenders: Arc::default(),
        over: over.clone(),
        grow: Some(Grow {
            max,
            work,
            me: me.clone(),
            started: Mutex::default(),
        }),
    });
    Group {
        queues,
        workers: Vec::new(),
    }
}

/// Gives this thread the OS's priority for executor priority `p` (0 low to 3 real-time): what
/// the OS refuses (a real-time priority without the right to it) is left as it was.
fn set_priority(p: i64) {
    use thread_priority::{ThreadPriority, ThreadPriorityValue, set_current_thread_priority};
    let level =
        |v: u8| ThreadPriority::Crossplatform(ThreadPriorityValue::try_from(v).unwrap_or_default());
    let p = match p {
        0 => ThreadPriority::Min,
        // The OS's normal one: what a worker lent a priority goes back to.
        1 => level(50),
        2 => level(75),
        3 => ThreadPriority::Max,
        _ => return,
    };
    let _ = set_current_thread_priority(p);
}

#[cfg(all(test, not(any(moddil_loom, moddil_shuttle))))]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{PRIORITY, enter_priority, run_at, start_growing};
    use crate::sync::AtomicBool;

    /// A worker runs at the priority its task is lent while that is more than its executor's,
    /// and at its executor's again after: the OS's too, where it lets a thread raise its own.
    #[test]
    fn a_worker_runs_at_the_priority_its_task_is_lent() {
        std::thread::spawn(|| {
            let os = || thread_priority::get_current_thread_priority().ok();
            let began = os();
            enter_priority(1);
            run_at(2);
            assert_eq!(PRIORITY.with(std::cell::Cell::get), (1, 2));
            if cfg!(windows) {
                assert_ne!(os(), began, "the thread's priority is raised");
            }
            // One less than its executor's is none.
            run_at(0);
            assert_eq!(PRIORITY.with(std::cell::Cell::get), (1, 1));
            run_at(-1);
            if cfg!(windows) {
                assert_eq!(os(), began, "and is the OS's normal one again");
            }
        })
        .join()
        .unwrap();
    }

    /// How many workers a growing executor has started.
    fn started(q: &super::Queues) -> usize {
        let g = q.grow.as_ref().expect("an executor that grows");
        g.started.lock().unwrap().len()
    }

    /// An executor for blocking calls has no thread until a task is queued on it, and never
    /// more than it may.
    #[test]
    fn a_growing_executor_starts_its_workers_as_tasks_come() {
        let over = Arc::new(AtomicBool::new(false));
        let ran = Arc::new(AtomicUsize::new(0));
        let r = ran.clone();
        let g = start_growing(7, 2, &over, move |q| {
            while q.next().is_some() {
                r.fetch_add(1, Ordering::AcqRel);
            }
        });
        assert_eq!(started(&g.queues), 0);
        g.queues.push(1);
        while ran.load(Ordering::Acquire) < 1 {
            std::thread::yield_now();
        }
        assert_eq!(started(&g.queues), 1);
        for t in 2..50 {
            g.queues.push(t);
        }
        while ran.load(Ordering::Acquire) < 49 {
            std::thread::yield_now();
        }
        assert!(started(&g.queues) <= 2);
        over.store(true, Ordering::Release);
        g.queues.wake_all();
        for w in g.queues.grown() {
            w.join().unwrap();
        }
    }
}

/// The queues under `loom` or `shuttle`: workers taking, stealing, lending and sleeping while
/// tasks are queued from outside and by the tasks they run, until the last task ends the run. A
/// task lost would leave the workers asleep, which they report as a deadlock; each is taken once.
#[cfg(all(test, any(moddil_loom, moddil_shuttle)))]
mod model {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use super::Queues;
    use crate::sync::deque::Worker;
    use crate::sync::{AtomicBool, AtomicUsize, RwLock, thread};

    /// What task `t` does once a worker has taken it.
    type Task = fn(&Run, usize);

    /// The run: its executors' queues, its end, how many times each of its tasks was taken, and
    /// how many have ended.
    struct Run {
        lenders: Arc<RwLock<Vec<Arc<Queues>>>>,
        over: Arc<AtomicBool>,
        taken: Vec<AtomicUsize>,
        ended: AtomicUsize,
        executors: RwLock<Vec<Arc<Queues>>>,
    }

    impl Run {
        /// A run of `n` tasks.
        fn new(n: usize) -> Arc<Run> {
            Arc::new(Run {
                lenders: Arc::default(),
                over: Arc::default(),
                taken: (0..n).map(|_| AtomicUsize::new(0)).collect(),
                ended: AtomicUsize::new(0),
                executors: RwLock::default(),
            })
        }

        /// The queues of the run's next executor, with `n` workers, lending them if `lends`;
        /// with its workers' own queues.
        fn executor(&self, n: usize, lends: bool) -> (Arc<Queues>, Vec<Worker<usize>>) {
            let mut executors = self.executors.write().unwrap();
            let id = executors.len() as i64;
            let (q, locals) = Queues::new(id, n, false, lends, &self.lenders, &self.over);
            executors.push(q.clone());
            (q, locals)
        }

        /// Queues task `t` on executor `e`, as a task given a turn is.
        fn push(&self, e: usize, t: usize) {
            let q = self.executors.read().unwrap()[e].clone();
            q.push(t);
        }

        /// Queues task `t` on executor `e`, as a task that waited and was given a turn is.
        fn wake(&self, e: usize, t: usize) {
            let q = self.executors.read().unwrap()[e].clone();
            q.push_woken(t);
        }

        /// Starts a worker of `q` with its own queue `local`, running the tasks it takes, each
        /// doing what `task` says; the last to end ends the run, waking every worker asleep.
        fn worker(
            self: &Arc<Run>,
            q: &Arc<Queues>,
            local: Worker<usize>,
            task: Task,
        ) -> thread::JoinHandle<()> {
            let (run, q) = (self.clone(), q.clone());
            thread::spawn(move || {
                q.enter(local);
                while let Some(t) = q.next() {
                    run.taken[t].fetch_add(1, Ordering::AcqRel);
                    task(&run, t);
                    if run.ended.fetch_add(1, Ordering::AcqRel) + 1 == run.taken.len() {
                        run.over.store(true, Ordering::Release);
                        for e in run.executors.read().unwrap().iter() {
                            e.wake_all();
                        }
                    }
                }
            })
        }

        /// Once the workers have ended: each task taken once.
        fn check(&self, workers: Vec<thread::JoinHandle<()>>) {
            for w in workers {
                w.join().unwrap();
            }
            // As the run's end does: each lender's queues hold the list of them.
            self.lenders.write().unwrap().clear();
            for n in &self.taken {
                assert_eq!(n.load(Ordering::Acquire), 1, "a task taken once");
            }
        }
    }

    /// Two tasks queued from outside the workers, on the shared queue, for two workers.
    fn tasks_queued_from_outside() {
        let run = Run::new(2);
        let (q, mut locals) = run.executor(2, false);
        let workers = vec![
            run.worker(&q, locals.remove(0), |_, _| {}),
            run.worker(&q, locals.remove(0), |_, _| {}),
        ];
        run.push(0, 0);
        run.push(0, 1);
        run.check(workers);
    }

    /// A task queued from outside queues another, on its worker's own queue, which the other
    /// worker may steal.
    fn a_task_queued_by_a_worker_is_stolen() {
        let run = Run::new(2);
        let (q, mut locals) = run.executor(2, false);
        let task: Task = |run, t| {
            if t == 0 {
                run.push(0, 1);
            }
        };
        let workers = vec![
            run.worker(&q, locals.remove(0), task),
            run.worker(&q, locals.remove(0), task),
        ];
        run.push(0, 0);
        run.check(workers);
    }

    /// Two pools of one worker each, lending them. A task on the first queues another there and
    /// runs until it has been taken: if the first pool's worker runs it, the second pool's is
    /// woken and takes the other.
    fn a_busy_pools_task_is_taken_by_a_lender() {
        let run = Run::new(2);
        let ((a, mut la), (b, mut lb)) = (run.executor(1, true), run.executor(1, true));
        let task: Task = |run, t| {
            if t == 0 {
                run.push(0, 1);
                while run.taken[1].load(Ordering::Acquire) == 0 {
                    thread::yield_now();
                }
            }
        };
        let workers = vec![
            run.worker(&a, la.remove(0), task),
            run.worker(&b, lb.remove(0), task),
        ];
        run.push(0, 0);
        run.check(workers);
    }

    /// A task wakes two others and ends: no worker is woken for the first as it is queued,
    /// and each is taken, by its worker or the other.
    fn tasks_woken_by_one_that_ends() {
        let run = Run::new(3);
        let (q, mut locals) = run.executor(2, false);
        let task: Task = |run, t| {
            if t == 0 {
                run.wake(0, 1);
                run.wake(0, 2);
            }
        };
        let workers = vec![
            run.worker(&q, locals.remove(0), task),
            run.worker(&q, locals.remove(0), task),
        ];
        run.push(0, 0);
        run.check(workers);
    }

    /// A task wakes another and runs on until that one has been taken, entering the runtime
    /// as it does: the wake put off is given, and the other worker takes the task.
    fn a_task_woken_by_one_that_runs_on() {
        let run = Run::new(2);
        let (q, mut locals) = run.executor(2, false);
        let task: Task = |run, t| {
            if t == 0 {
                run.wake(0, 1);
                while run.taken[1].load(Ordering::Acquire) == 0 {
                    super::entered();
                    thread::yield_now();
                }
            }
        };
        let workers = vec![
            run.worker(&q, locals.remove(0), task),
            run.worker(&q, locals.remove(0), task),
        ];
        run.push(0, 0);
        run.check(workers);
    }

    #[test]
    fn a_task_woken_is_taken_whether_its_waker_ends_or_runs_on() {
        crate::sync::check(3, tasks_woken_by_one_that_ends);
        crate::sync::check(2, a_task_woken_by_one_that_runs_on);
    }

    #[test]
    fn each_task_queued_is_taken_once() {
        crate::sync::check(3, tasks_queued_from_outside);
        crate::sync::check(3, a_task_queued_by_a_worker_is_stolen);
        crate::sync::check(2, a_busy_pools_task_is_taken_by_a_lender);
    }
}
