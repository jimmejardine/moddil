#![doc = include_str!("../README.md")]

use moddil_cast::{Fit, Low};
use std::collections::{HashMap, VecDeque};
use std::time::Duration;

mod channel;
mod feeds;
mod lock;
mod timers;
mod waiting;

use channel::Channel;
use feeds::{Delivery, Feeds};
pub use lock::Held;
use timers::Timers;
use waiting::Waiting;

/// What a program exits with after a trap (`EX_SOFTWARE`), on every runtime (`lifecycle.md`).
pub const TRAPPED: u8 = 70;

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
    /// Connection `.0`, which held more to write than a program should add to, has room again.
    Room(usize),
    /// Kernel launch `.0` is done on the GPU, with code `.1` (`gpu.launch.1`).
    Launched(usize, i64),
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
    /// A task begins to wait for what connection `id` brings (a `recv` on its arrivals, or a
    /// `select` with one): for a host with something to do first (`os.stdio.3`).
    fn waits(&mut self, _id: usize) {}
    /// The run has the event that connection `id` has something for it, on the channel of its
    /// arrivals if it has one now: said as the event is taken in, with nothing else of the
    /// run between (`os.stdio.3`).
    fn brought(&mut self, _id: usize) {}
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

/// What a task that has not ended does ([`Scheduler::tasks`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Doing {
    /// It runs.
    Runs,
    /// It is ready to.
    Ready,
    /// It joins a task.
    Joins(usize),
    /// It waits for a scope's tasks to end.
    EndsScope(usize),
    /// It sends on a channel, which has no room.
    Sends(usize),
    /// It waits for its value on a rendezvous channel to be taken.
    Hands(usize),
    /// It receives on a channel, which is empty.
    Receives(usize),
    /// It waits for a stop.
    AwaitsStop,
    /// It selects on this many operations.
    Selects(usize),
    /// It is parked at a sync cell, which this task holds, if the parking task named one.
    Parked(Option<usize>),
}

/// A task that has not ended ([`Scheduler::tasks`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TaskInfo {
    /// Its number.
    pub task: usize,
    /// The scope it was spawned in: none for the run's own.
    pub scope: Option<usize>,
    /// The task whose `scope` call that is.
    pub owner: Option<usize>,
    /// Its executor.
    pub executor: i64,
    /// What it does.
    pub doing: Doing,
    /// How long it has waited, in nanoseconds of the run's clock.
    pub waited: i64,
}

impl TaskInfo {
    /// How many words a task is given to a program as ([`TaskInfo::words`]).
    pub const WORDS: usize = 7;

    /// The task as a program reads it (`core::os::task_tree_copy`): its number, its scope and
    /// that scope's owner (-1 for none), its executor, what it does as a code and an operand,
    /// and how long it has waited.
    pub fn words(&self) -> [i64; Self::WORDS] {
        let id = |x: Option<usize>| x.map_or(-1, |x| x.fit::<i64>());
        let (code, operand) = match self.doing {
            Doing::Runs => (0, 0),
            Doing::Ready => (1, 0),
            Doing::Joins(t) => (2, t.fit::<i64>()),
            Doing::EndsScope(s) => (3, s.fit::<i64>()),
            Doing::Sends(c) => (4, c.fit::<i64>()),
            Doing::Hands(c) => (5, c.fit::<i64>()),
            Doing::Receives(c) => (6, c.fit::<i64>()),
            Doing::AwaitsStop => (7, 0),
            Doing::Selects(n) => (8, n.fit::<i64>()),
            Doing::Parked(h) => (9, id(h)),
        };
        [
            self.task.fit::<i64>(),
            id(self.scope),
            id(self.owner),
            self.executor,
            code,
            operand,
            self.waited,
        ]
    }
}

impl std::fmt::Display for Doing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Doing::Runs => f.write_str("runs"),
            Doing::Ready => f.write_str("is ready"),
            Doing::Joins(j) => write!(f, "joins task {j}"),
            Doing::EndsScope(s) => write!(f, "waits for scope {s}'s tasks"),
            Doing::Sends(c) => write!(f, "sends on channel {c}"),
            Doing::Hands(c) => write!(f, "waits for its value on channel {c} to be taken"),
            Doing::Receives(c) => write!(f, "receives on channel {c}"),
            Doing::AwaitsStop => f.write_str("waits for a stop"),
            Doing::Selects(n) => write!(f, "selects on {n} operations"),
            Doing::Parked(Some(h)) => write!(f, "waits at a sync cell task {h} holds"),
            Doing::Parked(None) => f.write_str("waits at a sync cell"),
        }
    }
}

