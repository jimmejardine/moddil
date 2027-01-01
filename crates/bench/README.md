# moddil-bench

## What it is for

The benchmarks of compiled code and of the runtime it runs on, above every backend they time.

## What it does not do

- It does not time the compiler: `moddil build --timings` does.
- Nothing depends on it: no backend, and not the CLI.

## Where to start reading

- `Suite` in `src/lib.rs`: a mod of benchmarks, read, checked and its results compared.
- `benches/compiled.rs` and `benches/runtime.rs`: the two benchmarks.

## What must stay true

- A run that gives another value than its `// =>` line fails: a benchmark of a wrong result
  measures nothing.
- A backend is an entry of `BACKENDS` in `benches/compiled.rs`, and nothing else names it.

## How to check a change

- `python tools/ci.py bench` runs both and holds each to its ceilings.

## Benchmarks

Two benchmark targets, each a mod of `benches/` whose tests are its benchmarks (a test's name
ends with its count of operations), sharing how a mod is read, its tests listed and a run's
values compared with the benchmark's `// =>` lines ([`src/lib.rs`](src/lib.rs)):
a run that gives another value fails, in either. `python tools/ci.py bench` runs both and
holds each to its ceilings; `ci.py scaling` runs the first across worker counts.

- **The runtime's** ([`benches/runtime.rs`](benches/runtime.rs),
  [`benches/runtime/`](benches/runtime/src/lib.moddil)): what a primitive of the runtime costs
  (a spawn, a task switch, a lock, a call, a trap), under the deterministic runtime and the
  parallel one. Ceilings in [`benches/runtime/budgets.toml`](benches/runtime/budgets.toml).
  The table's last row is the machine's own measure, what a thread's hand-off to another
  costs by the OS (0.2 µs on a machine, 25 to 50 in WSL2): a benchmark whose tasks hand off between
  workers has its parallel ceiling in those too, so a machine whose threads wake slowly
  passes and a runtime that hands off more often fails.
- **The compiled code's** ([`benches/compiled.rs`](benches/compiled.rs),
  [`benches/compiled/`](benches/compiled/src/lib.moddil)): what the code a backend makes costs.
  Twenty kernels: a hash over bytes and the prelude's hash, sorting ints and strings, building
  strings, a `HashMap`, a sieve, a matrix product, bodies under gravity, checked loops over
  slices, calls through `dyn` and of closures, trees of boxes, lists of shared `Rc`s, matching
  enums, `Simd` lanes, the Mandelbulb's distance estimate and its preview
  ([`examples/mandelbulb`](../../examples/mandelbulb/README.md), the mod as it is), and the FM
  synthesizer a voice at a time and in lanes
  ([`examples/fmsynth`](../../examples/fmsynth/README.md), the mod as it is).
  - **A column a backend.** A backend is an entry of `BACKENDS` in `compiled.rs`: its name, how
    it makes a kernel ready, whether that compiles, and how many runs it is timed over. Its
    column, its ratio and its rows of the CSV follow from the entry. Today: `cranelift` (the
    JIT), `llvm` (a release build's code, [`moddil-llvm`](../llvm/README.md), where an LLVM is
    installed; it has no ceilings yet) and `interp`, the MIR interpreter, no backend but what
    every backend's results must equal.
  - **Every run's result is checked.** A kernel gives a checksum of all its work, and its
    `// =>` line says which: each run on each backend is compared with it, and another value
    fails the benchmark. A kernel with no such line fails too.
  - **What is shown.** For each backend, a kernel's cost in ns an operation, the least of its
    runs (for a compiled backend 15 at least, and 0.4 s of them), and how far above it the
    runs' median was, which says how busy the machine was; the time to compile the kernel, in ms, the least of 5: its test
    and all it reaches lowered and its code generated, after one compile that leaves the front
    end's and the MIR's work done. Then each other backend's cost as a ratio of the first's
    (or of `--against=NAME`'s), and the ratios' geometric mean: `llvm/cranelift` is what a
    release build gains.
  - **The interpreter's column** is one run a kernel, and is empty for the kernels named in
    `TOO_SLOW_INTERPRETED` (none, now); a kernel it takes more than 10 s over fails, to be
    made smaller or named there.
  - **Ceilings**, in [`benches/compiled/budgets.toml`](benches/compiled/budgets.toml): for
    each backend with a section, each kernel's cost and compile time. `ci.py bench` fails a
    kernel past either, a kernel of the section's backend without a ceiling, and a ceiling
    for a kernel that did not run.

  `cargo bench -p moddil-bench --bench compiled -- [filter] [--backends=a,b] [--against=NAME]
  [--csv=PATH]` runs it alone; `ci.py bench` leaves its table in `target/bench-compiled.csv`
  (`benchmark,backend,ns_per_op,median,most,compile_ms`).
