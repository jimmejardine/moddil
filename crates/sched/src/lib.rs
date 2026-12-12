//! The scheduler (`task.sched.1`) the runtimes written in Rust share: the MIR interpreter's,
//! and `moddil-rt`'s, natively and in WebAssembly. It holds the tasks and scopes, which tasks are
//! ready and what the others wait for, how each ended, the channels, the timers, and the OS's
//! events. One scheduler for both is what makes a native run's order the interpreter's.
//!
//! One task runs at a time. The others are queued, first in, first out, and run only when the
//! running one suspends. A task waiting for something becomes ready once it has happened, in the
//! order the waiting tasks began to wait; a cancelled task waiting where cancellation is seen
//! becomes ready too, to unwind.
//!
//! What it is generic over, each runtime gives:
//! - `V`, a value a task gives or a channel carries: the interpreter's `Value`, or the runtime's
//!   bytes ([`Item`]);
//! - `T`, a trap, which fails an isolated scope (`task.isolate.1`);
//! - `D`, what drops a value nobody will take: the runtime's drop glue. A task given none has
//!   nothing given back;
//! - `H`, the OS of a run of `main` ([`Host`]).

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, VecDeque};
use std::time::Duration;

/// A value of a task or a channel.
pub trait Item: Clone {
    /// `()`, which a timer's channel delivers.
    fn unit() -> Self;
    /// An `int`, as the OS's channels deliver: a connection, a count of bytes, a signal.
    fn int(i: i64) -> Self;
}

/// A value as its bytes, as native code keeps it: `()` has none, and an `int` is its 8
/// little-endian bytes.
impl Item for Vec<u8> {
    fn unit() -> Self {
        Vec::new()
    }

    fn int(i: i64) -> Self {
        i.to_le_bytes().to_vec()
    }
}

/// What the OS brought (`os.1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Listener `.0` accepted connection `.1`.
    Accepted(usize, usize),
    /// Connection `.0` received `.1` bytes.
    Data(usize, usize),
    /// Connection `.0` ended.
    Ended(usize),
    /// A signal arrived.
    Signal(i64),
}

/// The OS of a run of `main`, whose events feed channels, and its clock.
pub trait Host {
    /// Reports listener's or connection's `id` events.
    fn watch(&mut self, id: usize);
    /// Reports the signals.
    fn watch_signals(&mut self);
    /// Whether anything watched may still bring an event.
    fn waiting(&self) -> bool;
    /// The events that have arrived, waiting up to `wait` for one (for ever with none).
    fn poll(&mut self, wait: Option<Duration>) -> Vec<Event>;
    /// The time since the run began, in nanoseconds: the wall clock's.
    fn elapsed(&self) -> i64;
}

/// How a task ended.
#[derive(Clone, Debug)]
pub enum Outcome<V> {
    /// Its value.
    Value(V),
    /// Its error.
    Error(V),
    /// It was cancelled, and unwound (`task.cancel.1`).
    Cancelled,
}

/// Why a scope failed: the first failure of its body or of a task given up (`task.error.1`), or
/// a trap in it, if it is isolated (`task.isolate.1`).
#[derive(Clone, Debug)]
pub enum Failure<V, T> {
    /// An error.
    Error(V),
    /// A trap.
    Trapped(T),
    /// A task `escape`d to a function outside the scope (`expr.escape.3`): the first one wins,
    /// its value in that function's slot, and the scope unwinds to it. Not an error.
    Escape,
}

/// What a suspended task waits for.
#[derive(Clone, Debug)]
pub enum Wait {
    /// A task to end.
    Join(usize),
    /// Every task of a scope, its body's included, to end.
    Scope(usize),
    /// Room in a channel, or its receiver to go.
    Send(usize),
    /// Its value, the `n`th sent on a rendezvous channel, to be received.
    Taken(usize, u64),
    /// A value in a channel, or its senders to go.
    Recv(usize),
    /// A stop to reach the task (`task.stop.1`).
    Stop,
    /// One of a `select`'s operations to be ready.
    Select(Vec<Op>),
    /// An `unpark` of the place with this key (a sync cell's word, `task.park.1`).
    Park(u64),
}

/// What a change of which wakes some of the tasks waiting: a channel, or a parked place's key.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Key {
    Channel(usize),
    Park(u64),
}

impl Wait {
    /// The channels and places whose changes may end this wait. A wait for a task, a scope or a
    /// stop has none: what ends it (a task's end, a cancellation, a stop) looks at every wait.
    fn keys(&self) -> Vec<Key> {
        match self {
            Wait::Send(c) | Wait::Recv(c) | Wait::Taken(c, _) => vec![Key::Channel(*c)],
            Wait::Park(k) => vec![Key::Park(*k)],
            Wait::Select(ops) => ops
                .iter()
                .filter_map(|o| match o {
                    Op::Recv(c) | Op::Send(c) => Some(Key::Channel(*c)),
                    Op::Join(_) | Op::Stop => None,
                })
                .collect(),
            Wait::Join(_) | Wait::Scope(_) | Wait::Stop => Vec::new(),
        }
    }
}

