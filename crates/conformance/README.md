# moddil-conformance

The runner for the [conformance suite](../../conformance/README.md).

**Status:** slices S0 to S11: runs the suite on the MIR interpreter, native code and WASM, and
checks reference coverage; `cargo test -p moddil-conformance` runs it (`tests/suite.rs`), one
test per area so the test runner spreads it over every core (a new area joins the `areas!` list
there; an area that takes long is listed with parts, `main: part1 part2`, each a test of its
own, `main::part1`, that runs a share of the area's tests).
The markers and how they bind are in the [suite's README](../../conformance/README.md).

## Does

- Finds `conformance/<edition>/<feature>/*.moddil` files, and directories with a `moddil.toml`
  (read with [`moddil-project`](../project/README.md)), and their inline expectations: `// =>`
  values, `//~ E…` diagnostic codes, `//~ trap`, `//~ error`, and `#~ E…` in a manifest.
- Runs each test on every available implementation (the MIR interpreter, native code, native code under the parallel runtime, native code built for one
  thread, LLVM's code where an LLVM is installed, and WASM) and reports any disagreement; under the parallel runtime a `// =>` line may
  also give what its `(in parallel, …)` lists (`item.test.value.2`).
- Holds each backend's skips to a list,
  [`conformance/2027/skips.toml`](../../conformance/2027/skips.toml) (`src/skips.rs`): a section
  a runner, named as it names itself (`[native]`, `["native, parallel"]`,
  `["native, one thread"]`, `[llvm]`, `[wasm]`; a new backend is a new section), and in it each test the
  runner does not compile yet, by its path from the edition's directory, with what the runner
  says of it, word for word. A backend runs every test that expects no diagnostics, and
  - a test it refuses that its section does not name fails, with the line to add;
  - a listed test whose refusal says something else fails, with the line as it is now;
  - a listed test it runs fails, and so does one it is never asked to run (a test that expects
    diagnostics, calls C under WASM, or is disputed): the line is to be removed;
  - `the_skip_list_names_runners_and_tests` fails a section for no runner and a line for no
    test.

  So a gap in a backend is written down, and the list cannot outlive it. What is not a refusal
  is not in the list: where WASM has no host (no Node, or one that cannot run a module with
  tasks), or no LLVM is installed, each area's test prints how many files that kept from
  running, and why.
- Trusts the cache of checked mods (`moddil_interp::checked::diagnostics_trusting`) for the
  standard mods (`mods/`) a test depends on, and for nothing else: this build of the suite
  checks each, and validates its MIR, once, in the first test process that wants it, while
  the others wait. Every file of the test, those of other mods in its directory included, is
  checked each time (`tests/trust.rs`). `MODDIL_CACHE_CHECKED=off` checks it all in every test.
- Validates the MIR of each file's own functions, tests and closures
  ([`moddil-mir`'s validator](../mir/README.md#the-validator)), as built and as compiled for
  this machine and for WASM: a body that breaks a rule fails the file, named with the rule.
- `tests/stress.rs`, the runtimes' stress suite: random trees of tasks (nested scopes, spawns,
  joins, channels, `yield_now`, `Rc`s shared across tasks, isolated scopes a task traps in) whose
  value is fixed whatever order the tasks run in, each run under many seeds of the deterministic
  runtime (`task.runtime.1`), on the MIR interpreter and natively: every seed gives the value,
  with no trap and no leak. `MODDIL_STRESS_TREES` and `MODDIL_STRESS_SEEDS` set how many.
  Built for ThreadSanitizer (`ci.py tsan`), one more test has two tasks race through a raw
  pointer, and holds the sanitizer to reporting it in their compiled code.
- Measures **reference coverage** from the paragraph IDs tests cite (`// covers: …`).
- Skips tests marked *disputed*.
