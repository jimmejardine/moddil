# Roadmap

The single place for planning. The [Roadmap](#roadmap) lists the work left on the language: its
compiler, runtime, tools and standard mods. [BUGS](#bugs) lists faults seen and not yet fixed.
[Showcases](#showcases) lists the applications built with it. Decisions live in each area's
document ([index](README.md)); what was built is in the git history, the reference
(`reference/2027/`) and the crates' READMEs.

## How work is built

- In vertical slices, each running end to end (grammar, checker, MIR, every runner) before the
  next, and landing with its reference paragraphs and conformance tests
  ([`definition.md`: Written with the compiler](definition.md#written-with-the-compiler)).
- Each item is numbered; the numbers are names, not an order. Sizes: **S** an hour or less,
  **M** a few hours, **L** a day or more, **XL** several L packages, built in stages. "Each M"
  is the size of one part of an item. An S, M or L item is a package an agent can finish in one
  go, in a small set of crates, needing no decision first, and ending with conformance tests on
  every runner. Items are independent unless one says otherwise.
- Every decision an item needed is made and written in the item ("Decided:"). A syntax marked
  provisional is settled with the grammar when the item is built.
- When an item is done, remove it; when part of one is, remove that part. A part left for later
  goes into its item, or becomes a new one.

## BUGS

**P162. A test of `mods/trace` that fails now and then** (`mods/trace`, `mods/runtime` or
`crates/native`, `crates/rt`, where the cause is; M). `moddil test mods/trace/tests` fails some
native runs: `a task's spans begin in the span it was started in` counts fewer spans of other
tasks than the 7 it expects (3, 4 and 6 were seen). So `trace::native` fails a `test` step for
changes that have nothing to do with it. Measured, in small samples: 5 of 14 runs failed with
code read from the cache and none of 6 with `MODDIL_CACHE_CHECKED=off`; later 1 of 11 failed.
Not seen on the interpreter or as WASM. Two guesses, neither looked into: code loaded from a
kept object (`crates/native` `image.rs`, `lower/kept.rs`), and the order the test's tasks run
in.
- Make it fail every time: many runs under each of kept code, generated code and the cache
  off, with `--seed` and `--seeds`, on the `parallel` runtime and the `sim` one. A seed it
  always fails under is the start.
- Find the cause: the test counting spans before the tasks that make them have ended,
  `mods/trace` giving a span to the wrong task, or compiled code that differs from the
  interpreter's.
- Fix it where the cause is, with a test that fails each time without the fix.
- 200 runs of `moddil test mods/trace/tests` with no failure, natively and on the `parallel`
  runtime, from kept code and from generated code.
- Then P157's project tests in turn, which wait for this.

**P176. A test of `mods/sync` that failed once** (`mods/sync/tests`; S). `a cancelled task
unwinds at a checkpoint` failed once under `--runtime parallel`, and has not been seen to fail
on the `sim` runtime. It looks like a race in the test, which was not looked into: nothing in it
orders the spawned task and the `halt()` that cancels its scope. On several threads the task may
pass its first `checkpoint()` before the scope is cancelled (`reached` is then true), which
`task.cancel.1` allows.
- Make it fail every time, or often: many runs with `--runtime parallel`, noting which of the
  three values it gives is wrong. If `cleaned` is false, suspect the runtime: the task ended
  without its cleanup, or never started.
- If it is the test's: have the task wait until the scope is cancelled before its first
  `checkpoint()`, so that it gives the same on every runtime.
- 200 runs on the `parallel` runtime with no failure.

**P180. A named argument before a `#[rest]` parameter's own name is dropped unseen** (`crates/sema`
`check/calls.rs`; S). Found by reading the checker line by line, January 2027. With `#[rest(more)]
fn sum(base: int, more: Vec<(&str, int)>) -> int`, the call `sum(1, k: 1 + true, more: v)` is
accepted with no diagnostic: `k: 1 + true` is never checked, never evaluated and never reported. The
other order (`more: v, k: …`) is refused with `E0215`. The cause: an argument whose name is no
parameter's is kept for the rest parameter while that parameter's slot is empty (`rest_named`), and
the kept arguments are used only if the slot is still empty at the end; a later `more: v` fills it.
A call that names the rest parameter and also gives an argument for it to collect is an error, in
either order, and every argument is checked.

**P181. A `bf16` converts to an `f16` without being asked** (`crates/sema` `check/mod.rs`, `widens`;
S). Found by reading the checker line by line, January 2027. `fn half(x: f16)` takes a `bf16` with
no conversion written. The function compares the significands' widths (8 bits for `bf16`, 11 for
`f16`), and its own comment says neither widens to the other: a `bf16` has `f32`'s range of
exponents, and `f16`'s largest value is 65504, so the conversion can give infinity. Float to float
widens only where the exponent's range is no narrower too, and a conformance test in `numbers`
refuses `bf16` to `f16` and `f16` to `bf16`.

**P183. A comparison in a closure moves what it compares** (`crates/sema` `check/closures.rs`; S).
Found by reading the checker line by line, January 2027. With `name` and `other` two `String`s, `let
same = || name == other;` captures both by move: calling `same` twice is `E0303` ("`same` was moved
out of earlier"), and so is any later use of `name`. Outside a closure a comparison borrows its
operands (`check/operators.rs`). The cause: the walk that decides how a closure uses each capture
(`children`, from `Walk::expr`) gives a comparison's operands as values, where a `fmt` string's
holes are given as reads. A comparison's operands are reads, and a conformance test in `closures`
calls such a closure twice.

**P184. A negated quantity is not a quantity to `+` and `*`** (`crates/sema` `check/operators.rs`,
`check/units.rs`; S). Found by reading the checker line by line, January 2027. With `a` and `b` both
`f64[m]`, `a + -b` is refused (`E0224`: "`+` needs one dimension, and these are `m` and a plain
number"), and so is `2.0 * -x`. The cause: `literal_operand` and `check_operand` take any unary
expression for a literal, so `-b` is checked as a plain number; `check/exprs.rs` already asks for a
negated integer literal. The two functions are one list of ten kinds written twice: one function,
which takes a negation only of a literal.

**P185. A large exponent of a unit hangs the checker, and an overflow gives the wrong unit**
(`crates/sema` `check/units.rs`, `units.rs`; S). Found by reading the checker line by line, January
2027. With `a: f64[m]` and `b: f64[cm]`, `a.powi(4000000000) + b.powi(4000000000)` does not end
(`moddil check` was stopped after 40 s): nothing bounds the exponent written, and `Ratio::pow`
multiplies once for each unit of it. Where an exponent does overflow, `UnitTy::mul`, `div` and `pow`
keep the left operand's unit (`unwrap_or_else(|| self.clone())`) and report nothing, as `per_radian`
does. An exponent beyond a small bound is an error of its own, `Ratio::pow` squares, and an overflow
is reported.

**P186. The advice for a sized integer's quantity leads to another error** (`crates/sema`
`check/units.rs`; S). Found by reading the checker line by line, January 2027. `fn metres(x:
i32[cm]) -> i32[m] { x }` gives `E0225`, which says to convert with `.to_unit::<[…]>(Round::…)`;
doing so gives `E0226`, "a rounding mode converts an `int` quantity; a float converts without one".
`E0225` is given for every integer type and `E0226` accepts only `int`: a rounding mode converts a
quantity of any integer type.

**P188. A vector's `%` traps in native code where the interpreter gives 0** (`crates/native`
`lower/body/simd.rs`, and `crates/llvm`'s copy of it; S). Found by reading the native lowering line
by line, January 2027. With `a: Simd<i64, 4>` holding the least `i64` and `b = Simd::splat(-1)`, `a
% b` traps with an overflow under `moddil test` and is `[0, 0, 0, 0]` under `moddil test --interp`;
a scalar `%` of the same values is 0 on both. The cause: the lowering checks a vector's `Rem` for
overflow as if it were `Div`, where MIR asks for that check of `Add`, `Sub`, `Mul`, `Div` and the
shifts only. `Rem` has no overflow check, and a conformance test in `simd` has this case on every
runner.

## Roadmap

**P21. GPU kernels** (`crates/gpu`, `mods/gpu`, `core::gpu`; XL as a whole, each part M unless
it says)
- `&mut` in a kernel: a borrow a function gives back (`iter_mut`, `as_mut`), a borrow of a
  slice, and a slice of an array kept in a value (so a `for` over an array's elements).
- Memory in a variant of an enum among a kernel's parameters (`Option<Vec<f32>>`), and with it
  a `String` among them; text in a `Vec`'s elements.
- Memory that stays on the device (`Buffer<T, dev>`): each launch copies its `Vec`s today (L).
- A method called on an error set (its `Display`) in a kernel.
- `launch_in`: a `Task` to join, and a device as an argument (`launch_in(s, g0, …)`).
- A program that only shows its frames checks for traps every 30th dispatch (a readback of one
  word a tile), so a trap is reported up to 30 frames late.
- Known differences from the CPU: a GPU may take a denormal as 0 (Chrome's software adapter
  does), so `ceil` or a comparison of one differs; only conversions to integers are exact
  (`gpu.int.1`). `Tile::set` outside the tile looks different on the two sides: read, not run.
- Tests missing:
  - a shader the browser refuses, falling back to the CPU (seen by hand);
  - a small integer widened to `f32` without a `to`;
  - `i8`, `i16` and `u16` fields of the parameters;
  - a `for` loop's failure on a GPU;
  - a launch cancelled while the GPU runs it;
  - a built program's trap note (seen by hand);
  - any run on macOS or Linux.
- Not measured:
  - the size and compile time of a kernel with many conversions (about 2 s each on the
    software adapter);
  - what it costs that every failing function writes its error's type;
  - how much lowering a tracked function once per call site grows a kernel's WGSL.

**P23. Documentation tooling** (`crates/syntax`, `crates/sema`, `crates/moddil`; L;
[`docs.md`](docs.md))
- `moddil doc`'s pages as fragments the site includes ([`web.md`](web.md)): today it writes
  Markdown, a file a module.
- A `[[path]]` linked to its page.
- The generated sections `docs.md` lists (effects, error set, contracts, tests), and groups and
  required overviews.
- Snapshot-style expected output ([`testing.md`](testing.md)).

**P29. Running out of memory** (the prelude, `mods/collections`, `mods/alloc`; each M;
`alloc.try.1`, `alloc.checked.1`)
- `try_` forms for the persistent collections other than the list (`PersistentVec`,
  `PersistentMap`, `PersistentSet`, `PersistentTreeMap`, `PersistentTreeSet`): each update
  makes several nodes, and one that fails frees those it made.
- A `try_` form of `fmt"…"`: `s.try_write(&x)` writes one value, and a literal makes a `String`
  first.
- `mods/alloc`'s `Arena` is made with `Vec::new()` and grows its list of blocks with a plain
  `push`, so a program with `alloc = "checked"` cannot install one.
- A mod says of itself that it is checked (`alloc = "checked"` in its own manifest), for every
  program that uses it. Today a dependency's code is checked only through a checked program's
  calls of it.
- The freestanding profiles hold code to these checks: the heap-less one and interrupt handlers
  to `#[no_alloc]` ([`freestanding.md`](freestanding.md)). It waits for those profiles, of which
  none is built.

**P39. Live update, the first step** (`crates/native`, `crates/moddil`; XL, in stages;
[`build-times.md`](build-times.md)). An indirection table in native debug builds, then
`moddil run --watch`, then swaps of changed bodies at suspension points. The later steps of
`build-times.md`'s staging become items of their own.

**P41. The parallel runtime on a large machine** (`crates/native/benches/runtime`,
`tools/ci.py`, `crates/rt`; each M; needs a machine with several NUMA nodes and a network card)
- `ci.py scaling`'s curves to 128 cores. "A contended lock" and "an rc shared across tasks"
  spawn 4 tasks, so past 4 workers their curves show only what idle workers cost: more tasks.
- What a NUMA node's executor allocates coming from that node's memory (node-local allocator
  arenas). Its placement on the node's cores (`crates/rt/src/numa.rs`) is tested on one node
  only.
- Sends without a copy past a size (`io_uring`'s `SEND_ZC`), measured through a network card:
  through the loopback the kernel copies all the same.

**P43. The LLVM release backend** (`crates/llvm`, `crates/moddil`; XL as a whole, each part M or
L; [`compiler.md`: Backends](compiler.md#backends)). Release builds are LLVM's where one is
installed, lowered from instance MIR on one pinned LLVM major version. Left:
- An LLVM where the work is checked: CI's runners install none, so its conformance runner and
  tests are skipped there. A pinned LLVM that CI installs and caches on each OS, and one a
  `moddil` release ships with or fetches.
- A release profile in place of the `--release` flag: optimisation levels, stripping, and
  unused code dropped by the linker on ELF and Mach-O too.
- `--lib` and `--wheel` in release, by LLVM: a library's object and its frames' registration.
- A linker that ships with `moddil` (a release link asks `rustc` for its `rust-lld`), and the
  runtime library built optimised whatever the compiler's own profile.
- What the optimiser is not told yet:
  - what a borrow cannot alias, that it is not null, and what a function only reads;
  - what a runtime function is (never returns, cold, pure, a result nothing aliases), beside
    its signature in `runtime_fns!`;
  - `memmove`, `fmod` and `i128` division as LLVM's own;
  - a `Simd` as LLVM's vector types, where its lanes are slots today (P62).
- The symbols a program and the runtime share, named in one place, with a version `main`
  checks: `MODDIL_RT_LIB` can name a stale runtime.
- Instances lowered on several threads: LLVM's time is most of a release build's, about five
  times Cranelift's on the benchmarks' kernels.
- Debug info: line tables, so a debugger shows lines in a default release build
  (`--backend cranelift` has them, P112), and variables, which the MIR says
  (`Body::variables`).
- Ceilings for the benchmarks' `llvm` column (`crates/native/benches/compiled/budgets.toml`),
  so `ci.py bench` holds its costs as it holds Cranelift's.
- Unwinding:
  - function sections: every function is a global (hidden) symbol the table of frames names,
    which keeps each alive through the link;
  - a call stores its site in the task's block: read from LLVM's inlining records and the
    frames' table instead, a call would cost one store less;
  - `throw` and `raise` behind one entry;
  - AArch64: `raise` and the landing in the runtime are not written. Mach-O objects and COFF
    for AArch64 are not read, so a release build there is `--backend cranelift`'s.

**P44. Python beyond the first bindings** (`crates/py`, `crates/moddil`; each L)
- `async` functions as `asyncio` awaitables, on Moddil's executor.
- More than one call into Moddil at a time (free-threaded CPython's separate pools).
- `moddil bind --lang python`.

**P50. Swift, Kotlin and TypeScript bindings** ([`ui.md`](ui.md); XL).

**P51. WASI components with stack switching** ([`compiler.md`](compiler.md); L; waits for
Wasmtime's support to leave Tier 3). Then JSPI's cost per switch measured on the game client,
and a task's shadow stacks growable on WASM in place of the fixed ones (4 MiB and 256 KiB,
pooled).

**P53. The semantic diff** ([`semantic-vcs.md`](semantic-vcs.md); XL). A diff of definitions,
with each mod's capability changes (which `moddil audit` already reports against the lockfile,
`mod.caps.2`), and content hashes per definition.

**P54. The generated Rust bridge and `moddil migrate rust`** (XL;
[`interop.md`: Rust: the generated bridge](interop.md#rust-the-generated-bridge),
[`adoption.md`](adoption.md#adopting-inside-existing-codebases)). A Moddil mod as a Rust crate,
and Rust crates read from rustdoc's JSON.

**P55. The mechanised core model** in Lean ([`model/`](../model/README.md),
[`definition.md`](definition.md); XL). The reference's core rules are generated from it, and
the conformance suite's core tests are validated against it.

**P56. Packaging** ([`packages-and-supply-chain.md`](packages-and-supply-chain.md); XL)
- Registry dependencies (`moddil.lock` exists; P76 extends it).
- Profiles, and targets beyond `when."<pred>".dependencies`.
- Executables with dependencies of their own.
- `mod name;` with a generating attribute.
- `String`, `Vec` and `core` as `moddil/core-*` mods.

**P57. C headers and C on WASM** ([`interop.md`](interop.md); each L)
- Header import through libclang (`#[c_import]`), with annotation overlays.
- C code in a program built as WASM.

**P60. `moddil bench`** (`crates/moddil`; L). Benchmarks with budgets that fail CI, as
`ci.py bench` does for the runtime's own (`crates/native/benches/runtime/budgets.toml`). The
HFT hot path's latency is measured this way, not checked by the compiler
([`examples/hft-platform.md`](examples/hft-platform.md)).

**P61. Units** ([`units.md`](units.md); `crates/sema`, the runners, `mods/units`; each M)
- Units in wire contracts across tiers, with P65's data contracts: serde writes a quantity as
  its number today.
- Impls of one trait on quantity types that differ only in their unit (`impl T for f64[m]` and
  `for f64[cm]`): units are erased, so E0406 refuses them (`unit.impl.1`).

**P62. `Simd`** ([`performance.md`](performance.md); XL), beyond `reference/2027/simd.md`:
- A `Mask` parameter or result in vector registers: one crosses a call as a byte a lane.
- Lane by lane today: vector integer `/` and `%` (through `f64` lanes, exact for 32-bit
  integers), a checked `*` of 64-bit lanes, and the lanes past the last whole 128 bits.
- AVX2 and AVX-512 through P43's LLVM backend, which is given a `Simd`'s lanes one by one today
  (Cranelift's x64 backend has no 256- or 512-bit registers). `*` and `+` are not contracted
  into FMA, so results stay the same bits.
- `#[multiversion]` for binaries built ahead of time; relaxed SIMD under `nondet`; `Simd` in
  GPU kernels; `#[vectorise]`.

**P64. Generators and coroutines** (XL).

**P65. Data contracts** ([`data.md`](data.md); XL).

**P66. Reconsider self-hosting** (S, a review; after v1;
[`compiler.md`: Staged bootstrap](compiler.md#staged-bootstrap)). What would justify it, and
whether Moddil-core (the stage 0 subset) is the right size to write a compiler in.

**P67. The rc cycle detector** (`crates/native`, `crates/interp`, `crates/rt`, the prelude; L;
[`memory.md`](memory.md)). Debug builds and `runtime-sim` report leaked `Rc` cycles with their
allocation sites. The compiler gives each type a trace of the `Rc`s it holds; the runtime keeps
the live allocations, and at a run's end, or when asked, finds those reachable only from each
other.

**P76. The lockfile** (`crates/project`, `crates/moddil`; M;
[`packages-and-supply-chain.md`](packages-and-supply-chain.md))
- A build whose mod's tree or C code differs from `moddil.lock` says so: nothing checks a build
  against the lock today.
- Git dependencies' commits and signing keys in the lockfile, once mods come from git.

**P78. `#[constant_time]`** (`crates/mir`; L). The compiler check [`security.md`](security.md)
specifies, for the Moddil code around the C calls that handles secrets: comparisons, encodings
and padding.

**P79. A cancelled file operation on the other platforms** (`crates/os`, `crates/rt`; each M)
- macOS and FreeBSD are not run: every file call there is a thread's, ended by a signal
  (`moddil_os::interrupt`). The tests are Linux's and Windows's; those of a FIFO and of a write
  cut part of the way are marked for Linux only.
- Tests missing: a sync and an opening ended on Windows (nothing there makes one wait), and a
  walk blocked in the kernel under `io_uring`.
- A program whose C code handles `SIGURG` loses its handler to the runtime's.

**P98. Per-target code** (`crates/syntax`, `crates/mir`, `crates/interp`; M)
- A const's value per target: a const block or item under `if const` is evaluated once, as the
  host's, where it is to be evaluated for each target the program is built for.
- `target.family`, `profile` and `Os::Wasi`, beside `os` and `arch`.
- `if const` on the target inside a template.

**P100. Compile-time configuration** (`crates/syntax`, `crates/sema`; each M;
`comptime.config.1` and after)
- `if const` around a struct's fields, an enum's variants, and an impl's or a trait's members.
- A configuration's value as an expression (`config.PRECISION` as an `int`), and text values.
- Whether a build is a debug one as a setting: compile-time code that reads `target.debug` is
  run as a debug build's whatever is built.
- The language server finds a program's settings only when it reads the program: a condition
  added while editing counts after the next reload.
- Each setting is collected and checked whole. Sharing what the settings agree on (the mods no
  condition reaches) makes a program with many settings cheaper.

**P107. Mutation testing of `sema` and MIR building** (`tools/`, `crates/sema`, `crates/mir`,
the conformance runner; L to build, then triage a file at a time). Break one rule at a time (a
check removed, a comparison flipped, a branch taken the other way, as `cargo-mutants` does) and
run the conformance suite as the only oracle. A mutant no test fails is a rule the suite does
not pin, and gets a test. Run when asked, not on every CI run.
- To build: `cargo-mutants`; `ci.py mutants [FILE...]`; a way to run the suite on the MIR
  interpreter only; exclusions for `Debug`, `Display` and diagnostic text.
- Scale: `sema` and `mir` are about 46,000 lines, about 8,000 mutants. A mutant takes 60 to
  75 s (a rebuild, then the suite on the interpreter), so a full pass is about 150 hours on one
  job. It runs a file at a time: a 1,500-line file is about 250 mutants, 1.5 to 5 hours.
- Then triage, file by file: each survivor is given a test or marked equivalent.

**P108. A program fuzzer** (`crates/fuzz`, new; L;
[`correctness.md`](correctness.md#differential-testing-of-the-compiler)), in Csmith's and
YARPGen's style:
- Generated valid programs run on the MIR interpreter, native code, LLVM's code and WASM, which
  must give the same results. A trap the MIR interpreter's checker reports is a bug.
- Metamorphic rewrites, for the front end every runner shares: a call inlined, names changed,
  expressions wrapped in blocks, an `if` negated with its branches swapped, independent `let`s
  reordered. Each must give the program's result.
- No input, valid or not, makes the compiler panic.
- Failures are shrunk to a small program, which joins the conformance suite.

**P112. A release build's lines in debuggers** (`crates/native`; M each, the PDB L). gdb on
Linux shows the statement that failed. Left, none of which runs on the machines the work was
done on:
- Windows has no line table until there is a PDB.
- lldb, and macOS's Mach-O through `dsymutil`, have not been looked at. CI's Linux runner skips
  the gdb test where gdb is not installed.
- What a call costs has not been measured on AArch64 Linux.

**P120. Building for another target** (`crates/moddil`, `crates/ffi`, `crates/native`,
`crates/project`; XL; [`targets.md`](targets.md)). `moddil build --target` refuses a target
that is not the host's. A cross build needs:
- the runtime library for the target (`moddil-rt-main` built for it, found by its triple);
- a C compiler, sysroot and linker for the target (where `host_only` refuses today, in `ffi`
  and `link.rs`), and Cranelift built with every architecture;
- a const's value per target (P98), and `moddil fetch` and the manifest's checks taking a
  target;
- a Python of the target's, for wheels;
- processor levels (`+v3`, `+v4`: Cranelift has the presets, C needs its flag),
  `#[multiversion]`, and `+native` for CMake parts and for C that MSVC compiles;
- `--wasm` as a target's name, and `linux-x86_64` as `targets.md` means it (static, no libc:
  the name gives the host's glibc or musl today);
- a run of the AArch64 baselines (ARMv8.0; `apple-m1` on macOS).

**P122. What the benchmarks found** (`crates/interp`, `crates/rt`; `ci.py bench`)
- The MIR interpreter takes 140 to 1,000 times the compiled code's time (370 the geometric
  mean). A profile shows no single cost: operands are found by matching on the MIR each time,
  a struct or array read is copied whole, each call makes a `Vec` of its frame's locals, and
  pending destructors are asked about before every statement. To build: a form of a body
  decoded once, with operands as slots and a place's steps laid out (L).
- "A box's allocation and free" costs 60 to 77 ns alone and 246 ns in a whole run of the table
  on Windows, past its ceiling: the process's heap is as the benchmarks before it left it.
  Decided: each benchmark runs in a process of its own (S).

**P125. Attributes a derive reads** (`crates/sema`, `mods/serde`; each M;
[`comptime.md`: Static reflection](comptime.md#static-reflection); `comptime.derive.reads.1`,
`comptime.type.2`)
- A type as a value in a template:
  - the arguments of a field's type are not named (the `T` of an `Option<T>` field);
  - a type a block named is not asked about in `if const` (`W.implements(Tr)`, whether it is a
    refinement);
  - `W { … }` makes no value of it;
  - a function named by its trait (`default = Default::default`) is no key's value.
- Reflection says whether a refinement has an `impl Default` of its own (`refine.own.1`) or
  only its base's: `f.implements(Tr)` holds for both today. Then `serde` gives a refined field
  the text leaves out (`#[default]`, `#[serde(skip)]`) a default that keeps the refinement, or
  a `DecodeError`, where it traps today; and `cli` takes a refinement marked `#[default]`
  (P129).
- `serde` reads an `f32` as the `f64` the text is, then as the nearest `f32` to what `Display`
  writes of that: a second rounding. Decided: the prelude gets an `f64` to `f32` conversion
  that rounds to nearest, written into the number rules beside `to` (`num.convert.1`), which
  fails on a value that is not exact.
- Tuples of more than four elements have no `Serialize`: a derive function outside the prelude
  has no `#[derive_for]`.

**P127. A model's states explored** (a mod `verify`; M;
[`correctness.md`: Bounded model checking](correctness.md#bounded-model-checking)). A library
first, with nothing of the compiler's: a state, its actions and what must hold in every state;
every state reached from the first, breadth first, up to a bound; and the shortest run to a
state that breaks the rule, which a test replays. Harnesses over a program's own code (`proof`
blocks, task interleavings) come after it.

**P128. Simulation's faults** (`mods/sim`, `mods/net`; each M;
[`determinism.md`](determinism.md#deterministic-simulation-testing))
- A network's delay, duplicates and reordering.
- A clock that jumps.
- A node crashed and restarted as one step: its tasks cancelled, its disk crashed, its
  connections gone.
- Fault points in a program's own code (`BUGGIFY`, an effect that does nothing in production).
- A `SimDisk`'s directory renamed once a file in it is written, and its links.

**P129. A CLI's arguments from a struct** (`mods/cli`, `mods/runtime`, `crates/sema`; each M;
[`lifecycle.md`](lifecycle.md))
- A field's default, and a parameter's, of a type that names a type parameter.
- A refinement marked `#[default]`, once reflection tells its own `impl Default` from its
  base's (P125).
- `#[derive(Config)]`: the layer of a configuration file between the defaults and the
  environment, `Secret<T>` fields read from neither the command line nor help, the variables'
  names from the struct's (`SERVER_PORT`), and `ExitCode::Config`.

**P131. Tests that cannot have changed are not run** (`crates/moddil`, `crates/sema`; L; after
P151; [`testing.md`: Test impact and caching](testing.md#test-impact-and-caching))
- A record on disk of what each test's run depended on (the bodies and signatures it reached,
  its seed, the runner), so a change to a body reruns only the tests that reach it. `moddil
  test` runs every test today.
- The functions whose effects are inferred are checked by one query of the whole program
  (`settled`, `check/needs.rs`), so a change to one body checks them all again. A query for
  each component of the call graph checks only its own.

**P132. Mods a program expects to find** (`mods/`; each M, one an agent;
[`stdlib.md`](stdlib.md), [`data.md`](data.md))
- Compression (`mods/compress`):
  - Zstandard: dictionaries, a stream read and written a piece at a time, a block's codes kept
    for the next, and a parse more than one step lazy (the best level lands between libzstd's
    3 and 19);
  - `zip`: zip64 written, an entry read as a stream, an archive written as it goes, the
    entries' times, and names that are not UTF-8 (CP437);
  - `tar`: an entry read without holding it whole, and pax or GNU headers written for the
    names ustar cannot hold;
  - a `Deflater` flushed before its end.
- `serde`'s formats on a model of their own: a `Serializer` and a `Deserializer` the formats
  implement. Each typed value goes through JSON's tree today, so a float that is not finite, a
  CBOR byte string and a TOML date do not survive a typed round trip, and a typed TOML error
  has no line. The manifest's TOML is still parsed in Rust.
- The terminal (`mods/term`):
  - a change of size told by the OS (`OsTty` asks four times a second);
  - the terminal put back when a program is stopped by a signal, or traps as WASM;
  - a character's width in `mods/text`, where the graphemes are (`term` has a table of its
    own);
  - the keys of kitty's protocol and rxvt's forms, the mouse before SGR, and what a terminal
    can show asked of it (its colours' depth);
  - in the UI: text of several styles, an input of several lines, a layer over the rest (a
    dialog), scroll bars, and a timer in `run`.
- Images (`mods/image`):
  - JPEG: four components (CMYK), 12 bits, arithmetic coding, a file cut short read as far as
    it goes, progressive files written, tables made for the picture, and restart markers;
  - PNG: 16 bits kept, palette and interlace written, gamma and ICC chunks, and APNG;
  - EXIF's orientation, and a picture read or written a part at a time.
- A diff of two large texts in linear space: `text::diff` keeps Myers' whole trace.

**P133. Tools a project expects to find** (`crates/moddil`, `editors/`; each M, the linter and
the profiler L; [`toolchain.md`](toolchain.md))
- `moddil lint` and `moddil fix` ([Linter](toolchain.md#linter)).
- A profiler ([Profiler](toolchain.md#profiler)).
- The toolchain's version in the manifest, fetched when it is not the one running, and
  `moddil update`.
- `moddil guide`: the language's rules and the prelude's surface as text sized for an agent's
  context, generated from the reference
  ([`agent-interface.md`](agent-interface.md#solving-the-cold-start)).
- Zed, Neovim and Sublime Text beside VS Code, on the tree-sitter grammar and `moddil lsp`.

**P134. Tasks run together** (the prelude, `crates/sema`; each M;
[`concurrency.md`](concurrency.md))
- `parallel_map`'s output as uninitialised places, not `Option`s, and a grain size below which
  a half is not split.
- `Split`, by which hash maps and trees take part.
- An anonymous impl's methods borrow each local they read, even a `Copy` one that never
  changes, where a closure holds a copy (`expr.closure.capture.2`).
- An error whose type is a type parameter does not widen to a set that lists it (`Some(e)`,
  `e` an `EA`, as an `Option<EA | EB>`), so `first_ok` keeps its `__widened`. A member's error
  does (`err.set.2`).
- `usize`, `isize` and the `uN` and `iN` widths have no `MIN` and `MAX`.

**P135. Refined values** (`crates/sema`, `crates/mir`; each M;
[`correctness.md`: Refinement types](correctness.md); `refine.base.1` to `refine.base.3`,
`refine.pure.1`). Until the first group is closed, the pass that removes checks does not trust
a refined place by its type.
- Not shown closed:
  - a refinement in an `extern` function's result or a callback's argument (FFI);
  - an `invariant`'s and a contract's calls are not asked what a predicate's are (what can
    differ for the same value over the program's instances, E1102): `invariant
    self.v.capacity() >= 8` is accepted, and a clone breaks it;
  - a program of more than 10,000 instances has an error (E1004) at each refinement with type
    parameters, at each generic `#[no_alloc]` function and at `alloc = "checked"`, in place of
    the check. To write: a walk of what those alone reach, for the type arguments the program
    gives them;
  - the check names the first call that leads to what differs, not each, and its cost on a
    large program is not measured.
- A predicate cannot hand `self` to a function that takes a borrow of a base that is not
  `Copy` (`type Alone = Rc<int> where Rc::strong_count(&self) == 1;` is E0201): only a method
  call takes either a value or a borrow.
- A closure written before the refined value it is given, in a call's arguments, does not take
  its parameter's type from it.
- The rules that refuse a trait are wider than they need be:
  - a refined iterator is no `Iterator` (`fn total(it: impl Iterator<Item = int>)` refuses
    one, though `for x in it` runs): it could be again for a base that holds no `&mut` borrow;
  - a refined map is no `Map` (its `insert` gives an `Option<V>`), and a trait with a function
    generic in its result is refused whatever its bounds;
  - a trait with a function one of whose bounds names `Self` is refused whole (`where Self:
    Default` too), though it is sound where the refinement has that trait from its base;
  - a trait with a const that holds `Self` is refused, where the const's value could be asked
    the predicate when compiling, as a literal is;
  - a base that holds a `dyn` value, a closure or a raw pointer is refused (E1105) whatever
    the predicate reads;
  - E0322 (a borrow that could outlive the check) stays conservative for a call through a
    trait or with bounded type parameters.
- What a refined value cannot be used as, though its base can:
  - a refined `Vec` or array is not iterated by borrow (`for x in &h`), and a `&Head` is no
    `&[int]` (E0201);
  - a refined struct's fields are not read (`g.x` is E0107), and it is not destructured;
  - `swap(&mut p, &mut z)` is E0201 where `swap(&mut z, &mut p)` is accepted: the type
    parameter is taken from the first argument;
  - a literal is taken as a refinement in a `Vec` (`let v: Vec<Pos> = [1, 2];`) but not in an
    array, an `Option`, a `Box` or a tuple (`Some(3)`, `Box::new(3)`, `(1, h)`: E0201);
  - a closure's call is not a lending call (`g(&mut p)` is E0201);
  - a conversion to a refinement is E0402 (`Small::new(z.to::<u8>()?)`);
  - an inline refinement that holds `Self` in a trait's signature is E0102.
- No isolated scope takes a `refinement broken` or an `invariant broken` trap, even for a value
  made and dropped inside the scope. To try: telling a value that lives outside apart.
- A trap's written reason (`?! "m"`, `unreachable("m")`) is printed by `moddil run` and
  `moddil test` only, not by a built executable or by WASM outside the CLI.
- To measure: every `clone` of a type parameter asks `__inherited<T>`; and the interpreter's
  rows of the benchmarks after this work.

**P138. Generic associated types** (`crates/syntax`, `crates/sema`, `crates/mir`; L;
[`types.md`](types.md#generic-associated-types)). `type Of<T>;` in a trait, over types and
consts, with bounds, defined by each impl and named `F::Of<int>`: the trait solver's
projection, coherence, a trait with one not `dyn`-compatible, and `moddil doc`'s pages. No mod
needs one yet: build it when one does.

**P141. Observability** (the prelude, `crates/sema`, `crates/rt`, `mods/trace`; each M;
[`observability.md`](observability.md))
- A `#[rest]` parameter (`expr.call.rest.1`) on a trait's method, so a handler's own operations
  take fields by name; `traced` and `span_in` taking theirs so.
- Interned events ([Compile-time interned events](observability.md#compile-time-interned-events),
  `obs.log.3`):
  - a name of an event's own (`name:`), so its text may change and its number not;
  - a hole of another number type kept as a number;
  - the events' table written beside what `moddil build` builds;
  - a logger in a mod that writes the number and the values to a buffer of the task's.
- A task that traps is not reported as ended to its tracer.
- A launch into a scope (`launch_in`) is its task's span, with no size.
- The exporter (`trace::otlp`) sends OTLP as JSON, one request an export, when asked. Left:
  protobuf, gzip, a batch on a timer, and a retry after a refusal (`Retry-After`, a partial
  success in the answer). A span does not say its task, and the spans of no trace are sent as
  one trace for the whole run.

**P147. Sound programs the borrow checker refuses** (`crates/mir` `ownership.rs`,
`ownership/permits.rs`, `crates/sema` `items.rs`, `traits.rs`, `held.rs`; each M;
[`views.md`](../reference/2027/views.md) `view.borrow.3` to `view.borrow.9`). A call is taken
to do all its signature permits, and a body is held to that.
- A stored closure gives back no borrow of what it owns: `Box<dyn Fn() -> &Vec<int>>` of
  `|| &v` is E0308, though the borrow is used only while the closure lives.
- A task spawned in a loop that borrows what the loop's body made is refused
  (`let tx2 = tx.clone(); s.spawn(|| { tx2.send(i) … })`): `let tx2 = tx2;` in the closure moves
  it in, and there is no `move` closure to say so.
- A closure that captures a `&mut` reached through a borrow (`let m = &mut ms[0]; let mut f = ||
  m(1);`) is E0308 where it is called, as if `ms` came to hold a borrow of itself.
- A function that lends its own local to a closure and gives the closure's result must say
  `R: Owned` (`Mutex::with`). Only `scope`, whose handle's type says it is lent for the call
  alone, gives a result that borrows what the closure captured. A second such type (a
  transaction, a lock's guard given to a closure) needs a way to say the same.
- A cell holds no borrow (`core.cell.2`), so there is no `Mutex<&T>` or `Mutex<Option<&mut
  T>>`, and `Lender::fold`'s accumulator is `Owned`. A cell that ties what it holds to its own
  borrow, as a `Vec<&T>` does, needs the checker to see a write through a shared borrow.
- A place given a borrow that ends keeps it until the place does: a slot written again before
  the local it borrowed ends, or a `Vec` of borrows cleared in the loop that made them, is
  E0308.
- Smaller:
  - a `for` over what a temporary lends (`for c in name.to_uppercase().chars()`) is E0308, the
    temporary ending with its statement;
  - a function given an iterator of borrows gives none back without `from it` (E0310);
  - a destructor written for a type is taken to read every borrow its value holds
    (`view.borrow.9`), so an `Rc<&T>` whose `Drop` reads none is held until it is dropped; and
    a closure that owns a value with a destructor gives no reborrow through it
    (`view.borrow.7`);
  - a borrow of a borrow is not looked through (`rr[0]` on a `&&Vec<int>` is E0205, `u.age`
    through a `&&User` E0107), and a call's result is not a place (`entry(&mut us, "a").age +=
    1` is E0206);
  - one fault can give two E0308 or E0402 (the store and the drop, the bound and its
    supertrait), and a `let` refused for its type's size (`type.size.2`) leaves the next that
    names it with an E0405.
- Gaps in the walks that say what a value of a type holds (`ItemTree::held`, `held.rs`):
  - while items are collected nothing is kept, so a signature's question walks the type again
    each time, and the check of a field for a view (E0309) looks only at the field's own type:
    a struct that is a view only through an associated type of a generic field (`struct A { w:
    W<Foo> }`, `W<T>` holding a `T::Out` that is `&int` for `Foo`) is declared with no error;
  - a type with more than 2^20 parts is "anything" to every question;
  - `size_of_depth` answers 0 past 32 types, so `Copy`'s 64-byte cap is not asked there;
  - `shares_state_in` answers no for an associated type; `no_length_in` does not follow a
    refinement to its base; `secret_in` answers no for a closure, a `dyn` value, an `impl
    Trait` and an associated type;
  - `selfs_reached`, `shares_state_in`, `no_length_in`, `clones_as_it_is`, `holds_rc` and
    `shares_end` do not remember the types they have answered for, so a type many others hold
    is asked once for each way there;
  - `Solver::owned` reads an associated type as its impl gives it only where the solver can
    find the impl;
  - `may_borrow_of` has no tests of its own; and the solver remembers what it found of a type
    (`Solver::known`, `assoc`), which is wrong if an answer hangs on more than the type and the
    bounds in scope: only the tests say none does.

**P150. A body of a thousand locals compiles slowly** (`crates/mir`, `crates/native`; M). One
function of 1,000 `let`s is checked in about 2 s (a debug compiler), then made native code in
12 to 16 s more.
- Native code: all of that time is Cranelift's on one function of 12,000 blocks, two thirds of
  it the register allocator. To find: what the lowering keeps live across every call that it
  could make again where it is used (each local's address).
- A sixth is Cranelift's verifier. Decided: it runs in a debug build of the compiler and in
  the compiler's own tests, not in a release compiler.
- The ownership check of a call given a place that holds a thousand borrows (`all.push(&v)`)
  gathers what the place holds and asks each borrow again, for each call (`Checker::permitted`,
  `lend`: half of the check's time).
- `moddil test` of a file checks the program twice, as two programs.
- `conformance/2027/ownership/drop-many.moddil` at a thousand locals in place of three hundred,
  once its time allows.

**P151. The cache of checked mods and the cache process** (`crates/sema`, `crates/mir`,
`crates/interp`, `crates/moddil`; each M or L; layers 1 and 2 of
[`build-times.md`: Cached builds](build-times.md#cached-builds)). With a release compiler, a
program on the umbrella `mods/moddil` (28 mods) takes 9 to 11 s to check first, 0.06 s
unchanged, and 0.45 s after a change to its own mod. Left:
- The 0.45 s after a change:
  - collecting the program's items on the mods beneath (0.14 s, half of it parsing those mods'
    derived source again);
  - the bodies its instances reach in the prelude and in the generic code of the mods it
    trusts, checked and lowered to MIR in each process (0.05 to 0.2 s);
  - `check_allocation` and `check_predicates` walk all the program reaches where it has a
    `#[no_alloc]` function or a refinement with a predicate.
- The prelude's own share in each process: collecting it (45 ms) and parsing its derived
  source (60 ms).
- A program is collected whole if its own mod has a tagged literal with fields, a
  `#[repr(packed)]` struct, a call in a length, or a const item that is run (`collect::layer`,
  `lengths::layers`). Each becomes a layer of its own.
- A layer for each mod, in the order they depend on each other: today the program beneath is
  every mod but the one being built, so a change to a mod that others of the project depend on
  collects all of them.
- A body checked in the program beneath is checked again in the one on top when it is reached
  (`infer`, `body` and `mir` are queries of an owner in its program). The cache process and the
  language server check it once if an owner of a mod beneath is the one beneath's.
- A program kept whole holds its prelude's items too (1 MiB a program on the umbrella): keep
  the items after the base's alone, once the collector says which of the base's it changed.
- `run`, `build` and `test` ask the cache process, as `check` does. Nothing lists the cache
  processes of other compilers or cache directories that are running.
- `--timings`: the time of each mod and each query
  ([`build-times.md`: Budgets](build-times.md#budgets)).

**P152. The cache of built code** (`crates/mir`, `crates/native`, `crates/llvm`, `crates/wasm`,
`crates/interp`, `crates/moddil`; each L; layer 2 of
[`build-times.md`: Cached builds](build-times.md#cached-builds)). A run's, a test's and a debug
build's native code is kept as an object a mod, so a changed program compiles only the changed
mods' code; a release build by LLVM links an object a mod too, each keyed by its module's text
before the passes (`moddil_llvm`'s `parts.rs`). WASM makes everything a changed program reaches
again. Left, in the order of what each gives:
- **A build that is still one object**: a release build by Cranelift (its line tables are
  written from the whole object's functions), a library and a wheel (`compile_library`), and a
  program whose `main` gives a value with a `dyn` in it (what shows it reads a vtable's type by
  the program's number; that program also lowers its parts before that is known, and then its
  one object).
- **A run's code where objects are not loaded yet**: AArch64 (ELF and Mach-O relocations,
  veneers for calls out of reach) and macOS on x86-64 (Mach-O). `moddil_native::Image` reads
  COFF and ELF for x86-64.
- **A test's code whatever the workers.** A worker's objects are of its share of the tests, so
  a run of other tests (one run again alone, another number of cores) generates its own. One
  object of every test was built and measured, and is slower both ways (a first run 1.5 s to
  5.1 s, a second 0.22 s to 0.39 s, on `mods/collections/tests`). Before it pays: the object
  generated on every core, and one image of the code that the workers share, each with its own
  data.
- **A release build's list without lowering twice**: the program is lowered to LLVM's IR once
  as one module, only to list what it compiles to, then again a module a unit (0.3 s of the
  1.1 s a small program on the standard mods takes to generate after a change; its first build
  generates in 2.9 s to the one object's 2.4 s). `moddil_mir::collect_for` lists the same for
  Cranelift's lowering; LLVM's needs its own `Lowering`, and what it reaches that the list does
  not have is compiled in each module that names it.
- **What a release build copies into a mod's module, chosen by what it gains**: a function of
  another mod is copied in for LLVM to inline by its size alone (48 statements, two calls
  deep). A profile of the benchmarks built both ways says where that loses a call LLVM inlined
  in one module, or copies what it never inlines.
- **LLVM's code loaded, a mod an object**: a `--release` run and test by LLVM
  (`Compiled::compile`, `crate::load`) compile one module in memory and keep nothing.
- **Cranelift's code a function**, for a mod that changed: a mod's object is compiled whole
  when one of its functions changes, or the program reaches one more of them.
  `cranelift-codegen`'s `incremental-cache` keys a function by its IR. First a trap's and a
  call's site (`sites`, `body/trap.rs`, `call.rs`, `frames.rs`) has to be numbered within its
  function: it is numbered in the object in the order compiled, so a change to one function
  changes the IR of every one after it. The object is then put together from functions' bytes.
- **A mod's objects compiled side by side**: a program's objects are compiled one after
  another on one thread at its first run (0.35 s of a small program's).
- **The key of a mod's code without its IR**: everything a changed program reaches is lowered
  to MIR and IR on each run, only to hash it (0.15 s of a small program on the standard mods).
  A key of a mod's own items and of what they name in the mods beneath spares it.
- **A function's types and its MIR**, for every runner, kept a function under the same key. It
  needs MIR and `Inference` in a form that can be written, and source offsets that are the
  function's own (0.1 s of a run of 600 functions).
- **The executable**, a link saved (0.2 s): keyed by the objects, the C code, the runtime
  library and the linker.
- **WASM's function bodies**, for a program that changed, after the key of a mod's code
  without its IR (above), not before. Of the 0.2 to 0.3 s a `--wasm` run of a small program on
  the standard mods takes to make its module after a change, translating Cranelift's IR to
  WASM is 0.02 s and putting the module together 0.01 s; the rest is the MIR and its lowering
  to IR, which a key of the IR needs made. Then a mod's bodies are kept as they are translated,
  before `WasmModule::finish` numbers anything: a body names a function and a data object by
  its symbol and a signature by its types (`Op::Call`, `Op::DataAddr`, `Env::type_index`), and
  the numbers are given as the module is put together, as now. (A numbering that does not move
  would leave every mod a range of the function table and of the types, and a change to what a
  mod reaches moves the ranges after it.)

**P154. Standard input and a stop under the parallel runtime** (`crates/os` `stdin.rs`,
`net.rs`, `crates/sched`, `mods/runtime`; `os.stdio.3`, `task.select.4`)
- Confirm the fix of the hang on Linux (S). `moddil run --runtime parallel
  conformance/2027/main/stdio -- stop < <(printf 'one\n'; sleep 100)` printed `= one` and never
  ended in about one run of six: one arrival made two tokens, and the second chose the arm
  with nothing to take. The fix (`flying`, `Host::brought`) was confirmed by some 20 runs only.
  - Run the command 200 times on Linux, in a loop that fails on a run over 60 s whose output
    has `= one`. A run takes 10 s there, so a shorter limit reports slow starts as hangs.
  - A test of the race that needs no luck, in `crates/os`: a handle opened on a pipe that has
    bytes, `events` taken, `rewatch` before `delivered`, then one token and no more; and the
    same with `delivered` first, where the token is made again. The reader takes its
    descriptor as an argument for this.
- A stop during a half-typed line (M). Once `next` is chosen and has a part of a line, a stop
  waits for the rest of it, where [`lifecycle.md`](lifecycle.md) says no Enter is needed.
  Decided: the arm is chosen only once a whole line, or the end of the input, is there. Until
  then the `select` goes on waiting, a stop can be chosen, and the part that came is kept for
  the next read. `task.select.4` says how a selectable function goes back to waiting; what a
  stop is does not change. A Windows console's read that has begun is left to end, so it may
  need more there.

**P155. A program too large for the compiler** (`crates/sema` `check`, `crates/mir` `build`,
`ownership.rs`, `crates/native`; each S or M)
- Time that grows faster than the nesting, measured with `moddil check` on a debug build: 80
  `for` loops each in the last take 14 s and 200 more than 90 s; a chain of 80 iterator
  adaptors of three kinds more than 60 s; an `Option` or a pattern 200 deep more than a minute.
  Past the stack's size they overflow it. Decided: nesting deeper than 128 levels (blocks,
  expressions, patterns, types) is an error that names the place. Then find the passes that
  take the square.
- A value too large for a frame. `let a = [0; 100000000];` (800 MB) is checked, runs on the
  interpreter, is reported as a bug of the compiler in native code, and overflows the stack as
  WASM. Decided: a local, a temporary, a parameter or a result of more than 1 MiB is an error,
  on every target alike, for each instance in generic code, as `type.size.1` is. The message
  names `Vec`, not `Box::new([0; N])`, which may make the array on the stack first. Frames that
  add up to more than the stack has still trap.
- A `type` item that names itself through another module's is not found by the cycle check of
  one module's items (`type.alias.cycle.1`), and no test says what happens.

**P156. An allocator's methods need `unsafe`** (`reference/2027/prelude` `alloc.moddil`,
`mods/alloc`, `crates/sema`; M; `alloc.trait.1`, `attr.unsafe.1`). A program with no `unsafe`
in it calls `System.free(p, n, a)` on a pointer it did not take from `System`, or twice.
Decided:
- `#[unsafe]` may mark a trait's method; its impls' are then marked too, and a call of one,
  through a bound or a `dyn` as well, is written in an `unsafe` block.
- `Alloc`'s `free` and `resize_in_place` are marked: each trusts a pointer it is given.
- `alloc` stays safe. Each allocator fails or traps on a size or alignment it cannot serve,
  with a test for each allocator in the repository.

**P157. The checks' time** (`tools/ci.py`, `crates/conformance`, `crates/moddil` `tests/`; each
M). The `test` step is about 4,000 test-seconds on 32 cores: the projects on each runner 1,100,
the browser's 700, the conformance suite 700, the CLI's commands 640, standard input and output
470.
- A project's `native` and `parallel` tests (`crates/moddil/tests/projects.rs`) run one after
  the other, behind a lock on a file a project, so the second reads the code the first kept
  (measured: 1,270 test-seconds to 1,030). After P162.
- `moddil test --interp` runs a project's tests on a thread each: it runs them one after
  another today (`compress`, 43 tests, takes 21 s alone and near 60 s beside the others).
- A process that runs a program on the standard mods lowers all `main` reaches before its first
  step: 1.1 s of `moddil run --interp` of a program that greets.
- One build of `moddil` for the tests and for the `tour` and `examples` steps: they are two
  builds with different features, each with a cache of its own, so the standard mods are
  checked twice (14 s).

**P159. The cache process runs from a copy of the compiler** (`crates/moddil`
`cache_process.rs`, `reference/2027` and [`build-times.md`](build-times.md) where they describe
it; M). A cache process started from a build directory (`target/debug/moddil.exe`) holds that
file on Windows, so the next build of the compiler fails at its link, and the process never
sees the new compiler it is meant to end for.
- `moddil cache start` copies the compiler to `moddil-agent-<hash>.exe` (no `.exe` off Windows)
  and starts the copy. `<hash>` is the compiler's identity (`moddil_interp::checked::identity`),
  so one compiler has one copy, and a copy already there is used as it is. Decided: the copy
  lies in the per-user cache directory, beside the cache's database.
- The process watches the file it was copied from: when that file changes or goes, the process
  ends.
- The copy is removed by the process as it ends, where the platform lets a running file go; by
  the next `moddil cache start` or `stop` otherwise; and by `moddil cache clean`.
- A command still reaches the process of its own compiler: the pipe's or socket's name is the
  compiler's identity, which the copy shares.
- The idle limit is 10 minutes, not 30 (`IDLE`; `MODDIL_CACHE_DAEMON_IDLE` still sets another).
- Tests, on Windows and Unix: with a cache process running, the compiler's file is written
  again and the process ends within its next look; a second start makes no second copy; no
  copy is left after `stop`.

**P160. Memory that runs out in native code is a trap** (`crates/rt`, `crates/native`,
`crates/moddil`; M; `alloc.try.1`). `Vec::<u8>::with_capacity(1 << 60)` ends a native run with
Rust's `memory allocation of … bytes failed`, which `moddil test` reports as a crash of the
backend; WASM ends with `unreachable`. The system allocator's failure becomes a trap of its own
class with the call's site, on every runner; the `try_` forms go on failing with `OutOfMemory`.
Tests: the trap's text and exit code on each runner, and a `try_with_capacity` beside it.

**P161. An allocator's loan** (`crates/mir` `ownership.rs`, `crates/sema` `held.rs`; the first
L, the others M; `alloc.view.1`)
- **Memory that outlives its arena in generic code** (L). A type parameter with no `Alloc`
  bound is not taken to be an allocator. `fn h<T>(t: T, f: impl Fn(&T) -> Out) -> String { let
  o = f(&t); o.s }`, called with an `Arena` and `|a| make(a)`, returns a `String` of an arena
  that is dropped: native code reads freed memory. Counting every unknown type as a possible
  allocator refuses ordinary generic code in five mods. Decided: the call is refused, not the
  function, as for a linear type (`lin.generic.1`). What a generic body does with a value of
  `T` that is unsound for an allocator (it drops the value while memory it may have given lives
  on) is found from the body, and only a call that gives `T` a type that is, holds or reaches
  an allocator is an error. First a prototype run on all of `mods/`: which generic functions
  and types it closes to an arena, and how the error names the line in the body.
- Owned data allocated in an arena leaves a function only inside a view. To build: `fn lex(a:
  &Arena) -> Vec<Tok> from a`, the loan of `a` on a result whose type holds none, checked by
  the rule that is there.
- Refused though sound:
  - a value made outside a `with Alloc` block that a call in it can write to, and that holds
    no storage a call could fill (a `Mutex<int>` is taken to own memory: E0305);
  - a closure that allocates from an arena it captured and writes the memory to its argument
    (E0317), though its caller could follow the capture;
  - a function given a view of an arena by `&` that writes its memory to a second lent place
    (E0317).
- Messages:
  - an outer `Vec<int>` pushed in the block and read after a reset is rightly refused, and the
    message does not say to reserve outside or to copy;
  - `let s = o.s.clone(); a.reset();` is rightly E0305 while `o` lives, and the message does
    not say which value still holds the memory;
  - a message names a field by its number (`p.0` for `p.a`).

**P163. LLVM's and Cranelift's lowering say the same things twice** (`crates/llvm` `lower/`,
`crates/native` `lower/body/`, `crates/mir`; XL as a whole, each part M or L). Found by the
codebase review of January 2027: 70 pairs of functions of the same name are half or more the
same, about 1,850 lines, so a change to how MIR is lowered is written twice and can differ.
- Seven methods are the same line for line but for the type of a value (`ir::Value`, LLVM's
  `Value`): `char_option`, `heap`, `take_at`, `element`, `operand_ty`, `drop_dyn` and
  `arguments`. Each is written once, over a trait of what a backend emits, or as a function
  of MIR alone where it emits nothing (`element`, `operand_ty`). What reads no backend's
  types is in `moddil_native::shared` already (S each).
- What each pair decides apart from the instructions it emits goes to `crates/mir`, as a plan
  the backend follows: which runtime function an operation calls and with what arguments
  (`buf`, 270 and 300 lines; `task`, 190 and 250; `str_intrinsic`, `mem_intrinsic`,
  `slice_intrinsic`, `char_intrinsic`, `display_text`), how a place is walked (`place`, 160
  and 200 lines), and how a call is resolved (`resolved`, 134 and 155).
- `simd` is written four times, 240 to 320 lines each (`crates/interp` `natives/simd.rs`,
  `crates/native` `lower/body/simd.rs`, `crates/llvm` `lower/simd.rs`, `crates/wasm`
  `clif_simd.rs`): one table of the operations, their lane types and their checks, which each
  runner reads.
- `statement`, `terminator`, `aggregate`, `const_value` and `scalar_rvalue` are 64% to 89% the
  same: the order of the steps is MIR's, and only the emitted instruction differs.

**P165. Types that hold too much, and the files they fill** (`crates/sema`, `crates/mir`,
`crates/wasm`, `crates/os`, `crates/sched`; each L). Found by the codebase review of January
2027. Eleven source files are over 2,000 lines, and each is long because one type does
everything: its methods all read and write the same large set of fields, so no part can be
read or tested alone. Each is divided into components with private state and a narrow
interface, not into files of the same `impl`.
- The type checker's `Checker` (`crates/sema` `check/mod.rs`) has 57 fields and `Inference` 42,
  and its `impl` is spread over ten files. Groups of fields are components in waiting: the
  hints (`boxed_hint`, `set_hint`, `seen_hint`, `opaque_hint`, `sig_hint`, `hint`), a closure's
  state (`closures`, `closure_control`, `closure_calls`, `checking_closures`,
  `result_closures`, `stored`, `stored_anons`), effects and control (`fx`, `fx_read`,
  `control_uses`, `own_control`, `bound_control`), and the requirements left for the end
  (`kind_reqs`, `copy_reqs`, `assoc_eqs`, `dim_reqs`, `obligations`, `deferred`, `late`).
- The ownership checker's `Checker` (`crates/mir` `ownership.rs`, 3,900 lines) is one `impl`
  of 2,850 lines over 36 fields. Its parts: what each place holds, the loans and when they
  end, moves and drops, a call's permits (`permits.rs` is the one part already apart), and
  the diagnostics.
- `impl Builder` (`crates/mir` `build/exprs.rs`, 2,780 lines in one `impl`, 33 fields),
  `impl Pass` (`proven.rs`, 1,490 lines), `impl Translator` (`crates/wasm` `clif.rs`, 1,730),
  `impl Collector` (`crates/sema` `collect/mod.rs`, 910), `impl ItemTree` (`items.rs`, 920),
  `impl Net` (`crates/os` `net.rs`, 1,040) and `impl Scheduler` (`crates/sched`, a crate of
  one file, 1,070).
- `FnSig` (`crates/sema` `items.rs`) has 51 fields, 20 of them `bool`s that say what kind of
  function it is (`kernel`, `foreign`, `export`, `py_export`, `intrinsic`, `selectable`,
  `const_item`, …). Flags that exclude each other become one enum, and those read together a
  struct of their own (the exports, the FFI's).
- The two compilers' `Compiler` (38 and 34 fields) and `Lower` (23 and 21) are the same
  shapes twice (P163).

**P166. Conventions kept by hand in many places** (`crates/native`, `crates/llvm`,
`crates/wasm`, `crates/gpu`, `crates/rt`, `crates/moddil`; each M, the first L). Found by the
codebase review of January 2027.
- Errors are `String`s: about 760 signatures return `Result<_, String>` (`crates/native` 228,
  `crates/llvm` 191, `crates/gpu` 89, `crates/wasm` 80, `crates/moddil` 52, `crates/sema` 49).
  A message cannot say whether it is the program's fault, a limit or a bug of the compiler,
  and carries no place in the source. One error type for the backends, with a kind and a
  range, which the CLI prints as a diagnostic (L).
- 27 environment variables (`MODDIL_…`) are read in 18 files, each by its name as text, and
  ten are in no document (`MODDIL_LLVM_IR`, `MODDIL_LLVM_OBJECTS`, `MODDIL_STDOUT_LINES`,
  `MODDIL_TEST_TRUST`, …). One module that names each with its doc comment and reads it, and
  a page of the reference generated from it.
- Numbers the compiler and the runtime agree on by hand. `file_what` (`moddil_native::shared`)
  gives 0 to 6, which `os_file_ctl`, `os_file_at`, `os_file_path` and `os_file_paths`
  (`crates/rt` `run.rs`) match as literals, the last arm taking any other number. The exit
  code of a trap, 70, is a literal in `crates/interp` `machine/ffi.rs`, `crates/rt` `run.rs`
  and `crates/wasm` `package.rs` beside `crates/rt-main`'s `TRAPPED`. Each becomes an enum or a
  constant in the crate both sides use.
- A poisoned lock is handled in 91 places of `crates/rt`, `crates/os` and `crates/sched`, and
  `crates/rt` still has 35 `lock().unwrap()`: one helper that every lock goes through.
- Eight dependencies are built in two or three versions (`hashbrown` and `windows-sys` three
  times; `syn`, `bitflags`, `rustc-hash`, `foldhash`, `hashlink`, `io-lifetimes` twice): the
  ones our own crates ask for are brought to one version, and `ci.py deny` holds the rest.

**P167. What the mods write for themselves that the prelude should give** (the prelude,
`mods/`; each S or M). Found by the codebase review of January 2027: the same private helper
is written in several mods.
- A copy of a slice as a `Vec` (`fn copy(bytes: &[u8]) -> Vec<u8>`) four times: `mods/aws-lc`
  `pkey.moddil`, and `mods/crypto`'s `asn1.moddil`, `curve25519.moddil` and `ecdsa.moddil`.
- A text's or a slice's byte at an index as an `int` (`fn byte`) four times: `mods/text`,
  `mods/time` `zone.moddil`, `mods/term` `key.moddil`, `mods/crypto` `asn1.moddil`.
- A number read from bytes, little or big endian (`two`, `number`): `mods/compress`'s
  `zip.moddil` and `zstd.moddil`, and `mods/serde` `toml.moddil`.
- Decimal digits read from a position in a text (`number`, `digits`, `is_digit`): `mods/time`
  `zone.moddil`, `mods/text` `diff.moddil`, `mods/compress` `tar.moddil`, `mods/serde`
  `toml.moddil` and `mods/runtime` `root.moddil`.
- Hexadecimal written and read: `mods/crypto` (`hex`, `digit`), `mods/crypto/vectors` (`hex`,
  `unhex`), `mods/text` (`hex`) and `mods/trace` `otlp.moddil` (`hex16`); and once more in the
  tests of `mods/compress`, `mods/serde` and `mods/image` (`bytes_of`, 16 lines each).

**P168. Small things written twice in the front end and the runtime** (`crates/sema`,
`crates/mir`, `crates/project`, `crates/conformance`; each S). Found by the codebase review of
January 2027. Outside the two compilers (P163) little is repeated: 380 runs of six lines or
more in 110,000. The largest:
- A mod's permissions are seven `bool`s of `moddil_project::Mod` (`stub`, `unsafe_ok`, `os_ok`,
  `ffi_ok`, `runtime_ok`, `alloc_checked`, …), each read by name where it is asked: one set
  of capabilities, which a diagnostic can list.
- The primitive types' names (`"int"`, `"bool"`, `"char"`, …) are matched in four places of
  `crates/sema` (`resolve.rs`, `collect/mod.rs`, `items.rs`, `lower/paths.rs`): one table of
  them.
- A walk over a type's shape (its fields, then its variants) is written twice in each of
  `crates/mir`'s `elaborate.rs` (18 lines), `glue.rs` (17) and `instance.rs` (13), and once
  more between `elaborate.rs` and `validate/drops.rs`: one walk that is given what to do at a
  part.
- `crates/sema`'s `check/exprs.rs` (14 lines), `lower/exprs.rs` (18), `held.rs` (12) and
  `lower/templates.rs` (12) each hold a block twice in the one file.
- Tests that build the same fixture by hand: `crates/mir` `tests.rs` (27 lines twice) and
  `validate/tests.rs` (15), and `crates/os`'s `aio/cancel_tests.rs` and `interrupt_tests.rs`
  (15).

**P169. Documents and tests that fell behind** (`crates/*/README.md`, `mods/`, `tour/`,
`crates/moddil` `tests/`; each S or M). Found by the codebase review of January 2027.
- Four documents give their status as a milestone or a slice the roadmap no longer has (`M0`,
  `M1`, `M2d`, `S5`): `crates/README.md` (its status, its table and its rules: "no code-generation
  backend exists until M1"), `mods/moddil`, `tour` and `model`. Each says what is there today,
  with no milestone.
- `crates/moddil` `tests/cli.rs` is 3,540 lines for 78 tests, most of it scaffolding written
  out each time: `Command::new(env!("CARGO_BIN_EXE_moddil"))` 38 times, a run's output made
  text with `String::from_utf8_lossy` 105 times, and the loop that waits for a program to
  listen on a port 7 times. A few helpers in `moddil_test_support` (a run that gives its exit
  code and both streams as text; a child that is waited for until it listens, and stopped
  when the test ends), then the file divided by what it tests (traps, deadlocks, the network,
  builds, `fmt`, `perf`).
- `tests/stdio.rs`, `web.rs`, `ffi.rs` and `link.rs` each have their own copy of the same
  helpers (`built`, `text`, `tmp`).

**P170. Files that hold several subjects, and names passed as text** (`crates/rt`,
`crates/conformance`, `crates/sema`, `mods/cli`; each M). Found by the codebase review of
January 2027.
- `crates/rt` `run.rs` (2,430 lines) is three things: the tasks' scheduling (its first 1,440
  lines), the 41 `os_…` and `gpu_…` functions compiled code calls (750 lines) and the
  channels' (250). The OS functions become a module that asks the scheduler only to park
  and wake a task; so do the channels'.
- `crates/conformance` `lib.rs` (1,210 lines) holds the six runners (430 lines: the
  interpreter, the three native ones, LLVM and WASM, each an `impl Implementation`), beside
  the suite that runs them: the runners become a module that gives the suite a list.
- `crates/sema` `items.rs` (2,500 lines) defines the item tree's data (`FnSig`, `AdtDef`,
  `TraitDef`, …) and, in one `impl ItemTree` of 920 lines, every question asked of it.
  `mods/cli` is one file of 1,330 lines: the description of a command (`Arg`, `Command`), the
  scan of the arguments and the `Cli` trait.
- A float function is named by text inside the runtime: the compiler passes its number, which
  `crates/rt` turns back into a name (`FLOAT_FNS` in `lib.rs`) and matches in `num.rs`, 19 names
  twice, for `f64` and `f32`, where `crates/mir` has `FloatOp`. One enum both use, and one table
  of its `libm` functions for the two widths. A template's predicates (`is_unit`, `is_positional`,
  `has_attr`, …) are likewise matched as text where they are evaluated (`crates/sema`
  `lower/templates.rs`), with no list a diagnostic could offer from.
- Tests that wait a fixed time for another thread to get somewhere: `crates/os`'s
  `interrupt_tests.rs` and `aio/cancel_tests.rs` (7 sleeps each, a `SETTLE` constant) and
  `crates/moddil` `tests/cli.rs` (8). Each waits for the state it needs, so a loaded machine
  neither fails them nor is waited for.

**P171. What the Moddil sources repeat for want of a way to say it once** (the prelude,
`mods/`, `crates/sema`; the first L, with a decision on its syntax; the rest S or M). Found by
the codebase review of January 2027.
- The prelude writes each integer type's methods out in full: `convert.moddil` has twelve
  `impl`s of 70 to 90 lines (`int`, `i8` … `isize`), the same but for the type's name, 870
  lines for 80; `float.moddil` does so for its four types. An `impl` written once for a list
  of types (`impl for T in (i8, i16, …)`, or a template applied to the primitive types), which
  the checker expands. It is what a user's mod needs for its own families of types too (L).
- A derive's template repeats its checks of the attributes in each `impl` it makes:
  `mods/serde` `lib.moddil` has 52 lines twice (`serialize` and `deserialize`, the `rename_all`
  checks), and `mods/cli` 57 lines twice (an argument made from a field, for a command and
  for a subcommand). Each becomes a `const fn` the two call; if a `const fn` cannot yet
  report an error on a field it is given (`f.error`), that is what is built.
- `mods/compress` has the writer of bits twice (`flate.moddil` and `zstd.moddil`, a `Writer`
  of 20 lines and its methods), and `mods/crypto` `chacha.moddil` and `mods/rand` each write
  ChaCha's quarter round and block: `rand` uses `crypto`'s, or both use one in the prelude's
  reach.
- `mods/collections`' persistent and plain structures share their walks (`tree.moddil` and
  `persistent_tree.moddil`; `deque.moddil`, `persistent_list.moddil` and
  `persistent_vec.moddil`), 8 or 9 lines at a time: small, and a sign of the iterator each
  could be given by one helper.
- `crates/wasm` `core.mjs` is the whole JavaScript runtime in one file of 2,060 lines (tasks,
  channels, files, the network, the GPU): modules by subject, joined when the package is
  made.

**P172. What the checks do not reach, and what is kept by hand for them** (`tools/ci.py`,
`crates/gpu`, `crates/py`, `crates/sema`, `mods/`; each M). Found by the codebase review of
January 2027.
- `ci.py quick` knows what a changed file reaches from a table written by hand (`REACH`): it
  has 47 lines for the compiler's 267 files, so a change to any of the other 211 runs every
  area (220 s, against a few seconds for a file with a line). The table is made by a command:
  each area's tests run with coverage, and a file reaches the areas whose tests run its
  lines. A file the table does not name still reaches every area.
- `crates/gpu` (5,600 lines) and `crates/py` (1,850) have no test of their own: they are
  tested only through the CLI's `tests/gpu.rs` and `tests/python.rs`, which `quick` leaves
  out. Each gets tests of its parts (the shader it writes for a function; the stubs and the
  wheel's layout it makes).
- 68 functions are more visible than their use: `pub(crate)` or `pub(super)` and called only
  in their own file (40 in `crates/sema`, 10 in `crates/mir`), 14 of them plainly `pub`. Rust's
  `unreachable_pub` does not see these; a script in `ci.py clippy` does, and they become
  private.
- Fifteen functions are allowed more than seven arguments (`clippy::too_many_arguments`):
  `simd_vector`, `vector_int` and `vector_mul` (`crates/native`), `quantity_binary` and
  `quantity_method` (`crates/sema` `check/units.rs`), `fn_sig`, `template_methods`,
  `closure_bound`, `called` (`crates/mir` `proven/certain.rs`), and `run_tests_within`,
  `run_tests_kept` and `run_compiled` (`crates/wasm` `run.rs`). The arguments that travel
  together become a struct.
- Of the 29 mods only `mods/moddil` and `mods/aws-lc` have a README: a mod gets one in the shape
  of a crate's (what it is for, what it does not do, where to start reading, what must stay true,
  how to check a change), which `python tools/ci.py links` checks as it does the crates'
  (`tools/check_crate_readmes.py`).

**P173. Crates that depend on one another for the wrong thing** (`crates/interp`,
`crates/mir`, `crates/rt`, `crates/native`, `crates/llvm`, `crates/wasm`; each M or L). Found
by the codebase review of January 2027: four edges of the crates' graph are there for
something that belongs to neither end.
- Checking a program is the interpreter's: `crates/interp` holds the database's making
  (`database`), a program's diagnostics and the cache of checked mods (`checked.rs`, 1,100
  lines), so `crates/native`, `crates/llvm`, `crates/wasm`, `crates/lsp` and the CLI depend on
  the interpreter to check before they compile. These move to a crate of their own, below
  every runner (L).
- `crates/mir` depends on the runtime, `crates/rt`, for the conversions between number types
  and a number's text (`moddil_rt::num`): functions of bits, with no runtime in them. They
  move to a small crate both use, and the compiler's middle no longer builds the scheduler.
- `crates/llvm` and `crates/wasm` depend on `crates/native`, the Cranelift backend, for what
  is not Cranelift's: a loaded image (`Image`), `Threads`, `Options`, `Build`, the host's
  functions and `shared`. With what P163 moves, that is a crate of what the backends share,
  and LLVM's builds without Cranelift.
- The values a `const` leaves for compiled code (`Frozen`, `FrozenRef`, `FrozenValue`) are the
  interpreter's types, which `crates/native` and `crates/llvm` lower: the data moves to
  `crates/mir`, and the interpreter fills it.
- `crates/native` takes `crates/llvm` as a development dependency, for the benchmarks' LLVM
  column, and `crates/llvm` depends on `crates/native`: the benchmarks move to a crate of
  their own, above both.

**P174. Numbers and platforms the types do not tell apart** (`crates/sema`, `crates/mir`,
`crates/rt`, `crates/interp`, `crates/os`; each L, the last M). Found by the codebase review
of January 2027.
- A function, a type, a trait, a file and a type parameter are each a bare `u32`: about 190
  parameters in `crates/sema`, `crates/mir`, `crates/interp` and `crates/native` are
  `func: u32`, `adt: u32`, `k: u32` and the like, and a call's target is
  `Option<(u32, Vec<Ty>)>`. Only MIR's `Local`, `BlockId` and `ScopeId` are types. One type
  for each kind of id, so passing a function where a type is meant does not compile.
- About 1,290 conversions written `as` can drop bits or a sign unseen (`crates/rt` 243,
  `crates/sema` 217, `crates/interp` 207, `crates/native` 170, `crates/mir` 149), in the
  compiler of a language whose own conversions are checked. Most are an id or a count between
  `u32`, `u64` and `usize`: the ids' types above give one checked conversion, and
  `clippy::cast_possible_truncation`, `cast_sign_loss` and `cast_possible_wrap` are turned on
  for a crate once it has none.
- A platform is chosen function by function: `crates/os` `files.rs` has 47 conditions
  (`#[cfg(windows)]` 21 times, `not(windows)` 9, `unix` 9), `aio.rs` 30, and `crates/rt`
  `run.rs` 34 for `wasm32`, with `allow(dead_code)` where a platform leaves a function
  unused (17 places). `crates/os` has `unix.rs` (41 lines) and `win.rs` (150) already: each
  platform becomes a module with the same functions, chosen once, and what is common calls
  it.
- `crates/os` compiles for Windows and for Unix only (its dependencies `errno` and `ctrlc`
  refuse the rest), yet `stdin.rs` and others keep a third branch, `not(any(windows, unix))`,
  that no build reaches: it is removed, or the crate is made to build for `wasm32-wasip1` and a
  check builds it (M).

**P175. One word for several things, and several for one** (`crates/moddil`,
`crates/conformance`, `crates/syntax`, `tools/ci.py`; each S or M). Found by the codebase
review of January 2027.
- How a program is run has a type in each place that asks: `moddil_syntax::Runner` (two flags),
  the CLI's own `Runner` (`run.rs`: native with its options, the interpreter, WASM) and `Backend`
  (`build.rs`: LLVM or Cranelift), `moddil_native::Threads`, the conformance suite's six
  `Implementation`s known by their names as text (`"native, one thread"`, which `skips.toml`
  repeats), and the CLI's tests' own words (`native`, `interp`, `parallel`, `built`). One type of
  the ways to run, with each way's name, that all of them use.
- Seven types are named `Target`: the platform (`moddil_syntax::target::Target`), and six
  private ones that mean something else (`crates/layout` `c_abi.rs`, `crates/mir`
  `build/errors.rs` and `ownership.rs`, `crates/native` `dwarf.rs`, `crates/os` `aio.rs`,
  `crates/sema` `collect/attrs.rs`). Each of the six takes the name of what it is.
- Comments are not held to the width the code is: 63 comment lines of Rust and 21 of Moddil
  are over 100 columns (`rustfmt` and `moddil fmt` leave a comment as written), and the specs
  have some thirty such lines each in `packages-and-supply-chain.md`, `ui.md`, `types.md` and
  `correctness.md`. `ci.py fmt` checks the width, of the comments and of the specs' prose.

**P177. Crate names that no longer say what the crate is** (`crates/`, `Cargo.toml`, every
document that names a crate; L as one change, by a script; the choice of each name is the
user's). Found by the codebase review of January 2027. A crate is renamed in one commit: its
directory, its package, every `use`, `ci.py`'s `REACH` and the documents.
- `moddil-native` is the Cranelift backend and its JIT, and LLVM's code is native too: it
  becomes `moddil-cranelift`, and what every backend shares (P173) `moddil-backend`. The
  conformance suite's runner keeps its name, `native`, which says how the code runs.
- `moddil` is the language, the CLI's crate (`crates/moddil`) and the umbrella mod
  (`mods/moddil`): the crate becomes `moddil-cli`, its binary still `moddil`.
- `moddil-interp` is the interpreter, compile-time evaluation, a program's checking and the
  cache of checked mods; once P173 moves the last two to a crate of their own
  (`moddil-check`), the name fits what is left.
- `moddil-sema` (46,000 lines) and `moddil-mir` (34,000) are each several crates under one
  name: `sema` is names, types, traits, effects, units and the derives' templates; `mir` is
  the IR, the ownership checker, the removal of proved checks and the making of instances.
  The ownership checker (`moddil-ownership`) and the templates are the two that stand alone,
  and a change to one no longer rebuilds the other.
- Three descriptions in the manifests are of an earlier crate: `moddil-rt` ("traps and test
  observations, for now"), `moddil-llvm` ("so far, how its code unwinds") and `moddil-wasm`'s
  crate documentation ("(M1)"). `moddil-os` is the host's side of `core::os`, not an operating
  system's interface in general, and `moddil-project` reads mods: both are named again or
  keep their names with that said first in their documentation.

**P179. Practices the repository does not have yet** (`tools/ci.py`, `.github/workflows`,
`crates/rt`, `crates/sema`, `crates/syntax`; each M). Found by the codebase review of
January 2027.
- Little throws arbitrary input at the compiler. The parser is held to the grammar's recogniser on
  random edits of the corpus (`ci.py grammars`), and that is all: a fuzzer (`cargo fuzz`, or
  `proptest` in the tests) for the lexer on arbitrary bytes, for `moddil fmt` on the same edits
  (it formats or refuses, and formatting twice gives the same), and for the checker on mutated
  conformance tests (a diagnostic, never a panic).
- `miri` is not run on `crates/rt`'s 248 `unsafe` blocks (`loom`, `shuttle` and TSan cover
  their ordering, not their memory): a step that runs the runtime's own tests under it, on the
  nightly toolchain it needs, for what it can run (no JIT, no threads of the OS's).
- The tests' coverage is not measured, which P172's table needs anyway.
- A panic of `moddil`'s own says it is a bug, with the version and the command, and exits with
  101; it does not yet say which file or function was being compiled. The analysis keeps what
  it is at (a query's name and item), and the message gives it.
- `cargo doc` is held to no warning without private items (`ci.py doc`); with
  `--document-private-items` it still gives about fifteen ("is both a function and a
  module"), which the step takes on once they are fixed.

**P182. What a line-by-line reading of the type checker found** (`crates/sema` `check/mod.rs`,
`exprs.rs`, `calls.rs`, `finish.rs`; each S or M). Read line by line, January 2027; the two faults
it found that accept a wrong program are P180 and P181.
- Nothing bounds how deep source nests. The checker's walks (`infer` and `check`,
  `known_bool`, `result_closure`, `result_literals`, `check_mutable`, `check_unique`) recurse
  with the expression, and the parser counts depth only to place comments: an expression
  nested some tens of thousands deep (`!!!…!true`, parentheses, blocks) ends the compiler
  with a stack overflow, not a diagnostic. One limit, where the tree is made, with an error
  of its own (M).
- A `match` loses its check of exhaustiveness (`E0209`) when an arm before the last has any
  error: `errors_before` is counted once before the arms, so an error in an earlier arm's
  body counts as a broken pattern of every later arm (`exprs.rs`, in the match's check). And
  a callee that is no function is inferred twice (`call` in `calls.rs`, then `closure_call`),
  and is shown as `_` in `E0203` ("this is a `_`, not a function") where its type had an
  error.
- Costs that grow faster than the source. A path `Type::name` clones the whole table of
  inference for each impl and each trait with a method of that name (`assoc_fn`; `lends` and
  `for_init` do so up to six times a `for`); `check_lengths` and `check_type_bounds` compare
  each expression's type with a `Vec` of every type seen, where a set would do; and
  `component_of` scans every module four times a call.
- The fields of `Inference` that hold types are listed by hand twice (`resolve_all` in
  `finish.rs`, `map_types` in `mod.rs`), and neither list has `rest_args` nor `set_patterns`:
  a rest parameter's element type still being inferred would reach MIR unresolved. One walk
  over the fields, which both use.
- Repeats and misplaced comments: the tail of `check_mutable` three times (11 lines) with
  `E0302`'s text a fourth; the wrong-number-of-arguments diagnostic (`E0202`) twice in
  `calls.rs` and once in `closures.rs`; "look through one borrow, then the refinements" four
  times in `exprs.rs`. Four doc comments sit on the function before the one they describe
  (`known_bool`, `check_lengths`, `set_hint` and `wrapped_literal` carry the docs of
  `check_type_bounds`, `adt_expr` and `refined_literal`, which have none).

**P187. What a line-by-line reading of the rest of the checker found** (`crates/sema`
`check/patterns.rs`, `closures.rs`, `errors.rs`, `contracts.rs`, `needs.rs`, `lent.rs`; each S or
M). Read line by line, January 2027; the faults it found that refuse a right program or do not end
are P183 to P186. Those marked "to confirm" were read, not run.
- A pattern's parts are walked by three functions, each with its own list of kinds:
  `value_bindings` and `has_missing` (`patterns.rs`) leave out slices, a slice's rest, refined
  and typed patterns, which `mut_binds` (`lent.rs`) has. So `let &[a, b] = v;` on non-`Copy`
  elements is not `E0304` with its advice but the ownership checker's `E0315`. One iterator
  over a pattern's children, which the three use.
- `moddil`'s check of a contract (`contracts.rs`) records an enum as its variants' names: a
  variant whose payload changes type is no break (to confirm). And `E0709`'s text has thirty
  spaces in it, a string continued without its `\`.
- An error type that is itself an error is delivered to a closure's `Fails` and to a `try`'s
  set (`deliver` in `errors.rs`, whose `Closure` and `Try` arms are the same thirteen lines),
  where a function's set filters it, so one mistake gives `E0502` or `E0501` after it; and
  `fmt_in_unit` (`check/units.rs`) drops the result of unifying two units, where its siblings
  report `E0224`.
- To confirm, each with a test: a closure borrowed as `&dyn Fn(&str) -> int` is not held to
  the result and the errors the `dyn` fixes (`unsize` in `needs.rs` drops them on the path of
  a borrow, and keeps them for a `Box` and an `Rc`); a `&mut` element passed to a closure
  is `E0322`, whose advice is what the code already does (`lent.rs`); and a contract's check
  of a `&mut` handed on pairs arguments with parameters by position, not by name
  (`comptime.rs`).
- Dead and slow: the `Escape` arm of `children` and the `!closure` test in `unsize` can never
  decide anything; `captured_evidence` builds a map of every expression for each closure,
  `called_as`, `ask_copies_again` and `ask_type_bounds_again` search lists for each item
  (quadratic); and `settle_keeping`'s list of impls to ask grows with no bound on its rounds.

**P189. What a line-by-line reading of a function body's native lowering found** (`crates/native`
`lower/body/`: `call.rs`, `rvalue.rs`, `simd.rs`, `simd/vector.rs`, `task.rs`, `place.rs`, `num.rs`,
`mod.rs`; each S or M). Read line by line, January 2027; the fault it found that a program shows is
P188. Each is to be looked for in `crates/llvm`'s lowering too (P163).
- To confirm with a test that counts allocations: the memory of a `Box<dyn FnOnce>` given up
  to its call is freed only where the call returns (`call.rs`, `free_after`). Where the
  closure fails, or its task is cancelled inside it, the code goes to the error edge or the
  landing pad first, and nothing frees the box, which MIR has moved.
- An offset is cut to 32 bits signed where an enum's tag or niche is read and written
  (`rvalue.rs`, `niche.offset as i32`, four places), and `moddil-layout` allows a type of up
  to 4 GiB: for a niche more than 2 GiB into a value behind a pointer the offset is negative.
  `place.rs`'s `offset` does it rightly, with a 64-bit add. Either every offset goes through
  it, or a type over 2 GiB is an error where its layout is made.
- A helper's result that is not a scalar has its first eight bytes loaded as an `int`, and
  says nothing (`call.rs`, under "A pointer is a word; anything else, an int", which is not
  what the code does either): it is an error. `CONVERSIONS.iter().position(…).unwrap_or(0)`
  (`num.rs`) takes an unknown conversion for the first in the list.
- Code that cannot run or does nothing: the closure's test in two arms of the locals' `match`
  (`mod.rs`), which an earlier arm has taken; the mask operations' arm in `simd.rs`, returned
  from a hundred lines before; `number_words`' parameter `ty` and the `I128` fallback of a
  number's storage (`num.rs`); and `band(below, below)` in the check of a vector's negation.
- Written more than once: the amount a rotation turns by (12 lines, `simd.rs` and
  `simd/vector.rs`); the buffer an error is written into (four times, `task.rs` and
  `call.rs`); the `Rc` and the `Box` arms of `Unsize` (12 lines, with a vtable's offset
  `3 * w` as a bare number here and in `call.rs`); a float's unary operations, for the chunks
  and for the tail; a value staged for the runtime (`DropIn` and `Send`, 8 lines); and a
  `PlaceRef` written out field by field six times where `PlaceRef::at` and one more
  constructor would do.

**P190. What a mod exports to C, as a line-by-line reading found it** (`crates/native`
`lower/header.rs`, `lower/c_abi.rs`, `crates/sema` `collect/sigs.rs`; each S). Read line by line,
January 2027, not run: each gets a test in `conformance/2027/ffi` or the CLI's `tests/ffi.rs` that
compiles the header with a C compiler.
- The header declares only the structs the exported signatures name, not the structs those
  hold: a `#[repr(C)]` struct with a field of another, or a pointer to another, gives a
  header that uses a type it never defines (`structs_in` does not look at fields). Every
  struct reached is declared, those a struct holds by value before it.
- A refined type in an exported signature, which the checker allows by its base, is written
  `/* Small */ void` (`c_type_name` has no arm for it): it is its base's C type. And `u128`
  is written `__int128`, signed, where a `*const u128` reaches it: `unsigned __int128`.
- `#[export(status)]` is accepted on a function of any result (`-> int` checks and runs),
  where the reference says it gives an `i32` (`ffi.export.2`), and the wrapper's path for a
  trap returns an `i32` whatever the signature says, which Cranelift's verifier would refuse.
  The checker refuses the attribute on another result.
- Two mods that each declare the same variadic C function (`extern fn printf(…, ...)`) make
  the thunk `moddil_va_printf` twice: the thunks are kept by the item and named by the C
  name, so the second definition is refused. They are kept by the name.
- A result struct is set to zero a byte a store (`c_abi.rs` on a trap, and `entry.rs`), so
  the code grows with the struct, where `copy_bytes` loops above 256 bytes: one `zero_bytes`
  beside it. And the wrapper's room for an error, a fixed 64 bytes behind a test that is
  never true (an export cannot fail), is removed.

**P191. What a line-by-line reading of the rest of the native lowering found** (`crates/native`
`lower/`: `units.rs`, `kept.rs`, `compile.rs`, `mod.rs`, `body/buf.rs`, `body/rebias.rs`,
`body/ffi.rs`, `body/operand.rs`; each S). Read line by line, January 2027.
- Doc comments on the wrong function or of an earlier crate: `moddil_exit_code`'s sits on
  `shows` (`compile.rs`) and `static_ref`'s on `const_of` (`body/operand.rs`), each leaving
  its own function with none; the rebias glue is said to give an `i8` and gives nothing
  (`body/rebias.rs`); and `lower/mod.rs` opens with "slices C0 and C1" and a link to
  `crate::layout`, which is `moddil_layout`.
- Written twice: `SetCapacity` and `TrySetCapacity` (15 lines, `body/buf.rs`, with the clamp
  to `i64::MAX / stride` a third time); the `Claim` and the `Glue` arms in `shared` and in
  `rebias` (9 lines); a cached entry made `Ready`, its linkage name and the entries' tuple
  type in `units.rs` and in `kept.rs`; the widening of a small C integer in `foreign` and
  `fn_ptr_call` (`body/ffi.rs`); and the check of "more sites than a number holds", run
  twice on one path (`units.rs`).
- To confirm: a mod's part takes its symbols' tag from the mod's name alone (`tag` in
  `units.rs`), so two mods of one name in a program would give one `moddil_site_base$…`
  twice at the link; and a part's code holds numbers of items counted over the whole program
  (`moddil_callback_{f}`, an error's tag), so a change to the program's own mod may change
  the key of every dependency's part and compile them again, against what the parts are for.

## Showcases

The applications built with Moddil: each proves a part of the language on a real program, and
what it needs of the language becomes an item of the [Roadmap](#roadmap). Their designs and
their order are in [`examples/`](examples/README.md).

**P42. The Hashiverse CLI and native client**, phase A, through the C ABI
([`examples/hashiverse.md`](examples/hashiverse.md); XL). Its durations and sizes are
quantities (`500[ms]`, `64[MiB]`, [`units.md`](units.md)).

**P45. Talk**, text to speech, published as `moddil-talk` ([`examples/talk.md`](examples/talk.md);
XL): on the CPU pool first, then on WebGPU.
- `moddil/tensor` loading safetensors, memory-mapped, with shapes checked at load time
  ([`accelerators.md`: Loading model weights](accelerators.md#loading-model-weights)).
- `moddil/audio`, the `Audio` effect with OS, Web Audio and simulated handlers
  ([`stdlib.md`: Audio](stdlib.md#audio)).
- English G2P: a lexicon, with a small open-weights neural model for unknown words.

**P46. The web store**, a backend service: its API with `sql`, HTTP and deterministic
simulation ([`examples/web-store.md`](examples/web-store.md); XL).

**P48. The browser clients**: the Hashiverse web client and the game client (XL; after P42 and
P46).

**P49. fumoca** ([`examples/fumoca.md`](examples/fumoca.md); XL). Its `engine`, `sim` and `gpu`
replaced together, and its workbooks compiled to kernels through a `dyn_kernel` shader-builder
mod, with bindings typed and checked at launch
([`accelerators.md`](accelerators.md#kernels-built-at-run-time)).

**P52. moddil.com** with the playground ([`web.md`: Hosting](web.md#hosting); L; once `/play`
runs real programs). Cloudflare Pages, with Astro (Starlight) for the site and, after P23,
`moddil doc`'s API pages and checked code blocks. The compiler's download for the playground
(estimated in the tens of MB) and its compile speed in the browser are measured against
[`toolchain.md`](toolchain.md#playground-learning-without-a-repl)'s budget.

**P59. The Mandelbulb browser program** as an exported `Flight` the page drives, in the Svelte
app (`crates/wasm`, `crates/moddil`, `mods/gpu`, `mods/web`, `examples/mandelbulb`; XL).
`examples/mandelbulb/web/app/src/App.svelte` says what `Flight` is: `Flight.new(context)` (a
promise), `frame(input, dt)` each animation frame, `camera()` and `set_camera`, `set_power`,
`set_iterations` and `max_steps()`, with `Camera` and `Input` plain objects. It needs:
- WASM exports of a struct with methods (`#[export]` on a struct and its impl,
  [`ui.md`](ui.md)), on a long-lived instance: the glue runs only `main` today, setting up its
  memory and stacks at each `run`.
- `moddil bind --lang typescript` (part of P50): the ES module and `.d.ts`, a struct of `pub`
  fields an interface, one with private fields a class over a handle; and `moddil build
  --target wasm32-browser`, which the app's `package.json` calls.
- Exported methods that suspend, as `Promise`s (JSPI's `promising`), and that use capabilities:
  exports reject effects and suspension today (E0222).
- A `GpuRoot` on a canvas context the page owns, outside `main`: `core.mjs` makes its own
  canvas, overlay and input listeners now, and the frame loop is Moddil's
  (`Window::next_frame`), not the page's.
- Then `web/` reshaped around `Flight`, the app built in CI, and a browser test of it beside
  `crates/moddil/tests/web.rs`'s.

**P70. Deeper Mandelbulb zoom by perturbation** (`examples/mandelbulb`; L). The flight stops
1e-4 from the surface, where a pixel is about `f32`'s step near the bulb (2.4e-7): the formula
needs each point's absolute position, so camera-relative `f32` cannot see finer. With
perturbation the CPU traces a reference orbit at the camera in `f64` (or wider), and the kernel
traces each pixel's small difference from it in `f32`, as deep-zoom Mandelbrot viewers do. The
power-8 step's difference formula is the new part. Then `MIN_DISTANCE` can fall by orders of
magnitude.

## Potential roadmap

Work that is well enough understood to list, with nothing yet showing it is needed: none is
planned. An item moves to the [Roadmap](#roadmap), with a number, when a program or a
measurement asks for it.

**Checks a condition proves** (`crates/mir`;
[`performance.md`: Checks and their elision](performance.md#checks-and-their-elision)). What the
pass that removes proven checks does not use or do:
- A refinement's predicate as a fact by a place's type (a parameter, a call's result, a field,
  an element): a refined place can hold a value its predicate does not hold of (P135).
- A struct's invariant, which does hold of a struct outside the functions of its impls
  (`contract.invariant.1`, `contract.invariant.2`).
- A predicate with a call (`self.len()`, a `const fn`), checked arithmetic or a division; a
  base wider than 64 bits; generic code after `refine.base.2`'s check.
- A small body put into its caller loses its marks, and marks taken out leave empty blocks and
  unused temporaries in an instance.
- The 128-bit integers; `checked_to`'s `Some` as the number it was given; a `Vec`'s length
  after a call given the `Vec` by `&mut` alone.
- A user's function put into its caller (a debugger then needs inlining records), and a callee
  that can fail, loops or has cleanup; `to` folded in MIR.
- `perf checks` for a generic function nothing reaches, and in the language server.
- The pass's time and the inliner's are not profiled; "matching enums and options" was about
  2% slower with inlining, the cause not found.
- What a callee ensures, as a fact:
  - a trait's own clauses, read for each impl;
  - a generic function's, for each instance;
  - `||`, a call (`result.is_some()`) and a `Vec`'s length in a clause;
  - a clause over memory in a function with a parameter that has something to drop;
  - a function a closure may `escape` to;
  - `old(e)` as the caller's facts moved, not a range.

**Checks that cannot pass (E1104)** (`crates/mir`). What is not reported:
- Behind a call: a refinement's check, an invariant of several clauses or with `&&`, and a
  trait's `requires`; a method's own `requires` where its trait has one too.
- An `ensures` certain to fail; a const item as an index or a divisor; `-x` and `%` of the
  least `int`; a default argument; a `Vec`'s index.
- A literal and then a field written that breaks its invariant; a `defer`'s body whose scope
  can unwind; a clause after one that may trap as it is evaluated.
- What a refinement's mark or a callee's `ensures` gives, and anything after a mark of a value
  the facts speak of (`let y = 3; match y { q: Low => a[20], … }`).
- For a sized integer: one a constant was assigned to (`let a: u8 = 200; a + 100`), a
  `requires` over one at a call, a quotient, a remainder and a number widened; `usize` and
  `isize`, whose bounds are a target's.
- Anything in a `test`'s body (an attribute saying a test expects its trap would let the
  others be checked), in a closure's, and in every arm under `if const`.
- Its second label, at the clause a call breaks, is only for a clause in the call's own file.
- `moddil check` is 4 to 7% slower with it, not profiled: each callee's HIR is lowered to see
  whether it has a `requires`, where a flag in the item tree would do.

**Contracts** (`crates/sema`, `crates/mir`;
[`correctness.md`: Contracts as syntax](correctness.md#contracts-as-syntax))
- An anonymous impl's method called by its own type's name (not through `dyn`) does not check
  its trait's contracts: they are checked in the body its vtable calls.
- A contract's call of a trait's method with an effect or an error is not E1102 (a function's
  is): a method's effects and errors may be those of a closure it is given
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
- AArch64's rule that a struct is not split between registers and the stack holds only as far
  as Cranelift assigns registers; the tests stay within them.
- `panic`: only bugs trap (`unreachable`, `todo`, `assert`, `?!`), by design so far.
