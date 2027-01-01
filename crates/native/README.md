# moddil-native

## What it is for

The Cranelift backend: instance MIR lowered to Cranelift IR, then run in process by Cranelift's JIT
or written as an object for `moddil build`. It also holds what the other backends share with it: a
loaded image, the host's functions, and the choices of lowering that are no backend's own.

## What it does not do

- It does not optimise for release: `moddil-llvm` does. This is the backend of `moddil run` and
  `moddil test`.
- It does not write WebAssembly: `moddil-wasm` translates the Cranelift IR this crate builds.
- The name says how the code runs, not what the crate is: LLVM's code is native too (the roadmap
  renames it).

## Where to start reading

- `run_test`, `run_main`, `Tests` and `build_object` in `src/lib.rs`.
- `src/lower/`: MIR to Cranelift IR. `src/lower/body/` is a function's body: `src/lower/body/emit.rs`
  has the instructions, for the lowering `moddil-lower` writes once for every backend.
- `src/jit.rs` and `src/image.rs`: code made in process, and an object loaded.
- `src/backend.rs`: the `Target` trait that the JIT, an object and the WASM module each are.

## What must stay true

- Code it cannot compile yet is `Native::Unsupported`, said aloud, never wrong code:
  `conformance/2027/skips.toml` lists each such test. What it met is a `CompileError`
  (`moddil-mir`), whose kind says whose matter it is: a new error picks the one it is.