/// An operation a `select` arm waits on (`task.select.1`).
#[derive(Clone, Debug)]
pub enum Op {
    /// A `recv` on a channel.
    Recv(usize),
    /// A `send` on a channel.
    Send(usize),
    /// A `join` of a task.
    Join(usize),
    /// `stop_requested()`.
    Stop,
}

/// What an OS channel brings (`os.1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OsSource {
    /// A listener's connections.
    Incoming,
    /// A connection's arrivals.
    Arrivals,
    /// The signals.
    Signals,
}

struct TaskState<V, D> {
    /// The scope it belongs to (none for the run's own task).
    scope: Option<usize>,
    outcome: Option<Outcome<V>>,
    /// When it ended, among the tasks that have.
    ended: Option<usize>,
    /// Whether its `Task` has been dropped without a `join`.
    detached: bool,
    cancelled: bool,
    /// Whether it is unwinding, during which cancellation is not seen again.
    unwinding: bool,
    waiting: Option<Wait>,
    /// The executor it runs on (`task.executor.1`): 0, the default one, unless placed.
    executor: i64,
    /// When it began to wait, on the run's clock.
    since: i64,
    /// Its place among the tasks waiting, while it waits: later waits have greater ones.
    seq: u64,
    /// What drops its value, if nobody takes it.
    drop: Option<D>,
    /// What drops its error, if it is suppressed (`err.suppressed.1`).
    err_drop: Option<D>,
}

/// A failure that came after a scope had failed already (`err.suppressed.1`), what drops it, and
/// the task it came from (`usize::MAX` for none).
pub type Suppressed<V, T, D> = (Failure<V, T>, Option<D>, usize);

struct ScopeState<V, T, D> {
    /// The task whose `scope` call it is.
    owner: usize,
    /// Its tasks: its body's first.
    tasks: Vec<usize>,
    isolated: bool,
    failure: Option<Failure<V, T>>,
    /// The failures after the first: kept, not dropped (`err.suppressed.1`).
    suppressed: Vec<Suppressed<V, T, D>>,
    /// The task its failure came from, if a task's error is it (`err.trace.1`).
    failure_task: Option<usize>,
    stopped: bool,
    /// The executor its body runs on, or -1 for its owner's (`task.executor.1`).
    on: i64,
}

/// An executor (`task.executor.1`): what `main` made it as. Under `runtime-sim` it is only kept,
/// and the tasks on it are recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Executor {
    /// 0 a pool, 1 pinned, 2 for blocking calls, 3 affine.
    pub kind: i64,
    /// Its cores, from the first up to the end.
    pub cores: (i64, i64),
    /// Its NUMA node, or -1 for any.
    pub node: i64,
    /// 0 low to 3 real-time.
    pub priority: i64,
    /// Whether its threads poll for work rather than sleep.
    pub busy_poll: bool,
    /// How many threads it may have, or 0 for one a core.
    pub threads: i64,
}

/// A channel: its values in order, how many it holds, how many senders it has, whether its
/// receiver is alive, and how many values have been sent and received.
struct Channel<V> {
    values: VecDeque<V>,
    capacity: usize,
    senders: usize,
    receiver: bool,
    sent: u64,
    received: u64,
}

/// The scheduler of one run.
pub struct Scheduler<V, T, D, H> {
    tasks: Vec<TaskState<V, D>>,
    scopes: Vec<ScopeState<V, T, D>>,
    channels: Vec<Channel<V>>,
    ready: VecDeque<usize>,
    /// The suspended tasks, by their places in the order they began to wait.
    blocked: BTreeMap<u64, usize>,
    /// The places of the tasks waiting on each channel or parked place: what a change to one may
    /// wake, so a change wakes only those, in the order they began to wait.
    waiters: HashMap<Key, BTreeSet<u64>>,
    /// The next wait's place.
    next_wait: u64,
    /// The task holding each sync cell a task is parked at, as the parking task said: while one
    /// is, the holder is as urgent as the most urgent of them (priority inheritance).
    holders: HashMap<u64, usize>,
    ended: usize,
    /// The run's virtual time, in nanoseconds (`task.timer.1`).
    now: i64,
    /// The timers not yet fired, earliest first, those due at once in the order made: when each
    /// fires, its number, and its channel.
    timers: BinaryHeap<Reverse<(i64, u64, usize)>>,
    /// The next timer's number.
    next_timer: u64,
    /// For a run of `main`: the OS, whose events feed channels, and whose clock the run's time
    /// then is (`os.1`).
    os: Option<H>,
    /// The channels the OS's events go to: each listener's connections, each connection's
    /// arrivals, and the signals.
    incoming: HashMap<usize, usize>,
    arrivals: HashMap<usize, usize>,
    signals: Option<usize>,
    /// The seed's generator, which picks the next ready task (`task.runtime.1`); with seed 0,
    /// none, and the first ready runs.
    seed: u64,
    /// The executors made, the first numbered 1.
    executors: Vec<Executor>,
    /// Whether a reactor brings the OS's events and fires the timers ([`Scheduler::tick`]):
    /// then the scheduler never waits for them itself.
    reactor: bool,
}

