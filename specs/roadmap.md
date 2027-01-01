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

## Roadmap

**P21. GPU kernels** (`crates/gpu`, `mods/gpu`, `core::gpu`; L)
- `&mut` in a kernel, further: a borrow a function gives back (`iter_mut`, `as_mut`), one of a
  slice, and a slice of an array kept in a value (so a `for` over an array's elements).
- A memory in a variant of an enum of a kernel's parameters (`Option<Vec<f32>>`), and with it
  a `String` of them (whose text is also of an array's bytes); text in a `Vec`'s elements;
  memory that stays on the device (`Buffer<T, dev>`), each launch copying its `Vec`s today.
- Still not a kernel's: a method called on an error set (its `Display`).
- A denormal in a GPU's arithmetic may be taken as 0 (Chrome's software adapter does), so
  `ceil` or a comparison of one differs from the CPU's; only conversions to integers are exact
  (`gpu.int.1`). `Tile::set` outside the tile looks different on the two sides (read, not run).
- Untested: a shader the browser refuses falling back to the CPU (seen by hand); a small
  integer widened to `f32` without a `to`. Not measured: the size and compile time of a kernel
  with many conversions (about 2 s each on the software adapter), and what every failing
  function writing its error's type costs.
- Untested: `i8`, `i16` and `u16` fields of the parameters; a `for` loop's failure on a GPU
  before it was refused. Not measured: how much lowering a tracked function per call site grows
  a kernel's WGSL.
- `launch_in`, further: a `Task` to join, and a device as an argument
  (`launch_in(s, g0, …)`).
- Untested: a launch cancelled while the GPU runs it (the release before its completion); a
  built program's trap note (seen by hand). Not run: macOS, Linux.
- A program that only shows its frames checks for traps every 30th dispatch, now a readback
  of one word per tile.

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

**P29. Running out of memory, what is left** (the prelude, `mods/collections`, `mods/alloc`; M)
`try_` forms fail with `OutOfMemory` where an allocator has no room (`alloc.try.1`),
`#[no_alloc]` is checked (`alloc.none.1`), and a program whose manifest has
`alloc = "checked"` is held to the `try_` forms (`alloc.checked.1`). Left:
- `try_` forms for the persistent collections of `mods/collections` other than the list
  (`PersistentVec`, `PersistentMap`, `PersistentSet`, `PersistentTreeMap`, `PersistentTreeSet`:
  each update makes several nodes, and one that fails is to free those it made), and for
  `fmt"…"` itself (`s.try_write(&x)` writes one value; a literal makes a `String` first).
- `mods/alloc`'s `Arena` keeps its blocks in a `Vec` it grows with a plain `push`, and is made
  with `Vec::new()`: a checked program cannot install one yet.
- The freestanding profiles, of which none is built, are to hold code to these checks: the
  heap-less one and interrupt handlers to `#[no_alloc]` (`freestanding.md`).
- A dependency's own code is checked through the program's calls of it; a mod cannot yet say
  of itself that it is checked, for every program that uses it.

The parallel runtime is built (`runtime.md`); P41 has its benchmarks. WASM stays
single-threaded; Web Workers come later.

**P39. Live update, the MVP** (`crates/native`, `crates/moddil`; L)
- The first step of `build-times.md`'s staging: an indirection table in native debug builds,
  `moddil run --watch`, swaps of changed bodies at suspension points. Its later steps follow as
  packages of their own.

**P41. The parallel runtime on a large machine** (`crates/native/benches/runtime`,
`tools/ci.py`, `crates/rt`; M, on a machine with several NUMA nodes):
- `ci.py scaling`'s curves to 128 cores, beside the ceilings `ci.py bench` holds in CI. ("a
  contended lock" and "an rc shared across tasks" spawn 4 tasks, so past 4 workers their
  curves show only what idle workers cost.)
- An executor made for a NUMA node is placed on its cores (`crates/rt/src/numa.rs`), tested on
  one node only. Still: what its tasks allocate coming from that node's memory (node-local
  allocator arenas).
