# sync

## What it is for

The state tasks share and change: `Mutex`, `RwLock`, `Condvar`, `Once` and `AtomicRc`.

## What it does not do

- Channels are the prelude's, and atomics the `core` mod's.

## Where to start reading

- `src/lib.moddil`: each cell in turn, `Mutex` first.

## What must stay true

- A wait costs nothing while it lasts: a task that finds a cell taken parks on its word
  (`task.park.1` in the reference).
- No wake-up is lost, on the parallel runtime too.
- What a cell holds is reached only while it is held: a `Guard` is a view.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^sync::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
- The parallel runtime is what finds a race: run the project's `parallel` test many times.
