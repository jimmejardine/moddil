# moddil-llvm

## What it is for

The LLVM backend, for release builds: instance MIR lowered to LLVM IR, optimised and compiled by
LLVM through this crate's own bindings to its C API. LLVM is loaded when a build first asks for it.

## What it does not do

- It is not needed to run or test a program: Cranelift (`moddil-cranelift`) does that, and a machine
  without LLVM still builds the workspace.
- It does not load or run the code it makes: `moddil-cranelift`'s `Image` does.

## Where to start reading

- `build_object`, `run_test` and `run_main` in `src/lib.rs`; `available` says whether LLVM is there.
- `src/lower/`: MIR to LLVM IR. `src/lower/emit.rs` has the instructions, for the lowering
  `moddil-lower` writes once for every backend.
- `src/emit.rs`: optimisation and the object.
- `src/ffi.rs`: the bindings. `src/eh.rs`: the table the runtime unwinds LLVM's frames by.

## What must stay true

- LLVM's code gives what Cranelift's gives: the conformance suite's `llvm` runner.
- A trap unwinds LLVM's frames as it does Cranelift's (`tests/unwind.rs`).
- Without LLVM installed, the tests that need it say so and pass: nothing here may fail for its
  absence, but where the environment says one is there (`LLVM_REQUIRED` of `moddil-env`). CI
  says so on Linux and Windows, where `tools/install_llvm.sh` installs one, so that the tests
  are not skipped there unseen (`llvm_is_here_where_it_is_required`).

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-llvm`
  runs this crate's own tests.
- `MODDIL_LLVM_DIR` names the LLVM to load.

## In more detail

The LLVM release backend ([`specs/compiler.md`: Backends](../../specs/compiler.md#backends);
[`specs/roadmap.md`](../../specs/roadmap.md): P43): instance MIR lowered to LLVM IR, optimised
and compiled by LLVM. `moddil build --release` uses it where an LLVM 22 is installed, and the
conformance suite and the benchmarks run its code beside Cranelift's.

- **LLVM is loaded, not linked** ([`src/ffi.rs`](src/ffi.rs)): bindings of our own to its C
  API (no `llvm-sys`, `inkwell` or `llvm-config`), each function looked up in LLVM's shared
  library the first time a build asks for it. So the compiler builds, and every other command
  runs, on a machine with no LLVM. The library is the one in the directory `MODDIL_LLVM_DIR`
  names, or where LLVM installs itself (`C:\Program Files\LLVM`, `/usr/lib/llvm-22`,
  Homebrew's), and must be LLVM 22: another major version is refused by name.
  `MODDIL_LLVM_DIR=none` uses none. [`src/ir.rs`](src/ir.rs) is the builder the lowering
  writes through, and [`src/emit.rs`](src/emit.rs) the target's machine (its triple, processor
  and features from `moddil_layout::TargetSpec`), the passes (`default<O2>`) and the object.
- **The lowering** ([`src/lower/`](src/lower/mod.rs)) reads what Cranelift's does: the
  instances `moddil-mir` lists, their MIR, `moddil-layout`'s layouts and how a value is
  passed, the runtime's functions by `moddil_rt::RtFn`, and each shim by `moddil_mir::Shim`.
  What it chooses for itself:
  - a local with bytes is a slot of bytes, which LLVM's passes take apart; a borrow, a raw
    pointer and a function pointer are LLVM pointers, and a `bool` is a byte;
  - a function takes its task's block first (`swiftself`), then its parameters as
    `moddil-layout` passes them, where a large result goes and where an error goes; it
    returns its status with its result;
  - a call counts itself in the task's block and stores its site there at its depth, as
    WASM's code does: LLVM inlines calls and lays frames out as it likes, so no return
    address names a call's site. A shim says so in the block while it runs
    (`moddil_rt::frames::KEPT`), and a trap's sites are read from there;
  - a call that can unwind into a frame with cleanup is an `invoke` whose landing pad
    restores the depth the frame began with; a trap an isolated scope takes, and `Resume`,
    are the runtime's `raise`; a shim catches whatever is thrown and returns its status;
  - C is called as the platform's C convention says, a struct by value as
    `moddil_layout::c_abi` passes it (its parts, a pointer to a copy, `byval`, `sret`), a
    variadic function as LLVM's own variadic call; a callback is a wrapper C calls;
  - `Simd` and `Mask` are lowered lane by lane, in memory: the vectors are LLVM's to make;
  - a `const` and a `const { }` block are data frozen when compiling, as Cranelift's are.
- **Run in this process** ([`src/load.rs`](src/load.rs)): `Compiled` and `Tests` compile
  entry points into one object, which `moddil_backend::Image` loads (its sections copied into
  memory that can run, its COFF or ELF relocations applied, what it names outside itself
  found among the runtime's functions and the C libraries loaded), its frames registered, and run as
  `moddil-cranelift` runs Cranelift's code (`moddil_backend::Loaded`): the same observed values,
  results and traps. The conformance suite's `llvm` runner and the benchmarks' `llvm` column
  are this.
- **Built ahead of time** (`build_object`): two objects, the program's, which exports what
  Cranelift's does for `moddil-rt-main` (`moddil_entry`, `moddil_drop_result`,
  `moddil_exit_code` and the tables a trap is reported from), and the table its code is
  unwound by, which its entry registers (`moddil_rt_register_frames`).
- **Built ahead of time, a mod an object** ([`src/parts.rs`](src/parts.rs), `build_parts`):
  the units `moddil-cranelift`'s debug build has (`moddil_backend::parts`). The program is
  lowered once as one module for the list of what it compiles to; then a module is made
  for each unit, of its functions in the order of their names. A function of another unit
  is a declaration, and a small one's body is there too, `available_externally`, for LLVM
  to inline. A module's key is a hash of its text before the passes, with the machine and
  the options; its object and the object of its frames' table (`moddil_frames$…`) are kept
  under it and read in place of the passes and the code generation. A function that is one
  module's alone (a shim, the personality, one the list does not have) has the part's name
  after its own, as each part may have one and a function with a frame is a symbol. A site's
  number is a constant, as in one object: a part's sites begin after the room of the parts
  before it (more than they have, the program's own part last), so one more site in a part
  moves no other until its room is full. One more module has the program's tables and the
  function the entry calls to register every part's frames
  (`moddil_register_frames_all`).
- **Frames from an object** ([`src/eh.rs`](src/eh.rs)). LLVM's code leaves by `invoke` and
  `landingpad`, with a personality of ours that nothing calls: for a personality it does not
  know, LLVM writes the Itanium ABI's call-site tables, on Windows too (with the MSVC triple,
  after a function's unwind codes), so there are landing pads and no funclets on every OS.
  `frames` reads, for each function of an object, its range, where its frame is from its
  frame pointer (its canonical frame address and the slot of each callee-saved register its
  prologue saved: from `.eh_frame`'s call frame instructions in an ELF object, from `.xdata`'s
  unwind codes in a COFF one) and its call sites with landing pads; `table` writes them as an
  object whose one symbol is the table [`moddil_rt::landing`](../rt/src/landing.rs) reads,
  each function's address a relocation against its symbol. So a function with a frame is a
  global symbol, and one that keeps no frame pointer is refused. Read: ELF for x86-64 and
  AArch64, COFF for x86-64; not Mach-O.
- **The fixtures** ([`tests/eh/frames.ll`](tests/eh/frames.ll)) are functions as the lowering
  writes them, by hand. [`build.rs`](build.rs) compiles them for each machine whose objects are
  read, with the `clang` of the LLVM in `MODDIL_LLVM_DIR` or of the default install; a machine
  without one takes another's objects from `MODDIL_LLVM_FIXTURES`, and with neither the tests
  say they are skipped. [`tests/unwind.rs`](tests/unwind.rs) reads each object, and on x86-64
  links this machine's with its table and throws through it: each cleanup runs with the
  values its frame kept in callee-saved registers (a `double` in `xmm6` under Windows), a
  trap that ends the run runs none, a shim catches either, and the same on a coroutine's
  stack, as a task's code runs. Run on Windows and on Linux.