/// Values given back to be dropped, each with what drops it.
pub type Dropped<D, V> = Vec<(D, V)>;

/// How a scope ended ([`Scheduler::scope_result`]): its body's value or its failure, and the
/// values nobody took, to be dropped.
pub type ScopeEnd<V, T, D> = (Result<Option<V>, Failure<V, T>>, Dropped<D, V>);

impl<V: Item, T: Clone, D: Copy, H: Host> Default for Scheduler<V, T, D, H> {
    fn default() -> Self {
        Self::new()
    }
}

impl<V: Item, T: Clone, D: Copy, H: Host> Scheduler<V, T, D, H> {
    /// A scheduler with the run's own task, and no OS.
    pub fn new() -> Self {
        Scheduler {
            tasks: vec![TaskState::new(None, None)],
            scopes: Vec::new(),
            channels: Vec::new(),
            ready: VecDeque::new(),
            blocked: BTreeMap::new(),
            waiters: HashMap::new(),
            next_wait: 0,
            holders: HashMap::new(),
            ended: 0,
            now: 0,
            timers: BinaryHeap::new(),
            next_timer: 0,
            os: None,
            incoming: HashMap::new(),
            arrivals: HashMap::new(),
            signals: None,
            seed: 0,
            executors: Vec::new(),
            reactor: false,
        }
    }

    /// For a run of `main`: the OS (`os.1`).
    pub fn set_os(&mut self, os: H) {
        self.os = Some(os);
    }

    /// The OS of a run of `main`, if this is one.
    pub fn os(&mut self) -> Option<&mut H> {
        self.os.as_mut()
    }

    /// A timer's channel, whose one value arrives `nanos` from now (`task.timer.1`).
    pub fn timer(&mut self, nanos: i64) -> usize {
        let c = self.channel(1);
        let at = self.clock().saturating_add(nanos.max(0));
        self.timers.push(Reverse((at, self.next_timer, c)));
        self.next_timer += 1;
        c
    }

    /// A channel the OS feeds: its events for `id` (a listener's connections, a connection's
    /// arrivals) or the signals. Outside a run of `main` nothing feeds it, so it has no sender,
    /// but for the signals, which never come.
    pub fn os_channel(&mut self, kind: OsSource, id: usize) -> usize {
        let c = self.channel(1024);
        match (kind, self.os.as_mut()) {
            (OsSource::Incoming, Some(os)) => {
                os.watch(id);
                self.incoming.insert(id, c);
            }
            (OsSource::Arrivals, Some(os)) => {
                os.watch(id);
                self.arrivals.insert(id, c);
            }
            (OsSource::Signals, Some(os)) => {
                os.watch_signals();
                self.signals = Some(c);
            }
            (OsSource::Signals, None) => {}
            (_, None) => self.channels[c].senders = 0,
        }
        c
    }

    /// The time since the run began: the wall clock's for a run of `main`, else virtual.
    fn clock(&self) -> i64 {
        match &self.os {
            Some(os) => os.elapsed(),
            None => self.now,
        }
    }

    /// Puts what the OS brought into the channels waiting for it.
    fn deliver_os(&mut self, events: Vec<Event>) {
        for e in events {
            match e {
                Event::Accepted(l, conn) => {
                    if let Some(&c) = self.incoming.get(&l) {
                        self.push(c, V::int(conn as i64));
                    }
                }
                Event::Data(conn, n) => {
                    if let Some(&c) = self.arrivals.get(&conn) {
                        self.push(c, V::int(n as i64));
                    }
                }
                Event::Ended(conn) => {
                    if let Some(c) = self.arrivals.remove(&conn) {
                        self.drop_sender(c);
                    }
                }
                Event::Signal(s) => {
                    if let Some(c) = self.signals {
                        self.push(c, V::int(s));
                    }
                }
            }
        }
    }

    /// Fires the earliest timer.
    fn fire(&mut self) {
        let Some(Reverse((at, _, c))) = self.timers.pop() else {
            return;
        };
        self.now = at;
        if self.channels[c].receiver {
            self.push(c, V::unit());
        }
        self.drop_sender(c);
    }

    /// When the earliest timer fires.
    fn earliest(&self) -> Option<i64> {
        self.timers.peek().map(|Reverse((at, _, _))| *at)
    }

