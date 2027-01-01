# moddil-conformance

## What it is for

The runner of the conformance suite: it runs the tests under `conformance/` on every implementation
(the MIR interpreter, the native runtimes, LLVM's code, WASM) and reports any disagreement with what
each test expects.

## What it does not do

- It holds no test: they are the `.moddil` files under `conformance/`.
- It is not how a user's tests run: that is `moddil test`, in `crates/moddil`.

## Where to start reading

- `tests/suite.rs`: one test an area (a directory of `conformance/2027`), run by `cargo nextest`.
- `Implementation` in `src/lib.rs`, and `src/runners.rs`: the six of them, and the list the suite
  runs.
- `src/expect.rs`: a test's expectations read from its comments, and compared with a run's outcome.
- `src/skips.rs`: the tests a runner is known not to run yet.

## What must stay true

- Every runner is held to the same expectations: a difference between two runners fails the test
  (`tests/suite.rs`).
- The list of skips is held to what happens, both ways: a test a runner refuses fails unless listed,
  and a listed test fails once the runner runs it (`src/skips.rs`).
- Every paragraph id a test cites is in the reference (`coverage` in `src/lib.rs`).

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p
  moddil-conformance` runs this crate's own tests.
- `python tools/ci.py quick <area>` runs one area on every runner.

## In more detail

The conformance runner: runs `conformance/` tests on every implementation and reports any
disagreement with their expectations.

A test is a `.moddil` file, or a directory with a `moddil.toml`: a mod, with its files and the
mods it depends on by path. Its files state its expectations in comments:

| Comment | Expects |
|---|---|
| `// covers: expr.arith.overflow.1, …` | The reference paragraphs the test covers |
| `// => 3` | The expression statement or final expression it follows evaluates to `3` (in a `test` item) |
| `//~ E0201` | A diagnostic with this code starting on this line (several codes may follow); warnings have `W` codes, and what the reference says is not supported yet `I0001` |
| `//~ trap` | A trap on this line |
| `//~ error` | An error leaves a test on this line, failing it |
| `//~ trace "note"` | A step of that error's trace is on this line, with this note (or none: `//~ trace`) |
| `//~ error suppressed E` | The error leaving here has an error of type `E` suppressed with it |
| `// disputed` | The test does not count until the reference is clarified |
| `// native` | It calls C: only native code and the MIR interpreter run it |

In a manifest, `#~ E0705` expects a diagnostic on its line. A test with expected diagnostics
is only checked; otherwise every `test` item of every mod in it runs, every `// =>` line must
run and produce exactly its value, and traps happen exactly on `//~ trap` lines. See this
crate's `README.md`.

A backend runs every test that expects no diagnostics, but for those
`conformance/<edition>/skips.toml` lists for it, each with what the backend says it does not
compile yet (`Skips`): a test it refuses that the list does not name fails, and so does a
listed one it runs.

The runner for the [conformance suite](../../conformance/README.md).

## Does

- Finds `conformance/<edition>/<feature>/*.moddil` files, and directories with a `moddil.toml`
  (read with [`moddil-project`](../project/README.md)), and their inline expectations: `// =>`
  values, `//~ E…` diagnostic codes, `//~ trap`, `//~ error`, and `#~ E…` in a manifest.
- Runs each test on every available implementation (the MIR interpreter, native code, native code under the parallel runtime, native code built for one
  thread, LLVM's code where an LLVM is installed, and WASM) and reports any disagreement; under the parallel runtime a `// =>` line may
  also give what its `(in parallel, …)` lists (`item.test.value.2`).
- Holds each backend's skips to a list,
  [`conformance/2027/skips.toml`](../../conformance/2027/skips.toml) (`src/skips.rs`): a section
  a runner, named as it names itself (`[native]`, `[parallel]`,
  `[one-thread]`, `[llvm]`, `[wasm]`; a new backend is a new section), and in it each test the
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
- Trusts the cache of checked mods (`moddil_check::cache::diagnostics_trusting`) for the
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