impl std::fmt::Display for TaskInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "task {} (", self.task)?;
        match (self.scope, self.owner) {
            (Some(s), Some(o)) => write!(f, "in scope {s} of task {o}")?,
            _ => f.write_str("the run's own")?,
        }
        write!(f, ", executor {}): {}", self.executor, self.doing)?;
        if !matches!(self.doing, Doing::Runs | Doing::Ready) {
            write!(f, ", for {} ms", self.waited / 1_000_000)?;
        }
        Ok(())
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
    /// A connection's room to write, again, after it held too much: one value, then no sender.
    Room,
    /// A kernel launch's completion (`gpu.launch.1`): its code, then no sender.
    Launch,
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
    /// The task that had what it was last moved: the one that spawned it, until it receives
    /// a message (the task that sent it) or joins a task (that one).
    mover: Option<usize>,
    /// When it began to wait, on the run's clock.
    since: i64,
    /// Its place among the tasks waiting, while it waits: later waits have greater ones.
    seq: u64,
    /// What drops its value, if nobody takes it.
    drop: Option<D>,
    /// What drops its error, if it is suppressed (`err.suppressed.1`) or nobody takes it.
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

/// The scheduler of one run.
pub struct Scheduler<V, T, D, H> {
    tasks: Vec<TaskState<V, D>>,
    scopes: Vec<ScopeState<V, T, D>>,
    channels: Vec<Channel<V>>,
    ready: VecDeque<usize>,
    /// The suspended tasks, and what wakes each.
    waiting: Waiting,
    ended: usize,
    /// The run's virtual time, in nanoseconds (`task.timer.1`).
    now: i64,
    timers: Timers,
    /// For a run of `main`: the OS, whose events feed channels, and whose clock the run's time
    /// then is (`os.1`).
    os: Option<H>,
    /// The channels the OS's events go to.
    feeds: Feeds,
    /// The seed's generator, which picks the next ready task (`task.runtime.1`); with seed 0,
    /// none, and the first ready runs.
    seed: u64,
    /// The executors made, the first numbered 1.
    executors: Vec<Executor>,
    /// Whether a reactor brings the OS's events and fires the timers ([`Scheduler::tick`]):
    /// then the scheduler never waits for them itself.
    reactor: bool,
    /// What to call if a task is cancelled while it waits where the scheduler does not see it
    /// (for the OS to do an operation, in no wait of the scheduler's): [`Scheduler::on_cancel`].
    on_cancel: HashMap<usize, Told>,
}

/// What a task's cancellation is told with ([`Scheduler::on_cancel`]).
pub type Told = Box<dyn FnOnce() + Send>;

/// Values given back to be dropped, each with what drops it.
pub type Dropped<D, V> = Vec<(D, V)>;

/// How a scope ended ([`Scheduler::scope_result`]): its body's value or its failure, and the
/// values nobody took, to be dropped.
pub type ScopeEnd<V, T, D> = (Result<Option<V>, Failure<V, T>>, Dropped<D, V>);

impl<V: Item, T: Clone, D: Clone, H: Host> Default for Scheduler<V, T, D, H> {
    fn default() -> Self {
        Self::new()
    }
}