    /// Opens a scope for task `owner`'s `scope` call, and gives its index.
    pub fn open_scope(&mut self, owner: usize, isolated: bool, on: i64) -> usize {
        self.scopes.push(ScopeState {
            owner,
            tasks: Vec::new(),
            isolated,
            failure: None,
            suppressed: Vec::new(),
            failure_task: None,
            stopped: false,
            on,
        });
        self.scopes.len() - 1
    }

    /// Puts task `t`, just spawned by task `by`, on executor `on`, or on `by`'s if `on` is -1
    /// (`task.executor.1`); a scope's body goes on the executor the scope was opened `on`.
    pub fn place(&mut self, t: usize, on: i64, by: usize) {
        let on = match self.tasks[t].scope {
            Some(s) if self.scopes[s].tasks.first() == Some(&t) && on < 0 => self.scopes[s].on,
            _ => on,
        };
        self.tasks[t].executor = if on < 0 { self.tasks[by].executor } else { on };
    }

    /// What executor `e` is, if it is one made (not the default one, 0).
    pub fn executor_spec(&self, e: i64) -> Option<Executor> {
        usize::try_from(e - 1)
            .ok()
            .and_then(|i| self.executors.get(i))
            .copied()
    }

    /// The executor task `t` runs on.
    pub fn executor(&self, t: usize) -> i64 {
        self.tasks[t].executor
    }

    /// Keeps executor `e`, giving its number; the default one is 0.
    pub fn new_executor(&mut self, e: Executor) -> i64 {
        self.executors.push(e);
        self.executors.len() as i64
    }

    /// Records a task, just started in `scope`, and gives its number. Unless it is the scope's
    /// body, which runs at once, it is ready after those already ready. A task started in a
    /// cancelled scope is cancelled. `drop` drops its value if nobody takes it.
    pub fn spawn(&mut self, scope: usize, body: bool, drop: Option<D>) -> usize {
        let t = self.tasks.len();
        let mut task = TaskState::new(Some(scope), drop);
        task.cancelled = self.scope_cancelled(scope);
        self.tasks.push(task);
        self.scopes[scope].tasks.push(t);
        if !body {
            self.ready.push_back(t);
        }
        t
    }

    fn scope_cancelled(&self, s: usize) -> bool {
        self.scopes[s].failure.is_some() || self.tasks[self.scopes[s].owner].cancelled
    }

    /// Records how task `t` ended: a body's error, or that of a task given up, fails its scope.
    /// What is to be dropped (a value nobody will take) is given back.
    pub fn end(&mut self, t: usize, outcome: Outcome<V>) -> Dropped<D, V> {
        let scope = self.tasks[t].scope;
        let fails = match &outcome {
            Outcome::Error(e) => {
                let body = scope.is_some_and(|s| self.scopes[s].tasks.first() == Some(&t));
                (body || self.tasks[t].detached).then(|| e.clone())
            }
            _ => None,
        };
        // A task that unwound though nothing cancelled it, nor a trap, `escape`d: the first
        // such ends its scope, cancelling the rest (`expr.escape.3`).
        let escaped = matches!(outcome, Outcome::Cancelled)
            && !self.tasks[t].cancelled
            && !self.tasks[t].unwinding;
        let mut dropped = Vec::new();
        let task = &mut self.tasks[t];
        task.ended = Some(self.ended);
        self.ended += 1;
        task.outcome = Some(if fails.is_some() {
            Outcome::Cancelled
        } else {
            outcome
        });
        // A detached task's value: nobody will take it.
        if task.detached
            && let (Some(Outcome::Value(v)), Some(d)) = (&task.outcome, task.drop)
        {
            dropped.push((d, v.clone()));
            task.outcome = Some(Outcome::Cancelled);
        }
        if let (Some(e), Some(s)) = (fails, scope) {
            let d = self.tasks[t].err_drop;
            self.fail_with(s, Failure::Error(e), d, t);
        }
        if let (true, Some(s)) = (escaped, scope) {
            self.fail(s, Failure::Escape);
        }
        self.wake();
        dropped
    }

    /// Fails scope `s` with `f`, and cancels it; if it has failed already, `f` is suppressed
    /// (`err.suppressed.1`).
    pub fn fail(&mut self, s: usize, f: Failure<V, T>) {
        self.fail_with(s, f, None, usize::MAX);
    }

    /// As [`Scheduler::fail`], for an error of task `t`, dropped by `d` if it is suppressed.
    fn fail_with(&mut self, s: usize, f: Failure<V, T>, d: Option<D>, t: usize) {
        if self.scopes[s].failure.is_none() {
            self.scopes[s].failure = Some(f);
            self.scopes[s].failure_task = (t != usize::MAX).then_some(t);
            self.cancel(s);
        } else {
            self.scopes[s].suppressed.push((f, d, t));
        }
    }

    /// The task scope `s`'s failure came from, if a task's error is it: whose trace the error
    /// goes on with (`err.trace.1`).
    pub fn failure_task(&self, s: usize) -> Option<usize> {
        self.scopes[s].failure_task
    }

