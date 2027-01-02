# Concurrency across CPUs

Builds on [`memory.md`](memory.md). GPUs and other accelerators, which reuse these rules for
kernel launches, are in [`accelerators.md`](accelerators.md).

## Summary

Moddil gets **data-race freedom by construction** from three ingredients:

1. The memory model ([`memory.md`](memory.md)): unique ownership,
   second-class borrows and views, immutable thread-safe `Rc`, shared mutation only through sync
   cells.
2. **Structured concurrency as the only way to start a task**: every task has a parent scope and
   finishes before that scope ends.
3. **Suspension is an effect**, not a function colour ([Effects and capabilities as a unifying
   idea](effects-and-capabilities.md)).

## No `Send` / `Sync`

Rust needs `Send` and `Sync` because it has non-thread-safe sharing (`Rc`, `Cell`, `RefCell`).
Moddil has none:

| Way to reach data | Why it is race-free across tasks |
|---|---|
| Owned value | Moved into the task; nobody else has it |
| `&` borrow / view | Read-only, and the source is frozen until all borrows end |
| `&mut` borrow | Exclusive; lent to exactly one task |
| `Rc<T>` | Biased RC is thread-safe; contents are immutable |
| Sync cell | Thread-safe by definition |

So **every type is sendable**, and there are no auto traits to learn, infer, or get wrong in
generic bounds. The one exception is `unsafe` code, which must uphold these rules itself (and is
visible in capabilities, [Package management and supply-chain
security](packages-and-supply-chain.md)).

## Tasks and borrowing

Because children always finish before their parent scope ends, children can **borrow from the
parent's frame**. This is Rust's `thread::scope`, but it is the only mode, so the `'static` +
`Arc::clone` dance disappears.

```rust
fn total(orders: &[Order]) -> Money with spawn {
    let (left, right) = orders.split_at(orders.len() / 2);
    scope(|s| {
        let a = s.spawn(|| sum(left));    // shared borrows: many children may read
        let b = s.spawn(|| sum(right));
        a.join() + b.join()
    })                                    // children are done here; borrows end
}

fn normalise(prices: &mut [Price]) with spawn {
    let (lo, hi) = prices.split_at_mut(prices.len() / 2);
    scope(|s| {
        s.spawn(|| scale(lo));            // each &mut borrow goes to exactly one child
        s.spawn(|| scale(hi));
    })
}
```

Rules:
- A child task closure is a **non-escaping closure** relative to its scope, so it may capture
  borrows and views from enclosing frames. See [`closures.md`](closures.md) for closures in general.
- A shared borrow may be captured by any number of children; a `&mut` borrow by exactly one.
- The parent cannot touch a source lent `&mut` to a child until the scope ends.
- Passing an `Rc` into children by borrow costs nothing. A child only clones it if it stores the
  `Rc` somewhere that outlives the borrow (e.g. in a value it sends on a channel).
