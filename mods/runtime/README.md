# runtime

## What it is for

What `main` is given and reaches the OS by: the root capabilities (`root`), the terminal's streams
(`io`), the executors (`cpus`), and `serve_until_stopped`.

## What it does not do

- The effects the capabilities handle are other mods': `Fs`, `Net`, `Rand`, `Time`.
- It schedules nothing: that is `crates/sched` and `crates/rt`.

## Where to start reading

- `src/root.moddil`: the capabilities.
- `src/io.moddil`: `Stdout`, `Stderr` and `Stdin`.
- `src/cpus.moddil`: `Cpus` and its executors.
- `src/lib.moddil`: a server run until it is asked to stop.

## What must stay true

- The OS is reached only through a capability `main` takes: no function here makes one.
- A cancelled task leaves standard input's `lines` whole: a line it was waiting for is the next
  one's to read.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^runtime::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