    /// Scope `s`'s tasks: its body's first.
    pub fn scope_tasks(&self, s: usize) -> &[usize] {
        &self.scopes[s].tasks
    }

    /// Task `t`'s error is dropped by `d`, if it is suppressed.
    pub fn set_error_drop(&mut self, t: usize, d: Option<D>) {
        self.tasks[t].err_drop = d;
    }

    /// The failures of scope `s` after its first, taken (`err.suppressed.1`): the runtime shows
    /// them with the error the scope fails with, and drops them.
    pub fn take_suppressed(&mut self, s: usize) -> Vec<Suppressed<V, T, D>> {
        std::mem::take(&mut self.scopes[s].suppressed)
    }

    /// Cancels scope `s`: its tasks, and the scopes they have opened.
    fn cancel(&mut self, s: usize) {
        let tasks = self.scopes[s].tasks.clone();
        for &t in &tasks {
            if self.tasks[t].ended.is_none() {
                self.tasks[t].cancelled = true;
            }
        }
        for inner in 0..self.scopes.len() {
            if tasks.contains(&self.scopes[inner].owner) && !self.scope_done(inner) {
                self.cancel(inner);
            }
        }
        self.wake();
    }

    /// The isolated scope a trap in task `t` ends, if any: its own scope's, or that of the task
    /// whose scope call that is, and so on out.
    pub fn isolating(&self, t: usize) -> Option<usize> {
        let mut scope = self.tasks[t].scope;
        while let Some(s) = scope {
            if self.scopes[s].isolated {
                return Some(s);
            }
            scope = self.tasks[self.scopes[s].owner].scope;
        }
        None
    }

    /// Whether task `t` is cancelled and not yet unwinding.
    pub fn cancelled(&self, t: usize) -> bool {
        self.tasks[t].cancelled && !self.tasks[t].unwinding
    }

    /// Whether task `t` is unwinding.
    pub fn unwinding(&self, t: usize) -> bool {
        self.tasks[t].unwinding
    }

    /// Task `t` starts unwinding.
    pub fn start_unwinding(&mut self, t: usize) {
        self.tasks[t].unwinding = true;
    }

    /// Task `t`'s `Task` has been dropped: an error it ended with fails its scope, and a value
    /// it ended with is given back to be dropped.
    pub fn detach(&mut self, t: usize) -> Option<(D, V)> {
        self.tasks[t].detached = true;
        match self.tasks[t].outcome.clone() {
            Some(Outcome::Error(e)) => {
                self.tasks[t].outcome = Some(Outcome::Cancelled);
                if let Some(s) = self.tasks[t].scope {
                    let d = self.tasks[t].err_drop;
                    self.fail_with(s, Failure::Error(e), d, t);
                }
                None
            }
            Some(Outcome::Value(v)) => {
                self.tasks[t].outcome = Some(Outcome::Cancelled);
                self.tasks[t].drop.map(|d| (d, v))
            }
            _ => None,
        }
    }

    /// Task `t`'s outcome, taken by its `join`, once it has ended.
    pub fn take(&mut self, t: usize) -> Option<Outcome<V>> {
        let task = &mut self.tasks[t];
        task.ended?;
        Some(std::mem::replace(
            task.outcome.as_mut()?,
            Outcome::Cancelled,
        ))
    }

    /// Whether every task of scope `s` has ended.
    pub fn scope_done(&self, s: usize) -> bool {
        self.scopes[s]
            .tasks
            .iter()
            .all(|&t| self.tasks[t].ended.is_some())
    }

    /// How scope `s` ends, once its tasks have: its failure, or its body's value (`None` for no
    /// value). The values of its other tasks that nobody took are given back to be dropped.
    pub fn scope_result(&mut self, s: usize) -> ScopeEnd<V, T, D> {
        let mut dropped = Vec::new();
        for &t in &self.scopes[s].tasks[1..] {
            if let (Some(Outcome::Value(v)), Some(d)) = (&self.tasks[t].outcome, self.tasks[t].drop)
            {
                dropped.push((d, v.clone()));
            }
        }
        for &t in &self.scopes[s].tasks.clone()[1..] {
            if matches!(self.tasks[t].outcome, Some(Outcome::Value(_))) {
                self.tasks[t].outcome = Some(Outcome::Cancelled);
            }
        }
        if let Some(f) = self.scopes[s].failure.take() {
            return (Err(f), dropped);
        }
        let body = self.scopes[s].tasks[0];
        let r = match self.tasks[body].outcome.take() {
            Some(Outcome::Value(v)) => Ok(Some(v)),
            Some(Outcome::Error(e)) => {
                self.scopes[s].failure_task = Some(body);
                Err(Failure::Error(e))
            }
            _ => Ok(None),
        };
        (r, dropped)
    }

    /// Asks scope `s` to stop (`task.stop.1`).
    pub fn stop(&mut self, s: usize) {
        self.scopes[s].stopped = true;
        self.wake();
    }

