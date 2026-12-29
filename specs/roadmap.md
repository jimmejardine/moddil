# Roadmap

The single place for planning: one numbered list of the work on the horizon. Decisions live in
each area's document ([index](README.md)); what was built is in the git history, the reference
(`reference/2027/`) and the crates' READMEs.

## How work is built

- In vertical slices, each running end to end (grammar, checker, MIR, every runner) before the
  next, and landing with its reference paragraphs and conformance tests
  ([`definition.md`: Written with the compiler](definition.md#written-with-the-compiler)).
- Each item below is numbered; the numbers are names, not an order. Sizes: **S** an hour or less,
  **M** a few hours, **L** a day or more, **XL** several L packages, built in stages. An S, M or L
  item is a package an agent can finish in one go, in a small set of crates, needing no decision
  first, and ending with conformance tests on every runner. Items are independent unless one
  says otherwise.
- When an item is done, remove it; when part of one is, remove that part. A part left for later
  goes into its item, or becomes a new one.
- Earlier work was built as milestones: M0 to M2 (the front end and both interpreters, the
  native and WASM backends, the first mods and the GPU path) and M3's first slices (M3a to M3c:
  the C ABI and the first Python bindings). Other documents name those slices.

## On the horizon

Python teams and backend teams come before the browser
([`adoption.md`: First audiences](adoption.md#first-audiences)).

**P21. GPU kernels** (`crates/gpu`, `mods/gpu`, `core::gpu`; L)
- `dyn` in a kernel. A decision first: [`mir.md`](mir.md) has a kernel's body with no `dyn` and
  [`accelerators.md`](accelerators.md) has kernel code always specialised to concrete types.
  If it is allowed: is a `dyn` call a tag and a switch over every impl of the trait the program
  links (a GPU has no function pointers, so a kernel's code would depend on other mods' impls);
  is it only `&dyn Trait` of a value the kernel has, or also a `&dyn` or `Box<dyn>` in the
  parameters (its vtable's address made a tag, its value a buffer sized per launch); or is only
  a call the compiler resolves accepted, the rest E0221.
- Text in a kernel. A decision first, the specs having nothing on text on a device: which text
  (literals and a `&str` the parameters borrow, which can cross as a slice does, or `String`
  too, an enum of inline bytes or a `Buf`); where a literal's bytes are (constants in the
  kernel's code, or a buffer the host fills); what a kernel may do with it (reading only, with
  `fmt` and all that allocates refused; `chars()` needs the `&mut` below); and what it is for,
  a trap's message being fixed at its site.
- `&mut` in a kernel beyond its tile (E0221 today, a borrow being lowered as a copy), and so
  `for` loops, iterators and `FnMut` closures: copy in and out, or pointer parameters.
- Enums in a kernel's parameters and in a `Vec`'s elements (`Option<f32>`); more than four
  `Vec`s, slices and `Box`es (limits asked of the adapter, or packing); memory that stays on
  the device (`Buffer<T, dev>`), each launch copying its `Vec`s today.
- A `Vec`'s memory crosses by its address in the parameters' bytes and a comment heading the
  kernel's WGSL, so a `Gpu` handler must pass the bytes to `start` while the parameters are
  borrowed; the other way is a `memory` argument through `Gpu::run` and `start`.
- Untested: `i8`, `i16` and `u16` fields of the parameters; a `for` loop's failure on a GPU
  before it was refused. Not measured: how much lowering a tracked function per call site grows
  a kernel's WGSL.
- `s.launch`, further: a `Task` to join, and a device as an argument (`s.launch(g0, …)`). It is
  `Scope::launch` in the prelude over `core::gpu`; as a trait's method it would need a decision:
  may a trait's method list a handler effect (`with Gpu, spawn`), reversing `eff.method.1` and
  "captured when the handler is built" ([`effects-and-capabilities.md`](effects-and-capabilities.md),
  which rejects "meeting a value's needs where it is called")? If so: is the trait still usable
  as `dyn` and as an effect; what a `&dyn Trait` or `T: Trait` call needs; may an impl list
  fewer effects; do anonymous impls and closures made into the trait carry them; and what
  becomes of E0603 and E0604.
- Untested: a launch cancelled while the GPU runs it (the release before its completion); a
  built program's trap note (seen by hand). Not run: a hardware GPU (the tests use Chrome's
  software adapter), macOS, Linux.
- A program that only shows its frames checks for traps every 30th dispatch, now a readback
  of one word per tile.

**P22. C interop, the next steps** (`crates/interp`; M)
- On the MIR interpreter, a `Vec`'s or a `Box`'s values keeping their address when it is moved,
  as in native code: a value C was given a pointer to is kept as its bytes only where it is
  (`Value::Pinned`, which no value read from a place is), so a move reads them back.
- A trap in a callback during compile-time evaluation, and in a `moddil test` run, which ends
  with the trap (as natively) without saying which test it was in.

**P23. Documentation tooling** (`crates/syntax`, `crates/sema`, `crates/moddil`; L)
- `moddil doc`'s pages as the site's fragments (`web.md`: Astro includes them): today it writes
  Markdown, a file a module, each public item's declaration and doc, and on the root page the mod's
  capabilities and C code parts; linking a `[[path]]` to its page, the generated sections `docs.md`
  lists (effects, error set, contracts, tests), and groups and required overviews (`docs.md`).
- Snapshot-style expected output (`testing.md`).

**P26. A line-by-line review of the checkers and the native lowering** (`crates/sema` `check/`,
`crates/native` `lower/`; L)
- The codebase review of November 2026 scanned these (repeated code, function lengths, markers,
  panics on input) but did not read their bodies, about 20,000 lines. Read them crate by crate
  for duplication, dead paths and limits missing from this list; fix what is small, and add the
  rest here as packages.

**P29. Running out of memory, what is left** (the prelude, `mods/collections`, `crates/sema`; M)
`try_` forms fail with `OutOfMemory` where an allocator has no room (`alloc.try.1`): the
prelude's, the `core` mod's maps' and those of `mods/collections` but the ones below, and
`mods/alloc` has a bounded arena. Left:
- `try_` forms for the persistent collections of `mods/collections` other than the list
  (`PersistentVec`, `PersistentMap`, `PersistentSet`, `PersistentTreeMap`, `PersistentTreeSet`:
  each update makes several nodes, and one that fails is to free those it made), and for
  `fmt"…"` itself (`s.try_write(&x)` writes one value; a literal makes a `String` first).
- In freestanding profiles, of which none is built, allocation is to fail by default rather
  than trap (`freestanding.md`): what a plain `push` means there, and how a function says it
  allocates, is not decided.

**P112. What a call costs, what is left** (`crates/native`, `crates/rt`; S). A call counts
its depth inline in a word of the task's, a trap's call sites are read from the frames, a
function that cannot fail returns no status, and gdb stopped at a trap in a release build
shows the statement that failed. Left:
- a throw's runtime call (`moddil_rt_throw`) has its function's line where several statements
  reach it, and a closure's code has no line rows; a debugger stops at a trap only where a
  breakpoint is set (`moddil_rt_trap`), which a gdb or lldb init file could set;
- not looked at: lldb and macOS's Mach-O through `dsymutil` (the same lines are kept); Windows
  has no line table until there is a PDB, and the lines are then kept for COFF too; CI's Linux
  runner skips the gdb test where gdb is not installed;
- not run: AArch64 on Linux (the block's register is `x21`; WSL has no emulator or target
  for it). macOS's CI runs it on AArch64.

The parallel runtime is P38's stages, with P41's benchmarks as each lands (`runtime.md`).

**P38. The parallel runtime** (`crates/rt`, `crates/sched`, `crates/native`; L, with
P41's tests). In stages, each a commit with P41's suite green:
1. (Tasks at once, as coroutines on a worker for each turn, and biased counting with each task's
   merge queue, are built: `crates/rt/src/turns.rs`, `baton.rs`, `deferred.rs`.) Under the
   parallel runtime the running task's number is a call (`moddil_rt_task_id`, a thread-local,
   1.6 ns), two to an `Rc`'s share and drop (55-70 ns). From the task's stack (stacks reserved
   aligned, the task's context at the base) it would be a mask and a load, but C calls Moddil
   functions on stacks of its own (`fn` pointers, `#[export]`), where the mask finds no context:
   each C entry would first have to move to a task's stack, or say on a word that it has not.
3. (A queue a worker, `crossbeam-deque`, with stealing, workers asleep woken one at a time, a
   task given its turn on a worker queued on that worker, and workers that file and resume tasks
   without the run's lock, are built.) The run's one lock, which holds the scheduler and the
   turns, is taken twice a block and wake (where the task waits, and where it resumes) and once
   by the task that wakes it. A task that wakes another and runs on wakes a sleeping worker for
   it each time (one that suspends or ends hands it to its own worker, with no wake): a switch
   between two tasks through rendezvous channels costs about 2 µs under `parallel` against
   0.9 µs under `sim`. A worker looking a few tens of microseconds longer before it sleeps was
   measured, one at a time an executor, and gained nothing here (`ci.py bench`, 32 cores).
6. (Reactors are built: `crates/os` waits in epoll, kqueue or IOCP (`mio`), and under the
   parallel runtime there is the run's and one for each worker of the default executor,
   `crates/rt/src/reactor.rs`; on Linux a worker's is an `io_uring`, which is handed its
   connections' reads and writes in one call.) Still:
   - The run's reactor waits for readiness, so the deterministic runtime and the interpreter
     make a call for each read and each write. A ring there that was handed each write at once
     was slower (12k to 14k round trips a second against 13k to 18k in WSL); one that is handed
     them when the scheduler next waits needs a bound on how long a write waits for a task that
     computes on, and that runtime has no slices.
   - A ring receives into 4 KiB of the connection's own, and reads on with a call each when
     that fills. Not used: buffers the kernel picks, receives and accepts that stay asked for,
     sends without a copy, and a wake from ring to ring in place of a byte through a socket.
   - A connection stays with the reactor it was made on: a task moved by stealing does not
     register it again, and the bytes for a task whose reactor's worker is busy wait for that
     worker's next look (61 tasks, or a slice) though another worker is asleep.
   - The workers of the other executors have no reactor, and a connection made before the
     default executor's workers start (in `main`, before its first spawn) stays with the run's.
   - Two tasks answering each other on two connections wake each other's worker through the
     OS each way: one connection's round trips are slower under `parallel` than under `sim`
     (5k against 13k a second in WSL), and only many connections gain.
7. (NUMA nodes' cores, from Linux's sysfs and Windows' `GetLogicalProcessorInformationEx`, and an
   executor made for a node placed on its cores, are built: `crates/rt/src/numa.rs`; tested on
   one node only.) Still: node-local allocator arenas.
8. (The task tree, `moddil/runtime`'s `Introspect::tasks`, is built: each task's scope,
   executor, and what it waits for and how long, as values; a deadlock's trap reports it, with
   the ring of tasks waiting for each other.) Still: spans for scopes and tasks; a ring through
   a channel, whose ends' tasks nothing records.

WASM stays single-threaded; Web Workers come later.

**P39. Live update, the MVP** (`crates/native`, `crates/moddil`; L)
- The first step of `build-times.md`'s staging: an indirection table in native debug builds,
  `moddil run --watch`, swaps of changed bodies at suspension points. Its later steps follow as
  packages of their own.

**P41. Benchmarking the parallel runtime on a large machine** (`crates/native/benches/runtime`,
`tools/ci.py`; M): `ci.py scaling`'s curves to 128 cores, beside the ceilings `ci.py bench` holds
in CI. ("a contended lock" and "an rc shared across tasks" spawn 4 tasks, so past 4 workers
their curves show only what idle workers cost.)

**P42. The Hashiverse CLI/native client**, phase A, through the C ABI
([`examples/hashiverse.md`](examples/hashiverse.md); XL).

The LLVM backend lowers from MIR, not from the Cranelift IR
([`compiler.md`: Backends](compiler.md#backends)). What a backend must know about Moddil is
in `crates/mir` (an instance's body, its calls, drops, glue and data); P116 and P117
are what is left of it before LLVM selects instructions and no more:

**P120. Building for another target** (`crates/moddil`, `crates/ffi`, `crates/native`,
`crates/project`; L; [`targets.md`](targets.md)). A build takes a target's description
(`moddil_layout::TargetSpec`, `moddil build --target`), and one that is not the host's is refused
by name. A cross build needs:
- the runtime library a target (`moddil-rt-main` built for it, found by its triple), and a C
  compiler, sysroot and linker a target (where `host_only` refuses today, in `ffi` and
  `link.rs`); Cranelift built with every architecture; a const's value a target (P98);
  `moddil fetch` and the manifest's checks taking a target; a Python of the target's for wheels;
- processor levels (`+v3`, `+v4`: Cranelift has the presets, C needs its flag) and
  `#[multiversion]`; `+native` for CMake parts and for C that MSVC compiles;
- `--wasm` as a target's name; `linux-x86_64` as `targets.md` means it (static, no libc: the
  name gives the host's glibc or musl today);
- not run: the AArch64 baselines (ARMv8.0; `apple-m1` on macOS).

**P116. Instance MIR, what is left** (`crates/mir`, `crates/native`, `crates/gpu`; L). A runner
lowers an instance's body in its own types (`Mono::code`), with its calls resolved, its drops
elaborated, glue as bodies, `select` a terminator and data as bytes (`moddil_layout::Data`). A
second lowering would still work out for itself:
- what to compile: the lowering finds instances as it lowers, where it could go down the
  collector's list (`moddil_mir::collect_for`, which a debug build checks is the set it
  declares): the frozen values the list asks for are then computed twice. The GPU backend
  keeps its own walk, whose key has a slice's capacity;
- task trampolines, C wrappers and `c_drop` wrappers, written in Cranelift IR by hand and
  unnamed: a `Code` each, whose body says it is called in the platform's C convention, with
  its result and its error written where it is told;
- frozen consts, static slots, the site tables and the unwind table, which are `Data` but
  built in `crates/native`;
- whether a body can trap, suspend or unwind (`Body::can_fail`, `address_taken`,
  `used_whole` and `Mono::mask_lanes` are there);
- a variable's location for debug info (a body has its scopes and each local's span; the
  DWARF writer emits lines only);
- layouts as a table a body, not a lookup by type on each use;
- the validator's `DropInit` following a move out of an array's element, and unwinding out
  of a part's drop;
- drop glue for a slice behind a wide pointer, which the lowering refuses;
- an error set's member aligned to 16 is read at an address that is 8 past a multiple of 16
  through loads marked aligned: not run on AArch64.

**P117. How LLVM's code unwinds** (`crates/rt`; a decision, then M). The unwinder
(`rt/src/unwind.rs`) reads Cranelift's call-site records and lands with the `tail` convention's
payload registers and nothing but the stack and frame pointers restored; LLVM's API gives no
such records and keeps values in callee-saved registers across an `invoke`. Decided: LLVM emits
`invoke` and `landingpad`, and the unwinder's table is read from the object's `.eh_frame` and
LSDA after code generation, so one unwinder serves both backends and works on a task's stack.
A spike on each OS comes first, with P43's LLVM: MSVC has no `.eh_frame` (funclets, or statuses
returned there, are its options). `throw` and the catching shims go behind one interface in the
runtime. LLVM's code keeps the conventions the Cranelift lowering has
(`crates/native/README.md`): the task's block in its register (`r15`, `x21`), frame pointers,
the depth saved at entry and stored at each landing pad, the frame pointer stored before a
runtime or C call, and each counted call's return address in the table; a call LLVM inlines
has no return address of its own, so a trap's sites need its inlining records.

**P122. What the benchmarks found, what is left** (`crates/interp`, `crates/rt`; M each).
From `ci.py bench`'s tables (`crates/native/benches`):
- the MIR interpreter takes 140 to 1,000 times the compiled code (370 the geometric mean of
  the kernels). A profile (`samply`, with the linker's map for names) now shows no one cost:
  a statement's operands are found by matching on the MIR each time, a struct or an array
  read is copied whole out of its place (a `Value` is a tree), each call makes a `Vec` of
  its frame's locals, and the pending destructors are asked about before every statement.
  Next is a form of a body decoded once (operands as slots, a place's steps laid out);
- "a box's allocation and free" costs 60 to 77 ns run alone and 246 in a whole run of the
  table on Windows, past its ceiling of 220 there (not on GitHub's runner). No one benchmark
  before it does it: after any one it costs 76 to 110 (`-- "an rc|a box"` runs the two), after
  three 119, and the runtime keeps only a count of the allocations, so it is the process's heap
  as the runs before left it. Each benchmark in a process of its own, or the heap looked into.

**P43. The LLVM release backend**, beside Cranelift for release builds (XL), lowering from
instance MIR (P116; it needs P116 and P117); on one pinned LLVM major version, upgraded about
once a year in one change ([`compiler.md`: Backends](compiler.md#backends)).
- `crates/llvm`, behind a feature of `moddil` that is off by default, with a pinned prebuilt
  LLVM an OS that CI caches: building and checking the compiler without it stays as fast.
- A release profile in place of `--release`'s flag: optimisation levels, unused code dropped
  by the linker on ELF and Mach-O too, stripping; `--lib` and `--wheel` in release; a linker
  that ships with `moddil` (a release link asks `rustc` for its `rust-lld`); the runtime
  library built optimised whatever the compiler's own profile.
- What a runtime function is (never returns, cold, pure, a result nothing aliases) beside its
  signature in `runtime_fns!`, and `memmove`, `fmod` and `i128` as LLVM's own.
- The symbols a program and the runtime share, named in one place, with a version `main`
  checks (`MODDIL_RT_LIB` can name a stale runtime).
- Instances lowered on several threads: nothing in the compiler is parallel, and LLVM's time
  will be most of a release build's.
- A conformance runner, and P108's differential half before it.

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
per-switch cost measured on the game client; then a task's shadow stacks growable on WASM, in
place of today's fixed ones (4 MiB and 256 KiB, pooled) ([`compiler.md`](compiler.md); L).

**P52. moddil.com** with the playground, once `/play` runs real programs: Cloudflare Pages, with
Astro (Starlight) for the site and, after P23, `moddil doc`'s API pages and checked code blocks
([`web.md`: Hosting](web.md#hosting); L). The compiler's download for the playground (estimated
in the tens of MB) and its compile speed in the browser are measured against
[`toolchain.md`](toolchain.md#playground-learning-without-a-repl)'s budget.

**P53. The semantic diff** (with each mod's capability changes, which `moddil audit` already
reports against the lockfile, `mod.caps.2`) and per-definition content hashes, which give
structured storage's benefits over plain text files ([`semantic-vcs.md`](semantic-vcs.md); L).

**P54. The generated Rust bridge** (a Moddil mod as a Rust crate, and Rust crates read from
rustdoc's JSON) and **`moddil migrate rust`**
([`interop.md`: Rust: the generated bridge](interop.md#rust-the-generated-bridge),
[`adoption.md`: Adopting inside existing codebases](adoption.md#adopting-inside-existing-codebases); XL).

**P55. The mechanised core model** in Lean ([`model/`](../model/README.md)), from which the
reference's core rules are generated and against which the conformance suite's core tests are validated
([`definition.md`](definition.md); XL).

**P56. Packaging** (XL): registry dependencies (`moddil.lock` exists; P76 extends it), profiles,
targets beyond `when."<pred>".dependencies`, executables with dependencies of their own, `mod name;`
with a generating attribute, and `String`, `Vec` and `core` as `moddil/core-*` mods.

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

**P60. `moddil bench`**, with budgets that fail CI, as `ci.py bench` already does for the runtime's
own benchmarks (`crates/native/benches/runtime/budgets.toml`); the HFT hot path's latency is
measured that way, not checked by the compiler
([`examples/hft-platform.md`](examples/hft-platform.md); L).

**P61. Units, what is left** ([`units.md`](units.md); `crates/sema`, the runners, `mods/units`; M
each)
- Units in wire contracts across tiers (`units.md`: Across tiers), with P65's data contracts:
  serde writes a quantity as its number today.
- Impls of one trait on quantity types that differ only in their unit (`impl T for f64[m]` and
  `for f64[cm]`): units are erased, so generic code is compiled once for both today, and E0406
  refuses them (`unit.impl.1`).
- Hashiverse's durations and sizes (`500[ms]`, `64[MiB]`) as quantities.

**P62. `Simd`** ([`performance.md`](performance.md); XL), beyond `reference/2027/simd.md`:
- A `Mask` parameter or result in vector registers: one crosses a call as a byte a lane,
  which the caller narrows to and the callee widens from.
- Vector integer `/` and `%` (neither x64 nor WASM divides integer lanes: through `f64`
  lanes, exact for 32-bit integers), a checked `*` of 64-bit lanes, and lanes past the last
  whole 128 bits, all lane by lane today.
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

Cryptography comes from an audited C library, aws-lc, through the C ABI, not rewritten in
Moddil, so Moddil inherits its audits and security fixes; the prelude's `Secret` and the OS's
CSPRNG (`Entropy`) make using it safe; TLS (`net::tls`, which Hashiverse needs) is its first large consumer.

**P110. TLS, further** (`mods/net`, `mods/aws-lc`; M). `net::tls` is TLS 1.3 only, as a client
or a server with one certificate:
- the OS's trusted roots are loaded into each connection's context: once a process, shared;
- client certificates (mutual TLS), session resumption, ALPN (for HTTP/2), and TLS 1.2 for
  servers that lack 1.3;
- `https` as WASM, through the host's `fetch`: making a `TlsConn` there fails.

**P76. The lockfile, further** (`crates/project`, `crates/moddil`; M): `moddil.lock` records each
mod's capabilities, C code and tree hash, and `moddil audit` flags a new capability or C code
(`mod.caps.2`), but nothing checks a build against it: a build whose mod's tree or C code differs
from the lock should say so, and the lockfile should take git dependencies' commits and signing
keys once mods come from git (`packages-and-supply-chain.md`: Lockfile and vendoring).

**P78. `#[constant_time]`** (`crates/mir`; L): the compiler check [`security.md`](security.md)
specifies, for the Moddil code around the C calls that handles secrets (comparisons, encodings,
padding).

**P79. A file operation cancelled, what is left** (`crates/os`, `crates/rt`, `mods/sim`; M)
- A call on the blocking executor is not interrupted (`os.file.cancel.3`): every file call on
  macOS and FreeBSD (a read of a pipe there ends only with its data), sync and open on Windows,
  the path functions everywhere, the run's own task and a task on an affine executor.
- `MemFs` is not a cancellation point; `SimDisk` does not model a cancelled write partly written.
- Untested: the position after a write cancelled partway on a file with a cursor; a write
  cancelled partway on Windows; a walk blocked in the kernel (its steps are fed and raced instead).
- Not run: macOS (CI's alone; `moddil-os`, `moddil-sched` and `moddil-rt` are checked for it),
  FreeBSD, OPFS and a browser.
- `a_task_writing_faster_than_its_peer_reads_waits_everywhere` hangs in WSL under plain `run`
  (`main/unsent`); not confirmed whether main does too.
- `cargo clippy --target aarch64-apple-darwin -p moddil-os` fails on dead code (`len`, `ptr`,
  `open`).

**P139. A `try` in a `defer` in a closure overflows the compiler's stack** (`crates/sema` or
`crates/mir`; S). `moddil check` of a closure holding
`defer { try { f()? } catch { _ => 0 }; }` does not return; the same in a function is fine.

**P98. Per-target code, further** (`crates/syntax`, `crates/mir`, `crates/interp`; M). A const's
value per target (it is the host's: a const block or item under `if const` evaluated once per
target the program is built for); `target.family`, `profile` and `Os::Wasi` beside `os` and
`arch`; `if const` on the target inside a template.

**P100. Compile-time configuration, what is left** (`crates/syntax`, `crates/sema`; M each).
`if const` chooses code, types and a module's items by the target and a mod's configuration
(`reference/2027/comptime.md`: `comptime.config.1` and after), each setting checked.
- `if const` around a struct's fields, an enum's variants and an impl's or a trait's members.
- A configuration's value as an expression (`config.PRECISION` as an `int`), and text values.
- Compile-time code that reads `target.debug` is run as a debug build's whatever is built: a
  program is checked as one, and whether a build is a debug one makes no setting.
- The language server finds a program's settings when it reads it: a condition added while
  editing is one after the next reload.
- Each setting's check parses once but collects and checks whole: sharing what the settings
  agree on (the mods no condition reaches) would make a program with many settings cheaper.

**P104. The prelude's base, once a machine** (`crates/sema` `collect/`, `crates/syntax`; L, a
decision first). A process parses the prelude and collects its items once (`Base`), which a
process that checks one program still pays whole: each `moddil` command and each of the CLI's
tests. Sharing it across processes needs a form of the base that can be stored and loaded
(and a place to keep it), or a collector fast enough not to need one. A program's tree is a
clone of the base (about 3 ms): sharing its parts instead means the tree's fields are read
through accessors.

**P107. Mutation testing of `sema` and MIR building** (`tools/`, `crates/sema`, `crates/mir`, the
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

**P108. A program fuzzer** (`crates/fuzz`, new; L), in Csmith and YARPGen's style
([`correctness.md`: Differential testing of the compiler](correctness.md#differential-testing-of-the-compiler)):
- Generated valid programs run on the MIR interpreter, native code and WASM (and LLVM, P43),
  which must give the same results; a trap the MIR interpreter's checker reports is a bug.
- Metamorphic rewrites, for the front end every runner shares: a call inlined, names changed,
  expressions wrapped in blocks, an `if` negated with its branches swapped, independent `let`s
  reordered; each must give the program's result.
- Any input, valid or not, must never make the compiler panic.
- Failures shrunk to a small program, which joins the conformance suite.

**P125. Attributes a derive reads, what is left** (`crates/sema`, `mods/serde`; M;
[`comptime.md`: Static reflection](comptime.md#static-reflection)). A derive function names the
attributes its template reads, each key with what it is written on and the type of its value:
a literal, a function with its signature, or a const (`comptime.derive.reads.1` to `.6`).
Left:
- A type as a value: a template has no way to use what `attr(…)` gives where a type or the
  start of a path is written. A trait's function (`int::default`) and a const of a type as
  values; effects other than `fail(E)` in a key's signature.
- A variant's number of fields in reflection, so `serde` writes a variant of one positional
  field as that value and not a list of one.
- `serde`: `f32` (the prelude has no `f64` to `f32` that may lose digits), and an enum with
  fields written under its variant's name, with no `tag` and no `untagged` (refused today).
- `if v.is(x) { } else { }` in a template still warns (W0201) for an enum of one variant; the
  error for a wrapper's bound names `__Args_f<…>` and not `f::Args`; the interpreter's own
  checks report a template's error once for each type.

**P126. Property tests, what is left** (`mods/prop`, `crates/sema`, `crates/moddil`; M;
[`correctness.md`: Property-based testing](correctness.md#property-based-testing-with-contracts-as-free-oracles)).
`property "…" for f (…) { }` runs on every runner by the mod `prop`: values made from types
(`#[derive(Arbitrary)]`, a refined parameter or field within its type), a failing value made
small, drawn again under `--hash-seed`, and with no block the function's own contracts. Left:
- values for floats, the sized integers but `u8`, arrays, maps and sets, `Result`, `Box` and
  `Rc`; an enum's variants and a refined field made smaller; generators chosen for a parameter
  (`#[prop(range = …)]`, a function);
- how many values, and the seed, from the command (`moddil test --cases n`); a failing value
  kept in the project and tried first in later runs;
- a failing property's report: the trap itself, with the parts of its `assert`, where it has
  only `Failed`'s text; the value left as `Debug` shows it;
- a property for every function with contracts, without one written
  ([`testing.md`](testing.md): Contracts as implicit tests), listed in the docs;

**P127. A model's states explored** (a mod `verify`; M;
[`correctness.md`: Bounded model checking](correctness.md#bounded-model-checking)). A library
first, with nothing of the compiler's: a state, its actions and what must hold in every state;
every state reached from the first, breadth first; the shortest run to a state that breaks the
rule, which a test replays; a bound on states. Harnesses over a program's own code
(`proof` blocks, task interleavings) come after it.

**P128. Simulation's faults, what is left** (`mods/sim`, `mods/net`; M;
[`determinism.md`: Deterministic simulation testing](determinism.md#deterministic-simulation-testing)).
`sim` drops a network's messages and partitions it; its disk loses what is not synced, tears
writes, lies about a sync, fills, and fails at its nth call; a node's clock is ahead or behind.
Left: a network's delay, duplicates and reordering; a clock that jumps; a node crashed and
restarted as one step (its tasks cancelled, its disk crashed, its connections gone); fault
points in a program's own code (`BUGGIFY`, an effect that does nothing in production); a
`SimDisk`'s directory renamed once a file in it is written, and its links.

**P129. A CLI's arguments from a struct** (a mod; M). `Args` gives the strings. A
derive that makes a struct's fields flags and positions (a `bool` a switch, an `Option` one
that may be left out, a default, an enum a subcommand), with `--help` from the doc comments and
errors that name the argument.

**P130. Checks a condition proves, what is left** (`crates/mir`; M;
[`performance.md`: Checks and their elision](performance.md#checks-and-their-elision)). A pass
on instance MIR removes the checks a function's own conditions prove, small tracked bodies of
the prelude are put into their callers first (a `Vec`'s index and `len`, a slice's iterator),
`moddil perf checks` lists the checks left and why, and `ci.py verify` runs the suite with the
proven checks kept. Left:
- a refinement's range (`u8 where self <= 100`) as a fact. A decision first: MIR holds a
  refined value as its base and puts it in its place before `refine.base.2`'s check, so a
  place of the type is not known to satisfy its predicate, and assuming so would prove the
  refinement's own check. MIR needs a mark where a value is validated (a conversion after the
  check, the unvalidated value in a place of the base), and a type for `self` in the
  predicate's body;
- the number types other than `int`: each type's bounds at the pass's uses of the least and
  greatest `int`, a `u64` constant above `int`'s greatest, and conversions as known calls;
- a `Vec`'s length after a write to an element or a call given the `Vec` by `&mut` alone
  (`while i < v.len() { v[i] = …; i += 1 }` keeps the step's overflow check);
- a user's function put into its caller (a debugger then needs inlining records), and a
  callee that can fail, loops or has cleanup; `to` folded in MIR (the back end lowers it in
  place, and "a hash over bytes" kept its cost);
- `perf checks` for a library's function no test reaches and for closures, and in the
  language server; `moddil explain` adds 1 to a line that is 1-based already;
- the pass's time, not profiled (about 2.7 ms of "sorting ints"' 19), and the inliner's
  (0.6 ms); "matching enums and options" was about 2% slower with inlining in a run side by
  side, the cause not found;
- `CLAUDE.md`'s steps before a commit do not name `verify`.

**P131. Tests that cannot have changed are not run** (`crates/moddil`, `crates/sema`; L; after
P104; [`testing.md`: Test impact and caching](testing.md#test-impact-and-caching),
[`build-times.md`: Cached builds](build-times.md#cached-builds)). The queries are a function
each and live in one process: every `moddil check` starts from nothing and `moddil test` runs
every test. A cache on disk of what a function's checking and a test's run depended on (the
bodies and signatures it reached, its seed, the runner), so a change to a body rechecks that
body and reruns the tests that reach it. In one process too, the functions whose effects are
inferred are checked by one query of the program (`settled`, `check/needs.rs`): a change to
one's body checks them all again, where a query a call graph's component would check its own.

**P132. Mods a program expects to find** (`mods/`; each M, one an agent;
[`stdlib.md`](stdlib.md), [`data.md`](data.md)):
- compression written in Moddil (deflate and gzip, then zstd; `examples/zlib` wraps C's), and
  `tar` and `zip` over it;
- `serde`'s other formats: TOML (the manifest's is parsed in Rust), CSV, CBOR;
- a terminal: its size, raw mode, keys and colours, and a text UI over it (the one UI library
  Moddil has: [`ui.md`](ui.md) leaves windows to the platform);
- images decoded and encoded (PNG, JPEG) into `gpu::Image`; a diff of two texts.

**P133. Tools a project expects to find** (`crates/moddil`, `editors/`; each M;
[`toolchain.md`](toolchain.md)):
- `moddil lint` and `moddil fix` ([Linter](toolchain.md#linter)); a profiler
  ([Profiler](toolchain.md#profiler));
- the toolchain's version in the manifest, fetched when it is not the one running, and
  `moddil update`;
- `moddil guide`: the language's rules and the prelude's surface as text sized for an agent's
  context, generated from the reference
  ([`agent-interface.md`: Solving the cold start](agent-interface.md#solving-the-cold-start));
- Zed, Neovim and Sublime Text beside VS Code, on the tree-sitter grammar and `moddil lsp`.

**P134. Tasks run together, what is left** (the prelude, `crates/sema`; M;
[`concurrency.md`](concurrency.md)). `all`, `race`, `first_ok`, `timeout` and `parallel_map`
are the prelude's. Left:
- `parallel_map` as the spec has it: a slice split in halves that workers steal, results
  written to their places (a task an item or `limit` tasks today, over a queue of indices);
  `parallel_map_all`, `parallel_for_each_mut`, `parallel_reduce` and `Split`; a `limit` on
  `race` and `first_ok`;
- what the library went around: an error of a set's member does not widen to the set where a
  value is expected (`Option<EA | EB>` takes no `EA`); a task cannot capture a loop body's
  local, a `Copy` one either (E0308); `first_ok` of closures that cannot fail still fails with
  `AllFailed<!>`; `int` has no `MAX`;
- `moddil test --seeds` with `--wasm` is refused, and whether a seed changes a run's order
  under `--runtime parallel` is not shown; a tie (a body ending at its limit, two racers at one
  instant) is either's, and not tested.

**P135. A refinement made by its base's trait, what is left** (`crates/sema`, `crates/mir`; M;
[`correctness.md`: Refinement types](correctness.md)). What a function of its base's trait
makes or changes of a refinement is checked where it is called (`refine.base.2`), but not:
- a result that holds a `Self` inside another type (`fn pair() -> Option<Self>`, a
  `Result<Self, E>`, a tuple, a `Vec<Self>`): the walk into the result is the type's, as drop
  glue's is;
- a `&mut self` function called through a `dyn` value (`let d: &mut dyn Tr = &mut pos;
  d.change()`): the call does not know the type; the vtable's slot for a refinement is then a
  body that calls the base's and asks.

**P136. Patterns that move, what is left** (`crates/sema`, `crates/mir`; M). A member's struct
pattern matches a set that names a closure's errors, and a part moved out of a member is
dropped once. Left:
- a `match` with two guarded arms that each bind by move is refused (E0306, "a temporary … is
  borrowed"), on a plain enum too: `E::A { who, why } if who > most => why, … E::B { left,
  right } if left.len() == 0 => right, …`. One such guard is accepted;
- a set that holds two instances of one generic type (`F::Fails | Wrapper<T>` where `F` fails
  with a `Wrapper<U>`): an instance's places find their member by its type, and `ErrorIs`
  tests the struct or enum alone. Not tested.

**P137. Lending iterators, what is left** (the prelude, `crates/sema`; M). `Lender`, `from self`
and `for` over a lender are built ([`stdlib.md`: Iteration](stdlib.md#iteration)). Left:
- lazy adaptors of a lender (`map`, `filter`), whose own `next` lends what the inner one lent;
- `&mut L` as a lender, so that `for x in &mut lender` leaves the lender to its owner;
- the prelude's own lenders: a reader's lines, a slice's `windows_mut`.

**P138. Generic associated types** (`crates/syntax`, `crates/sema`, `crates/mir`; L). `type Of<T>;`
in a trait, over types and consts, with bounds, defined by each impl and named `F::Of<int>`
([`types.md`: Generic associated types](types.md#generic-associated-types)): the trait solver's
projection, coherence, a trait with one not `dyn`-compatible, and `moddil doc`'s pages. No mod
needs one yet: build it when one does.

## Known limits, with no package yet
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
| **v1** | One binary per component, OCI images, Compose and Kubernetes adapters, skew checking against deployed contracts, the topology's keys for platforms, replicas and bound requirements |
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
