# moddil-rt-wasm

## What it is for

`moddil-rt` built for `wasm32-unknown-unknown`: the runtime a Moddil WASM module calls into, in the
module's own memory.

## What it does not do

- It adds no behaviour of its own to the runtime: it exports `moddil-rt`'s functions, an allocator
  that only grows memory, and the `i128` arithmetic WASM has no instructions for.
- It is not the host: the JavaScript that runs a module is `crates/wasm/src/js`.

## Where to start reading

- `src/lib.rs`: the exports. `moddil-wasm`'s build script builds this crate.

## What must stay true

- It shares the program's memory: it imports its memory and allocates above the program's data and
  stack (`src/lib.rs`).
- A WASM run gives what a native run gives: the conformance suite's runner for WASM.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-rt-wasm`
  runs this crate's own tests.
- `cargo nextest run -p moddil-wasm`, which builds it.

## In more detail

[`moddil-rt`](../rt/README.md) built for `wasm32-unknown-unknown`: the runtime a Moddil WASM
module calls into.

- **Built by `moddil-wasm`'s build script** ([`build.rs`](../wasm/build.rs)), into that build's
  own target directory. The target is pinned in `rust-toolchain.toml`. The module imports its
  memory and exports `__heap_base`, where the program's own memory starts.
- **One memory:** the program shares it, so it calls `moddil-rt`'s functions (`moddil_rt_*`, as
  native code links them) with its own addresses. Its allocator takes memory only by growing
  it, above the program's data and stack. It is the heap, and it counts live allocations for
  the leak check.
- **What it adds** ([`src/lib.rs`](src/lib.rs)):
  - for the host: `moddil_wasm_begin` (a new run), `moddil_wasm_live` and `moddil_wasm_record`
    (the trap and the last `fail` a run recorded);
  - `moddil_wasm_task`, a task's call, which the host starts as a promising one;
  - `moddil_wasm_sites`, where the program's site tables are (the text of a `Trapped`);
  - for the code: `moddil_wasm_i128`, the `i128` arithmetic WASM has no instructions for;
    `moddil_wasm_no_room`, the stack overflow of a frame its shadow stack has no room for.
- **Tasks:** its baton (`moddil-rt`'s `src/sys/wasm/baton.rs`) hands the turn over through the host's
  suspending `moddil_host_switch`. It calls the program's task code and drop glue through the
  shim module (`moddil_call_task`, `moddil_call_drop`), so no JS frame is in between.
- **Its stack pointer** is exported too (`__stack_pointer`): the host gives each task its own.