    /// Whether a stop has reached task `t`: its scope, or one around it, has been asked to stop,
    /// and the scopes its scope's tasks have opened inside it have all ended.
    pub fn stop_reached(&self, t: usize) -> bool {
        let Some(own) = self.tasks[t].scope else {
            return false;
        };
        let mut stopped = false;
        let mut scope = Some(own);
        while let Some(s) = scope {
            stopped |= self.scopes[s].stopped;
            scope = self.tasks[self.scopes[s].owner].scope;
        }
        let tasks = &self.scopes[own].tasks;
        stopped
            && (0..self.scopes.len())
                .all(|s| !tasks.contains(&self.scopes[s].owner) || self.scope_done(s))
    }

    /// A channel holding up to `capacity` values, with one sender and its receiver.
    pub fn channel(&mut self, capacity: usize) -> usize {
        self.channels.push(Channel {
            values: VecDeque::new(),
            capacity,
            senders: 1,
            receiver: true,
            sent: 0,
            received: 0,
        });
        self.channels.len() - 1
    }

    /// Channel `c` has another sender.
    pub fn clone_sender(&mut self, c: usize) {
        self.channels[c].senders += 1;
    }

    /// A sender of channel `c` is gone.
    pub fn drop_sender(&mut self, c: usize) {
        self.channels[c].senders -= 1;
        self.wake_on(Key::Channel(c));
    }

    /// The receiver is gone: what the channel holds is given back, for its destructors to run
    /// (`task.channel.2`).
    pub fn drop_receiver(&mut self, c: usize) -> Vec<V> {
        let ch = &mut self.channels[c];
        ch.receiver = false;
        let left: Vec<V> = ch.values.drain(..).collect();
        self.wake_on(Key::Channel(c));
        left
    }

    /// Whether channel `c`'s receiver is alive.
    pub fn receiver_alive(&self, c: usize) -> bool {
        self.channels[c].receiver
    }

    /// Whether `send` on channel `c` can go ahead: it has room, or its receiver is gone.
    pub fn can_send(&self, c: usize) -> bool {
        let ch = &self.channels[c];
        !ch.receiver || ch.values.len() < ch.capacity.max(1)
    }

    /// Puts `v` in channel `c`, which has room: the number it is among those sent, and whether
    /// the sender waits for it to be received (a rendezvous).
    pub fn push(&mut self, c: usize, v: V) -> (u64, bool) {
        let ch = &mut self.channels[c];
        ch.values.push_back(v);
        ch.sent += 1;
        let r = (ch.sent, ch.capacity == 0);
        self.wake_on(Key::Channel(c));
        r
    }

    /// Whether the `n`th value sent on channel `c` has been received, or cannot be.
    pub fn taken(&self, c: usize, n: u64) -> bool {
        let ch = &self.channels[c];
        ch.received >= n || !ch.receiver
    }

    /// Whether `recv` on channel `c` can go ahead: it holds a value, or has no senders.
    pub fn can_recv(&self, c: usize) -> bool {
        let ch = &self.channels[c];
        !ch.values.is_empty() || ch.senders == 0
    }

    /// The next value of channel `c`, which can be received: `None` if it has no senders left.
    pub fn pop(&mut self, c: usize) -> Option<V> {
        let ch = &mut self.channels[c];
        let v = ch.values.pop_front()?;
        ch.received += 1;
        self.wake_on(Key::Channel(c));
        Some(v)
    }

    /// Whether `op` can go ahead for task `t`.
    pub fn op_ready(&self, t: usize, op: &Op) -> bool {
        match op {
            Op::Recv(c) => self.can_recv(*c),
            Op::Send(c) => self.can_send(*c),
            Op::Join(j) => self.tasks[*j].ended.is_some(),
            Op::Stop => self.stop_reached(t),
        }
    }

    /// Task `t` parks at sync cell `cell`, which task `holder` holds, as `t` read it: until no
    /// task is parked there, `holder` is as urgent as the most urgent of those that are
    /// (`task.park.2`). A holder that is no task (one that has ended, or none named) is none.
    pub fn park_held(&mut self, t: usize, cell: u64, holder: i64) {
        self.block(t, Wait::Park(cell));
        // With the default executor alone, every task is as urgent as every other.
        if self.executors.is_empty() {
            return;
        }
        match usize::try_from(holder) {
            Ok(h) if h != t && h < self.tasks.len() && self.tasks[h].ended.is_none() => {
                self.holders.insert(cell, h);
            }
            _ => {}
        }
    }

