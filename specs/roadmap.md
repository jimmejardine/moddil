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

**P11. Compile-time evaluation** (`crates/sema`, the MIR interpreter as evaluator; XL)
- A length a `const fn` gives (`[int; table_size()]`): sema folds lengths from the syntax when
  it collects the program, before bodies are checked, so it would run the interpreter on
  demand, with cycle detection.
- Const parameters of types other than `int` (`specs/types.md`: `bool`, `char`, strings, and
  enums and structs of them): a type form for const values, compared by structure, through
  resolution, unification and every runner.
- Const arithmetic on parameters beyond `+`, `-` and an integer times one (`N * M`, `N / 2`,
  shifts), if a use needs it: kept as an expression, equal only when the same.
- The impl's const parameter in a method of the reference interpreter, which is untyped and
  cannot tell a value's `S` (`Fixed<S>`'s `fn scale(&self) -> int { S }`).

**P15. Selectable trait methods** (`crates/mir` `build/select.rs`, `crates/interp`,
`crates/native`; L)
- A `select` arm on a `#[selectable]` trait method reached through a bound
  (`fn f<S: Source>(s: &S) { select { x = s.take() => … } }`) traps: the impl's two parts
  (`task.select.4`) are known only once `S` is. Free functions and inherent methods, generic ones
  too, already work.

**P16. Errors and effects** (`crates/mir`, both runtimes, the CLI's reports; L)
- Notes after `?` kept as an error return trace, shown with an error that escapes. The design:
  kept in a buffer of the task's, not in the error value, and printed under an
  error that escapes `main` or a test, in every build for now.
- Suppressed errors: a scope's losing tasks' errors kept, not dropped. The design: printed under the
  one that escapes; no `e.suppressed()` yet (there is no `Error` trait).
- An error set written as a type. The design: `A | B` wherever a type is (a `let`, an alias, a type
  argument), matched by type patterns.
- A handler that holds another handler it captured; `log` with handlers; a test run for listed
  types, or declaring capabilities.

**P19. Standard collections** (`mods/collections`, prelude `rc`, `core::collections`; L)
- `EnumSet`'s bits in the smallest unsigned integer that fits its enum, as `stdlib.md` decides
  (for packed structs and wire formats): a `u128` for now. It waits on generics the compiler
  does not have (I0001 today): bounds on a struct's type parameters, bounds on an associated
  type (`type Bits: BitWord`), and a projection as a field's type (`bits: T::Bits`). Then
  `#[derive(Variant)]` picks `Bits` from the enum's number of variants.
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
`crates/native` `lower.rs`; L)
- The codebase review of November 2026 scanned these (repeated code, function lengths, markers,
  panics on input) but did not read their bodies, about 30,000 lines. Read them crate by crate
  for duplication, dead paths and limits missing from this list; fix what is small, and add the
  rest here as packages.

**P29. The allocator in scope, what is left** (`mods/alloc`, `crates/sema`, `crates/mir`, the
runners; M each)
- `Scratch` in debug builds: poison reset memory and report each scope's high-water mark
  (`stdlib.md`: Scratch arenas).
- Running out of room: growth traps today (`alloc.oom.1`); in freestanding profiles it should fail
  with `OutOfMemory` to the caller (`freestanding.md`).
- A bound for "holds no borrow", so `Scratch::scope` can return a value made outside the arena.
- A trait's handler from outside a `with Alloc` block (E0613) allowed when its trait promises not
  to keep what it is given (a marker trait).
- An arena that grows its last allocation in place, rather than copying it (`__heap_realloc`
  always moves).
- The header: in a program that installs an allocator anywhere, every allocation carries one,
  the default's included; a table of the arenas' address ranges would spare the default ones.
