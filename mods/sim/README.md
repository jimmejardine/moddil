# sim

## What it is for

Deterministic simulation: nodes with a clock and a disk each, a network between them that loses
messages and is partitioned, and standard streams a test types and reads.

## What it does not do

- It does not schedule: the deterministic runtime's order and virtual time are `crates/sched`'s.
- It runs under no parallel runtime, which refuses it: its cells assume one task at a time.

## Where to start reading

- `src/lib.moddil`: `Sim`, its nodes and its network.
- `src/disk.moddil`: `SimDisk` and its faults.
- `src/stdio.moddil`: `SimStdin`, `SimKeys` and `SimOutput`.

## What must stay true

- The same seed gives the same run: everything random is drawn from the simulation's.
- Waiting takes no real time.
- What a `SimDisk` was not asked to `sync` is lost at a `crash`.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^sim::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