    /// How urgent task `t` is: its executor's priority (`task.executor.1`), or, holding a sync
    /// cell a more urgent task is parked at, that task's (`task.park.2`), through a chain of
    /// such holders up to `depth`.
    fn urgency(&self, t: usize, depth: u32) -> i64 {
        let own = match self.tasks[t].executor {
            0 => 1,
            e => self.executors[e as usize - 1].priority,
        };
        if depth == 0 || self.holders.is_empty() {
            return own;
        }
        self.holders
            .iter()
            .filter(|&(_, &h)| h == t)
            .flat_map(|(cell, _)| self.waiters.get(&Key::Park(*cell)).into_iter().flatten())
            .filter_map(|seq| self.blocked.get(seq))
            .map(|&w| self.urgency(w, depth - 1))
            .fold(own, i64::max)
    }

    /// Suspends task `t` until `w` happens.
    pub fn block(&mut self, t: usize, w: Wait) {
        self.forget_wait(t);
        let seq = self.next_wait;
        self.next_wait += 1;
        for k in w.keys() {
            self.waiters.entry(k).or_default().insert(seq);
        }
        self.tasks[t].waiting = Some(w);
        self.tasks[t].since = self.clock();
        self.tasks[t].seq = seq;
        self.blocked.insert(seq, t);
    }

    /// Task `t`, waiting, waits no more: it is ready.
    fn unblock(&mut self, t: usize) {
        self.forget_wait(t);
        self.ready.push_back(t);
    }

    /// What task `t` waits for, if anything, is forgotten.
    fn forget_wait(&mut self, t: usize) {
        let Some(w) = self.tasks[t].waiting.take() else {
            return;
        };
        let seq = self.tasks[t].seq;
        self.blocked.remove(&seq);
        for k in w.keys() {
            if let Some(set) = self.waiters.get_mut(&k) {
                set.remove(&seq);
                if set.is_empty() {
                    self.waiters.remove(&k);
                    if let Key::Park(cell) = k {
                        self.holders.remove(&cell);
                    }
                }
            }
        }
    }

    /// The task tree (`observability.md`: Task-aware stacks and the task tree): a line for each
    /// task that has not ended, in the order they were spawned, each under its scope's owner,
    /// with its executor and what it does: runs, is ready, or what it waits for and how long it
    /// has, on the run's clock.
    pub fn task_tree(&self) -> String {
        let now = self.clock();
        let mut out = String::new();
        for (t, task) in self.tasks.iter().enumerate() {
            if task.ended.is_some() {
                continue;
            }
            let parent = match task.scope {
                Some(s) => format!("in scope {s} of task {}", self.scopes[s].owner),
                None => "the run's own".to_string(),
            };
            let what = match &task.waiting {
                None if self.ready.contains(&t) => "is ready".to_string(),
                None => "runs".to_string(),
                Some(w) => {
                    let ms = (now - task.since).max(0) / 1_000_000;
                    let on = match w {
                        Wait::Join(j) => format!("joins task {j}"),
                        Wait::Scope(s) => format!("waits for scope {s}'s tasks"),
                        Wait::Send(c) => format!("sends on channel {c}"),
                        Wait::Taken(c, _) => {
                            format!("waits for its value on channel {c} to be taken")
                        }
                        Wait::Recv(c) => format!("receives on channel {c}"),
                        Wait::Stop => "waits for a stop".to_string(),
                        Wait::Select(ops) => format!("selects on {} operations", ops.len()),
                        Wait::Park(_) => "waits at a sync cell".to_string(),
                    };
                    format!("{on}, for {ms} ms")
                }
            };
            out.push_str(&format!(
                "task {t} ({parent}, executor {}): {what}\n",
                task.executor
            ));
        }
        out
    }

    /// Makes ready up to `n` of the tasks parked on `key`, in the order they parked
    /// (`task.park.1`): how many.
    pub fn unpark(&mut self, key: u64, n: usize) -> usize {
        let parked: Vec<u64> = match self.waiters.get(&Key::Park(key)) {
            Some(set) => set.iter().take(n).copied().collect(),
            None => return 0,
        };
        for seq in &parked {
            let t = self.blocked[seq];
            self.unblock(t);
        }
        parked.len()
    }

    /// Queues task `t` again, after those already ready (`yield_now`).
    pub fn requeue(&mut self, t: usize) {
        self.ready.push_back(t);
    }

    /// The next task to run, if any is ready. With none, time moves to the earliest timer,
    /// which fires (`task.timer.1`), until a task is ready or no timer is left; in a run of
    /// `main`, the OS's events and the wall clock's timers come in, waiting for either.
    pub fn next_ready(&mut self) -> Option<usize> {
        if self.reactor {
            self.tick();
        } else if self.os.is_some() {
            while self.ready.is_empty() {
                let now = self.clock();
                if let Some(at) = self.earliest()
                    && at <= now
                {
                    self.fire();
                    continue;
                }
                let until = self.earliest();
                let os = self.os.as_mut().expect("the OS");
                if until.is_none() && !os.waiting() {
                    break;
                }
                let wait = until.map(|at| Duration::from_nanos((at - now).max(0) as u64));
                let events = os.poll(wait);
                self.deliver_os(events);
            }
        } else {
            while self.ready.is_empty() && self.earliest().is_some() {
                self.fire();
            }
        }
        self.pop_ready()
    }

