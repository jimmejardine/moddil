# Roadmap

The single place for planning: one numbered list of the work on the horizon. Decisions live in
each area's document ([index](README.md)); what was built is in the git history, the reference
(`reference/2027/`) and the crates' READMEs.

## How work is built

- In vertical slices, each running end to end (grammar, checker, MIR, every runner) before the
  next, and landing with its reference paragraphs and conformance tests
  ([`definition.md`: Written with the compiler](definition.md#written-with-the-compiler)).
- Each item below is numbered; the numbers are names, not an order. Sizes: **M** a few hours,
  **L** a day or more, **XL** several L packages, built in stages. An M or L item is a package an
  agent can finish in one go, in a small set of crates, needing no decision first, and ending
  with conformance tests on every runner. Items are independent unless one says otherwise.
- When an item is done, remove it; when part of one is, remove that part. A part left for later
  goes into its item, or becomes a new one.
- Earlier work was built as milestones: M0 to M2 (the front end and both interpreters, the
  native and WASM backends, the first mods and the GPU path) and M3's first slices (M3a to M3c:
  the C ABI and the first Python bindings). Other documents name those slices.

## On the horizon

Python teams and backend teams come before the browser
([`adoption.md`: First audiences](adoption.md#first-audiences)).

**P1. Mutation testing of `sema` and MIR building** (`tools/`, `crates/sema`, `crates/mir`, the
conformance runner; L, then triage per file): break one rule at a time (a check removed, a
comparison flipped, a branch taken the other way, as `cargo-mutants` does) and run the
conformance suite as the only oracle; a mutant no test fails is a rule the suite does not pin,
and gets a test. Run when asked, not on every CI run.
- Scale: `sema` and `mir` are about 46k lines, about 8,000 mutants (1,200 functions, 2,400
  comparisons and `&&`/`||`, 600 `!`, 3,500 match arms).
- Cost: a mutant takes about 60–75 s: 40–60 s to rebuild `sema` and the crates after it, and
  10–15 s for the suite on the MIR interpreter alone (38 s on all five runners). A full pass is
  about 150 hours on one job, or 40–50 hours with 3–4 jobs (each with its own ~7 GB target
  directory). So it runs a file at a time: a 1,500-line file is about 250 mutants, 1.5–5 hours.
- To build: `cargo-mutants` (`ci.py` says how to install it); `ci.py mutants [FILE...]`; a way to
  run the suite on the MIR interpreter only; exclusions for `Debug`, `Display` and diagnostic
  text. Then triage, file by file, with each survivor given a test or marked equivalent.

**P2. A program fuzzer** (`crates/fuzz`, new; L), in Csmith and YARPGen's style
([`correctness.md`: Differential testing of the compiler](correctness.md#differential-testing-of-the-compiler)):
- Generated valid programs run on the MIR interpreter, native code and WASM (and LLVM, P43),
  which must give the same results; a trap the MIR interpreter's checker reports is a bug.
- Metamorphic rewrites, for the front end every runner shares: a call inlined, names changed,
  expressions wrapped in blocks, an `if` negated with its branches swapped, independent `let`s
  reordered; each must give the program's result.
- Any input, valid or not, must never make the compiler panic.
- Failures shrunk to a small program, which joins the conformance suite.

**P11. Compile-time evaluation** (`crates/sema`, the MIR interpreter as evaluator; XL)
- Const parameters of structs and of enums with fields (`specs/types.md`), and of a const
  item's value as the argument (`Format<UTF8>`): `Ty::Value` holding fields, built by each
  runner as a variant without fields is.
- Const arithmetic on parameters beyond `+`, `-` and an integer times one (`N * M`, `N / 2`,
  shifts), if a use needs it: kept as an expression, equal only when the same.

**P19. Standard collections** (`mods/collections`, prelude `rc`, `core::collections`; L)
- Perceus-style reuse of a node no one else holds, as a pass on MIR (`mir.md`: Reference
  counting). It needs a MIR pass layer (a query over `mir`, which the runners then call),
  `Rc`'s operations visible to MIR (today `Rc` is prelude code that MIR sees as ordinary
  calls), updates of the persistent collections that take `self` (they borrow it, so the old
  node is never dead), and a count of allocations to test the reuse with.

**P21. GPU kernels** (`crates/gpu`, `mods/gpu`, `core::gpu`; L)
- Closures kept in values, `dyn` and text in a kernel; a slice of the CPU's memory (a `Vec`
  field of its parameters), crossing as a buffer of its own.
- A GPU trap that names the instance (the tile) it was in: traps are sites with a fixed message,
  so that needs a trap with a message made when it happens.
- `scope`'s `s.launch`, so `launch` need not wait for the GPU. A decision first: it cannot be a
  method today, as `Scope` is the prelude's (only it can give `Scope` methods) and a trait's
  method lists only `fail` (E0604), while a launch needs `Gpu`, `spawn` and `suspend`; so either
  effects on trait methods, or `Scope::launch` in the prelude over a `Gpu` moved into `core::gpu`.
  Then a dispatch that does not block the program: started, with its completion an OS event the
  scheduler delivers to the launching task (as a connection's arrivals are), and buffers of its
  own for each launch in flight.

**P22. C interop, the next steps** (`crates/ffi`, `crates/native`, `crates/interp`; L)
- Variadic C functions, in each platform's convention.
- Struct values in callbacks.
- On the MIR interpreter: `slice_mut` over C memory, borrows of it without copies, hooks C keeps
  past the call (zlib's `zalloc`), and a trap in a callback raised where it happens. Borrows
  passed to C without copies matter for secrets too (`secret.zero.1`): today a key given to a C crypto call
  leaves a copy in a scratch buffer no one wipes.

**P23. Documentation tooling** (`crates/syntax`, `crates/sema`, `crates/moddil`; L)
- `moddil doc`'s pages as the site's fragments (`web.md`: Astro includes them): today it writes
  Markdown, a file a module, each public item's declaration and doc; linking a `[[path]]` to its
  page, the generated sections `docs.md` lists (effects, error set, contracts, tests), and groups
  and required overviews (`docs.md`).
- Snapshot-style expected output (`testing.md`).

**P26. A line-by-line review of the checkers and the native lowering** (`crates/sema` `check/`,
`crates/native` `lower/`; L)
- The codebase review of November 2026 scanned these (repeated code, function lengths, markers,
  panics on input) but did not read their bodies, about 30,000 lines. Read them crate by crate
  for duplication, dead paths and limits missing from this list; fix what is small, and add the
  rest here as packages.

**P29. The allocator in scope, what is left** (`mods/alloc`, `crates/sema`, `crates/mir`, the
runners; M each)
- Running out of room: growth traps today (`alloc.oom.1`); in freestanding profiles it should fail
  with `OutOfMemory` to the caller (`freestanding.md`).
- Decisions to revisit:
  - In a `with Alloc` block, every place borrowed `&mut` whose type may own heap memory holds
    the allocator's loan, not only types like `Vec<String>`: a call given `&mut v` of a
    `Vec<int>` could replace it with arena memory (`*v = Vec::new()`). So pushing onto an outer
    `Vec<int>` in the block is allowed, but the `Vec` then cannot outlive the arena, and a place
    the caller lent cannot be changed there at all (E0317).
  - While an allocator's own `alloc` or `free` runs, the default allocator is in scope
    (`alloc.self.1`), not the one below it in the stack: popping and re-pushing breaks when the
    buffer's allocator is not the innermost one.

**P34. Traps unwind only in isolated scopes** (`crates/native`, `crates/wasm`, `crates/rt`; L)
- Today every internal call returns a status that its caller checks and passes on
  (`crates/native/src/lower/body/call.rs`), so every call pays a branch. `mir.md` decides instead:
  - ordinary code has no landing pads, and a trap there ends the process;
  - inside `scope(…, isolate: true)`, a trap unwinds through tables, with exnref on WASM,
    running drops and `abandon`.
- Add a benchmark that guards the cost of isolated scopes.
- Keep traps at the C ABI as they are now (`ffi.export.3`).

The parallel runtime is three packages, done in this order: what is left of P40 and P41's logic
half, then P38's stages, with P41's benchmarks as each lands (`runtime.md`).

**P38. The parallel runtime** (`crates/rt`, `crates/sched`, `crates/native`; L, after P40, with
P41's tests). In stages, each a commit with P41's suite green:
1. (Tasks at once, as coroutines on a worker for each turn, are built: `crates/rt/src/turns.rs`
   and `baton.rs`.) Under the parallel runtime an `Rc` is counted atomically by every task, as
   no task is its owner. Biased counting comes back with the running task's number from its
   stack (stacks reserved aligned, the task's context at the base), and the merge queue
   (`memory.md`): a non-owner that takes the shared count below 0 queues the allocation to its
   owner task, which the runtime drains when it resumes the task and at its end. The run's own
   task runs on the thread that began the run, not as a coroutine, so it cannot be stopped at a
   safe point of an aborted run.
3. (A queue a worker, `crossbeam-deque`, with stealing, workers asleep woken one at a time, and
   a task given its turn on a worker queued on that worker, are built.) The scheduler's state
   per worker: the turns, the tasks and the channels are still under the run's one lock, which
   every turn's change takes (a ping-pong of tasks, about 0.8 µs a switch).
4. (Preemption is built: a thread sets the safe-point word for the last 200 µs of each 10 ms
   slice, and a task on a worker past its slice gives its turn to a ready one.) `pinned`
   executors' code leaving the checks out. Eight CPU-bound tasks take 1.22 s under `parallel`
   with coroutines, against 1.04 s with a thread each (stage 1): what costs it is still to find.
5. (Each executor's own workers are built, `crates/rt/src/executors.rs`: pinned to its cores,
   with the OS's priority, idle pools lending theirs.) Still: the manifest's core count
   (`[[exe]] cores`, which needs integers in the manifest's TOML subset); `blocking` C functions
   (a `#[blocking]` on an `extern` function) running on the `blocking` executor, which starts
   all its threads now rather than growing on demand; priority inheritance (a task parked at a
   sync cell lending its executor's priority to the task holding it, which the cell would have
   to record).
6. (A reactor a run, on `mio`, is built: `crates/os` waits in epoll, kqueue or IOCP, and under
   the parallel runtime `crates/rt/src/reactor.rs` brings the events in while tasks run.) Still:
   one reactor a worker rather than a run; a timer wheel rather than the scheduler's list; a
   write that waits for the socket in the reactor rather than trying again; io_uring.
7. (NUMA nodes' cores, from Linux's sysfs and Windows' `GetLogicalProcessorInformationEx`, and an
   executor made for a node placed on its cores, are built: `crates/rt/src/numa.rs`; tested on
   one node only.) Still: node-local allocator arenas.
8. (The task tree, `moddil/runtime`'s `Introspect::task_tree`, is built: each task's scope,
   executor, and what it waits for and how long.) Still: spans for scopes and tasks; deadlock
   reports from the tree; the tree as values rather than text.

WASM stays single-threaded; Web Workers come later.

**P39. Live update, the MVP** (`crates/native`, `crates/moddil`; L)
- The first step of `build-times.md`'s staging: an indirection table in native debug builds,
  `moddil run --watch`, swaps of changed bodies at suspension points. Its later steps follow as
  packages of their own.

**P40. Hardening the language for threads** (prelude `pointers`, `mods/sync`, `crates/rt`,
`crates/native`, `crates/mir`; L, before P38 runs two tasks at once). Each item a commit, the
single-threaded behaviour unchanged. Each commit's message gives single-threaded benchmarks
before and after (rc-heavy code, locks, tight loops): recorded, not gated.
- `Rc`'s counts when two tasks run at once: the last owner is found by reading the owner's
  count, which holds while one task runs at a time (a unique transfer rebiases, `rc.task.2`).
- The scheduler's state per worker: the run's lock now holds only the scheduler, the turns and
  the baton (the report, the OS and the allocators in scope have their own), but every block
  and wake still takes it about five times (`waiting`, `suspend`, the worker's filing and
  resuming, the `aborted` check), and turns are handed out centrally. (A per-thread cache of
  small blocks in front of the system's allocator was measured and bought nothing: the system
  allocator is thread-safe and did not contend, `ci.py bench allocation`.)

**P41. Testing the parallel runtime** (`crates/rt` tests and benches, `tools/ci.py`,
`conformance`; L, its logic half before P38's first stage).
- Logic (the conformance suite, every mod's tests and the stress suite run natively under
  `parallel`, `item.test.value.2` marking what may differ; the workers' sleeping under `loom` and
  `shuttle`, `ci.py loom`; the runtime's and scheduler's tests under ThreadSanitizer, `ci.py
  tsan`; are built): `select` in the stress suite; ThreadSanitizer over tasks (see Known
  limits); `loom` over the deques,
  the turns and the reactor, not only the sleeping.
- Performance (`crates/native/benches/runtime`, `ci.py bench`: spawning, a switch, channels,
  locks, `Rc`s, a loop on every core, under each runtime, are built): budgets that fail CI, and
  scaling curves from 1 to 128 cores on a large machine. A spawn costs about 2.5 µs (`sim`) to
  6.4 µs (`parallel`) and a switch about 0.8 µs: both still the run's one lock.

**P42. The Hashiverse CLI/native client**, phase A, through the C ABI
([`examples/hashiverse.md`](examples/hashiverse.md); XL).

**P43. The LLVM release backend**, beside Cranelift for release builds (XL). Its route,
translating the Cranelift IR or lowering from MIR, is open
([`compiler.md`: Open questions](compiler.md#open-questions)); on one pinned LLVM major version,
upgraded about once a year in one change ([`compiler.md`: Backends](compiler.md#backends)).

**P44. Python beyond the first bindings** (`crates/py`, `crates/moddil`; L)
- `async` functions as `asyncio` awaitables, on Moddil's executor.
- More than one call into Moddil at a time (free-threaded CPython's separate pools).
- `moddil bind --lang python`.

**P45. Talk**, the showcase, published as `moddil-talk` ([`examples/talk.md`](examples/talk.md);
XL): on the CPU pool first, then on WebGPU.
- `moddil/tensor` loading safetensors, memory-mapped, with shapes checked at load time
  ([`accelerators.md`: Loading model weights](accelerators.md#loading-model-weights)).
- `moddil/audio`, the `Audio` effect with OS, Web Audio and simulated handlers
  ([`stdlib.md`: Audio](stdlib.md#audio)).
- English G2P: a lexicon, with a small open-weights neural model for unknown words.

**P46. A backend service**: the web store API with `sql`, HTTP and deterministic simulation
([`examples/web-store.md`](examples/web-store.md); XL).

**P48. The browser**: the Hashiverse web client and the game client (XL, after P42).

**P49. fumoca**: its `engine`, `sim` and `gpu` replaced together, its workbooks compiled to
kernels through a `dyn_kernel` shader-builder mod with bindings typed and checked at launch
([`accelerators.md`: Kernels built at run time](accelerators.md#kernels-built-at-run-time); XL).

**P50. Swift, Kotlin and TypeScript bindings** ([`ui.md`](ui.md); XL).

**P51. WASI components with stack switching**, once Wasmtime's support leaves Tier 3; and JSPI's
per-switch cost measured on the game client ([`compiler.md`](compiler.md); L).

**P52. moddil.com** with the playground, once `/play` runs real programs: Cloudflare Pages, with
Astro (Starlight) for the site and, after P23, `moddil doc`'s API pages and checked code blocks
([`web.md`: Hosting](web.md#hosting); L).

**P53. The semantic diff** (with each mod's capability changes, as `moddil audit` reports them
against the lockfile, `mod.caps.2`) and per-definition content hashes, which give structured storage's
benefits over plain text files ([`semantic-vcs.md`](semantic-vcs.md); L).

**P54. The generated Rust bridge** (a Moddil mod as a Rust crate, and Rust crates read from
rustdoc's JSON) and **`moddil migrate rust`**
([`interop.md`: Rust: the generated bridge](interop.md#rust-the-generated-bridge),
[`adoption.md`: Adopting inside existing codebases](adoption.md#adopting-inside-existing-codebases); XL).

**P55. The mechanised core model** in Lean ([`model/`](../model/README.md)), from which the
reference's core rules are generated and against which the conformance suite's core tests are validated
([`definition.md`](definition.md); XL).

**P56. Packaging** (XL): registry dependencies, a lockfile, targets and profiles, executables
with dependencies of their own, `mod name;` with a generating attribute, and `String`, `Vec` and
`core` as `moddil/core-*` mods.

**P57. Header import through libclang** (`#[c_import]`), with annotation overlays; C on WASM (L).

**P59. The Mandelbulb browser program** as an exported `Flight` the page drives, in the Svelte
app (`crates/wasm`, `crates/moddil`, `mods/gpu`, `mods/web`, `examples/mandelbulb`; XL).
`examples/mandelbulb/web/app/src/App.svelte` already says what `Flight` is: `Flight.new(context)`
(a promise), `frame(input, dt)` each animation frame, `camera()`/`set_camera`, `set_power`,
`set_iterations` and `max_steps()`, with `Camera` and `Input` plain objects. It needs:
- WASM exports of a struct with methods (`#[export]` on a struct and its impl, `specs/ui.md`), on
  a long-lived instance: the glue runs only `main` today, setting up its memory and stacks at
  each `run`.
- `moddil bind --lang typescript` (part of P50): the ES module and `.d.ts`, a struct of `pub`
  fields an interface, one with private fields a class over a handle; and `moddil build
  --target wasm32-browser`, which the app's `package.json` calls.
- Exported methods that suspend, as `Promise`s (JSPI's `promising`), and that use capabilities:
  exports reject effects and suspension today (E0222).
- A `GpuRoot` on a canvas context the page owns, outside `main`: `core.mjs` makes its own canvas,
  overlay and input listeners now, and the frame loop is Moddil's (`Window::next_frame`), not the
  page's.
- Then `web/` reshaped around `Flight`, the app built in CI, and a browser test of it beside
  `crates/moddil/tests/web.rs`'s.

**P60. `moddil bench`**, with budgets that fail CI; the HFT hot path's latency is measured that
way, not checked by the compiler ([`examples/hft-platform.md`](examples/hft-platform.md); L).

**P61. Units, what is left** ([`units.md`](units.md); `crates/sema`, the runners, `mods/units`; M
each)
- Units in wire contracts across tiers (`units.md`: Across tiers), with P65's data contracts:
  serde writes a quantity as its number today.
- Impls of one trait on quantity types that differ only in their unit (`impl T for f64[m]` and
  `for f64[cm]`): units are erased, so generic code is compiled once for both today, and E0406
  refuses them (`unit.impl.1`).
- The unit name in plain `{x}` of a quantity: `unit.trait.1` writes the number alone today, and
  writing the unit too changes what every quantity's `Display` gives (a decision).
- Hashiverse's durations and sizes (`500[ms]`, `64[MiB]`) as quantities.

**P62. `Simd`** ([`performance.md`](performance.md); XL), beyond `reference/2027/simd.md`:
- `Mask` values in vector registers, as lane masks of the width their `Simd` uses: today a
  mask is a byte a lane in memory, which a comparison narrows to and `blend` widens from.
- Vector comparisons and `blend` of 64-bit lanes (WASM has no narrowing of them); vector
  integer `*`, `/` and `%`; float `min` and `max`; shuffles; and lanes past the last whole
  128 bits, all lane by lane today.
- AVX2 and AVX-512 through P43's LLVM backend: Cranelift's x64 backend has no 256- or 512-bit
  registers. Without contracting `*` and `+` into FMA, so results stay the same bits.
- `#[multiversion]` for binaries built ahead of time; relaxed SIMD under `nondet`; `Simd` in
  GPU kernels; `#[vectorise]`.

**P64. Generators and coroutines** (XL).

**P65. Data contracts** ([`data.md`](data.md); XL).

**P66. After v1: reconsider self-hosting**
([`compiler.md`: Staged bootstrap](compiler.md#staged-bootstrap)): what would justify it, and
whether Moddil-core (the stage 0 subset) is the right size to write a compiler in.

**P67. The rc cycle detector** (`crates/native`, `crates/interp`, `crates/rt`, prelude; L).
Debug builds and `runtime-sim` report leaked `Rc` cycles with their allocation sites
(`memory.md`: no garbage collector). The compiler gives each type a trace of the `Rc`s it holds;
the runtime keeps the live allocations, and at a run's end (or on asking) finds those only
reachable from each other.

**P70. Deeper Mandelbulb zoom by perturbation** (`examples/mandelbulb`; L). The flight stops 1e-4
from the surface, where a pixel is about `f32`'s step near the bulb (2.4e-7): the formula needs
each point's absolute position, so camera-relative `f32` cannot see finer. Perturbation would: the
CPU traces a reference orbit at the camera in `f64` (or wider), and the kernel traces each pixel's
small difference from it in `f32`, as deep-zoom Mandelbrot viewers do; the power-8 step's
difference formula is the new part. Then `MIN_DISTANCE` can fall by orders of magnitude.

Cryptography comes from a validated C library through the C ABI, not rewritten in Moddil, so
Moddil inherits its FIPS validation, audits and security fixes; P71 and P72 are the core, the
prelude's `Secret` and the OS's CSPRNG (`Entropy`) make using it safe, P75 is its first large consumer (Hashiverse needs it).

**P72. `moddil/crypto` over aws-lc** (`mods/aws-lc`, `mods/crypto`; L). In `moddil/aws-lc` and
through `crypto`'s typed API, over aws-lc's `EVP_PKEY`: ECDSA (P-256, P-384), RSA (verifying, and
for interop), ML-KEM-768 and ML-DSA-65, as owned handles freed by `Drop`, with their keys' encodings
(raw, DER, PEM). Tested against Wycheproof's and NIST's
vectors. Then aws-lc's assembly (NASM on Windows), then its FIPS build (which needs Go) with its own
self-tests, each a step of this item. As WASM, where `crypto` uses Web Crypto: SHA-3 and
ChaCha20-Poly1305, which Web Crypto lacks, from `crypto::portable` (written in Moddil); ECDSA
there too once it is in; aws-lc itself in WASM waits for C on WASM (P57).

**P75. TLS** (`mods/net`, `mods/crypto`; L). TLS 1.3 from aws-lc's libssl over memory BIOs, so
Moddil keeps doing the IO: a `TlsConn` wraps a `net::Conn`, its handshake and records suspending
as Moddil tasks; certificates verified against the OS's roots; the hybrid post-quantum key
exchange (X25519MLKEM768) by default; `https` in the `http` client and server. Needs P72.

**P76. The lockfile, further** (`crates/project`, `crates/moddil`; M): `moddil.lock` records each
mod's capabilities, C code and tree hash, and `moddil audit` flags a new capability or C code
(`mod.caps.2`), but nothing checks a build against it: a build whose mod's tree or C code differs
from the lock should say so, and the lockfile should take git dependencies' commits and signing
keys once mods come from git (`packages-and-supply-chain.md`: Lockfile and vendoring).

**P78. `#[constant_time]`** (`crates/mir`; L): the compiler check [`security.md`](security.md)
specifies, for the Moddil code around the C calls that handles secrets (comparisons, encodings,
padding).

**P79. The file system, further** (`mods/fs`, `core::os`, `crates/os`, `crates/rt`; L), beyond
`os.file.*` and `moddil/fs`:
- `sync`, to have a file's data reach the device (closing leaves it to the OS); `seek` and reading
  or writing at an offset; metadata past the size (times, permissions, kind) and symbolic links.
- `Narrowed` checks paths as text: confinement by the OS as well (`openat2`'s
  `RESOLVE_BENEATH`, `O_BENEATH`), so a symbolic link inside the directory cannot lead out.
- File I/O as suspension points on io_uring and IOCP, as the network's are; a browser's file
  system (OPFS) for WASM there, which has `NO_FS` today.
- A `Writer` that is linear (`resources.md`), so one not closed is an error.

**P98. Per-target code, further** (`crates/syntax`, `crates/mir`, `crates/interp`; M). A const's
value per target (it is the host's: a const block or item under `if const` evaluated once per
target the program is built for); `target.family`, `profile` and `Os::Wasi` beside `os` and
`arch`; `if const` on the target inside a template.

**P99. Selectable trait methods through `dyn`** (`crates/sema`, `crates/mir`, both runtimes; L).
A `select` arm on a `#[selectable]` trait method reached through `dyn` (`s: &dyn Source`) is
E0217 (`task.select.5`): what the impl's channel carries differs per impl, so the `select` cannot
hold what it receives. It needs the received value boxed (or the rest run with it on the impl's
side) behind the `dyn` call; through a bound it already works.

**P100. Compile-time configuration** (`crates/syntax`, `crates/sema`, `crates/project`; L). A
mod's own consts deciding code and types, as the target does: `if const TRACING { … }` around
statements and around items (chunks of code on or off), and as a type outside a template
(`type Real = if const PRECISION == 64 { f64 } else { f32 }`; in a template it is
`comptime.template.type.1`). Decisions first:
- how the branch not taken is checked: only the one taken (Zig's way, which lets it rot), or
  each configuration the manifest declares, as the tier-1 targets are;
- who may set a const: a mod's own, perhaps an executable's manifest for its build, but not a
  dependent mod, which would be a feature flag (`modules.md`: No feature flags);
- per-target types (`if const target.arch == … { u32 } else { u64 }` as a type), whose users
  must then be checked once for each target.

**P101. The prelude's ownership errors** (prelude `text`, `iter`, `pointers`, `crates/mir`; M).
A program's diagnostics do not check the prelude's bodies (they are the same in every program);
`the_prelude_passes_the_ownership_checks` (`crates/mir/src/tests.rs`) checks them once, and
lists four functions that do not pass: `String::push_byte` (E0305, a borrow of the heap buffer
held across the match), the slices' `split_at_mut` (E0308, the intrinsic's two borrows returned
through a tuple), and `Rc::share` and `Weak::upgrade` (E0303, a `core::atomic::Ordering` used
after it moved: the enum is not `Copy`). Each is either the function's to mend or the checker's
to accept; the list ends empty.

**P102. Every attribute of a list** (`crates/sema` `collect/`, `derive.rs`; M). `#[a, b]` is one
`OUTER_ATTR` holding two attributes, and only `#[around]` reads them all: everywhere else the
first is read (`ast::Attr::first_in`) and the rest ignored without a diagnostic, so
`#[derive(Clone), repr(C)]` drops `repr(C)` and `#[track_caller, bounded]` sets only
`track_caller`. Each reader takes `ast::attrs`, with a conformance file of lists for the
attributes there are (`derive`, `repr`, `default`, `track_caller`, `derive_by`, `derive_for`,
`placement`, `component`); `crates/syntax/src/components.rs` reads attributes by hand still.

**P103. The linker's failure paths** (`crates/moddil/src/link.rs`; M). What a failed or odd link
leaves wrong, each with a test that forces it:
- the program's object stays on disk when the linker or archiver is not found or does not start
  (`link_shared`, `archive_library`): a guard removes it;
- `archive_library` deletes the library that is there before it knows there is an archiver;
- `rust_tools` ignores `rustc --print sysroot`'s exit status, so a failing `rustc` is reported
  as `rust-lld` missing, and it takes the host for `*-unknown-linux-gnu` or MSVC, so a musl
  host never finds `rust-lld`;
- the object (and on Linux the `.debug` file) is named by `with_extension` on the output, so
  building `foo.bar` writes and then deletes `foo.obj`, whatever that was;
- `ar`'s script is written to its standard input while its output is piped and unread.

**P104. The prelude checked once, not once a program** (`crates/sema` `collect/`, the queries
keyed on `Program`; L, a decision first). Every program's item tree holds the prelude's items,
so each program a process checks collects and resolves the prelude's 8,000 lines again: about
190 ms of an empty program's check in a development build, which is most of what a conformance
file or a CLI test costs (the prelude's parse is shared already, and its bodies are checked
only by `the_prelude_passes_the_ownership_checks`). Sharing it needs the prelude's items to
have ids that do not depend on the program: a tree of their own that a program's tree extends.

**P105. One WASM host for a run of files** (`crates/wasm/src/run.rs`, `host.cjs`; M). Every
`Host::start` writes the runtime's four files and starts a Node that compiles `runtime.wasm`
again: a conformance file costs about 415 ms as WebAssembly and 250 ms natively. The host
takes a `load` command for the next module, the runtime compiled once, and the suite keeps a
host a worker.

**P106. What the tidy of the crates left** (each its own M; no decision needed):
- the runtime operations' names are strings matched in four places (`mir/src/runtime_op.rs`,
  `native/src/lower/mod.rs` `Rt` and `TASK_FNS`, `interp/src/machine/tasks.rs`, `rt/src/lib.rs`'s
  symbol table): one typed table in `moddil-rt` that the four read;
- `interp`'s public `run_test`, `run_test_seeded` and `run_test_hashed`, and `native`'s
  `run_test_with` and `run_main_with`, take an options struct each, as `machine::run` takes `Run`;
- the test files of ten crates each write the repository's root, a fresh directory, the walk
  over `.moddil` files, "a database, a program and no diagnostics" and the probe for Node: a
  dev-only crate holds them;
- in `native/src/lower/`: the C-convention wrappers (`trampoline`, `drop_result`, `c_drop`,
  `task_tramp`, `anon_thunk`, `c_wrapper`) each build a signature and store a result by `Pass`;
  `body_of` and `glue_body` each write out `Lower`'s twenty fields; `abi::zero` and
  `Lower::zero`; the three `heap_*` functions' one shape;
- in `interp`: `machine::run_frozen` builds the `Machine` as `run` does; `checks.rs` walks the
  instances twice and words a `Stop` as E1004, E1008 or E1010 three times (and only
  `check_instances` reports instances over the cap); a generic const computed at run time
  takes its hash seed from the OS where its neighbour takes 0;
- number text to float bits is written in `mir::float_const`, `mir::convert` and
  `interp::checks::literal_value`; `place_ty` (`mir/src/lib.rs`) and `type_upto`
  (`mir/src/ownership.rs`) both type a place, with tests first for the cases each lacks;
- `crates/gpu/src/lib.rs` (one file) by concern, as `native/src/lower/` is;
- the long functions: `mir::build::eval_kind`, `wasm::clif::inst`, `sema::check::infer_inner`
  and `check_body`, `sema::lower::body`, `py::glue::write`, `core.mjs`'s `instantiate`;
- in the mods: the tests' `hex`, `bytes` and `check` helpers copied across `mods/crypto` and
  `mods/aws-lc`, the three `number(text)` parsers, and `Sha256` and `Sha512`'s `update` and
  `finalize`.

## Known limits, with no package yet
- ThreadSanitizer cannot follow tasks yet: on coroutines' stacks it crashes in
  `__tsan_func_entry`, with or without its fiber calls (`__tsan_switch_to_fiber`, tried and left
  out), so `ci.py tsan` runs only the runtime's and scheduler's own tests, which switch no
  stacks.
- On Linux, the CLI's test of the tour serving natively has its connection reset about one run
  in five (`cli.rs`, `the_tour_serves_natively`), before and after the OS layer moved to `mio`;
  draining or lingering on close did not change it.
- The float functions other than `sqrt` are `libm`'s, not yet correctly rounded.
- `String`'s inline size is 23 on every target (11 on 32-bit targets comes with them), and
  strings are byte by byte in Moddil, so slower in the interpreter.
- `crypto::portable`'s hashes are not constant-time; `crypto`'s own are aws-lc's.
- A trap in a Moddil function called through a `fn` value ends the process natively (it runs
  through its C-ABI wrapper), while the MIR interpreter traps as for any call.
- AArch64's rule that a struct is not split between registers and the stack holds only as far as
  Cranelift assigns registers; the tests stay within them.
- `panic`: only bugs trap (`unreachable`, `todo`, `assert`, `?!`), by design so far.

## Staging: distributed programs

| Stage | Delivers |
|---|---|
| **v0** | Layer A: components and placement, the `Remote` effect over in-process, HTTP and simulated handlers, generated contracts checked against the recorded ones, deadlines and retries, `Untrusted` and `Secret`, a minimal topology file (built) |
| **v1** | One binary per component, OCI images, Compose and Kubernetes adapters, skew checking against deployed contracts, the topology's platform keys |
| **Later** | Nomad and WASI-platform adapters, generated policies, Temporal/Restate workflow handlers, choreographies |

## Order of the reference examples

1. **Hashiverse client.** A real protocol with real users, with existing Rust servers to interoperate
   against. It exercises WASM, interop, crypto and effects-as-pluggable-traits. The CLI/native client
   comes first (P42), and the browser client follows (P48).
2. **Multiplayer game.** Multi-tier, browser, real-time, WebGPU.
3. **Web store.** Everyday ergonomics, databases and the mobile question.
4. **HFT platform.** The hardest latency requirements and the flagship "same code in simulation and live"
   demonstration.

The order is open for discussion. HFT has the strongest single demonstration of effects, but the
largest scope.

The **flagship showcases** are not in this order: each is built as soon as what it needs is,
because they exist to market Moddil to its first audiences.
1. **[Mandelbulb flight](examples/mandelbulb.md), first:** built, the simplest program that runs
   on the GPU in a browser.
2. [Talk](examples/talk.md), with the Python bindings (P45).
3. [fumoca](examples/fumoca.md), with the browser (P49).