- The interpreters ask allocators for 8 bytes an element, not the elements' sizes.
- Decisions to revisit:
  - In a `with Alloc` block, every place borrowed `&mut` whose type may own heap memory holds
    the allocator's loan, not only types like `Vec<String>`: a call given `&mut v` of a
    `Vec<int>` could replace it with arena memory (`*v = Vec::new()`). So pushing onto an outer
    `Vec<int>` in the block is allowed, but the `Vec` then cannot outlive the arena, and a place
    the caller lent cannot be changed there at all (E0317).
  - `Scratch::scope` gives nothing back (a generic result could borrow the arena, and no bound
    says it does not): a frame's results leave through what its closure captures, changed
    outside its `with Alloc` block.
  - `mods/alloc` is not run by the reference interpreter, which has no raw pointers
    (`core::ptr`); giving it them would let it cross-check the arena.
  - While an allocator's own `alloc` or `free` runs, the default allocator is in scope
    (`alloc.self.1`), not the one below it in the stack: popping and re-pushing breaks when the
    buffer's allocator is not the innermost one.

**P30. Exact decimal literals, `f16` and `bf16`** (`crates/sema`, `crates/mir`, the runners; L)
- A decimal literal coerces to `Fixed<S>` exactly, or is an error (`numerics.md`: Exact literals).
- `f16` and `bf16` as built-in floats, with conversions, on every runner.

**P31. Arbitrary integer widths** (`crates/sema`, `crates/mir`, the runners; L)
- `uN` and `iN` (`numerics.md`): stored in the next standard size, packed to their bits only in a
  `#[repr(packed)]` struct, with overflow traps at the width, and a lint for an odd width outside
  a packed struct.

**P34. Traps unwind only in isolated scopes** (`crates/native`, `crates/wasm`, `crates/rt`; L)
- Today every internal call returns a status that its caller checks and passes on
  (`crates/native/src/lower.rs`), so every call pays a branch. `mir.md` decides instead:
  - ordinary code has no landing pads, and a trap there ends the process;
  - inside `scope(…, isolate: true)`, a trap unwinds through tables, with exnref on WASM,
    running drops and `abandon`.
- Add a benchmark that guards the cost of isolated scopes.
- Keep traps at the C ABI as they are now (`ffi.export.3`).

**P36. The reference interpreter's own type inference** (`crates/refinterp`; L, in stages)
- Written from the reference's typing rules, not taken from `sema` (the reference interpreter
  stays independent), so that it checks the checker too. One commit per stage:
  1. Literals and collection literals typed locally, from expected types and later uses
     (`let x = 250; let y: u8 = x;` makes `250` a `u8`), from every context, not only a
     `let`'s type, a parameter or a result.
  2. Associated types and error sets resolved from the impls (`I::Fails`), so `?` on a call
     whose errors turn out to be `!` takes apart its `Option`.
  3. Trait selection by type: a trait's function without `self` by the expected type
     (`Zero::zero()`), impls of one trait for different arguments of a generic type told apart,
     and a bound trait's method preferred over an inherent one of the same name in generic code;
     then the conformance suite's avoidance of these ends.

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