- Long-lived tasks (e.g. a server's per-connection tasks, children of an accept-loop scope near the
  top of `main`) still borrow from that top-level frame, or receive owned values and `Rc`s.
  **Libraries package the shape:** `http::serve(listener, app)` is an accept loop with an
  isolated scope per connection ([`stdlib.md`: HTTP](stdlib.md#http)), and
  `supervise(|s| …, restart: …)` in `moddil/sync` covers pollers and workers with restart policies.
  The hand-written loop in the [tour](tour.md) is the documented pattern underneath.
- Cancellation and errors propagate through scopes
  ([`error-handling.md`: Tasks and concurrency](error-handling.md#tasks-and-concurrency)).
  Cancellation is cooperative and observed only at suspension points, and the cancellation path
  must consume linear values like the error path
  ([`lifecycle.md`: Cancellation and shutdown](lifecycle.md#cancellation-and-shutdown)). There is no
  async drop ([`stdlib.md`: I/O](stdlib.md#io)).
- **A task does not outlive the handlers it uses.** A task that uses a
  handler a `with` installs must be spawned into a scope opened inside that `with`, so the scope,
  and the task, ends before the handler does; spawning it into a scope opened outside the `with`
  is a compile error (E0610). Handlers installed around the scope reach its tasks as they reach
  any code ([`tour.md`: Gaps](tour.md#gaps-the-tour-exposed), 4).
- **Spawning a closure that can fail is marked twice.** `c.spawn(|| serve(conn)?)?`: the closure
  raises its own errors with `?`, and the `spawn` call, which passes a closure that can fail, is
  marked, as `xs.visit(|x| f(x)?)?` is ([`closures.md`: Effects flow
  through](closures.md#effects-flow-through)). Every way an error leaves stays visible ([`tour.md`:
  Gaps](tour.md#gaps-the-tour-exposed), 5).

## Shared mutable state

All shared mutation goes through sync cells ([`memory.md`: rc contents are
immutable](memory.md#rc-contents-are-immutable)):

- **Core intrinsics:** atomic loads/stores/RMW with explicit memory orderings, fences.
- **`moddil/sync`:** `Atomic<T>`, `AtomicRc<T>`, `Mutex<T>`, `RwLock<T>`, channels, lock-free
  SPSC/MPMC queues.
- Locks expose their contents through **scoped access** (a closure, or a guard that is a view),
  never through a storable guard:

```rust
config.with(|c| c.max_conns = 100);         // lock held for the closure only
```

**A lock gives a guard.** `Mutex::lock(&self)` gives a `Guard<T>`, a view of the mutex that
unlocks it when dropped. It reaches the value through `Deref` and `DerefMut`, so the value's
methods are called on the guard (`map.lock().get(k)`), and a guard cannot outlive the mutex it
locks ([`tour.md`: Gaps](tour.md#gaps-the-tour-exposed), 7). A guard is a view (second-class), so
it cannot leak out of the scope or be held across task boundaries by accident. Holding a lock
across a suspension point is allowed but visible (the closure has the `suspend` effect); a lint
can flag it.

**Deadlocks.** The model prevents data races, not deadlocks, so:
- a mutex may carry a **lock level** (`Mutex<T, level: 3>`). Taking a lock whose level is equal to
  or lower than one already held is a compile error where it can be seen statically, and a trap
  otherwise, as in kernel lock-ordering schemes; unlevelled mutexes are allowed;
- `runtime-sim` detects actual deadlocks (every task blocked) and reports the cycle with the seed
  that replays it;
- documentation steers towards channels and actors.

**Software transactional memory is a library pattern, not a language feature.** Nothing in the
core is needed: `atomically(|tx| …)` can take a closure whose effects are restricted to an `Stm`
trait ([`effects-and-capabilities.md`: Restricted code is one
mechanism](effects-and-capabilities.md#restricted-code-is-one-mechanism)), so a retried body can do
no I/O, `spawn` or `suspend`, and immutable `Rc` contents make snapshots cheap. It is not in the
standard mods; community mods may provide it. *Why:* logging every read and write allocates (so it
is unusable under `#[no_alloc]`), contention causes retry storms, and it is unavailable in
freestanding builds and on GPUs.

## Patterns the model makes easy

| Pattern | Shape |
|---|---|
| Fork/join data parallelism | Split borrows; children in a scope ([Tasks and borrowing](#tasks-and-borrowing)); see [Data parallelism: `parallel_map`](#data-parallelism-parallel_map) for `parallel_map` |
| Several calls at once: all, the first, the first to succeed, within a time | `all`, `race`, `first_ok`, `timeout` ([Tasks run together](#tasks-run-together)) |
| Read-mostly shared config | `AtomicRc<Config>`; readers take a snapshot `Rc`, writers swap |
| Pipelines (e.g. NIC → decode → strategy) | Owned values / owning views moved through SPSC queues; zero copy ([`memory.md`: Zero-copy I/O](memory.md#zero-copy-io)) |
| Fan-out of immutable data | rc slices |
| Actors | A task owning its state, plus a channel; a library pattern, not a language feature |
| Thread-per-core / sharded state | Each shard owns its data; cross-shard work is messages; `pinned` executors ([Tasks, threads and executors](runtime.md#tasks-threads-and-executors)) |
| GPU offload | A kernel launch is a child task borrowing its buffers; the scope end is the fence ([`accelerators.md`: Launches are structured tasks](accelerators.md#launches-are-structured-tasks)) |

### Tasks run together

`scope`, `select` and timers are the parts; the prelude has the shapes written over them each
time ([`reference/2027/concurrency.md`](../reference/2027/concurrency.md), `task.together.1`):

```rust
let (user, orders) = all(|| users.get(id)?, || orders.of(id)?)?;     // both; the first error stops the other
let page = race(|| primary.fetch(url)?, || mirror.fetch(url)?)?;     // the first to end, value or error
let page = mirrors.first_ok(|m| m.fetch(url)?)?;                     // the first to succeed, or every error
let page = timeout(Duration::seconds(5), || primary.fetch(url)?)?;   // or `TimedOut`
let pages = urls.parallel_map(|u| primary.fetch(u)?, limit: 8)?;     // each, eight at a time
```

- **Structured.** Each opens a scope of its own and hands out no task: when the call returns,
  every task it started has ended, and a task it cancelled has run its cleanup. A loser of a
  `race` holding a connection has given it back before the winner's value is used.
- **The closures' errors and effects are the call's**, as a `scope`'s tasks' are: `all`, `race`
  and `parallel_map` fail with what their closures fail with, `timeout` with that or `TimedOut`,
  and `first_ok`, which keeps the failures, only with `AllFailed`, holding them all.
- **`race` and `first_ok` come in two forms**, for two closures of different types, and as a
  method of a slice for one closure over many items, as `parallel_map` is.
- **A limit is a count of tasks**, not a semaphore to hold: `limit: n` starts `n` tasks, which
  share out the items.

### Data parallelism: `parallel_map`

A worked example, in the prelude with `parallel_map_all`, `parallel_for_each_mut` and
`parallel_reduce` (the items halved into tasks the runtime's workers take, each result written
to its place, or `limit` tasks sharing the items out), and for hash maps and trees in
`moddil/collections`. It needs no new language features: structured scopes ([Tasks and
borrowing](#tasks-and-borrowing)), shared borrows ([`memory.md`: Borrowing](memory.md#borrowing)),
closure parameter modes ([`closures.md`: Closure parameters: `Fn`, `FnMut`,
`FnOnce`](closures.md#closure-parameters-fn-fnmut-fnonce)) and effect polymorphism
([`error-handling.md`: Results and effects](error-handling.md#results-and-effects)) are enough.
`parallel_map` runs on the CPU's workers only: a lambda that would be safe as a GPU kernel does not
make the call dispatch to a GPU, which a program asks for through `gpu` itself
([`accelerators.md`](accelerators.md)), so where code runs stays visible.

```rust
let thumbs = photos.parallel_map(|p| render_thumbnail(p));            // CPU-bound
let pages  = urls.parallel_map(|u| http.get(u)?, limit: 32);          // I/O-bound: suspends, can fail
```

Same shape as `map`; output order matches input order; the lambda's effects flow through.

**Signature**

```rust
impl<T> [T] {
    fn parallel_map<U, E>(&self, f: impl Fn(&T) -> U with E, limit: int = 0) -> Vec<U> with spawn, suspend, E
}
```

- `&self`, the items, is a read-only borrow, so the collection is **frozen for the whole call**.
  That the collection is read-only is enforced by the compiler, not presumed.
- `f: impl Fn…` means the closure may be called concurrently, so its captures are read-only.
- Elements arrive as `&T` borrows; to own part of an element, the lambda copies it or takes an rc.

**How it runs** (the prelude's `__share_out`)

- **Recursive splitting with work stealing** (Rayon's `join` model): the input is halved into
  tasks until a minimum grain size, 1,024 items (starting a task costs what some thousands of the
  cheapest calls do).
- **A run of calls below the grain is not one task's.** A call may suspend (a fetch), and all
  such calls are to wait at once; and one may be long. The run's tasks take its items from a
  count: each, before its first call, starts another that does the same with what is left. If no
  call waits and no worker is idle, that one finds nothing left; otherwise it goes on with the
  next item. So the grain need not be chosen by the caller, nor guessed from what the closure
  does.
- **Output:** the storage of the `Vec` it gives, its places uninitialised, with a mark beside each
  set once its value is written. Each item's call writes its own place: no locks and no copying.
  If a call fails, the marked places are dropped. The one piece of `unsafe` lives in the prelude,
  never in user code. (Slots of a linear type, which the type system would check are each filled,
  are not built: [`resources.md`: Resources: affine and
  linear](resources.md#resources-affine-and-linear).)
- When the scope ends, every child has finished, so the borrows end and the output is complete.

**Errors, cancellation and limits**

- If `f` fails, the first error cancels the sibling tasks and propagates; errors from siblings that
  fail before stopping are attached to it as suppressed ([`error-handling.md`: Tasks and
  concurrency](error-handling.md#tasks-and-concurrency), D15).
- `parallel_map_all` returns `Vec<Result<U, E>>` instead: each item's failure is captured as a
  value, so nothing is cancelled and every item runs to completion, even when some fail.
- `limit:` caps concurrency for I/O-bound work. Without it every call that waits has a task,
  and the tasks run on the executor's workers, so CPU-bound work is bounded by the runtime's
  worker count.

**What the compiler rejects**

```rust
let mut count = 0;
items.parallel_map(|x| { count += 1; f(x) });   // error: `count` is mutated inside an `Fn` closure
```

This is a genuine data race. The error suggests `parallel_reduce`, an `Atomic` counter, or `.len()`
on the result.

**Related operations**

- `parallel_for_each_mut(items: &mut [T], f: impl Fn(&mut T) with E)`: in-place updates; each
  child receives its own disjoint `&mut` sub-slice (as in [Tasks and
  borrowing](#tasks-and-borrowing)).
- `parallel_reduce(items, identity, f, combine)`: `combine` must be associative. For floating point,
  a **fixed split tree** gives the same result regardless of thread count
  ([`determinism.md`: Sources of nondeterminism](determinism.md#sources-of-nondeterminism)).
- Hash maps and trees take part through a `Split` trait in `moddil/collections` (Rayon's
  producers): an iterator that can be halved without being walked, a hash map's at its buckets and
  a tree's at a node, so a range of a tree too. `tree.iter().parallel_map(|(k, v)| …)`,
  `parallel_map_all` and `parallel_reduce` read the entries (borrows) in parallel into a `Vec` and
  then are a slice's, so errors, `limit` and what waits are as above, and a reduction depends on
  the entries alone, not on a tree's shape. Linked lists split badly and should be collected
  first.

**Runtime behaviour**

- Single-threaded targets (browser WASM without cross-origin isolation): children interleave on one
  thread. Same result, just not faster.
- Under `runtime-sim`: interleavings are explored deterministically.
- With a deterministic `f`, the output is identical across runs and thread counts.

**Compared with Rayon:** `items.par_iter().map(f).collect()` needs `F: Fn + Sync + Send`,
`T: Sync` and `U: Send`, cannot take async closures, and needs `collect::<Result<Vec<_>, _>>()` to
use `?`. None of that applies here.

## Background

The problem and the state of the art that led to this design.

**Problem.** Shared-memory parallelism is still the main source of the hardest bugs: data races,
deadlocks, priority inversion, and memory-ordering mistakes. Async programming has split many
ecosystems into "sync" and "async" halves.

**State of the art.**
- **Rust**: `Send`/`Sync` traits plus ownership give compile-time freedom from data races. This is a
  real breakthrough.
- **Erlang/BEAM**: share-nothing processes, message passing, supervisors, and preemptive scheduling
  of millions of lightweight processes. It has the best story for fault tolerance.
- **Go**: goroutines and channels make concurrency cheap and ergonomic, and there are no coloured
  functions.
- **Pony**: reference capabilities (`iso`, `val`, `ref`, `tag`, …) give actors data-race freedom by
  construction, plus a per-actor GC (ORCA) with no stop-the-world pauses.
- **Structured concurrency**: Trio (Python), Swift's `TaskGroup`, Kotlin coroutine scopes, and
  Java's virtual threads plus `StructuredTaskScope`. A task's lifetime is bounded by its lexical
  scope, so cancellation and errors propagate properly.

**What still hurts.**
- **Function colouring** (Bob Nystrom's "What color is your function?"). In Rust, C#, JS and Python,
  `async` spreads through the codebase, and libraries split into sync and async variants. Rust async
  adds `Pin`, `Send` bounds across `.await`, and executor lock-in (Tokio vs others).
- Go has no compile-time protection against races. The race detector is dynamic and optional.
- Erlang's isolation costs copying, and its raw compute performance is weak.
- Rust's guarantees come with a learning curve that is still the most common complaint about the
  language.
- Cancellation is an afterthought almost everywhere. Blocking reads (stdin, `accept`) ignore
  shutdown, forcing workarounds such as pressing Enter after Ctrl-C or connecting to your own
  socket.
- **No async constructors** in C#, JavaScript, Python, Java or C++. The workarounds (`CreateAsync`
  factories, two-phase `InitAsync`, `Lazy<Task<T>>`) give awkward APIs or leave invalid objects
  reachable.

**Directions.**
- Actors, channels and thread-per-core sharding as library patterns built on these primitives, not
  as the only model.
- Deterministic scheduling mode for tests (see [Determinism and reproducibility](determinism.md)).
- Lints for holding a lock across a suspension point.

## Alternatives considered

- **`Send` and `Sync` auto traits, as in Rust:** Moddil has no non-thread-safe sharing, so every
  type is sendable and the traits would only add bounds to learn and get wrong.
- **Unstructured, `'static` tasks:** a task could outlive its parent's frame, so it could not
  borrow from it and would need `Arc::clone`; scoped tasks are the only mode.
- **Software transactional memory in the language or the standard mods:** it allocates on every
  read and write, causes retry storms under contention, and is unavailable in freestanding builds
  and on GPUs.

## Prior art

Rust (`Send`/`Sync`, `thread::scope`, rayon); Trio, Swift `TaskGroup`, Kotlin scopes, Java
`StructuredTaskScope`; Pony reference capabilities; Erlang/OTP; Go; Koka and OCaml 5 effect
handlers; FoundationDB and TigerBeetle deterministic simulation; Choi et al., biased reference
counting (PACT 2018).