- A compiled run gives what the interpreter gives: the conformance suite's `native` runners.
- A runtime function is called by its `RtFn`, whose signature is `moddil-rt`'s (`src/lower/rt.rs`).

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-native`
  runs this crate's own tests.
- What LLVM's lowering would repeat goes in `crates/lower`.

## In more detail

The native backend: each function's MIR
is lowered to Cranelift IR and compiled by `cranelift-jit` into executable memory in the
compiler's own process, so `moddil run` and `moddil test` need no linker; or, for `moddil build`,
by `cranelift-object` into an object file, linked with
[`moddil-rt-main`](../rt-main/README.md). The lowering is generic over Cranelift's `Module`,
so both are the same code.

- **What it compiles** grows in slices: C0 covers scalars (`int`, `bool`, `char`, the sized
  integers and the floats), arithmetic with its checks, control flow and direct calls of
  non-generic functions. Anything else a program reaches is reported as not supported yet.
- **Instances** are `moddil-mir`'s: a function, test or closure with its type arguments is
  compiled once, the first time lowering names it, from its own body (`Mono::code`), whose
  types are the instance's: the lowering reads a local's, a conversion's and a callee's types
  off the body and substitutes nothing. What a call runs is `Mono`'s answer, and a call has an
  error edge only if it can fail. Which locals live in memory is the body's answer too
  (`Body::address_taken`), as is which are only ever used whole (`Body::used_whole`), which a
  `Simd` kept in vector variables must be, and a `select`'s arms are the terminator's. Each is declared under its symbol name (`moddil-mir`'s
  `Instances`: `_M`, the mod, the module, the item and the type arguments), local to the
  module, so an object file's symbols, a profile and a linker's map name the program's
  functions. A type's drop glue and rebias glue, and an anonymous impl's method as a vtable
  calls it, are bodies declared the same way, under `_M$drop.`, `_M$rebias.` or `_M$thunk` and
  the type. The shims the host, the runtime and C call are `moddil-mir`'s to name and to list
  (`Shim`): a task's code is its closure's symbol with `$task`, a drop for the runtime its
  type's glue's with `$c`. What a program compiles to is `moddil_mir::collect_for`'s list from the entry points:
  the lowering declares it first, then compiles, and a debug build checks that nothing
  else was declared and nothing listed left out. A call of a function that cannot unwind
  (`Mono::effects`) has no landing pad.
- **Drops** are the MIR's: an instance's body has its drops elaborated for
  the instance's own types, so a `Drop` is a call of the type's drop glue where the MIR says
  the place holds a value, and a drop flag is a local like any other. The lowering keeps no
  flags of its own, and a destructor's body drops `self`'s fields one by one. Drop glue is
  `moddil-mir`'s too (`Code::Drop`): a body compiled like any other, a function per
  type, without preemption checks. What is left to the lowering
  ([`moddil-lower`'s `drop.rs`](../lower/src/drop.rs)) is the `Drop` itself: a call of the
  type's glue, or of the glue in a `dyn` value's vtable; and the leaves glue calls, a
  `Buf`'s storage freed (`Buf::__free`, by its vtable's size and alignment for a
  `Buf<dyn Trait>`) and a handle's destructor, a call of the runtime.
- **Traps** leave by exceptions ([`src/lower/unwind.rs`](src/lower/unwind.rs),
  [`moddil_rt::unwind`](../rt/src/unwind.rs)). A failed check calls `moddil-rt` to record
  where, its site's top bit set if no isolated scope takes the trap (`moddil_rt::UNCONTAINED`:
  a refinement's predicate or a struct's invariant, `TrapClass::ends_the_program`,
  `task.isolate.1`); a trap that ends the run throws one no Moddil code handles, and unwinding (a cancelled
  task, or a trap an isolated scope takes) runs each frame's cleanup, a `try_call`'s handler,
  then throws on. A call at a point without cleanup is a plain call, and one that returns
  checks its status only for an error, where the function returns one: only a function that
  can fail does (`Compiler::returns_status`; a call through a vtable goes by the trait's
  declaration, `Compiler::slot_fails`, and a function that differs from its slot is compiled a
  second time for it, `Compiler::declare_for_slot`), and takes where its error goes. A check
  that fails, a call too deep and a throw jump to a block their function shares for each
  (`ColdPaths`, [`src/lower/body/trap.rs`](src/lower/body/trap.rs)), so each costs a constant
  and a jump where it is. Where the function's lines are kept for a line table (a release
  object, ELF or Mach-O), the blocks that record a trap and throw are shared by the checks of one
  statement only, so a debugger stopped at `moddil_rt_trap` or `moddil_rt_throw` shows the
  statement that failed in the frame above. The shims the host and the runtime call catch any
  exception and return its status, so a trap in a test never takes the process down. Each
  module's table of handlers is registered as the JIT finishes it, or written into the object
  as `moddil_unwind_table`. WASM's module, built through [`backend`](src/backend.rs), writes no
  table: it translates the runtime's `throw` and each `try_call` to WASM's exceptions, whose
  handlers the engine finds (`Target::UNWIND_TABLES`).
- **A call counts itself** ([`src/lower/frames.rs`](src/lower/frames.rs),
  [`moddil_rt::frames`](../rt/src/frames.rs)): how deep a task's calls are is a word of a block
  the task has, whose address every function finds in the pinned register (`r15`, `x21`),
  which shims set and the unwinder sets again where it lands. A call of a Moddil function
  loads the word, compares it plus one with the limit, stores it, and takes one off after it
  returns; only the call too deep calls the runtime. A body with cleanup code reads the depth
  as it begins, and each landing writes it back. A call of the runtime's (but its leaves,
  `RtFn::leaf`) or of C's stores the frame pointer first, where a trap's walk of the frames
  begins; the table lists each counted call's return address with its site, known by the
  source location the call's instruction alone has. A call is a safe point, as a loop's
  back-edge is, by that one comparison: in code that may run on several threads the limit
  is a word of the runtime's, which it makes 0 to ask the running task to give way, and the
  call whose depth is not below it asks the runtime which it is (`RtFn::AtLimit`). A module that is translated (WASM) has no such register: its code finds the
  block through a word of its data, a call stores its site in the block, and the counting
  is two functions of the module's own, for its size.
- **The target** is a description, `moddil_layout::TargetSpec`
  ([`src/lower/compile.rs`](src/lower/compile.rs), `isa`): Cranelift's ISA is looked up by its
  triple and given its processor. An object (`build_object`'s `Build::target`,
  `build_library`) is for the target's baseline unless it asks for `Cpu::Native`: on x86-64,
  x86-64-v2 (SSE3 to SSE4.2, POPCNT, CMPXCHG16B), so `floor`, `ceil` and `trunc` are `roundsd`,
  a bit count is `popcnt` and a vector's blends and shuffles single instructions, with no AVX
  (no VEX encodings), FMA, BMI or LZCNT, whichever machine builds it; on AArch64, ARMv8.0
  (atomics without LSE), or an Apple M1's features on macOS. The JIT compiles for
  `TargetSpec::host().native()`, what `cranelift_native` detects, as it runs here. The
  description also gives the lowering its word, which `if const` branches it compiles, and how C
  passes structs. A target whose architecture this Cranelift is built without (any but the
  host's) is refused by name.
- **`unsafe`** is confined to `jit.rs`, which calls the finished code, `arena.rs`, which
  maps its memory, and `image.rs`, `lower/kept.rs` and `lower/units.rs`, which load an
  object's.
- **A run's code, kept** ([`lower/kept.rs`](src/lower/kept.rs)): `Tests::compile_kept` and
  `run_main_kept`, which `moddil test` and `moddil run` use, compile what the entries reach
  into an object file (Cranelift's, for this machine's own processor, not position
  independent) and load it in place of the JIT's code ([`image.rs`](src/image.rs): its
  sections copied into one block of memory that can run, its COFF or ELF relocations for
  x86-64 applied, what it names outside itself found among the runtime's functions and words
  and the C libraries loaded, its `moddil_unwind_table` registered). The object is kept in
  the cache of what the compiler made (`moddil_interp::checked::made`) with what a run reads
  beside the code (each entry's symbols and types, the sites, the types of its vtables),
  under the key of the program whole, the entries, the threads and the processor's features:
  the next run of the program as it is loads it and generates nothing. Where objects are
  not loaded (AArch64, macOS), under ThreadSanitizer, or with the cache off, the JIT compiles
  as before. `moddil-llvm` loads its objects with the same `Image`.
- **A run's code, kept a mod at a time** ([`lower/units.rs`](src/lower/units.rs)): where the
  program's functions are listed before any is compiled, the code is an object for each mod
  that has some of it and one of the prelude's, loaded together (`Image::load_all`: a symbol
  one object names and another defines is the other's address, and each object's
  `moddil_unwind_table` is registered, its sites counted from where the object's begin).
  An instance that names anything of the program's own mod is in that mod's object; any
  other in the object of the mod its item is written in. A module that wraps Cranelift's
  (`Unit`) hashes each function's IR, each datum and each declaration into the object's key
  and compiles nothing until the key is known: an object kept under it
  (`moddil_interp::checked::made_units`) is read in place of the compiling. So that an
  object is the same whatever the rest of the program is, its functions are compiled in the
  order of their names, another object's function and a `const`'s slot are symbols, and a
  site's number and a vtable's type number are the object's own, added to a symbol the
  loader gives its value (`moddil_site_base`, `moddil_dyn_base`). The program as it was run
  before is found whole, by a row that names its objects. A debug build links
  the same units (`build_parts`): objects for the build's target, position independent,
  each with its unwinding table under a name of its own and its sites counted from a word
  (`moddil_site_base$…`) that one more object defines, with the program's tables (`sites`,
  `moddil_exit_code`, the options) and the list of the unwinding tables
  (`moddil_unwind_tables`, which `moddil-rt-main` registers). `CodePart` says of each object
  whether it was read or generated, which `--timings` shows. `MODDIL_CODE_PARTS=off` keeps
  the code as one object, as a program too large to list is kept.
- **The JIT's memory** is one arena a module ([`arena.rs`](src/arena.rs)): 1.5 GiB of address
  space, reserved and given back with the module, in three parts (code, constants, data)
  committed 64 KiB at a time as they fill. A function takes the address of another of its
  module's symbols relative to its own (a 32-bit displacement on x86-64, an `adrp` on AArch64),
  which reaches anywhere in the arena, so on no architecture can `cranelift-jit` find one out of
  reach; the runtime and C libraries, which may be anywhere, it reaches by an absolute address,
  and calls through a veneer where a call's displacement does not reach. A program with more
  than 512 MiB of code, of constants or of data is refused, and told so.
- **Threads**: the JIT and `moddil build` lower the `core` mod's atomics (`core.atomic.1`) to
  Cranelift's atomic instructions; the modules of [`backend`](src/backend.rs), which WASM uses, run
  one thread (`Threads::One`) and read and write plainly.
- **ThreadSanitizer** (`--cfg moddil_tsan`, `ci.py tsan`): the JIT's code tells the sanitizer
  in the process of its accesses ([`src/tsan.rs`](src/tsan.rs)). Before each function is
  compiled, each load and store calls `__tsan_readN` or `__tsan_writeN` with its address, unless
  the address is one of the function's own stack slots (a frame is its task's alone) or one of
  the runtime's words, which the runtime writes atomically; each atomic instruction becomes the
  sanitizer's call that makes it. Built otherwise, nothing changes.
- **Layouts and the ABI** are [`moddil-layout`](../layout/README.md)'s: each type's layout, how
  a value crosses a call (`Pass`), how C passes a struct, a vtable's words and a wide pointer's,
  in scalars of its own. Data is described as `moddil-layout`'s `Data` (bytes, and the
  addresses in them): a vtable, an error set's table and the site tables by `moddil-mir`, a
  const's frozen value by `moddil-interp`, a static's slot by `moddil-layout`, and a text,
  the unwinding table and what else a built program exports by the lowering; [`src/lower/data.rs`](src/lower/data.rs) is the one place that becomes a
  Cranelift `DataDescription`. They become Cranelift's types at the edge (`clif`,
  [`src/lower/abi.rs`](src/lower/abi.rs)), so the lowering decides none of them.
  [`src/show.rs`](src/show.rs) describes types from the same layouts for
  [`moddil-show`](../show/README.md).
- The conformance suite runs every file it can natively, and its results must equal the
  interpreter's.

## Benchmarks

Two benchmark targets, each a mod of `benches/` whose tests are its benchmarks (a test's name
ends with its count of operations), sharing how a mod is read, its tests listed and a run's
values compared with the benchmark's `// =>` lines ([`benches/harness`](benches/harness/mod.rs)):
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
    installed; it has no ceilings yet) and `mir`, the MIR interpreter, no backend but what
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

  `cargo bench -p moddil-native --bench compiled -- [filter] [--backends=a,b] [--against=NAME]
  [--csv=PATH]` runs it alone; `ci.py bench` leaves its table in `target/bench-compiled.csv`
  (`benchmark,backend,ns_per_op,median,most,compile_ms`).
