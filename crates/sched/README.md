# moddil-sched

## What it is for

The task scheduler that the runtimes written in Rust share: the MIR interpreter's and `moddil-rt`'s,
natively and in WebAssembly. It holds the tasks and scopes, who is ready and what the others wait
for, the channels, the timers and the OS's events. What those runtimes agree on beside it is here too: how a lock is
taken (`Held`), and a trap's exit code (`TRAPPED`).

## What it does not do

- It runs no code: a runtime asks it who runs next, and runs that task itself.
- It knows no value: it is generic over what a task gives and a channel carries (`Item`).
- It does not wait in the OS: a `Host` does, for it.

## Where to start reading

- `Scheduler` in `src/lib.rs`, and what it is generic over: `Item`, `Host`.
- `Held` in `src/lock.rs`: how the runtimes take a lock, a poisoned one too.
- `Wait` and `Op`: what a task waits for, and what it asked.
- The parts it is made of, each with its own state: `Channel` (`src/channel.rs`), `Waiting`, the
  suspended tasks and what wakes each (`src/waiting.rs`), `Feeds`, the channel each of the OS's
  events goes to (`src/feeds.rs`), and `Timers` (`src/timers.rs`).

## What must stay true

- One task runs at a time; the others run first in, first out, only when the running one suspends
  (`src/tests.rs`).
- A native run's order is the interpreter's, because both ask this crate:
  `conformance/2027/concurrency` runs on both.
- It has no dependency on another crate of the workspace.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-sched`
  runs this crate's own tests.
- A change reaches `conformance/2027/concurrency` and `conformance/2027/main`.

## In more detail

The scheduler (`task.sched.1`) the runtimes written in Rust share: the MIR interpreter's,
and `moddil-rt`'s, natively and in WebAssembly. It holds the tasks and scopes, which tasks are
ready and what the others wait for, how each ended, the channels, the timers, and the OS's
events. One scheduler for both is what makes a native run's order the interpreter's.

One task runs at a time. The others are queued, first in, first out, and run only when the
running one suspends. A task waiting for something becomes ready once it has happened, in the
order the waiting tasks began to wait; a cancelled task waiting where cancellation is seen
becomes ready too, to unwind.

What it is generic over, each runtime gives:
- `V`, a value a task gives or a channel carries: the interpreter's `Value`, or the runtime's
  bytes (`Item`);
- `T`, a trap, which fails an isolated scope (`task.isolate.1`);
- `D`, what drops a value nobody will take: the runtime's drop glue. A task given none has
  nothing given back;
- `H`, the OS of a run of `main` (`Host`).
