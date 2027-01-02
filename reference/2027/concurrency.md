# Concurrency

```rust
fn sum(xs: &[int]) -> int { … }

fn total(left: &[int], right: &[int]) -> int {      // with spawn, suspend: inferred
    scope(|s| {
        let a = s.spawn(|| sum(left));               // two tasks share the borrows
        let b = s.spawn(|| sum(right));
        a.join() + b.join()
    })                                               // both have ended here
}
```

A **task** runs a closure alongside the code that started it. Tasks are structured: each belongs
to a scope, which ends only once all of its tasks have
([`specs/concurrency.md`: Tasks and borrowing](../../specs/concurrency.md#tasks-and-borrowing)).

**task.scope.1** `scope(body)` runs `body` as the scope's first task, at once, with `&mut Scope`,
a handle that further tasks are spawned into; the code that called `scope` waits for every task of
the scope to end, then the call gives `body`'s value, or fails with the scope's failure
(**task.error.1**, **task.isolate.1**). `scope` needs `spawn` (**task.effects.1**).

**task.scope.2** The handle and the tasks of a scope do not leave it. The handle is lent to
`body` for the call, and a `Task` borrows the scope it was spawned into, as the handle does:
neither is `body`'s value, nor kept in what `body` captured (E0308, **view.borrow.2**), so no
task is joined, and none is spawned, once the scope has ended.

```rust
let t = scope(|s| s.spawn(|| 1));          // E0308: the task leaves its scope
let mut keep = None;
scope(|s| { keep = Some(s); });            // E0308: so does the handle
```

**task.spawn.1** `s.spawn(f)` starts a task running closure `f` (taking nothing), queued to run,
and gives a `Task` for it. A call that passes a closure that can fail is marked, as any such call
is (E0501, [Closures](expressions/closures.md)): so the scope's errors are those of its body and
of every task spawned into it. `spawn` itself does not fail: a task's error goes where
**task.error.1** says. `launch_in(s, k, &params, &mut image)` starts a task that runs a GPU kernel
([GPU kernels](gpu.md), **gpu.launch.2**).

**task.join.1** `t.join()` waits for task `t` to end and gives its result, or fails with its error.
It takes `t`, so a task is joined at most once. `join` needs `suspend`.

**task.sched.1** One task runs at a time. A task that is spawned, or woken because what it waited
for has happened, joins the back of a queue of ready tasks. The running task runs until it
suspends: at a `join` of a task that has not ended, at a scope's end while its tasks have not,
at a channel's `send` or `recv` that must wait, at a `select` or `stop_requested()` with nothing
ready, or at `yield_now()`, which needs `suspend` and lets the ready tasks run first. Then the task
at the front of the queue runs; with none ready, every task waits for another, and the program
traps (a deadlock): the trap's report says what each task waits for, and names the tasks waiting
for each other in a ring, if some do (each joining the next, waiting for its scope's tasks,
parked at a sync cell it holds, or waiting on a channel whose other end the next holds or has
used: the next made the channel or cloned its sender, was moved the end in its captures, a
message or a joined task's result, borrows it in its captures, or has sent or received on it;
a task that moves an end away, in a message too, holds it no more. An end in the value of an
`Rc` is taken to be held by each task moved a handle to it, which is more tasks than may use
it: not one inside another `Rc`, a `dyn` value or an `UnsafeCell` there, which is its
holder's only once used). So a program's tasks run in the same order every time, under the
deterministic runtime with seed 0 (**task.runtime.1**); tasks running in parallel come with the
parallel runtime.

**task.error.1** A task's error goes to its `join`. When a task whose `Task` has been dropped (so
it can no longer be joined) fails, or has failed, or the body fails, the scope **fails** with that
error and is cancelled (**task.cancel.1**). Only the first failure counts: the others' errors are
suppressed with it (**err.suppressed.1**).

**task.cancel.1** A cancelled scope cancels its tasks, its body's included, and the scopes they
have opened, and so on in. A cancelled task runs on until it next suspends (**task.sched.1**); there
it **unwinds** instead: it leaves every block it is in as an error would, running their `defer`s,
`errdefer`s and drops ([Statements](statements.md)), and ends; the value a `send` it waits in was
to send is dropped. A task waiting at a scope's end
waits for that scope's tasks first. A `join` of a cancelled task unwinds the joining task, whose
scope is cancelled too; so only a task that is unwinding already, in its cleanup, reaches one
(**task.cancel.2**).

**task.cancel.2** While a task unwinds, its cleanup is not cancelled again: its suspension points
wait as they would. A `join` of a cancelled task in its cleanup leaves the `defer` or `errdefer`
block it is in, as unwinding leaves any block, and the unwinding goes on with the rest of the
cleanup. A trap while unwinding ends the program, a destructor's too: the trap of a
destructor run by no unwinding is any trap's ([Ownership](ownership.md), **own.drop.trap.1**).

**task.isolate.1** `scope(body, isolate: true)` is **isolated**: a trap in one of its tasks, or in
the tasks of the scopes inside it that are not isolated themselves, does not end the program but
fails the scope, cancelling it, with the prelude's `Trapped { class, at, note }`: the trap's kind
(`overflow`), its `file:line:column`, the file as messages show it, and what was noted of it when
it happened (**trap.note.1**), empty for most traps; shown, it is `overflow at file:4:5`, then `, `
and the note if there is one. The task that trapped unwinds from where it trapped
(**task.cancel.1**). Only an isolated scope's call can fail with `Trapped`: one whose `isolate` is
left out, or known to be `false` when compiling, cannot. Known are `true` and `false`, `!`, `&&`
and `||` of known values, and `bool` const items of them; any other `isolate` is taken as one
that may be `true`.

Two traps no isolated scope takes, wherever they are raised: `refinement broken`
(**refine.base.2**, **refine.base.3**) and `invariant broken` (**contract.invariant.1**). The
value the predicate or the invariant does not hold of may live outside the scope (a refined
local a task borrowed, a struct it changed), and would be left so once the scope had failed
with `Trapped`: these end the program, as a trap while unwinding does (**task.cancel.2**).
A value made and dropped inside the scope is no exception. One changed through a borrow (a
parameter's, a capture's) does not say where it lives; and one that is a local of the task would
still be read broken as the task unwinds, by the `defer`s and the destructors of the blocks it
leaves.
One raised in a kernel's instance is taken as any trap is (**gpu.trap.1**): an instance
changes only its own values and its tile.

**task.isolate.2** A trap outside any isolated scope ends the program, as before
([Traps](traps.md)).

**task.channel.1** `channel::<T>(n)` makes a channel holding up to `n` values (a negative `n`
traps), and gives its `Sender<T>` and `Receiver<T>`. `tx.send(v)` puts `v` in it, waiting while it
is full; with `n` of 0, `send` also waits until `v` has been received (a rendezvous). `rx.recv()`
gives the next value, in the order sent, waiting while there is none. Both need `suspend`.

**task.channel.2** A `Sender` can be cloned. Once every `Sender` of a channel is dropped, `recv`
gives `None` when the channel is empty; once its `Receiver` is dropped, `send` fails with the
prelude's `Closed`, and the values left in the channel are dropped, their destructors run.

**task.channel.3** The ends of a channel are values like any other: a task borrows them, or has
them moved into its closure (`let tx = tx;`), so that the channel closes when the task ends.

**task.channel.4** What a channel carries holds no borrow: `channel::<T>` needs `T` to be the
prelude's `Owned` (**alloc.owned.1**, E0402), and so does generic code that makes one of a type
parameter (`fn pipe<T: Owned>() -> (Sender<T>, Receiver<T>)`). A channel keeps a value past the
call that sent it, for whoever holds the other end, which may be another task or a longer-lived
function: a borrow sent through one (`tx.send(&mut x)`) could be received and used once `x` is
gone, or while `x` is used. So a struct sent between tasks holds a closure as a `Box<dyn Fn() + Owned>`
(**type.box.dyn.owned.1**), not as a `Box<dyn Fn()>`, which may borrow a handler
(**expr.closure.stored.1**).

**task.timer.1** A run's time is **virtual**: it starts at zero and moves only when every task
waits, straight to the earliest timer, which fires then. `Duration` is a length of time
(`Duration::seconds(n)`, `Duration::millis(n)`, `d.nanos()`); `timer(d)` is a `Receiver<()>`
whose one value arrives once `d` has passed, after which it has no sender, so a `select` arm
`_ = timer(d).recv()` is a timeout; `sleep(d)` waits until `d` has passed. Timers that fire at the
same time fire in the order they were made.

**task.timer.2** `elapsed()` is how much of the run's time has passed, a `Duration`: virtual
time, which a `sleep` moves on by exactly what it waited; in a run of `main`, whose timers are
the wall clock's, the time since the run began.

**task.select.1** `select { p = op => body, … }` waits on several operations, each an arm's `op`:
`rx.recv()`, `tx.send(v)`, `t.join()` or `stop_requested()` (E0217), maybe marked with `?`. Every
arm's handle and value to send are evaluated first, in order; then the first arm, in written
order, whose operation is ready does it, its pattern (which matches every value, E0209) binds the
result, and its body is the `select`'s value. With none ready, the task waits until one is. The
other arms' operations are not done: a value an arm would have sent is dropped. An error of an
operation marked with `?` passes on as `?` passes it. A `send` arm on a rendezvous channel is done,
as a `send` is, once its value is received.

**task.select.2** The arms' values have one type (E0201), as a `match`'s do.

**task.select.3** `#[selectable]` on a function that needs `suspend` (E0217 otherwise) makes a call
of it an operation a `select` arm may wait on, as a library's `listener.accept()` is. It is called
as any other function.

**task.select.4** A selectable function **receives first**: its body is one expression that
starts with `p.recv()`, where `p` is a parameter or a field of one, read without running anything;
the rest works with what was received (`match self.incoming.recv() { Some(c) => …, None => fail(…) }`)
(E0217 otherwise). A `select` arm on a call of it evaluates the call's arguments, then waits on
`p`'s channel as an arm `p.recv()` would; if the arm is chosen, the rest of the body runs with what
was received, and its value is the arm's result, its error passing on as the arm's `?` says. The
rest runs where the `select` is, so it may fail but uses no handler (E0217).

**task.select.5** A trait's method may be `#[selectable]`, with no default body; each impl's method
is then `#[selectable]` too (E0217) and receives first, as task.select.4 says. A `select` arm on it
through a bound (`fn f<S: Source>(s: &S) { select { x = s.take() => … } }`) waits on the channel
the impl for `S` receives from, and runs the rest of that impl's method. Through `dyn`
(`s: &dyn Source`), where what the channel carries is each impl's own, the arm waits until the
impl's channel has a value or has no senders left; if it is chosen, the method is called as any
other, and receives what is there. (Should another task receive from the same channel first, the
call waits for the next value, as the method would.)

**task.together.1** The prelude's `all`, `race`, `first_ok`, `timeout`, `parallel_map`,
`parallel_map_all`, `parallel_for_each_mut` and `parallel_reduce` run closures as tasks, in the shapes a program would otherwise write over `scope`, `select` and timers
each time. Each opens a scope of its own and gives no `Task`: its call ends once every task it
started has, so a task it cancels (**task.cancel.1**) has unwound, its `defer`s, `errdefer`s and
drops done, before the call gives its result or fails. A closure borrows as a task's does
(**task.borrow.1**), its errors pass on as each rule says, and its effects are met where it is
written ([Closures](expressions/closures.md)). Each needs `spawn` and `suspend`. A trap in one of
the tasks is a trap of the scope around the call (**task.isolate.1**, **task.isolate.2**).

```rust
let (user, orders) = all(|| users.get(id)?, || orders.of(id)?)?;         // both, or the first error
let page = race(|| primary.fetch(url)?, || mirror.fetch(url)?)?;         // the first to end
let page = mirrors.first_ok(|m| m.fetch(url)?)?;                         // the first to succeed
let page = timeout(Duration::seconds(5), || primary.fetch(url)?)?;       // or `TimedOut`
let pages = urls.parallel_map(|u| primary.fetch(u)?, limit: 8)?;         // each, eight at a time
```

**task.all.1** `all(a, b)` runs closures `a` and `b` as two tasks and gives both results, as the
tuple `(a's, b's)`: the results may be of different types. The first of them to fail cancels the
other, and the call fails with its error. `all3(a, b, c)` is the same for three; more nest
(`all(a, || all(b, c))`).

**task.map.1** `items.parallel_map(f)`, for a slice, an array or a `Vec`, calls `f` with a borrow
of each item, in tasks it starts, and gives the results as a `Vec` in the items' order. The first
call to fail cancels the others, and those not yet started are not made; the call fails with its
error, and each result already made is dropped. `limit: n` lets no more than `n` of the calls run
at once (the next starts when one ends); without it, or with 0, all of them do (**task.map.3**).
A negative `limit` breaks the method's `requires` ([Contracts](contracts.md)). `f` is an `Fn`, so
the calls share what it captures, read-only.

**task.map.2** `items.parallel_map_all(f)` is `parallel_map` with each call's result kept as a
value, `Ok` or `Err`: a `Vec<Result<U, E>>` in the items' order. No call cancels another, every
one is made, and the call does not fail. It takes `limit` as `parallel_map` does.

**task.map.3** Without a limit, a `parallel_map` call that waits never holds up another: all those
that wait do so at once, and one may wait for what another does (receive what it sends). Calls
that do not wait need no task each, since starting one costs more than a small call does: the
items are halved, and each half again, a task for each half, until a run is short, and a run's
calls are made one after another. A task that makes a run's calls has started another for what is
left of it, which goes on with the next item once a call waits, or as soon as a worker is free to
run it: so under the parallel runtime a run whose calls are long is shared out too. With
`limit: n`, `n` tasks share the items out.

**task.each.1** `items.parallel_for_each_mut(f)`, for a `&mut` slice, an array or a `Vec`, calls
`f` with a `&mut` borrow of each item, in tasks that share the items out as `parallel_map`'s do
(**task.map.3**). The first call to fail cancels the others, and the call fails with its error;
what the calls that ended had changed stays changed. `limit: n` splits the items into `n` runs of
as near one length as halving gives, a task for each, which takes its items in turn.

**task.reduce.1** `items.parallel_reduce(identity, f, combine)` calls `f` with a borrow of each
item, in tasks, as `parallel_map` does, and joins the results with `combine`: an item's result is
`f`'s, and a run's is `combine` of its two halves' results, the first half's first. The halves are
of the items alone, at `len / 2`, so the calls of `combine` are the same every run and on every
runtime, and a `combine` that is not exact (a sum of floats) gives the same result each time;
it is to be associative only for the result to be that of the items in turn. With no items the
result is `identity`, which is not used otherwise. The first call of `f` to fail cancels the
others, and the call fails with its error.

**task.race.1** `race(a, b)` runs `a` and `b`, which give the same type, as two tasks, and has
the result of the first to end: its value, or its error, which the call fails with. The other is
cancelled. `items.race(f)` is the same over the calls of `f`, one for each item of a slice, an
array or a `Vec`, which must have one at least (a `requires`). It takes no `limit`: the first
call to end wins, so the calls a limit kept waiting would never start; race a part of the items
(`items[..n].race(f)`) for that.

**task.first-ok.1** `first_ok(a, b)` runs `a` and `b` as two tasks and gives the value of the
first to succeed, cancelling the other. A task that fails leaves the other running, and its error
is kept: if both fail, the call fails with the prelude's `AllFailed<E> { errors }`, which holds
each task's error in the order the closures were given, `E` being the closures' errors together.
These are the call's only errors: a closure's own do not pass on. `items.first_ok(f)` is the same
over the calls of `f`, one for each item, the errors in the items' order; with no items it fails
with none. `limit: n` there lets no more than `n` of the calls run at once, the next starting
when one fails. Closures that cannot fail are for `race`: `first_ok` of them still has
`AllFailed` in its errors, though the call never fails with it.

**task.timeout.1** `timeout(d, body)` runs `body` as a task and gives its result, or fails with
its error, if it ends before `d` has passed (**task.timer.1**); otherwise it cancels the task and
fails with the prelude's `TimedOut`, once the task has unwound. A body that ends just as `d`
passes may be either. Time being virtual under the deterministic runtime, a test of a time limit
is exact and takes no time.

**task.stop.1** `s.stop()` asks scope `s` to stop. `stop_requested()`, which needs `suspend`,
waits until a stop reaches the running task: it is in `s` or in a scope inside it, and every scope
the tasks of its own scope have opened has ended, so the innermost scopes stop first. A stop
cancels nothing: the code that asks for it chooses what to do, typically to stop taking new work
and let the work in hand finish.

**task.park.1** `__park(p, expected, holder)`, which needs `suspend`, waits if the `int` that `p` points
to holds `expected`, and gives back at once if not: the word is read and the task parked as one
step. A parked task waits until `__unpark(p, n)` makes ready up to `n` of the tasks parked on the
same place, in the order they parked (it gives how many), or until it is cancelled, when it
unwinds (**task.cancel.1**). A cancelled task unwinds at one that would not wait too, so a
park on a word that never holds `expected` is a suspension point that never waits, and gives
no other task a turn: `moddil/sync`'s `checkpoint()`, for code that stands in for what would
wait. Tasks parked with nothing else ready are a deadlock
(**task.sched.1**). They are what sync cells wait with ([`mods/sync`](../../mods/sync)): a task
that finds a `Mutex` held parks on it, and the task that lets it go unparks one.

**task.park.2** `holder` is the task holding the cell, as the parking task knows it (its
`__task_id`, or -1 for none). While a task is parked at a cell, its holder is as urgent as the
most urgent task parked there, if that is more than its executor's priority (**task.executor.1**),
and so on along a chain of holders: of the ready tasks the runtime picks it before less urgent
ones, so a less urgent task holding what an urgent one waits for runs first (priority
inheritance). A `Mutex` keeps the task that holds it in the word it parks on, and an `RwLock` the
task that writes its value in a word beside it (its readers are many, so a task waiting for them
lends none). Under the parallel runtime the holder's thread runs at that task's priority too,
where the OS lets a thread raise its own: from its next safe point if it is running, until it
lets the cell go.

**task.runtime.1** How a program's tasks run is its **runtime**, a handler `main` installs:
`with Runtime = Runtime::seeded(n) { … }` runs them under the deterministic runtime, one at a
time (**task.sched.1**), where the next task to run is the one seed `n` picks from those ready;
with seed 0 it is the first, as when nothing is installed. A seed gives the same order every run.
The runtime is installed by `main`'s outermost `with`, once and outside its closures, before any
task runs; anywhere else is an error (E0611). `moddil test --seed n` runs the tests with seed `n`,
and `--seeds n` with each seed up to `n`, naming one a test fails with: natively, on the
interpreter and as WASM, where a seed picks the same order. `with Runtime =
runtime::cpus::parallel(&cpus)` (or, natively, `--runtime parallel`) runs them under the
**parallel runtime**: as many at once as the machine has cores (or as the executable's
`[[exe]] cores` in the manifest says, under `moddil run` and `test` and in what `moddil build`
builds), so the order they run in, and
what depends on it, may differ from run to run, and the tasks share only what sync cells hold.
A seed changes which ready task a worker takes there too, and repeats no order.
The interpreter and WASM run its tasks one at a time, in an order it may also take.

**task.executor.1** An `Executor` is where tasks run: a pool of threads with a priority, which
`main` makes from the `Cpus` root capability with `moddil/runtime`'s `pool`, `pinned`, `blocking`
or `affine` ([`specs/runtime.md`: Starting a program](../../specs/runtime.md#starting-a-program)).
`s.spawn(f, on: e)` runs its task on `e`, and `scope(body, on: e)` its body; without `on:`, a
task runs on the executor of the task that spawns it, and a scope's body on the running task's.
The run's first task is on executor 0, the default one. `Executor::current()` is the running
task's, and `e.workers()` how many of `e`'s tasks run at once: its threads under the parallel
runtime (the default executor's one a core, or as many as the run was given), one under the
deterministic runtime and wherever tasks run one at a time. Under the deterministic runtime tasks run one at a time as any do (**task.sched.1**), and
of the ready tasks, those on the executors of the highest priority run first (the default one's
is `Normal`); the rest of what an executor is takes effect under the parallel runtime.

**task.borrow.1** A task's closure may borrow what outlives the scope: a shared borrow by any
number of tasks, a `&mut` borrow by one. The scope keeps what its tasks borrow until it ends, so
the code around them cannot use what a task borrows mutably, or change what it borrows, before
then (E0305, E0306). A task cannot borrow a local of the scope's body, which ends before the
tasks do (E0308); one it holds a copy of (**expr.closure.capture.2**), it does not borrow.

**task.effects.1** `suspend` and `spawn` are the control effects ([Effects](effects.md)): a
function that may suspend its task needs `suspend`, and one that starts tasks needs `spawn`. A
task's other effects are met where its closure is written, so tasks use the handlers installed
around their scope ([Closures](expressions/closures.md)).

**task.with.1** A task may not outlive a handler it uses: a task whose closure uses a handler a
`with` installs must be spawned into a scope opened inside that `with`, which ends, and so ends
its tasks, before the handler does. Spawning it into a scope opened outside the `with` is an
error (E0610).