    /// From now on a reactor brings the OS's events and fires the timers, calling
    /// [`Scheduler::tick`] when the OS has something or a timer is due: the scheduler never waits
    /// for them itself, so it can be locked meanwhile (the parallel runtime).
    pub fn set_reactor(&mut self) {
        self.reactor = true;
    }

    /// Delivers the OS's events that have come, and fires the timers due, waiting for nothing.
    pub fn tick(&mut self) {
        let now = self.clock();
        while let Some(at) = self.earliest()
            && at <= now
        {
            self.fire();
        }
        if let Some(os) = self.os.as_mut() {
            let events = os.poll(Some(Duration::ZERO));
            self.deliver_os(events);
        }
    }

    /// How long until the next timer is due, if any is: what a reactor waits at most.
    pub fn until_timer(&self) -> Option<Duration> {
        let now = self.clock();
        self.earliest()
            .map(|at| Duration::from_nanos((at - now).max(0) as u64))
    }

    /// Whether, with no task ready, the reactor may still make one so: the OS has something
    /// watched, or a timer is set.
    pub fn awaits_reactor(&self) -> bool {
        self.reactor && (!self.timers.is_empty() || self.os.as_ref().is_some_and(|o| o.waiting()))
    }

    /// Whether a task is ready to run.
    pub fn has_ready(&self) -> bool {
        !self.ready.is_empty()
    }

    /// The next of the ready tasks to run, if any, with no time passing: what a runtime with
    /// tasks still running takes (`task.runtime.1`).
    pub fn pop_ready(&mut self) -> Option<usize> {
        // Those of the most urgent executor's priority (`task.executor.1`), or lent it by a task
        // parked at a cell they hold (`task.park.2`), in order.
        let priority = |t: usize| self.urgency(t, 8);
        let best = self.ready.iter().map(|&t| priority(t)).max()?;
        let first: Vec<usize> = (0..self.ready.len())
            .filter(|&i| priority(self.ready[i]) == best)
            .collect();
        let k = if self.seed == 0 || first.len() < 2 {
            0
        } else {
            (split_mix(&mut self.seed) % first.len() as u64) as usize
        };
        self.ready.remove(first[k])
    }

    /// Runs the tasks from now on in the order seed `seed` picks (`task.runtime.1`): with 0,
    /// first in, first out.
    pub fn set_seed(&mut self, seed: u64) {
        self.seed = seed;
    }

    /// Makes ready, in the order they began to wait, the suspended tasks whose wait is over, or
    /// which are cancelled where cancellation is seen (anywhere but a scope's end).
    fn wake(&mut self) {
        let waiting: Vec<usize> = self.blocked.values().copied().collect();
        self.wake_these(waiting);
    }

    /// Makes ready, in the order they began to wait, the tasks waiting on channel or place `k`
    /// whose wait has ended: a change to `k` ends no other.
    fn wake_on(&mut self, k: Key) {
        let Some(set) = self.waiters.get(&k) else {
            return;
        };
        let waiting: Vec<usize> = set.iter().map(|seq| self.blocked[seq]).collect();
        self.wake_these(waiting);
    }

    /// Makes ready those of `waiting`, waiting tasks in the order they began to, whose wait has
    /// ended.
    fn wake_these(&mut self, waiting: Vec<usize>) {
        for t in waiting {
            let done = match self.tasks[t].waiting.as_ref().expect("a waiting task") {
                Wait::Scope(s) => self.scope_done(*s),
                w => {
                    self.cancelled(t)
                        || match w {
                            Wait::Join(j) => self.tasks[*j].ended.is_some(),
                            Wait::Send(c) => self.can_send(*c),
                            Wait::Taken(c, n) => self.taken(*c, *n),
                            Wait::Recv(c) => self.can_recv(*c),
                            Wait::Stop => self.stop_reached(t),
                            Wait::Select(ops) => ops.iter().any(|o| self.op_ready(t, o)),
                            Wait::Park(_) => false,
                            Wait::Scope(_) => unreachable!("handled above"),
                        }
                }
            };
            if done {
                self.unblock(t);
            }
        }
    }
}

impl<V, D> TaskState<V, D> {
    fn new(scope: Option<usize>, drop: Option<D>) -> Self {
        TaskState {
            scope,
            outcome: None,
            ended: None,
            detached: false,
            cancelled: false,
            unwinding: false,
            waiting: None,
            executor: 0,
            since: 0,
            seq: 0,
            drop,
            err_drop: None,
        }
    }
}

/// The next number of the SplitMix64 generator whose state is `state` (Steele, Lea and Flood,
/// 2014): what a seed's order of tasks is made from (`task.runtime.1`). The state never becomes
/// 0, so a seeded scheduler stays seeded.
pub fn split_mix(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    if *state == 0 {
        *state = 0x9e37_79b9_7f4a_7c15;
    }
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}
