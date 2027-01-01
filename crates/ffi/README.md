# moddil-ffi

## What it is for

C interop for the runtimes: a mod's C sources built by the system's C compiler, C libraries loaded,
a C function found by its symbol, and a call of one by its address, which is how the MIR interpreter
calls C.

## What it does not do

- It does not decide how C passes a struct: `moddil-layout`'s `c_abi` does.
- Compiled code calls C directly; only the interpreter calls through this crate's trampolines.
- It does not read the manifest's `[c]` table: `moddil-project` does.

## Where to start reading

- `build` in `src/build.rs`: a mod's C parts, compiled and cached.
- `load` and `lookup` in `src/libs.rs`.
- `src/call.rs`: a call by address, through a trampoline built with Cranelift.
- `src/variadic.rs`: how a variadic C function is called on each target.
- `src/kept.rs`: what is kept of built C code, and its removal.

## What must stay true

- A call passes each argument as the platform's C compiler expects it (`tests/call.rs`).
- Built C code is kept by what it is made of, so two worktrees share it and a change rebuilds it
  (`src/kept.rs`).

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-ffi` runs
  this crate's own tests.
- A change reaches `conformance/2027/ffi`.

## In more detail

C interop for Moddil's runtimes (`reference/2027/interop.md`).

- `build`: a mod's C sources (its manifest's `[c]` table) compiled by the system's C
  compiler, through the `cc` crate, into a static library (for `moddil build`) and a shared one
  (for the JIT and the MIR interpreter), cached by what went into them.
- `sweep`: what is kept of them removed, once nothing reads it.
- `load` and `lookup`: the C libraries a run has, and the address of a C function by its
  symbol, in them or in the C runtime.
- `call`: a call of a C function by its address, with arguments as words, through a
  trampoline per signature built with Cranelift: how the MIR interpreter calls C. How C
  passes a struct by value is `moddil_layout::c_abi`'s to say; `c_signature` makes
  Cranelift's signature of it.
- `variadic`: how a variadic C function is called on each target, which Cranelift has no
  call for: what `call_variadic` and native code's calls are made from.