impl<V: Item, T: Clone, D: Clone, H: Host> Scheduler<V, T, D, H> {
    /// A scheduler with the run's own task, and no OS.
    pub fn new() -> Self {
        Scheduler {
            tasks: vec![TaskState::new(None, None)],
            scopes: Vec::new(),
            channels: Vec::new(),
            ready: VecDeque::new(),
            waiting: Waiting::default(),
            ended: 0,
            now: 0,
            timers: Timers::default(),
            os: None,
            feeds: Feeds::default(),
            seed: 0,
            executors: Vec::new(),
            reactor: false,
            on_cancel: HashMap::new(),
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
        self.timers.add(at, c);
        c
    }

    /// A channel the OS feeds: its events for `id` (a listener's connections, a connection's
    /// arrivals, a kernel launch's completion) or the signals. Outside a run of `main` nothing
    /// feeds it, so it has no sender, but for the signals, which never come.
    pub fn os_channel(&mut self, kind: OsSource, id: usize) -> usize {
        let c = self.channel(1024);
        match (kind, self.os.as_mut()) {
            (OsSource::Incoming, Some(os)) => {
                os.watch(id);
                self.feeds.incoming(id, c);
            }
            (OsSource::Arrivals, Some(os)) => {
                os.watch(id);
                // The channel asked for before gets no more: whoever waits on it is told so.
                if let Some(before) = self.feeds.arrivals(id, c) {
                    self.drop_sender(before);
                }
            }
            (OsSource::Signals, Some(os)) => {
                os.watch_signals();
                self.feeds.signals(c);
            }
            (OsSource::Room, Some(_)) => {
                let channels = &self.channels;
                (self.feeds).room(id, c, |c| channels[c].has_receiver());
            }
            // Launch 0 is no launch (`gpu.launch.1`): nothing completes it.
            (OsSource::Launch, Some(_)) if id != 0 => {
                self.feeds.launch(id, c);
            }
            (OsSource::Signals, None) => {}
            (_, _) => self.channels[c].close(),
        }
        c
    }

    /// The time since the run began, in nanoseconds: the wall clock's for a run of `main`, else
    /// virtual (`task.timer.2`).
    #[must_use]
    pub fn clock(&self) -> i64 {
        match &self.os {
            Some(os) => os.elapsed(),
            None => self.now,
        }
    }

    /// Puts what the OS brought into the channels waiting for it.
    fn deliver_os(&mut self, events: Vec<Event>) {
        for e in events {
            for d in self.feeds.deliver(e) {
                match d {
                    Delivery::Value(c, v) => {
                        self.push(c, V::int(v));
                    }
                    Delivery::Last(c, v) => self.tell(c, V::int(v)),
                    Delivery::End(c) => self.drop_sender(c),
                }
            }
            if let (Event::Data(conn, _), Some(os)) = (e, self.os.as_mut()) {
                os.brought(conn);
            }
        }
    }

    /// Sends `v` on channel `c`, if its receiver is alive, and nothing more.
    fn tell(&mut self, c: usize, v: V) {
        if self.channels[c].has_receiver() {
            self.push(c, v);
        }
        self.drop_sender(c);
    }

    /// Fires the earliest timer.
    fn fire(&mut self) {
        let Some((at, c)) = self.timers.pop() else {
            return;
        };
        self.now = at;
        self.tell(c, V::unit());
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
        self.tasks[t].mover = Some(by);
    }

    /// The task that had what task `t` was last moved: the one that spawned it (its
    /// captures), sent the message it last received, or that it last joined. What a channel's
    /// end found in that value was held by ([`Scheduler::holds`]).
    pub fn mover(&self, t: usize) -> Option<usize> {
        self.tasks[t].mover
    }

    /// Task `t` takes the result of task `from`, which it joined.
    pub fn joined(&mut self, t: usize, from: usize) {
        self.tasks[t].mover = Some(from);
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
        self.executors.len().fit::<i64>()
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
            && let (Some(Outcome::Value(v)), Some(d)) = (&task.outcome, &task.drop)
        {
            dropped.push((d.clone(), v.clone()));
            task.outcome = Some(Outcome::Cancelled);
        }
        if let (Some(e), Some(s)) = (fails, scope) {
            let d = self.tasks[t].err_drop.clone();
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
                // One unwinding already is not cancelled again (`task.cancel.2`).
                if !self.tasks[t].unwinding
                    && let Some(tell) = self.on_cancel.remove(&t)
                {
                    tell();
                }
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

    /// Has `tell` called, once, if task `t` is cancelled before [`Scheduler::forget_cancel`]:
    /// at once if it is cancelled already, and else from whatever cancels its scope. For a task
    /// that waits where no wait of the scheduler's would wake it (for the OS to do an
    /// operation, which `tell` asks the OS to end). `tell` is called with the scheduler
    /// borrowed, so it calls nothing of it.
    pub fn on_cancel(&mut self, t: usize, tell: Told) {
        if self.cancelled(t) {
            tell();
        } else {
            self.on_cancel.insert(t, tell);
        }
    }

    /// Task `t` waits so no more: what [`Scheduler::on_cancel`] kept for it is forgotten.
    pub fn forget_cancel(&mut self, t: usize) {
        self.on_cancel.remove(&t);
    }

    /// Whether task `t` is unwinding.
    pub fn unwinding(&self, t: usize) -> bool {
        self.tasks[t].unwinding
    }

    /// Task `t` starts unwinding.
    pub fn start_unwinding(&mut self, t: usize) {
        self.tasks[t].unwinding = true;
    }

    /// Task `t`, which a trap in code run for another task has made unwind, is not in code of
    /// its own that can: it unwinds where it next finds itself cancelled, as that trap's scope's
    /// other tasks do.
    pub fn unwinds_later(&mut self, t: usize) {
        self.tasks[t].unwinding = false;
    }

    /// Task `t`'s `Task` has been dropped: an error it ended with fails its scope, and a value
    /// it ended with is given back to be dropped.
    pub fn detach(&mut self, t: usize) -> Option<(D, V)> {
        self.tasks[t].detached = true;
        match self.tasks[t].outcome.clone() {
            Some(Outcome::Error(e)) => {
                self.tasks[t].outcome = Some(Outcome::Cancelled);
                if let Some(s) = self.tasks[t].scope {
                    let d = self.tasks[t].err_drop.clone();
                    self.fail_with(s, Failure::Error(e), d, t);
                }
                None
            }
            Some(Outcome::Value(v)) => {
                self.tasks[t].outcome = Some(Outcome::Cancelled);
                self.tasks[t].drop.clone().map(|d| (d, v))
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
    /// value). The values of its other tasks that nobody took are given back to be dropped, and its
    /// body's too if the scope failed.
    pub fn scope_result(&mut self, s: usize) -> ScopeEnd<V, T, D> {
        let mut dropped = Vec::new();
        let taken = usize::from(self.scopes[s].failure.is_none());
        for &t in &self.scopes[s].tasks[taken..] {
            let task = &mut self.tasks[t];
            if let Some(Outcome::Value(v)) = &task.outcome {
                dropped.extend(task.drop.clone().map(|d| (d, v.clone())));
                task.outcome = Some(Outcome::Cancelled);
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

    /// As [`Scheduler::scope_result`], where nobody takes how the scope ended, as its owner
    /// unwinds: the body's value or the scope's error is given back to be dropped too.
    pub fn scope_abandoned(&mut self, s: usize) -> Dropped<D, V> {
        let (result, mut dropped) = self.scope_result(s);
        let (drop, v) = match result {
            Ok(Some(v)) => (self.tasks[self.scopes[s].tasks[0]].drop.clone(), v),
            Err(Failure::Error(e)) => {
                let of = self.scopes[s].failure_task;
                (of.and_then(|t| self.tasks[t].err_drop.clone()), e)
            }
            _ => return dropped,
        };
        dropped.extend(drop.map(|d| (d, v)));
        dropped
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
        self.channels.push(Channel::new(capacity));
        self.channels.len() - 1
    }

    /// Task `t` holds an end of channel `c`, a sender (`sends`) or its receiver: it made the
    /// channel, cloned the sender, or was moved a value that owns the end (its captures as
    /// it started, a message it received, the result of a task it joined), in which case
    /// task `from` ([`Scheduler::mover`]), if known, holds it no more. What a deadlock's report
    /// follows, with [`Scheduler::used`], from a task waiting on the channel to those at its other
    /// end. An end a task borrows, or one in a `dyn` value or shared by an `Rc`, is not known to be
    /// its.
    pub fn holds(&mut self, c: usize, t: usize, sends: bool, from: Option<usize>) {
        let ch = &mut self.channels[c];
        if !sends {
            ch.receiver_held(t);
            return;
        }
        if let Some(from) = from {
            ch.sender_let_go(from);
        }
        ch.sender_held(t);
    }

    /// Task `t` holds one sender of channel `c` fewer, if it was known to hold one: it
    /// dropped it, or it was moved to another task.
    pub fn lets_go(&mut self, c: usize, t: usize) {
        self.channels[c].sender_let_go(t);
    }

    /// Task `t` sends on channel `c` (`sends`), or receives from it: what a deadlock's report
    /// follows from a task waiting on the channel to those at its other end
    /// (`wait_cycle`), with the tasks known to hold an end ([`Scheduler::holds`]).
    pub fn used(&mut self, c: usize, t: usize, sends: bool) {
        self.channels[c].used(t, sends);
    }

    /// Channel `c` has another sender.
    pub fn clone_sender(&mut self, c: usize) {
        self.channels[c].add_sender();
    }

    /// A sender of channel `c` is gone.
    pub fn drop_sender(&mut self, c: usize) {
        self.channels[c].drop_sender();
        self.wake_on(Key::Channel(c));
    }

    /// The receiver is gone: what the channel holds is given back, for its destructors to run
    /// (`task.channel.2`).
    pub fn drop_receiver(&mut self, c: usize) -> Vec<V> {
        let left = self.channels[c].drop_receiver();
        self.wake_on(Key::Channel(c));
        left
    }

    /// Whether channel `c`'s receiver is alive.
    pub fn receiver_alive(&self, c: usize) -> bool {
        self.channels[c].has_receiver()
    }

    /// Whether `send` on channel `c` can go ahead: it has room, or its receiver is gone.
    pub fn can_send(&self, c: usize) -> bool {
        self.channels[c].can_send()
    }

    /// Puts `v` in channel `c`, which has room: the number it is among those sent, and whether
    /// the sender waits for it to be received (a rendezvous).
    pub fn push(&mut self, c: usize, v: V) -> (u64, bool) {
        let sent = self.channels[c].push(v);
        self.wake_on(Key::Channel(c));
        sent
    }

    /// Whether the `n`th value sent on channel `c` has been received, or cannot be.
    pub fn taken(&self, c: usize, n: u64) -> bool {
        self.channels[c].taken(n)
    }

    /// Whether `recv` on channel `c` can go ahead: it holds a value, or has no senders.
    pub fn can_recv(&self, c: usize) -> bool {
        self.channels[c].can_recv()
    }

    /// The next value of channel `c`, which can be received: `None` if it has no senders left.
    pub fn pop(&mut self, c: usize) -> Option<V> {
        let (v, from) = self.channels[c].pop()?;
        // What the value owns was its sender's: its receiver said it receives just before.
        if let Some(by) = self.channels[c].received_by() {
            self.tasks[by].mover = from;
        }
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
        match usize::try_from(holder) {
            Ok(h) if h != t && h < self.tasks.len() && self.tasks[h].ended.is_none() => {
                self.waiting.hold(cell, h);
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
            e => self.executors[e.low::<usize>() - 1].priority,
        };
        // With the default executor alone, every task is as urgent as every other.
        if depth == 0 || !self.waiting.any_held() || self.executors.is_empty() {
            return own;
        }
        (self.waiting.parked_at(t))
            .map(|w| self.urgency(w, depth - 1))
            .fold(own, i64::max)
    }

    /// The priority task `t` is lent, if it is more than its executor's: that of the most urgent
    /// task parked at a sync cell it holds (`task.park.2`). What its thread runs at meanwhile,
    /// under a runtime whose executors have threads.
    pub fn lent(&self, t: usize) -> Option<i64> {
        if self.executors.is_empty() || !self.waiting.any_held() || t >= self.tasks.len() {
            return None;
        }
        let urgency = self.urgency(t, 8);
        (urgency > self.urgency(t, 0)).then_some(urgency)
    }

    /// Whether the program has made an executor: with the default one alone, every task is as
    /// urgent as every other.
    pub fn has_executors(&self) -> bool {
        !self.executors.is_empty()
    }

    /// A task begins to wait on channel `c`: the OS is told, if a connection feeds it.
    fn waits(&mut self, c: usize) {
        if let Some(id) = self.feeds.connection(c)
            && let Some(os) = self.os.as_mut()
        {
            os.waits(id);
        }
    }

    /// Suspends task `t` until `w` happens.
    pub fn block(&mut self, t: usize, w: Wait) {
        self.forget_wait(t);
        match &w {
            Wait::Send(c) | Wait::Taken(c, _) => self.used(*c, t, true),
            Wait::Recv(c) => {
                self.used(*c, t, false);
                self.waits(*c);
            }
            Wait::Select(ops) => {
                for op in ops {
                    match op {
                        Op::Send(c) => self.used(*c, t, true),
                        Op::Recv(c) => {
                            self.used(*c, t, false);
                            self.waits(*c);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        let seq = self.waiting.add(t, &w);
        self.tasks[t].waiting = Some(w);
        self.tasks[t].since = self.clock();
        self.tasks[t].seq = seq;
    }

    /// Task `t`, waiting, waits no more: it is ready.
    fn unblock(&mut self, t: usize) {
        self.forget_wait(t);
        self.ready.push_back(t);
    }

    /// What task `t` waits for, if anything, is forgotten.
    fn forget_wait(&mut self, t: usize) {
        if let Some(w) = self.tasks[t].waiting.take() {
            self.waiting.remove(self.tasks[t].seq, &w);
        }
    }

    /// The tasks that have not ended, in the order they were spawned (`observability.md`:
    /// Task-aware stacks and the task tree): each with its scope and that scope's owner, its
    /// executor, and what it does.
    pub fn tasks(&self) -> Vec<TaskInfo> {
        let now = self.clock();
        let mut out = Vec::new();
        for (t, task) in self.tasks.iter().enumerate() {
            if task.ended.is_some() {
                continue;
            }
            let (doing, waited) = match &task.waiting {
                None if self.ready.contains(&t) => (Doing::Ready, 0),
                None => (Doing::Runs, 0),
                Some(w) => {
                    let doing = match w {
                        Wait::Join(j) => Doing::Joins(*j),
                        Wait::Scope(s) => Doing::EndsScope(*s),
                        Wait::Send(c) => Doing::Sends(*c),
                        Wait::Taken(c, _) => Doing::Hands(*c),
                        Wait::Recv(c) => Doing::Receives(*c),
                        Wait::Stop => Doing::AwaitsStop,
                        Wait::Select(ops) => Doing::Selects(ops.len()),
                        Wait::Park(cell) => Doing::Parked(self.waiting.holder(*cell)),
                    };
                    (doing, (now - task.since).max(0))
                }
            };
            out.push(TaskInfo {
                task: t,
                scope: task.scope,
                owner: task.scope.map(|s| self.scopes[s].owner),
                executor: task.executor,
                doing,
                waited,
            });
        }
        out
    }

    /// [`Scheduler::tasks`] as a program reads them: each one's [`TaskInfo::words`], as bytes.
    pub fn task_words(&self) -> Vec<u8> {
        self.tasks()
            .iter()
            .flat_map(TaskInfo::words)
            .flat_map(i64::to_le_bytes)
            .collect()
    }

    /// The task tree as text: a line for each of [`Scheduler::tasks`].
    #[cfg(test)]
    fn task_tree(&self) -> String {
        self.tasks().iter().map(|t| format!("{t}\n")).collect()
    }

    /// The tasks that wait for each other in a ring, if some do, each waiting for the next and
    /// the last for the first: a task joining a task, waiting for its scope's tasks, parked
    /// at a sync cell another holds, or waiting on a channel whose other end another holds
    /// or has used (the tasks that hold a sender of one it receives from, or have sent on it;
    /// the task that holds the receiver of one it sends on, or received from it:
    /// [`Scheduler::holds`], [`Scheduler::used`]). A `select`, which waits for any of several,
    /// is followed to none.
    fn wait_cycle(&self) -> Option<Vec<usize>> {
        let on = |t: usize| -> Vec<usize> {
            let others = |mut ts: Vec<usize>| {
                ts.retain(|&o| o != t);
                ts
            };
            match &self.tasks[t].waiting {
                Some(Wait::Join(j)) => vec![*j],
                Some(Wait::Scope(s)) => self.scopes[*s].tasks.clone(),
                Some(Wait::Park(cell)) => self.waiting.holder(*cell).into_iter().collect(),
                Some(Wait::Recv(c)) => others(self.channels[*c].at_senders()),
                Some(Wait::Send(c) | Wait::Taken(c, _)) => others(self.channels[*c].at_receiver()),
                _ => Vec::new(),
            }
        };
        let live = |t: usize| self.tasks[t].ended.is_none();
        // 0 not seen, 1 on the path, 2 done.
        let mut mark = vec![0u8; self.tasks.len()];
        for start in (0..self.tasks.len()).filter(|&t| live(t)) {
            if mark[start] != 0 {
                continue;
            }
            // The path from `start`, each task with those it waits for still to follow.
            let mut path: Vec<(usize, Vec<usize>)> = vec![(start, on(start))];
            mark[start] = 1;
            while let Some((t, next)) = path.last_mut() {
                let Some(n) = next.pop() else {
                    mark[*t] = 2;
                    path.pop();
                    continue;
                };
                if !live(n) || mark[n] == 2 {
                    continue;
                }
                if mark[n] == 1 {
                    let from = path.iter().position(|(p, _)| *p == n).expect("on the path");
                    // From its lowest-numbered task.
                    let mut ring: Vec<usize> = path[from..].iter().map(|(p, _)| *p).collect();
                    let first = (0..ring.len()).min_by_key(|&i| ring[i]).unwrap_or(0);
                    ring.rotate_left(first);
                    return Some(ring);
                }
                mark[n] = 1;
                path.push((n, on(n)));
            }
        }
        None
    }

    /// What a run that deadlocks says (`observability.md`: Deadlock reports): the ring of tasks
    /// waiting for each other, if there is one, and the task tree.
    pub fn deadlock_report(&self) -> String {
        let mut out = String::new();
        if let Some(ring) = self.wait_cycle() {
            let names: Vec<String> = ring.iter().map(|t| format!("task {t}")).collect();
            out.push_str(&format!(
                "tasks waiting for each other: {}, which waits for task {}\n",
                names.join(", which waits for "),
                ring[0]
            ));
        }
        out.push_str("every task waits:\n");
        for t in self.tasks() {
            out.push_str(&format!("  {t}\n"));
        }
        out
    }

    /// Makes ready up to `n` of the tasks parked on `key`, in the order they parked
    /// (`task.park.1`): how many.
    pub fn unpark(&mut self, key: u64, n: usize) -> usize {
        let parked: Vec<usize> = self.waiting.on(Key::Park(key)).take(n).collect();
        for &t in &parked {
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
                if let Some(at) = self.timers.earliest()
                    && at <= now
                {
                    self.fire();
                    continue;
                }
                let until = self.timers.earliest();
                let launched = self.feeds.launched();
                let os = self.os.as_mut().expect("the OS");
                if until.is_none() && !launched && !os.waiting() {
                    break;
                }
                let wait = until.map(|at| Duration::from_nanos((at - now).max(0).cast_unsigned()));
                let events = os.poll(wait);
                self.deliver_os(events);
            }
        } else {
            while self.ready.is_empty() && self.timers.earliest().is_some() {
                self.fire();
            }
        }
        self.pop_ready()
    }

    /// From now on reactors bring the OS's events ([`Scheduler::bring`]) and fire the timers
    /// ([`Scheduler::tick`], when one is due): the scheduler never asks the OS for them itself,
    /// nor waits, so it can be locked meanwhile (the parallel runtime).
    pub fn set_reactor(&mut self) {
        self.reactor = true;
    }

    /// Fires the timers due, waiting for nothing.
    pub fn tick(&mut self) {
        let now = self.clock();
        while let Some(at) = self.timers.earliest()
            && at <= now
        {
            self.fire();
        }
    }

    /// Puts `events`, which a reactor took from the OS, into the channels the program waits on.
    pub fn bring(&mut self, events: Vec<Event>) {
        self.deliver_os(events);
    }

    /// How long until the next timer is due, if any is: what a reactor waits at most.
    pub fn until_timer(&self) -> Option<Duration> {
        let now = self.clock();
        self.timers
            .earliest()
            .map(|at| Duration::from_nanos((at - now).max(0).cast_unsigned()))
    }

    /// Whether, with no task ready, the reactor may still make one so: the OS has something
    /// watched, or a timer is set.
    pub fn awaits_reactor(&self) -> bool {
        self.reactor
            && (self.timers.earliest().is_some()
                || self.feeds.launched()
                || self.os.as_ref().is_some_and(|o| o.waiting()))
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
            (split_mix(&mut self.seed) % first.len() as u64).fit::<usize>()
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
        self.wake_these(self.waiting.all());
    }

    /// Makes ready, in the order they began to wait, the tasks waiting on channel or place `k`
    /// whose wait has ended: a change to `k` ends no other.
    fn wake_on(&mut self, k: Key) {
        let waiting = self.waiting.on(k).collect();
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
            mover: None,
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
fn split_mix(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    if *state == 0 {
        *state = 0x9e37_79b9_7f4a_7c15;
    }
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

#[cfg(test)]
mod tests;