- Sends without a copy (`io_uring`'s `SEND_ZC`), past a size: to be measured on a machine
  with a network card, since through the loopback the kernel copies all the same.

**P42. The Hashiverse CLI/native client**, phase A, through the C ABI
([`examples/hashiverse.md`](examples/hashiverse.md); XL).

The LLVM backend lowers from MIR, not from the Cranelift IR
([`compiler.md`: Backends](compiler.md#backends)). What a backend must know about Moddil is
in `crates/mir` (an instance's body, its calls, drops, glue and data, the list of what to
compile and its shims), so that LLVM's lowering selects instructions and no more:

**P43. The LLVM release backend, what is left** (`crates/llvm`, `crates/moddil`; XL as a
whole, each part M or L). Release builds are LLVM's where one is installed, lowered from
instance MIR, on one pinned LLVM major version, upgraded about once a year in one change
([`compiler.md`: Backends](compiler.md#backends)); every conformance test runs on its code.
Left:
- An LLVM where the work is checked: CI's runners install none, so there its conformance
  runner, its tests and the CLI's are skipped (they say so); a pinned LLVM an OS that CI
  installs and caches, and one a `moddil` release ships with or fetches.
- A release profile in place of `--release`'s flag: optimisation levels, unused code dropped
  by the linker on ELF and Mach-O too, stripping; `--lib` and `--wheel` in release, by LLVM
  (the wrapper of an `#[export]` is written, a library's object and its frames' registration
  are not); a linker that ships with `moddil` (a release link asks `rustc` for its
  `rust-lld`); the runtime library built optimised whatever the compiler's own profile.
- What the optimiser is not told yet: what a borrow cannot alias, that it is not null, what
  a function only reads; what a runtime function is (never returns, cold, pure, a result
  nothing aliases) beside its signature in `runtime_fns!`; and `memmove`, `fmod` and `i128`
  division as LLVM's own. A `Simd` as LLVM's vector types, where its lanes are slots today
  (P62).
- The symbols a program and the runtime share, named in one place, with a version `main`
  checks (`MODDIL_RT_LIB` can name a stale runtime).
- Instances lowered on several threads: nothing in the compiler is parallel, and LLVM's time
  is most of a release build's (about five times Cranelift's on the benchmarks' kernels).
- Debug info: LLVM's code has no line tables, so a debugger shows no lines in a default
  release build (`--backend cranelift` has them, P112); and variables, which the MIR says
  (`Body::variables`, in its scopes) and LLVM's builder is to be given.
- Ceilings for the benchmarks' `llvm` column (`crates/native/benches/compiled/budgets.toml`),
  so `ci.py bench` holds its costs as it holds Cranelift's.
- How its code unwinds, what is left:
  - function sections: every function is a global (hidden) symbol the table of frames names,
    which keeps each alive through the link;
  - a call stores its site in the task's block, as WASM's does: from LLVM's inlining
    records and the frames' table instead, a call would cost a store less;
  - `throw` and `raise` behind one entry (one takes its caller's frame pointer, the other
    keeps the registers itself);
  - AArch64: `raise` and the landing in the runtime are not written (the reading of an ELF
    object's frames is, and tested on bytes); Mach-O objects, whose unwind information is
    compact and whose relocations are pairs, and COFF for AArch64 are not read: a release
    build there is `--backend cranelift`'s. Code loaded into the compiler's own process (the
    conformance runner, the benchmarks) is x86-64's, from COFF and ELF objects.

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
reference's core rules are generated and against which the conformance suite's core tests are
validated ([`definition.md`](definition.md); XL).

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
- AVX2 and AVX-512 through P43's LLVM backend, whose lowering gives LLVM a `Simd`'s lanes one
  by one today: Cranelift's x64 backend has no 256- or 512-bit registers. Without contracting
  `*` and `+` into FMA, so results stay the same bits.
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

**P76. The lockfile, further** (`crates/project`, `crates/moddil`; M): `moddil.lock` records each
mod's capabilities, C code and tree hash, and `moddil audit` flags a new capability or C code
(`mod.caps.2`), but nothing checks a build against it: a build whose mod's tree or C code differs
from the lock should say so, and the lockfile should take git dependencies' commits and signing
keys once mods come from git (`packages-and-supply-chain.md`: Lockfile and vendoring).

**P78. `#[constant_time]`** (`crates/mir`; L): the compiler check [`security.md`](security.md)
specifies, for the Moddil code around the C calls that handles secrets (comparisons, encodings,
padding).

**P79. A file operation cancelled, what is left** (`crates/os`, `crates/rt`; M)
- Not run: macOS (CI's alone; `moddil-os`, `moddil-sched` and `moddil-rt` are checked for it)
  and FreeBSD, where every file call is a thread's, ended by a signal (`moddil_os::interrupt`):
  its tests are Linux's and Windows's, and the ones of a FIFO and of a write cut part of the
  way are marked for Linux only.
- Untested: a sync and an opening ended on Windows (nothing there makes one wait); a walk
  blocked in the kernel under `io_uring` (its steps are fed and raced instead).
- A program whose C code handles `SIGURG` loses its handler to the runtime's.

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
- Generated valid programs run on the MIR interpreter, native code, LLVM's code and WASM,
  which must give the same results; a trap the MIR interpreter's checker reports is a bug.
- Metamorphic rewrites, for the front end every runner shares: a call inlined, names changed,
  expressions wrapped in blocks, an `if` negated with its branches swapped, independent `let`s
  reordered; each must give the program's result.
- Any input, valid or not, must never make the compiler panic.
- Failures shrunk to a small program, which joins the conformance suite.

**P112. A release build's lines in debuggers, what is left** (`crates/native`; M). gdb on
Linux shows the statement that failed at a trap and at its throw. Left, none of which runs on
the machines the work was done on:
- Windows has no line table until there is a PDB (the lines are then kept for COFF too);
- lldb, and macOS's Mach-O through `dsymutil` (the same lines are kept), have not been looked
  at; CI's Linux runner skips the gdb test where gdb is not installed;
- what a call costs has not been run on AArch64 Linux (the block's register is `x21`; WSL has
  no emulator or target for it). macOS's CI runs it on AArch64.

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

**P125. Attributes a derive reads, what is left** (`crates/sema`, `mods/serde`; M;
[`comptime.md`: Static reflection](comptime.md#static-reflection)). A derive function names the
attributes its template reads, each key with what it is written on and the type of its value:
a literal, a function with its signature, a const or a type (`comptime.derive.reads.1` to
`.7`); a block names a type, a key's or a field's, and writes the name where a type is
(`comptime.type.2`).
Left:
- A type as a value, further: the arguments of a field's type are not named (the `T` of an
  `Option<T>` or a `Vec<T>` field), a type a block named is not asked about in `if const`
  (`W.implements(Tr)`, whether it is a refinement), and `W { … }` makes no value of it. A
  function named by its trait (`default = Default::default`) is no key's value.
- `serde`: a refined field the text leaves out (`#[default]`, `#[serde(skip)]`) is its type's
  default, which traps where it breaks the refinement and is no `DecodeError`. A template can
  ask the base's default and make the value with `refine` (`F::Base`, `comptime.type.2`), but
  that is not the type's default where the refinement has an `impl Default` of its own
  (`refine.own.1`), and reflection does not say whether it has: `f.implements(Tr)` holds for
  an impl of its own and for its base's alike. `cli` refuses a refinement marked `#[default]`
  for the same reason.
- `serde`: an `f32` is read as the `f64` the text is, then as the nearest `f32` to what
  `Display` writes of that, a second rounding: the prelude has no `f64` to `f32` that rounds
  (`num.convert.1` has `to`, which fails on a value that is not exact), nor do the number
  rules ask for one. Tuples of more than four elements have no `Serialize` (a derive
  function outside the prelude has no `#[derive_for]`).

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

**P129. A CLI's arguments from a struct, what is left** (`mods/cli`, `mods/runtime`; M;
[`lifecycle.md`](lifecycle.md)). `#[derive(Cli)]` makes a struct's fields flags and positions
and an enum's variants subcommands, with `--help` from the doc comments
(`comptime.template.doc.1`) and errors that name the argument; `Args::parsed` is `main`'s part.
Left:
- a field's default of a type that names a type parameter is not built (nor is a
  parameter's: `crates/sema`);
- a refinement marked `#[default]`: its type's default may break it, and a template cannot
  tell a refinement's own `impl Default` from its base's (P125);
- `#[derive(Config)]`: the layer of a configuration file between the defaults and the
  environment, `Secret<T>` fields read from neither the command line nor help, the
  variables' names from the struct's (`SERVER_PORT`), and `ExitCode::Config`.

**P131. Tests that cannot have changed are not run** (`crates/moddil`, `crates/sema`; L; after
P151; [`testing.md`: Test impact and caching](testing.md#test-impact-and-caching),
[`build-times.md`: Cached builds](build-times.md#cached-builds)). The queries are a function
each and live in one process: every `moddil check` starts from nothing and `moddil test` runs
every test. A cache on disk of what a function's checking and a test's run depended on (the
bodies and signatures it reached, its seed, the runner), so a change to a body rechecks that
body and reruns the tests that reach it. In one process too, the functions whose effects are
inferred are checked by one query of the program (`settled`, `check/needs.rs`): a change to
one's body checks them all again, where a query a call graph's component would check its own.

**P132. Mods a program expects to find** (`mods/`; each M, one an agent;
[`stdlib.md`](stdlib.md), [`data.md`](data.md)):
- compression, further (`mods/compress` has DEFLATE, gzip and zlib, whole and as streams,
  Zstandard, `tar` and `zip`). Zstandard: dictionaries, a stream read and written a piece at a
  time, a block's codes kept for the next, and a parse that is more than one step lazy (the
  best level lands between libzstd's 3 and 19). `zip`: zip64 written, an entry read as a
  stream and an archive written as it goes, the entries' times, and names that are not UTF-8
  (CP437). `tar`: an entry read without holding it whole, and pax or GNU headers written for
  the names ustar cannot hold. A `Deflater` flushed before its end;
- `serde`'s formats on a model of their own: TOML, CSV and CBOR are built, and each typed
  value goes through JSON's tree (`Json::of`, `Json::read`), so a float that is not finite, a
  CBOR byte string and a TOML date do not survive a typed round trip, and a typed TOML error
  has no line: a `Serializer` and a `Deserializer` the formats implement, in `lib.moddil`.
  The manifest's TOML is still parsed in Rust;
- the terminal, further (`mods/term` has the terminal, its events and a text UI). A change of
  size told by the OS (`os.term.1` gives none: `OsTty` asks four times a second); the
  terminal put back when a program is stopped by a signal or traps as WASM; a character's
  width in `mods/text`, where the graphemes are (`term` has a table of its own); the keys of
  kitty's protocol and rxvt's forms, the mouse before SGR, and what a terminal can show asked
  of it (its colours' depth); in the UI, text of several styles, an input of several lines,
  a layer over the rest (a dialog), scroll bars, and a timer in `run`;
- images, further (`mods/image` reads and writes PNG and JPEG): JPEGs of four components
  (CMYK), 12 bits and arithmetic coding, and a file cut short read as far as it goes;
  progressive JPEGs, tables made for the picture and restart markers written; PNG's 16 bits
  kept, its palette and interlace written, its gamma and ICC chunks, and APNG; EXIF's
  orientation; a picture read or written a part at a time;
- a diff of two large texts in linear space (`text::diff` keeps Myers' whole trace).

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
[`concurrency.md`](concurrency.md)). The prelude has `all`, `race`, `first_ok`, `timeout`,
`parallel_map`, `parallel_map_all`, `parallel_for_each_mut` and `parallel_reduce`. Left:
- `parallel_map`'s output as uninitialised places, not `Option`s, and a grain size below which
  a half is not split; `Split`, by which hash maps and trees take part;
- an anonymous impl's methods borrow each local they read, a `Copy` one that never changes
  too, where a closure holds a copy (`expr.closure.capture.2`);
- an error whose type is a type parameter does not widen to a set that lists it (`Some(e)`,
  `e` an `EA`, as an `Option<EA | EB>`), so `first_ok` keeps its `__widened`; a member's error
  does (`err.set.2`);
- `usize`, `isize` and the `uN` and `iN` widths have no `MIN` and `MAX`.

**P135. A refined value that breaks its predicate, what is left** (`crates/sema`, `crates/mir`;
M; [`correctness.md`: Refinement types](correctness.md)). A refined value lent as its base, a
part of it written (an element or a slice), and what a function of its base's trait makes or
changes are checked (`refine.base.1` to `refine.base.3`); a borrow that could outlive the
check is E0322; a trait whose functions put a value of the refinement where it could not be
asked, or hand a base's value out, is not inherited; a base holds no shared state
(`refine.shared.1`), a cell holds no borrow (`core.cell.2`) and a predicate reads the value
alone (`refine.pure.1`); and no isolated scope takes a `refinement broken` or an `invariant
broken` trap. Left, before the checks pass trusts a refined place by its type:
- not shown closed: a refinement in an `extern` function's result or a callback's argument
  (FFI). A predicate's calls are asked for what can differ for the same value over the
  program's instances (`refine.pure.1`, E1102), which a contract's and an `invariant`'s are
  not: `invariant self.v.capacity() >= 8` is accepted, and a clone breaks it (P144). What the
  check costs a large program is not measured, and it names the first call that leads to
  what differs, not each. A program of more than 10,000 instances has an error (E1004) at
  each refinement with type parameters, and at each generic `#[no_alloc]` function and
  `alloc = "checked"`, in place of the check: a walk of what those alone reach, for the type
  arguments the program gives them, is not written;
- a predicate does not hand `self` to a function that takes a borrow of a base that is not
  `Copy` (`type Alone = Rc<int> where Rc::strong_count(&self) == 1;` is E0201, with `self`
  too: the predicate is checked for a value and for a borrow of one, and only a method call
  takes either); a closure written before the refined value it is given, in a call's
  arguments, does not have its parameter's type from it;
- the rules that refuse are wider than they need be. A refined iterator is no `Iterator`
  (`fn total(it: impl Iterator<Item = int>)` refuses one, though `for x in it` and `it.next()`
  run): its `next` gives an associated type, taken for a view of the iterator, which
  `view.borrow.1` says it is not unless the trait says `from`; it was inherited before P135,
  and could be again for a base that holds no `&mut` borrow. A refined map is no `Map` (its
  `insert` gives an `Option<V>`, a type the trait does not know), and a trait with a function
  generic in its result is refused whatever its bounds. A trait with a function one of whose
  own bounds names `Self` is refused whole, `where Self: Default` among them, which is sound
  where the refinement has that trait from its base too. A trait with a const that holds
  `Self` is refused, where the const's value could be asked the predicate when compiling, as a
  literal is. A base that holds a `dyn` value, a closure or a raw pointer is refused
  (E1105) whatever the predicate reads. E0322 stays conservative for a call through a trait
  or with bounded type parameters;
- what a refined value cannot be used as, though its base can, all older than P135's checks:
  a refined `Vec` or array is not iterated by borrow (`for x in &h`: `&Head` is no
  `IntoIterator`), nor is a `&Head` a `&[int]` (E0201); a refined struct's fields are not
  read (`g.x` is E0107) nor is it destructured (E0201); `swap(&mut p, &mut z)` is E0201
  where `swap(&mut z, &mut p)` is accepted, the type parameter being taken from the first
  argument; a literal is taken as a
  refinement in a `Vec` (`let v: Vec<Pos> = [1, 2];`) and not in an array, an `Option` or a
  `Box` (`[Pos; 2] = [1, 2]`, `Some(3)`, `Box::new(3)`: E0201);
- no isolated scope takes the two traps wherever they are raised, also for a value made and
  dropped inside the scope: telling a value that lives outside apart was not tried;
- a channel carries only what is `Owned` (`task.channel.4`), so no `Box<dyn Fn()>`, which may
  borrow a handler: whether a stored closure that borrows none should be `Owned`, or the
  borrow checker should tie a channel's two ends together, is not decided.

To measure: every `clone` of a type parameter asks `__inherited<T>`, its cost not measured,
as the interpreter's rows of the benchmarks were not after this work. Small: a closure's call
is not a lending call (`g(&mut p)` is E0201); a conversion to a refinement is E0402
(`Small::new(z.to::<u8>()?)`); a literal in a tuple is not taken as a refinement
(`let t: (Pos, Head) = (1, h)` is E0201); an inline refinement that holds `Self` in a trait's
signature is E0102; a trap's written reason (`?! "m"`, `unreachable("m")`) is printed by
`moddil run` and `moddil test` only, not by a built executable or WASM outside the CLI.

**P138. Generic associated types** (`crates/syntax`, `crates/sema`, `crates/mir`; L). `type Of<T>;`
in a trait, over types and consts, with bounds, defined by each impl and named `F::Of<int>`
([`types.md`: Generic associated types](types.md#generic-associated-types)): the trait solver's
projection, coherence, a trait with one not `dyn`-compatible, and `moddil doc`'s pages. No mod
needs one yet: build it when one does.

**P141. Observability, what is left** (the prelude, `crates/sema`, `crates/rt`; each M;
[`observability.md`](observability.md)). Spans (a scope's and a task's too), typed fields,
`metric`, the trace a call carries over HTTP and an exporter (`trace::otlp`) are built
(`obs.span.1` to `obs.trace.1`). Left:
- a `#[rest]` parameter (`expr.call.rest.1`) on a trait's method, so a handler's own
  operations take fields by name, and `traced` and `span_in` taking theirs so (their body
  comes last today);
- interned events, further
  ([Compile-time interned events](observability.md#compile-time-interned-events); `obs.log.3`
  has the number, the template and the typed values): a name of an event's own (`name:`), so
  its text may change and its number not; a hole of another number type kept as a number;
  the events' table written beside what `moddil build` builds; and a logger in a mod that
  writes the number and the values to a buffer of the task's;
- a task that traps is not said to end to its tracer, and a launch into a scope (`launch_in`)
  is its task's span, with no size;
- the exporter (`trace::otlp`) sends OTLP as JSON, one request an export when asked: not
  protobuf, gzip, a batch on a timer, or again after a refusal (`Retry-After`, a partial
  success in the answer); a span says not its task, and a span of no trace is sent in one
  trace for the whole run.

**P147. What the borrow checker refuses that is sound, and the walks over a type left**
(`crates/mir` `ownership.rs`, `ownership/permits.rs`, `crates/sema` `items.rs`, `traits.rs`;
each M; [`views.md`](../reference/2027/views.md) `view.borrow.3` to `view.borrow.9`). A call
is taken to do all its signature permits and a body is held to it, by one function from
signatures to what they permit (`Permits`). What that refuses, though the program is sound:
- a trait's method keeps an argument only where the argument's type is a type parameter of
  the trait (`trait Visitor<N> { fn visit(&mut self, n: N); }`): `fn visit(&mut self, n:
  &Node)` lends `n`, and an impl that pushes it into `self.out` is E0308. A closure bound
  is the same: `F: FnMut(Tok)` lends the `Tok`, so a callback cannot collect the tokens of a
  text its caller holds (`each_tok(src, |t| ts.push(t))`), since the function could as well
  give it one of its own local. Decided: `from` says it, closure bounds first. In a bound it
  says what the function lends the closure borrows from (`f: impl FnMut(Tok from src)`), so
  the closure may keep it as long as `src`'s borrow, and the function's body is held to it;
  on a parameter it says what that one may keep (`fn visit(&mut self from n, n: &Node)`).
  The syntax is provisional: settled with the grammar when it is built;
- a closure written for no bound (a `let`) is held to the strictest reading, since it may
  be given for any bound later: `let mut g = |n: &Node| { out.push(n); };` is E0308. Reading
  it as a function of what it captured (`out: &mut Vec<&Node>` keeps a `&Node`) needs a
  check where a closure's value meets a bound; a stored closure gives back no borrow of
  what it owns (`Box<dyn Fn() -> &Vec<int>>` of `|| &v` is E0308, though the borrow is used
  only while the closure lives); a closure that calls a `FnOnce` it captured borrows it, and
  cannot (`scope(|s| f(s))`, E0304: `let f = f;` in it moves it in);
- a function that lends its own local to a closure and gives the closure's result says
  `R: Owned` (`Mutex::with`); only `scope`, whose handle's type says it is lent for the call
  alone, gives a result that borrows what the closure captured. A second such type (a
  transaction, a lock's guard given to a closure) needs the same said of it;
- a cell holds no borrow (`core.cell.2`), so there is no `Mutex<&T>` or `Mutex<Option<&mut
  T>>`: a cell that ties what it holds to its own borrow, as a `Vec<&T>` does, needs the
  checker to see a write through a shared borrow; `Lender::fold`'s accumulator is `Owned`
  for the same reason;
- a place given a borrow that ends keeps it until the place does: a slot written again
  before the local it borrowed ends, or a `Vec` of borrows cleared in the loop that made
  them, is E0308; a task spawned in a loop with a borrow of the loop's item
  (`for j in jobs.iter() { s.spawn(|| *j) }`) is refused where the item is a local of the
  loop's body (`let tx2 = tx.clone(); s.spawn(|| { tx2.send(i) … })`: `let tx2 = tx2;` in the
  closure moves it in, and there is no `move` closure to say so);
- a `dyn` value may hold a borrow unless its trait says `Owned` (`view.2`), so a struct
  that holds one is not `Owned` and a channel carries none (`channel::<Box<dyn Fn() ->
  int>>`, E0402): a stored closure may borrow a handler, or the parameters of the function
  that returns it, and no type says one that does not (`dyn Fn() -> int + Owned`, or the
  bound read off the closure boxed);
- a place that owns a `dyn` value keeps what every other argument holds, so a list of
  observers cannot be told of an event that ends before the list does (`fn fire(obs: &mut
  Vec<Box<dyn Obs>>, ev: &str)` called in a loop with a `String` made in it is E0306, and so
  is `o.notify(ev)` through a `&mut Box<dyn Obs>`, and a `&mut Vec<Box<dyn FnMut(&str)>>`),
  though the trait's declaration lends `ev` and no impl keeps it. Decided: the place keeps
  no argument that is only lent (a borrow of a type known to the signature that holds no
  borrow) unless the declaration of the value's trait lets a method keep one; the body is
  then held to it, so `fn add(out: &mut Vec<Box<dyn Get>>, x: &Vec<int>)` that pushes a
  value made of `x` becomes E0308 with nothing a signature can say to allow it (a `from`
  for a place), and is written taking the view, a `Box<dyn Get>` or a `T: Get`. In
  `Reach::keeps` (`permits.rs`) it is some ten lines, where `seen_as` says the place keeps;
- a `dyn` type that names a borrow is a view (`Box<dyn Fn(&str) -> int>`, as `dyn
  Sink<&Node>` must be), so a function that returns one with no `from` is taken to give a
  borrow of each borrow it was lent (`fn lener(p: &str) -> Box<dyn Fn(&str) -> int>`), though
  a closure holds nothing of what its calls lend it: the walk (`held.rs`) would leave out
  the parameters of a closure trait;
- a stored closure is called through a borrow of its box only by hand (`for h in
  hs.iter() { h("x") }` is E0203, `this is a &Box<dyn Fn<(&str,)>>, not a function`: it is
  `(*h)("x")` or `(hs[i])("x")`); a `for` over what a temporary lends (`for c in
  name.to_uppercase().chars()`, `for x in make().iter()`) is E0308, the temporary ending with
  its statement; and a function given an iterator of borrows gives none of them back
  without `from it` (`fn first<I: Iterator<Item = &User>>(it: I) -> Option<&User>`, E0310),
  which the message says;
- a result declared `impl Iterator<Item = T>` says nothing of `Fails`, so a `for` over it is
  E0501 until the type says `Fails = !`: the message does not name that;
- a destructor written for a type is taken to read every borrow its value holds
  (`view.borrow.9`): an `Rc<&T>` or a `Wrap<&T>` whose `Drop` impl reads none is still held
  until it is dropped. A closure that owns a value with a destructor gives no reborrow
  through it at all (`view.borrow.7`), though one whose closure outlives the borrow is sound;
- a borrow of a borrow is not looked through (`rr[0]` on a `&&Vec<int>` is E0205,
  `u.age` through a `&&User` E0107), and a call's result is not a place
  (`entry(&mut us, "a").age += 1` is E0206);
- one place can be given two E0308 or E0402 for one fault (the store and the drop, the bound
  and the trait's supertrait), and a `let` refused for the size of its type (`type.size.2`)
  leaves the next that names it with an E0405.
What the checker asks of a type for what a value of it holds is answered by one walk
(`ItemTree::held`, `held.rs`: the parts a value may hold or reach, kept for each type once
the tree is whole, "anything" where it cannot know), and a type that holds itself with
arguments that grow is refused (`item.struct.recursive.2`). While the items are collected the
tree is not whole and nothing is kept: a question a signature asks then walks the type
again each time, and the check of a field for a view (E0309) looks only at what the field's
own type shows, so a struct that is a view only through an associated type of a generic
field (`struct A { w: W<Foo> }`, `W<T>` holding a `T::Out` that is `&int` for `Foo`) is
declared with no error. A value whose type has more than 2^20 parts is "anything" to every
question. Walks of their own are left for
questions that are not about borrows, audited and not changed: `size_of_depth` answers 0
past 32 types, so `Copy`'s 64-byte cap is not asked there; `shares_state_in` answers no for
an associated type; `no_length_in` does not follow a refinement to its base; `secret_in`
answers no for a closure, a `dyn` value, an `impl Trait` and an associated type; and
`selfs_reached`, `shares_state_in`, `no_length_in`, `clones_as_it_is`, `holds_rc` and
`shares_end` keep the types they are in, not those they have answered for, so a type that
many others hold twice is asked once for each way there. `Solver::owned` asks the walk, and
reads an associated type as its impl gives it only where the solver can find the impl.
`may_borrow_of` has no tests of its own, only the conformance cases. The solver remembers
what it found of a type with no inference variable in it (`Solver::known`, `assoc`), for the
life of one solver: an answer that hung on more than the type and the bounds in scope would
be remembered wrongly, and only the tests say none does.

**P150. A body of a thousand locals takes the square of their number to compile**
(`crates/mir`, `crates/native`; M). One function of 1000 `let`s of a `Vec` each is checked in
2 s and of 1000 `let`s of an `int` each, with a borrow of each pushed to one `Vec`, in 2.3 s
(a debug compiler), then made native code in 12 to 16 s more. Left:
- The native code: all of that time is Cranelift's on the one function of 12 000 blocks, two
  thirds of it its register allocator (`regalloc_algorithm=single_pass` takes a third of the
  time) and a sixth its verifier, which is on in a release compiler too. To find: what the
  lowering keeps live across every call that it could make again where it is used (each
  local's address), and whether the verifier is for a debug compiler alone.
- The ownership check of a call given a place that holds a thousand borrows
  (`all.push(&v)`): what the place holds is gathered and each borrow of it asked again
  whether it may enter the place, for each call (`Checker::permitted`, `lend`: half of the
  check's time).
- `moddil test` of a file checks the program twice, as two programs.
- `conformance/2027/ownership/drop-many.moddil` at a thousand locals in place of three
  hundred, once its time allows.

**P151. A warm compiler and a local cache of checked mods, what is left** (`crates/sema`,
`crates/mir`, `crates/interp`, `crates/moddil`; each L; layers 1 and 2 of
[`build-times.md`: Cached builds](build-times.md#cached-builds)). A mod checked before is not
checked again; a program checked before as it is now is not collected again (its items,
effects and diagnostics are kept whole: `moddil_sema::Kept`); a program is collected on top
of the mods its own depends on (`Program::under`, `collect::layer`), which are collected and
settled once and kept, so a change to the mod being built reads that mod's files alone; and
`moddil check` asks a cache process that was started. With a release compiler on a program of the
umbrella `mods/moddil` (28 mods): a first check 9 to 11 s, one of the program unchanged
0.06 s, one after a change to its own mod 0.45 s (1.5 s before the layer). Left:
- What is left of a check after a change to the program's own mod (0.45 s): collecting its
  items on the mods beneath (0.14 s, half of it parsing the derived source of those mods
  again), and the bodies the walk of its instances reaches in the prelude and in the generic
  code of the mods it trusts, which are checked and lowered to MIR in each process (0.05 to
  0.2 s). A function of a trusted mod with no type parameters is not walked into
  (`moddil_mir::collect_above`); `check_allocation` and `check_predicates` walk all the
  program reaches where it has a `#[no_alloc]` function or a refinement with a predicate.
- The base's own share: collecting the prelude (45 ms) and parsing its derived source
  (60 ms) each process, which a program collected on kept items reads little of.
- A program whose own mod has a tagged literal with fields, a `#[repr(packed)]` struct, a
  call in a length or a const item that is run is collected whole (`collect::layer`,
  `lengths::layers`): each of those reads every mod together. Each as a layer of its own.
- More than one layer: the program beneath is every mod but the one being built, so a
  change to a mod that others of the project depend on collects all of them. A layer a
  mod, in the order they depend on each other.
- A body checked in the program beneath is checked again in the one on top when it is
  reached (`infer`, `body`, `mir` are queries of an owner in its program): the cache process and
  the language server check them once if an owner of a mod beneath is the one beneath's.
- A program kept whole holds its prelude's items too (1 MiB a program on the umbrella): the
  items after the base's alone, once the collector says which of the base's it changed.
- The cache process for the other commands: `run`, `build` and `test` run or write from the database
  in their own process, and ask the cache process nothing. Nothing lists the cache
  processes of other compilers or cache directories that run. (The file a cache process
  runs from is P159.)
- The cache for the conformance suite, which checks in its own process and reads no entry:
  it is to read the mods a test depends on from it (P157).
- `--timings`, further: the time of each mod and each query
  ([`build-times.md`: Budgets](build-times.md#budgets)).

**P152. What a build made, kept, what is left** (`crates/mir`, `crates/native`,
`crates/llvm`, `crates/wasm`, `crates/interp`, `crates/moddil`; each L; layer 2 of
[`build-times.md`: Cached builds](build-times.md#cached-builds)). `moddil build` keeps the
objects it generated under the key of the program whole and the build's options, and a
second build of the program as it is links them (`moddil_interp::checked::made`); `moddil
run` and each worker of `moddil test` keep theirs the same way and load them
(`moddil_native::Image`), so a second run of a program generates nothing. A `--wasm` run
and test keep their module, with what a run reads beside it (`moddil_wasm::compile_kept`):
a second is Node's start and the read; a `moddil build --wasm` keeps its own. A run's and
a test's code is an object a mod, each under the key of the IR it is compiled from
(`moddil_native`'s `lower/units.rs`, `moddil_interp::checked::made_units`): a program that
changed compiles the changed mods' code and reads the rest, after lowering all it reaches
to IR. A build, LLVM and WASM make all a changed program reaches again. The layers left,
in the order of what each gives:
- **A debug build's objects, a mod each** (`crates/native` `lower/units.rs`, `kept.rs`,
  `crates/moddil` `build.rs`; L): `moddil build` links the objects a run loads. What a run's
  loader gives has to come from the link: where each object's sites and vtable types begin
  (`moddil_site_base`, `moddil_dyn_base`, one value an object: a symbol named for the
  object, defined absolute by a small object the build makes, or by the linker's own
  options), the table of sites and the entry in the program's own object, and the objects'
  unwinding tables found as one (a section each, or a list in the small object). Position
  independent code where the executable is, which a run's objects are not.
- **A run's code where objects are not loaded yet**: AArch64 (ELF and Mach-O relocations,
  veneers for calls out of reach) and macOS on x86-64 (Mach-O), in `moddil_native::Image`,
  which reads COFF and ELF for x86-64.
- **A test's code whatever the workers**: a worker's objects are of its share of the tests
  (the program's own object, and of each mod beneath what that share reaches of it), so
  a run of other tests (one run again alone after a crash or a time limit, another number
  of cores) generates its own. One object of every test of the program, which each worker
  loads, was built and measured on 32 cores, and is slower both ways: the first run
  generates on one thread what the workers generated side by side (`mods/collections/tests`,
  46 tests, 1.5 s to 5.1 s; `mods/serde/tests`, 78 tests, 4.1 s to 8.2 s), and a second
  loads the whole object in each worker (0.22 s to 0.39 s; 0.25 s to 0.55 s). Before it
  pays: the object generated on every core (functions compiled side by side into one
  module), and one image of the code that the workers share, each with its own data.
- **LLVM's objects**, a mod's instances an object (which mod an instance is of, as
  `lower/units.rs` says), under the instances' MIR after the passes that read other
  functions (inlining, the checks proven), the target and the options: a release build
  after a change generates the changed mods' code and links. LLVM's IR is not hashed as
  Cranelift's is (a module's text is slow to make and names what is numbered), so the key is
  of the MIR, and inlining across objects is what the key has to say or the build gives up.
- **Cranelift's code**, a function, for a mod that changed: a mod's object is compiled
  whole when one of its functions changes or the program reaches one more of them (a
  program's first use of a `Vec` method compiles the prelude's object again).
  `cranelift-codegen`'s `incremental-cache` (`Context::compile_with_cache`, a `CacheKvStore`
  over the cache's database) keys a function by its IR. First the numbers that code holds of
  its object have to be the function's own: a trap's and a call's site (`sites`,
  `body/trap.rs`, `call.rs`, `frames.rs`) is numbered in the object in the order compiled,
  so a change to one function changes the IR of every one after it; and the object is then
  put together from functions' bytes, its unwinding table from each one's rows.
- **A mod's objects compiled side by side**: the objects of a program run first are
  compiled one after another on one thread, when each is a module of its own (0.35 s of a
  small program's first run).
- **The key of a mod's code without its IR**: every function the program reaches is lowered
  to MIR and to IR on every run that is not the program as it was (0.15 s of a small
  program on the standard mods, of which the MIR is 0.12 s), to hash what the code is made
  from. A key of a mod's own items and of what they name in the mods beneath, which says the
  IR is the same, spares it; it is the same key the MIR kept (below) needs.
- **A function's types and its MIR**, for every runner (the interpreter runs MIR, and all
  three compilers lower it): 0.1 s of a run of 600 functions, so after the others. Kept a
  function, under the key of its mod and of what it names; it needs MIR and `Inference` in a
  form that can be written, and source offsets that are the function's own.
- **The executable**, a link saved (0.2 s): under the objects' key, the C code's, the
  runtime library's and the linker's.
- **WASM's function bodies**, as Cranelift's code, for a program that changed.

**P153. The built C code that is kept, removed** (`crates/ffi`, `crates/native`,
`crates/project`, `crates/moddil`; M). A mod's C code is built once into `c/` of the per-user
cache, an entry a key (`moddil_ffi::build`), and nothing removes one: on a machine that
develops the compiler, 31 entries of `moddil.com/aws-lc` and 49 of the tests' `app` in two
days, and the directory of a CMake build that was stopped (`…-cmake-<key>.<pid>`, hundreds of
MiB while aws-lc builds) stays.
- An entry read is marked (its directory's time), and one not read for 14 days is removed,
  by the sweep that prunes the checked mods (`moddil_interp::checked`'s, once a day), with
  the build directories no process holds.
- A ceiling on the whole of `c/` (a few GiB), the entries read longest ago going first.
- A fetched source (`src/`) goes when no kept build is of it, not by its age: getting it
  again needs the network.
- Why a mod whose C code did not change gets a new entry (what the key holds beside the
  sources, the options and the target), and the key without it.
- `moddil cache show` says what each part holds a mod.

**P154. A stop that met a read of standard input under the parallel runtime on Linux: the
fix confirmed, and a test that repeats it** (`crates/os` `stdin.rs`, `net.rs`, `crates/sched`;
`os.stdio.3`; S). What was seen, in WSL (Ubuntu), under `--runtime parallel` only:
`moddil run --runtime parallel conformance/2027/main/stdio -- stop < <(printf 'one\n'; sleep 100)`
(the `repl` of [`lifecycle.md`](lifecycle.md), its scope stopped after 700 ms, standard
input left open) printed `= one` and then never ended: 2 runs of 12, 2 of 13, and once in
the stdio tests (`a_line_is_an_arm_of_a_select_and_a_stop_ends_its_wait_everywhere::parallel`,
stopped by its 180 s limit). Never under the deterministic runtime or the interpreter (24
runs), nor on Windows; a program with the same `select` over a plain channel and
`stop_requested()` did not hang in 40 runs, so it is standard input's. A run takes 10 s and
more there (the sources are on a Windows drive), so a time limit under a minute reports
hangs that are slow starts.
- The cause found: a traced hung run shows the stop waking nobody, the task being in the
  plain `recv` of `Lines::next` (the wait for the rest of a line, which a stop does not end:
  `task.select.4`) and not in the `select`. It got there on a second token for one arrival.
  A reactor's turn took the token (`stdin::events`), and before it gave it to the scheduler
  the run asked for the arrivals (`Stdin::arrivals`, `stdin::rewatch`), which made the token
  again: both came on the new channel, the second chose the arm with nothing to take.
- The fix made: the handle keeps that its token is on its way (`flying`), the scheduler says
  when it takes a data event in (`Host::brought`, under its own lock, as the watch is), and
  `rewatch` makes no second token meanwhile. Some 20 runs of the command above then ended,
  and the stdio tests pass there; that is too few to rule out a second cause.
- Left: run the command above some 200 times on Linux (a loop that fails on a run over 60 s
  whose output has `= one`), and keep a test of the race itself that needs no luck: in
  `crates/os`, a handle opened on a pipe that has bytes, `events` taken, `rewatch` before
  `delivered`, then one token and no more; and the same order with `delivered` first, where
  the token is made again. Standard input is the process's, so such a test wants the reader
  to take its descriptor as an argument.
- Also there: once `next` is chosen and has a part of a line, a stop waits for the rest of
  it, where [`lifecycle.md`](lifecycle.md) says no Enter is needed. Decided (M): the arm is
  chosen only once a whole line, or the end of the input, is there. Until then the `select`
  goes on waiting, a stop can be chosen, and the part that came is kept for the next read.
  `task.select.4` is to say how a selectable function goes back to waiting; what a stop is
  does not change (it is seen only where code asks). A Windows console's read that has begun
  is left to end, so there it may need more.

**P155. What the compiler does with a program too large for it** (`crates/sema` `check`,
`crates/mir` `build`, `ownership.rs`, `crates/native`; each S or M). Cycles among `type` items,
associated types and consts are errors, instances that grow are (`generic.grow.1`), and the
commands run on a stack of 256 MB. Left, each measured with `moddil check` on a debug build:
- time that grows faster than the nesting: 80 `for` loops each in the last take 14 s, 120
  take 23 s and 200 more than 90 s; a chain of 80 iterator adaptors of three kinds
  (`.map(…).enumerate().chain(…).filter(…)` repeated) more than 60 s, a hundred `.map`s
  11 s; an `Option` nested 120 deep 6 s, and a pattern or an `Option` 200 deep more than a
  minute. Nothing refuses them, and past the stack's size they overflow it: a limit on
  nesting with a diagnostic, and the passes that take the square found;
- a value too large for a frame: `let a = [0; 100000000];` (800 MB, a type within
  `type.size.1`) is checked, runs on the interpreter, and is `Cranelift:
  Compilation(ImplLimitExceeded) (a bug in moddil)` in native code, a `stack overflow` trap
  in WebAssembly; a function that returns one by value overflows the native stack
  (`crashed (a bug in the native backend)`). Decided: a local, a temporary, a parameter
  or a result of more than 1 MiB is an error, on every target alike (a program's stack as
  WASM is 4 MiB), for each instance in generic code, as `type.size.1` is. The message names
  `Vec`, not `Box::new([0; N])`, which may make the array on the stack first. Frames that
  add up to more than the stack has still trap;
- a `type` item that names itself through another module's is not found by the cycle check
  of one module's items (`type.alias.cycle.1`), and no test says what happens then.

**P156. An allocator's own methods are called with no `unsafe`** (`reference/2027/prelude`
`alloc.moddil`, `mods/alloc`, `crates/sema`; M; [`alloc.md`](../reference/2027/alloc.md)
`alloc.trait.1`). `System.alloc` and `System.free` are the `Alloc` trait's methods, and a
program with no `unsafe` in it calls them: `System.free(p, n, a)` of a pointer it did not
take from `System`, or twice. The prelude's `claim_memory` and `release_memory` need the
block (E0218), and a function can be marked `#[unsafe]`, but not a method. Decided:
`#[unsafe]` may mark a trait's method, whose impls' are then too, and a call of one, through
a bound or a `dyn` as well, is written in an `unsafe` block (`attr.unsafe.1` says no method is
marked today). `Alloc`'s `free` and `resize_in_place` are marked, as each trusts a pointer it
is given. `alloc` is not, if a bad size or alignment makes it fail or trap in each allocator:
to check first, and it is marked too where one does not.

**P157. What the checks' time is spent on, what is left** (`tools/ci.py`, `crates/conformance`,
`crates/moddil` `tests/`, `crates/wasm`; each M). The `test` step
is some 4,000 test-seconds on 32 cores (each test's time, added up; 4,500 before): the
projects on each runner 1,100 (`moddil::projects`), the browser's 700 (`moddil::web`), the
conformance suite 700, the CLI's commands 640 (`moddil::cli`), standard input and output 470
(`moddil::stdio`). Left:
- A conformance test that depends on `mods/moddil` (eight in `main`, two in `items`) checks
  all 28 standard mods in its own process, ten seconds each alone: they are the longest
  tests of the suite. The CLI reads them from the cache of checked mods
  (`moddil_interp::checked::diagnostics`); the suite checks everything itself. Decided: the
  suite trusts that cache for the mods a test depends on, as the CLI does. The test's own
  files are still checked by the suite each time.
- `trace::native` fails in a `test` step now and then: P162.
- A project's `native` and `parallel` tests (`crates/moddil/tests/projects.rs`) are two
  `moddil test` processes that generate the same code at the same time (the code kept is one:
  the runtime is no part of its key), each with a process a core. One after the other (a
  lock on a file a project, measured: `moddil::projects` 1,270 test-seconds to 1,030), the
  second reads what the first kept: once P162 is mended, as the second run is
  then always from kept code.
- `moddil test --interp` runs a project's tests one after another on one thread:
  `compress` takes 21 s alone (43 tests), near 60 s beside the others, and is the longest
  test but one. The tests of a project share nothing: a thread each.
- A process that runs a program on the standard mods lowers what `main` reaches before its
  first step: 1.1 s of `moddil run --interp` of a program that greets (`mir`'s `body` of
  `main`).
- `cargo build -p moddil` and the workspace's tests build two `moddil` programs (their
  crates' features differ), each with a cache of its own: the `tour` and `examples` steps
  check the standard mods again (14 s) after the `test` step did. One build for both.
- Measured and not done: an allocator of its own (`mimalloc` in `moddil`: a check of the
  standard mods 9.9 s to 8.3 s, an interpreted run of `compress`'s tests 24 s to 21 s;
  decided against for now, a C dependency of the compiler for what the cache of checked mods
  mostly saves), and `opt-level = 3` for the tests' build,
  which gains nothing (8.9 s and 21 s; the first build 3 min).

**P159. The cache process runs from a copy of the compiler** (`crates/moddil`
`cache_process.rs`, `reference/2027` and `specs/build-times.md` where they describe it; M).
A cache process is the `moddil` it was started from, and a running program's file cannot
be written again on Windows: one started from a build directory
(`target/debug/moddil.exe`) makes the next build of the compiler fail at its link until
the process is stopped, and it never sees the new compiler it is meant to end for
(`moddil_interp::checked::identity() != compiler` is asked of a file that could not
change).
- `moddil cache start` copies the compiler to `moddil-agent-<hash>.exe` (no `.exe` off
  Windows) and starts that: `<hash>` is of the compiler's identity
  (`moddil_interp::checked::identity`), so one compiler has one copy and a second start
  finds it. Where the copy lies is to settle in the work: beside the cache's database
  (the per-user cache directory) keeps a build directory clean and is the first choice. A
  copy that is there with the same hash is used as it is.
- The process watches the file it was copied from, not itself: when that file is another
  than it was (its identity, or gone), the process ends, as it does today on every
  platform but Windows.
- The copy is removed: by the process as it ends where the platform lets a running file
  go, by the next `moddil cache start` or `stop` otherwise (a copy no process runs from),
  and by `moddil cache clean`.
- A command still reaches the process of its own compiler: the pipe's or socket's name is
  of the compiler's identity, which the copy shares with the original.
- The idle limit is 10 minutes, not 30 (`IDLE`; `MODDIL_CACHE_DAEMON_IDLE` still sets
  another).
- Tests, on Windows and Unix: with a cache process running, the compiler's file is written
  again (a copy of it over itself, then another file in its place) and the process ends
  within its next look; a second start makes no second copy; no copy is left after `stop`.

**P160. Memory that runs out in native code is a trap** (`crates/rt`, `crates/native`,
`crates/moddil` where a test's end is reported; M; [`alloc.md`](../reference/2027/alloc.md)
`alloc.try.1`). A `Vec::with_capacity` too large for the machine (`Vec::<u8>::with_capacity(1
<< 60)`) ends a native run with Rust's `memory allocation of … bytes failed`, and `moddil
test` reports it as a crash of the backend; WebAssembly ends with `unreachable`. The
system allocator's failure becomes a trap of its own class with the call's site, as an
overflow or a bounds check has, on every runner (the MIR interpreter, native code,
WebAssembly, the parallel runtime); the `try_` forms go on failing with `OutOfMemory`.
Tests: the trap's text and exit code on each runner, and a `try_with_capacity` beside it.

**P161. An allocator's loan, what is left** (`crates/mir` `ownership.rs`, `crates/sema` `held.rs`;
[`alloc.md`](../reference/2027/alloc.md) `alloc.view.1`; the first is L, tried on the mods before
it is built whole, the others are M). The loan of an allocator goes with the memory it gave, in
every function, for a loan of a place whose type says it may be an allocator: an impl of `Alloc`,
a `dyn` of it, a bound. Left:
- a type parameter with no `Alloc` bound is not taken to be one, so a generic function that
  owns a value it does not know is an arena, and is given a closure that allocates from it,
  gives the memory back with no loan: `fn h<T>(t: T, f: impl Fn(&T) -> Out) -> String { let
  o = f(&t); o.s }` called with an `Arena` and `|a| make(a)` returns a `String` of an arena
  that is dropped (native code reads freed memory; the interpreter's arena does not reuse
  it). Counting every place of a type not known as a possible allocator closes it and
  refuses ordinary generic code: tried, it is E0317 or E0308 in `mods/collections`'
  persistent list, map and tree, `mods/net`, `mods/prop`, `mods/remote` and `mods/runtime`
  (a value of a type parameter handed to shared state, a borrow of one returned). Decided:
  the call is refused, not the function, as for a linear type (`lin.generic.1`): what a
  generic body does with a value of `T` that would be unsound were it an allocator (drops it
  while memory it may have given lives on) is found from the body, and only a call that gives
  `T` a type that is, holds or reaches an allocator is an error. Generic code is written as
  it is today, with nothing to say in a signature. First a prototype, run on all of `mods/`:
  which generic functions and types it closes to an arena, and how the error names the line
  in the body that does it;
- owned data allocated in an arena leaves a function only inside a view. `fn lex(a: &Arena)
  -> Vec<Tok> from a` (the loan of `a` on a result whose type holds none) would return it
  as it is, checked by the rule that is there: the caller's local takes the loan as it
  does from a view. Not built;
- refused though sound: a value made outside the block that a call in it can write to and
  that holds no storage a call could fill (`let m = Mutex::new(0); with Alloc = &a {
  m.with(|n| { *n += 1; }); } a.reset(); m.with(…)`: a `Mutex<int>` is taken to own
  memory, E0305); an outer `Vec<int>` pushed in the block and read after a reset (the `Vec`
  may have grown in the arena: sound to refuse, and the message does not say to reserve
  outside or copy); a closure that allocates from an arena it captured and writes the
  memory to its argument (E0317 in the closure, though its caller could follow the
  capture); a function given a view of an arena by `&` that writes its memory to a second
  lent place (E0317);
- a copy made of memory in a view is accepted only once the view is dropped before the
  allocator is reset (`let s = o.s.clone(); a.reset();` is E0305 while `o` lives, since
  dropping `o` gives its memory back): right, and the message does not say which value
  still holds the memory;
- a message names a field by its number (`p.0` for `p.a`).

**P162. A test of `mods/trace` that fails now and then** (`mods/trace`, `mods/runtime` or
`crates/native`, `crates/rt`, where the cause is; M once it is found). `moddil test
mods/trace/tests` fails some runs natively: `a task's spans begin in the span it was started
in` (`mods/trace/tests/src/lib.moddil`) counts fewer spans of other tasks than the 7 it
expects, and the count is not one number (3, 4 and 6 were seen). So `trace::native`
(`crates/moddil/tests/projects.rs`) fails a `test` step now and then, for a change that
has nothing to do with it. What was measured, each a small sample:
- 5 of 14 runs failed with the code read from the cache of what a compiler made, the same
  hash seed passing and failing, and none of 6 with `MODDIL_CACHE_CHECKED=off` (main at
  `2f8fc57f`).
- Of 11 runs each, later: 4 failed before a mod's code was kept a mod at a time, 1 after,
  2 after with `MODDIL_CODE_PARTS=off`.
- Not seen on the interpreter or as WASM, and not looked for there.
Two causes were guessed and neither was looked into: code loaded from a kept object
(what a span's task is there: `crates/native` `image.rs`, `lower/kept.rs`), and the order
the test's tasks run in (a count that varies is what an order gives; code read from the
cache starts the tasks sooner, which would change how often and not whether). To do:
- A way to make it fail every time: many runs under each of kept code, generated code and
  the cache off, with `--seed` and `--seeds`, the `parallel` runtime and the `sim` one, to
  say which of them it needs. A seed it fails under each time is the start.
- The cause, and which it is: the test counting spans before the tasks that make them have
  ended, `mods/trace` giving a span to the wrong task, or compiled code that differs from
  the interpreter's.
- The mend where the cause is, and a test that fails each time without it (the seed, or
  the order written out).
- 200 runs of `moddil test mods/trace/tests` with no failure, natively and on the
  `parallel` runtime, from kept code and from generated code.
- Then P157's project tests in turn, which wait for this.

## Potential roadmap

Work that is well enough understood to list, with nothing yet showing it is needed: none is
planned. An item moves to the [Roadmap](#roadmap), with a number, when a program or a
measurement asks for it.

**Checks a condition proves, further** (`crates/mir`;
[`performance.md`: Checks and their elision](performance.md#checks-and-their-elision)). The pass
on instance MIR removes the checks a function's own conditions prove, small tracked bodies of
the prelude are put into their callers first, `moddil perf checks` lists the checks left and
why, and `ci.py verify` runs the suite with the proven checks kept. What it does not do:
- a refinement's predicate as a fact by a place's type (a parameter, a call's result, a field,
  an element): a refined place can hold a value its predicate does not hold of (P135). Nor a
  struct's invariant, which does hold of a struct outside the functions of its impls
  (`contract.invariant.1`, `contract.invariant.2`). Nor from
  a predicate with a call (`self.len()`, a `const fn`), checked arithmetic or a division, from
  a base wider than 64 bits, or in generic code after `refine.base.2`'s check. A small body put
  into its caller loses its marks. Marks taken out leave empty blocks and unused temporaries
  in an instance;
- the 128-bit integers; `checked_to`'s `Some` as the number it was given; a `Vec`'s length
  after a call given the `Vec` by `&mut` alone;
- a user's function put into its caller (a debugger then needs inlining records), and a
  callee that can fail, loops or has cleanup; `to` folded in MIR (the back end lowers it in
  place, and "a hash over bytes" kept its cost);
- `perf checks` for a generic function nothing reaches, and in the language server;
- the pass's time, not profiled (about 2.7 ms of "sorting ints"' 19), and the inliner's
  (0.6 ms); "matching enums and options" was about 2% slower with inlining in a run side by
  side, the cause not found;
- what a callee ensures as a fact, further: a trait's own clauses, read for each impl (a
  clause names the impl's parameter as its body left it); a generic function's for each
  instance; `||`, a call (`result.is_some()`) and a `Vec`'s length in a clause; a clause over
  memory in a function with a parameter that has something to drop; a function a closure may
  `escape` to (its clauses are checked in cleanup code, which is not read); `old(e)` as the
  caller's facts moved, not a range.

**Checks that cannot pass (E1104), further** (`crates/mir`):
- a refinement's check, an invariant of several clauses or with `&&`, and a trait's `requires`
  (each behind a call); a method's own `requires` where its trait has one too; an `ensures`
  certain to fail; a const item as an index or a divisor; `-x` and `%` of the least `int`; a
  default argument; a `Vec`'s index (its body is not put in place in the shared body); a
  literal and then a field written that breaks its invariant; a `defer`'s body whose scope can
  unwind; a clause after one that may trap as it is evaluated; what a refinement's mark or a
  callee's `ensures` gives, and anything after a mark of a value the facts speak of (`let y = 3;
  match y { q: Low => a[20], … }` is not reported);
- for a sized integer: one a constant was assigned to (`let a: u8 = 200; a + 100`), a
  `requires` over one at a call, a quotient, a remainder and a number widened; `usize` and
  `isize`, whose bounds are a target's;
- it is silent in a `test`'s body (no mark says a test expects its trap: an attribute would
  let the others be checked), in a closure's, and in every arm under `if const`, the one taken
  too; its second label, at the clause a call breaks, is only for a clause in the call's own
  file;
- `moddil check` is 4 to 7% slower with it (a `Mono` a function, and each callee's HIR lowered
  to see whether it has a `requires`: a flag in the item tree would do), not profiled.

**Contracts, further** (`crates/sema`, `crates/mir`;
[`correctness.md`: Contracts as syntax](correctness.md#contracts-as-syntax)):
- an anonymous impl's method called by its own type's name (not through `dyn`) does not check
  its trait's contracts: they are checked in the body its vtable calls;
- a contract's call of a trait's method with an effect or an error is not E1102 (a
  function's is): a method's effects and errors may be those of a closure it is given
  (`xs.iter().all(…)`), so the check needs what the call has, not what the method declares.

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

