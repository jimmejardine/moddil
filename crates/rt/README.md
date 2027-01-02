# moddil-rt

## What it is for

The runtime that compiled Moddil code calls into: traps and unwinding, the heap, tasks and channels,
the numbers' and the text's functions that no instruction gives, and the OS's functions.
JIT-compiled code is given these functions' addresses; a built program links them.

## What it does not do

- It compiles nothing, and the interpreter does not use it: it has its own machine. What a
  number is on its bits, which both need, is `moddil-num`'s.
- It does not decide who runs next: `moddil-sched`. It does not talk to the OS: `moddil-host`.
- For wasm32 it is built by `moddil-rt-wasm`; a built program's `main` is `moddil-rt-main`.

## Where to start reading

- `src/symbols.rs`: `RtFn`, every function compiled code may call, with its signature. Start here
  when adding one.
- `src/lib.rs`: `trap`, `observe`, and what a run records.
- `src/run.rs`: a run, its tasks and scopes. What compiled code asks beside them is in
  `src/channels.rs`, `src/os_calls.rs` and `src/gpu_calls.rs`, which ask the scheduler only through
  `run`.
- `src/unwind.rs` and `src/landing.rs`: how a trap unwinds compiled frames.
- `src/sys/native/` and `src/sys/wasm/`: what differs by platform, the same functions in each.
  Their `baton` is how tasks take turns: on worker threads (`src/sys/native/executors.rs`), or as
  calls the host resumes.

## What must stay true

- A function compiled code calls is declared once, in `src/symbols.rs`: every backend takes its name
  and signature from there.
- Each task is a thread and one runs at a time, unless the run is parallel; the order is
  `moddil-sched`'s (`src/tests.rs`).
- The workers' sleeping and waking has no lost wake-up: `python tools/ci.py loom` and `tsan` check
  it.
- An allocation an `Rc` shares is not accessed after, or at once with, its being freed, nor its value
  after it is dropped: `python tools/ci.py loom` checks the prelude's steps, as written again in
  `src/rc_model.rs`, in every order.
- A platform is chosen once, where its module is named (`sys` in `src/lib.rs`, `kept` in
  `src/frames.rs`): what is common calls the module's functions and asks for no platform. `ci.py
  clippy` checks the crate for `wasm32` too.
- Recursion without end is a trap, not a native stack overflow (`src/frames.rs`).

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-rt` runs
  this crate's own tests.
- `python tools/ci.py loom` and `python tools/ci.py tsan` when what the threads share changes.
- A change reaches every conformance area on the compiled runners.

## In more detail

`moddil-rt`: the runtime that native Moddil code calls into.

JIT-compiled code is given the addresses of these functions.

- A failed check calls `trap` (or, in `#[track_caller]` and the prelude's code,
  `trap_tracked`) with its site, which says whether the run ends (1) or the task unwinds
  (3): the code then throws it, natively through `unwind`, on WASM as WASM's exception
  (`specs/compiler.md`: Traps in compiled code).
- A test's `// =>` expression calls `observe` with its value's address, which hands it to
  the observer the host installed (`set_observer`) while the value is still there to read.
- Compiled code counts how deep its calls are in a word of its task's (`frames`) and calls
  `too_deep` for the call past `MAX_DEPTH`: so recursion without end traps as the
  interpreter's does, rather than overflowing the native stack. A trap finds the sites of the
  calls it is in from the frames, so one in tracked code can be reported where untracked code
  called it.
- Text and float functions the code needs and Cranelift has no instruction for.

- Tasks and scopes (`run`) and channels (`channels`): each task is a thread, and one runs at a time.

What they record is kept per run, shared by its threads, until the host `take`s it.

The runtime that native Moddil code calls into.
Slice C0 has the functions JIT code calls when a check fails (`trap`) and when a test observes a
value (`observe`), and the float remainder Cranelift has no instruction for. Each is a plain Rust
function whose address `moddil-cranelift` gives the JIT; what they record is kept per thread, and
the host takes it once a run ends.