**P47. Distributed programs, v0** ([Staging: distributed programs](#staging-distributed-programs);
XL): the decisions are in [`distribution.md`: v0](distribution.md#v0-the-decisions), and the work
is P88 to P91.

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

**P53. The semantic diff** and per-definition content hashes, which give structured storage's
benefits over plain text files ([`semantic-vcs.md`](semantic-vcs.md); L).

**P54. The generated Rust bridge** (a Moddil mod as a Rust crate, and Rust crates read from
rustdoc's JSON) and **`moddil migrate rust`**
([`interop.md`: Rust: the generated bridge](interop.md#rust-the-generated-bridge),
[`adoption.md`: Adopting inside existing codebases](adoption.md#adopting-inside-existing-codebases); XL).

**P55. The mechanised core model** in Lean ([`model/`](../model/README.md)), from which the
reference's core rules are generated and against which the reference interpreter is validated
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
- Exact decimal unit literals for `Fixed` (`101.2550[USD]`, P30): a `Fixed` takes its unit by
  `with_unit` today.
- Exchange rates (`Fixed<6>[EUR/USD] * Fixed<4>[USD]`): a `Fixed` `*` across scales as an
  operator (`Fixed::mul_exact` gives `Fixed<{S + T}>` now), and generic `Mul`/`Div` on
  quantities whose base is not a number.
- Unit packs' preludes (`use moddil::units::si::prelude::*`).
- Impls on quantity types.
- A dimension bound on a unit parameter (`fn f<U: Length>`).
- `parse_quantity` of `f32`, the sized integers and `Fixed`; the unit name in plain `{x}`.
- The reference interpreter gives a sum the unit a type wants only at a `let`; elsewhere it adds in
  the finer unit and converts after, which a float may round differently from compiled code.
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

**P63. Linear types** ([`resources.md`](resources.md); XL): the decisions are in
[`resources.md`: v1](resources.md#v1-the-decisions), and the work is P94 to P97.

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
prelude's `Secret` and P74 make using it safe, P75 is its first large consumer (Hashiverse needs it).

**P71. Linking a real C library** (`crates/project`, `crates/ffi`, `crates/moddil` link; M).
`moddil.toml` has only `[c] sources/include/defines/libs`, C sources compiled by the system's
compiler: a CMake project with assembly, as aws-lc and BoringSSL are, can be neither built nor
linked by a mod. Needed: `[c] lib_dirs` and `static_libs` (a prebuilt `.a`/`.lib`) and
`pkg_config`; a `[c.cmake]` step (a source directory and its options, built once into the cache,
as `[c] sources` are), with the shared library the JIT and the MIR interpreter load made from the
static one; a test with a small CMake library called from a mod. Open, to decide when it is
built: how a library's source reaches builds (fetched by URL and pinned by hash into the cache,
vendored in the repository, or installed on the system).

**P72. `moddil/crypto` over aws-lc** (`mods/crypto`; L). aws-lc: FIPS 140-3 validated, BoringSSL's
API, and the post-quantum ML-KEM and ML-DSA already in it. A typed Moddil API over it: hashes
(SHA-2, SHA-3), HMAC, HKDF, AEADs (AES-GCM, ChaCha20-Poly1305), X25519, Ed25519, ECDSA (P-256,
P-384), RSA (verifying, and for interop), ML-KEM-768 and ML-DSA-65; keys are owned handles freed by
`Drop`, private key material held as `Secret` handles (`secret.1`) and cleaned with
`OPENSSL_cleanse` (a `Zeroize` impl over it), errors are `fail(CryptoError)`, never C status codes, buffers are slices. Tested against
Wycheproof's and NIST's vectors. The pure-Moddil SHA-2 and BLAKE3 stay as `crypto::portable`, for
WASM and the reference interpreter. First without assembly (portable C: no NASM or Go here), then
with it, then its FIPS build (which needs Go) with its own self-tests, each a step of this item.
Needs P71.

**P74. A real CSPRNG** (`crates/os`, `mods/rand`, `mods/runtime`; M). `moddil_os::random()` is
SipHash over a counter, `Rand` has no byte fill, and `below` has modulo bias. The `Entropy` root
reads the OS's CSPRNG (`getrandom`, `BCryptGenRandom`, `crypto.getRandomValues` on WASM, or
aws-lc's `RAND_bytes` once P72 is in); `Rand` gains `fill(&mut [u8])`; `below` samples by
rejection; simulations get a seeded ChaCha20 stream ([`determinism.md`](determinism.md)).

**P75. TLS** (`mods/net`, `mods/crypto`; L). TLS 1.3 from aws-lc's libssl over memory BIOs, so
Moddil keeps doing the IO: a `TlsConn` wraps a `net::Conn`, its handshake and records suspending
as Moddil tasks; certificates verified against the OS's roots; the hybrid post-quantum key
exchange (X25519MLKEM768) by default; `https` in the `http` client and server. Needs P72.

**P76. The `ffi` capability and its audit** (`crates/project`, supply chain; M). Only `unsafe` is
checked today; [`interop.md`](interop.md) requires `ffi`, apart from it, shown in signatures, in
`moddil audit` and in diffs, with each mod's C libraries, their versions and hashes, in the
lockfile.

**P77. Crypto in the browser** (`crates/wasm`, `mods/crypto`; M). WebCrypto through the host, its
promises suspending as tasks, for what it has (SHA-2, HMAC, HKDF, AES-GCM, ECDSA, Ed25519, X25519),
and `crypto::portable` for the rest; aws-lc itself in WASM waits for C on WASM (P57).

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
- A `Writer` that is linear once P63 builds linear types, so one not closed is an error; and
  `test "…" with FsRoot` (`security.md`), a test that declares the real file system.

**P88. The distributed example** (`examples/`; M): a client, an API and a worker as components,
its tests run in CI under every topology mode.

**P89. Evolving a contract compatibly** (`mods/serde`, `crates/sema`; M): `moddil/serde` decoding
an absent member as `None` for an `Option` field, or as a field's default, so a field can be
added without breaking a component's contract (`dist.contract.1`); and a field marked deprecated,
still sent, before it is removed.

**P90. Retry policies in the topology, and cancellation over HTTP** (`crates/project`,
`crates/moddil`, `mods/remote`, `mods/net`; M): a topology's default deadline and retries for each
component's calls (`dist.retry.1` takes them only at the call), passed to the program as
`remote::link` reads its peers; and a caller cancelled before its deadline cancelling the
operation over HTTP, as the deadline does (`dist.deadline.1`), through the connection's closing.

**P91. Trust, checked** (`crates/sema`, `crates/refinterp`, `mods/remote`; M): an operation a
`client` or `peer` component calls taking a value it has not been given as `Untrusted` (or as a
refined type, which decoding checks) is an error (`dist.trust.1`); and `Untrusted<T>` and
`Secret<T>` decoding for any `Deserialize` `T`, not only `String`, once the
reference interpreter binds an impl's type parameters in a function with no `self`.

**P94. Linear structs and consumption** ([`resources.md`: v1](resources.md#v1-the-decisions);
`crates/sema`, `crates/mir`, `crates/refinterp`; L): `linear struct`, linearity held
structurally, and the ownership check that each linear value is consumed on every path, the
cancellation path of each suspension point included; no `Copy`, `Clone`, `Drop` or `dyn`.

**P95. Linear values in generic code** (`crates/mir`, `crates/sema`; L): "may drop `T`" inferred
per generic function and type, as `dyn` arguments are, so `Vec<Txn>` and `txn.to_rc()` are errors
and `Option<Txn>` is not; closures capturing linear values.

**P96. `abandon`** (the prelude, `crates/sema`, `crates/mir`, `crates/refinterp`; M): the `Abandon`
trait, required of a `linear struct` and checked like `Drop`, and the trap cleanup of an isolated
scope calling it on every runtime.

**P97. Suppressed errors** (the prelude, `crates/mir`, the runtimes, `crates/refinterp`; L): an
`Error` trait with `suppressed()`, and an `errdefer`'s own error attached to the primary error
through its trace (D10), on every runtime, where today it is discarded.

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
  strings are byte by byte in Moddil, so slower in the interpreters.
- `crypto` is not constant-time: P72 replaces it with aws-lc, keeping it as `crypto::portable`.
- A trap in a Moddil function called through a `fn` value ends the process natively (it runs
  through its C-ABI wrapper), while the MIR interpreter traps as for any call.
- AArch64's rule that a struct is not split between registers and the stack holds only as far as
  Cranelift assigns registers; the tests stay within them.
- `panic`: only bugs trap (`unreachable`, `todo`, `assert`, `?!`), by design so far.

## Staging: distributed programs

| Stage | Delivers |
|---|---|
| **v0** | Layer A: components and placement, the `Remote` effect over in-process, HTTP and simulated handlers, generated contracts checked against the recorded ones, deadlines and retries, `Untrusted` and `Secret`, a minimal topology file (P88 to P91) |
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