- **Tasks** ([`src/run.rs`](src/run.rs), [`src/sched.rs`](src/sched.rs)): the tasks with a turn
  run ([`src/turns.rs`](src/turns.rs)), given out in the order of the scheduler it shares with
  the MIR interpreter ([`moddil-sched`](../sched/src/lib.rs)): one turn under the deterministic
  runtime, so one task runs at a time; one a core under the parallel runtime (`set_workers`,
  `with Runtime = runtime::cpus::parallel(&cpus)`), so tasks run at once. A trap then stops the
  running ones at their next safe point. A run of `main` under it has reactors
  ([`src/sys/native/reactor.rs`](src/sys/native/reactor.rs)), which wait in the OS's waits for readiness without the
  run's lock and bring the OS's events while tasks run: the run's, on a thread of its own, with
  the listeners and the signals, which also fires the timers; and one for each worker of the
  default executor, with the connections (and of each executor of its own but one for
  blocking calls, with the connections its tasks read), in which a worker with no task waits, so that bytes
  arriving for a task asleep wake the worker that runs it, and no other thread. A connection
  follows its task: one whose bytes a task asks for or takes on a worker whose reactor it is
  not with (it was accepted for another, or the task was stolen) is moved to that worker's.
  A worker with
  tasks looks at its reactor every 61 of them and once a slice, and the run's reactor takes a
  turn of one left for 10 ms. On Linux a worker's reactor is an `io_uring`, where the kernel
  has one: what the worker's tasks write, and the connections it is to receive for, go to the
  kernel in one call when it next looks at its reactor, and a thread with no reactor hands
  over what it wrote at once (`MODDIL_NET_IO=epoll` in the environment: no `io_uring`). A
  connection's receive stays asked for where the kernel has that (6.0), in buffers the ring
  lends (64 of 4 KiB a ring), ending at the connection's bound of bytes held where the kernel
  counts them (6.17), and a worker wakes another's ring from its own (5.18). Accepts are not
  asked for so: the listeners are the run's reactor's, which waits on a thread of its own,
  so an accept costs no worker a call. One connection's round trips to a peer in another
  process cost the same under either runtime (5k a second in WSL, each a thread woken by
  the kernel); with both ends in one process the deterministic runtime, which never sleeps
  between the two, makes 16.5k against 11.6k. The
  run's reactor waits for readiness, so the deterministic runtime makes a call for each read
  and each write: a ring there that was handed each write at once was slower (12k to 14k round
  trips a second against 13k to 18k in WSL), and one handed them when the scheduler next waits
  would need a bound on how long a write waits for a task that computes on, which a runtime
  with no slices has not. A task
  that has run its 10 ms slice gives its turn
  to a ready one there: a thread sets the safe-point word for the last 200 µs of each slice. What differs between targets is the baton
  ([`src/sys/native/baton.rs`](src/sys/native/baton.rs), [`src/sys/wasm/baton.rs`](src/sys/wasm/baton.rs)):
  - natively, a coroutine per task (`corosensei`), each with a 256 MiB stack reserved and
    committed as it is used, resumed by a worker thread (one a turn) once it has a turn: each executor has its workers and queues ([`src/sys/native/executors.rs`](src/sys/native/executors.rs)): a worker takes from its own queue, then its executor's shared one, then steals, then, in a pool, from the other pools, and sleeps when there is nothing; a task queued wakes a worker asleep, but for the first a worker queues as its own task suspends or ends, which it takes itself; a pinned executor's workers are pinned to its cores; an executor for blocking calls (the run's own, for `#[blocking]` functions, or one the program makes) starts its workers as its tasks need them, each taking one task at a time, and a task moves to the run's for the call, holding no turn, and back after; a worker running a task that holds a sync cell a more urgent task is parked at runs at that task's OS priority (`task.park.2`); under the deterministic runtime there is the default executor's one worker; the
    run's own task runs on the thread that began the run, waiting on a condition variable. What
    a task keeps of its thread's locals (its frames' block, its `const` depth) goes with it, and the
    runtime reads its thread's locals afresh after a switch. Each task has a slot, whose state
    (waiting, queued, running, or given a turn again while it runs,
    [`src/sys/native/whereabouts.rs`](src/sys/native/whereabouts.rs)) changes atomically, so a
    worker files and resumes a task without the run's lock; the queues hold the slots themselves.
    A task that waits takes the run's lock where it begins to wait and where it resumes, which
    it does with the lock held, to try its operation again. A task that waited, given a turn
    by a worker's running task, is queued on that worker with no worker woken for it: one is
    woken when the running task wakes a second or enters the runtime twice without
    suspending, and if it suspends first its worker takes the woken task itself, so two
    tasks answering each other run on one worker with no thread woken (a switch costs 1.1
    times the deterministic runtime's, from 2). After a wake put off for nothing the next
    ones are not, twice as many each time up to 64, so a producer and its consumer run
    beside each other as before. A new task has a worker woken at once;
  - built for `wasm32` ([`moddil-rt-wasm`](../rt-wasm/README.md)), a JSPI call per task, which
    suspends in the host's `switch` until its turn comes again.
- **The file system's operations** ([`src/files.rs`](src/files.rs), `os.file.5`): under the
  parallel runtime a task gives up its turn while the OS does one. A read, write or sync goes to
  `moddil-host`'s asynchronous I/O (`io_uring` on Linux, a completion port on Windows), whose thread
  wakes the task once it completes, so the task holds no thread meanwhile, and on Linux so do
  opening a file and asking what is at a path (`openat2`s, kept beneath a root by the kernel);
  any other operation,
  and each where there is no such I/O (macOS, FreeBSD, a kernel refusing `io_uring`,
  `MODDIL_FILE_IO=threads`), is done as a blocking call, on a thread of the run's blocking
  executor. The OS reads and writes bytes of its own, copied to and from the task's buffer, so a
  task abandoned by a trap leaves it nothing freed. Under the deterministic runtime each is done at
  once, keeping the turn. As WASM the host does each, suspending the run through JSPI.
  A cancelled task (`os.file.cancel.1`, `os.file.cancel.2`): under every runtime a function that
  asks the OS, called by a task that is cancelled, does nothing and gives `CANCELLED`, which
  `FsRoot` unwinds at. A task that waits for the OS's side leaves the scheduler what cancels its
  operation (`moddil-sched`'s `on_cancel`, called under the run's lock by whatever cancels the
  task's scope, or at once if it is cancelled already, so neither misses the other); the task is
  then woken as ever, by the operation's completion, with the result the OS gives it: the
  operation's own if the OS had done it, `CANCELLED` if it ended it. A call on the blocking
  executor, or one a task makes where it is, is one of its thread's that the OS is asked to
  end (`moddil_host::interrupt`: a signal on Unix, `CancelSynchronousIo` on Windows), by the
  same `on_cancel`, and by a trap that ends the run (the run keeps what ends each call under
  way); closing is not ended.
- **Values dropped in another task** ([`src/deferred.rs`](src/deferred.rs), `__drop_in`): what an
  `Rc` hands the task its counts are biased to. Under the parallel runtime each task has a queue
  from its start to its end, drained when the task resumes and when it ends. Otherwise the value
  is dropped at once.
- **The running task's number** (`src/run.rs`, `RUNNING`; `__task_id`): a word of the process, which
  compiled code reads with one load. It holds a number only while the process has run one run at a
  time, a task at a time; once two runs are under way at once, or one is parallel, it holds
  `NO_TASK` for good and the code calls `task_id`, which gives the thread's.
- **Models of the protocols between threads** (`ci.py loom`): the runtime's locks, atomics and
  threads are [`src/sync.rs`](src/sync.rs)'s, `std`'s or, built with `--cfg moddil_loom` or
  `--cfg moddil_shuttle`, `loom`'s or `shuttle`'s, which run each module's `model` tests in
  every order their threads may run in, or in many random ones: the workers' sleeping, a task's
  whereabouts, the executors' queues (how tasks are queued, taken, stolen and lent, on deques
  over a lock in place of `crossbeam-deque`'s, whose atomics the checkers cannot see), the
  reactor's stop, and the prelude's `Rc` counting and `try_unwrap`, written again in Rust
  ([`src/rc_model.rs`](src/rc_model.rs)), which a change to the prelude's counting changes too.
  Under ThreadSanitizer (`--cfg moddil_tsan`, `ci.py tsan`) the baton tells it of each switch
  between a worker's stack and a task's, as a fiber of its own, and `symbols()` binds the
  sanitizer's entry points that compiled code calls.
- **Unwinding natively** ([`src/unwind.rs`](src/unwind.rs)): compiled code throws a trap that
  ends the run, or unwinding, by calling `throw` with its frame pointer; the frames are walked
  by their frame pointers, each return address looked up in the tables registered for the
  JIT's modules and a built program's (`register`; `register_from` for one object of
  several loaded together, whose sites are counted from where its own begin), and execution
  goes on at the first handler (a frame's
  cleanup, or a shim's catch), its stack and frame pointers restored, in inline assembly for
  x86-64 and AArch64, with the pinned register pointing at the task's block again. On WASM
  the engine unwinds, by its own exceptions.
- **Unwinding through LLVM's code** ([`src/landing.rs`](src/landing.rs); x86-64 only so far):
  its functions keep values in callee-saved registers across a call that may unwind, and
  under Windows a frame pointer points into the frame's locals, so each function's row of a
  table (`register_frames`; `moddil-llvm` makes it from the object) says where its frame is
  from its frame pointer. `raise` keeps the callee-saved registers as its caller has them;
  the walk gives back, frame by frame, what each prologue saved, and lands at the first
  landing pad for the status with the registers and stack pointer that frame had at its
  call, the status and whether the pad catches in the two registers a `landingpad` reads. It
  reads no DWARF, and nothing but the frames, so it works on a task's stack.
- **A task's frames** ([`src/frames.rs`](src/frames.rs)): each task has a block of words that
  compiled code reaches by a register no function uses for anything else (`r15`, `x21`; a
  word of a WASM module's data). The code counts how deep its calls are there, inline, and
  calls the runtime only for the call past `MAX_DEPTH`, which every runner traps at. A trap's
  call sites are not kept as the program runs: natively the frames are walked from the frame
  pointer the code stored before it called the runtime, each return address looked up in the
  module's table of counted calls, and a shim's frame (whose caller is Rust or C) goes on at
  the compiled frame that called out, which the shim linked; on WASM each call stores its
  site at its depth in the block, and so does LLVM's code natively, whose frames and inlined
  calls no return address names: its shims say so in the block while they run (`KEPT`), and a
  trap reads the sites from there. A frame an exception lands in writes back the depth it
  began with. The block goes with its task when another runs on the thread.
- **Site tables** ([`src/sites.rs`](src/sites.rs)): the text of a trap for a program run without
  the compiler, shared by `moddil-rt-main` and `moddil-rt-wasm`.
- **The table of what compiled code calls** ([`src/symbols.rs`](src/symbols.rs)): `RtFn` names
  each function once, with its symbol (`moddil_rt_*`), its signature, checked against the
  function's own, and its address. `moddil-cranelift` imports and calls the functions by it, the
  JIT binds `symbols()`, and `moddil-wasm` says by it which ones the host gives and which need
  JSPI. A function added here is added to the table; a test holds the table to the exports.
