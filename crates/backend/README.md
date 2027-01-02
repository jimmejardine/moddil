# moddil-backend

## What it is for

What the backends share, whichever code generator made the code: how a run of it goes (`Options`)
and how a build is made (`Build`), an object's code loaded into this process (`Image`), an entry
point run there and what it observed (`Loaded`), how a run that did not return is reported
(`Native`), and the mods' C code a program reaches.

## What it does not do

- It generates no code: `moddil-cranelift` (Cranelift), `moddil-llvm` and `moddil-wasm` do. What their
  lowerings of MIR share is `moddil-lower`.
- It depends on no backend, so that one builds without another.

## Where to start reading

- `Options`, `Build` and `Native` in `src/lib.rs`.
- `Loaded` in `src/run.rs`: a run, on a thread of its own, with what it reports.
- `src/image.rs`: an object loaded. `src/show.rs`: a value shown from its bytes and its type.
- `src/parts.rs`: which object of a program's a function is compiled in.
- `src/c_code.rs`: the mods' C code, fetched and built.

## What must stay true

- A value is shown, and a trap reported, as the interpreter does: the conformance suite holds every
  backend to it.
- The run's tasks observe at once under the parallel runtime, so what `src/run.rs` keeps of a run is
  under a lock; and a trap shows the values of its own `assert` alone (`src/asserted.rs`).
- A run leaves nothing allocated: one that returned and did is `Native::Leak`.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches.
- A change reaches every compiled runner: `cargo nextest run -p moddil-cranelift -p moddil-llvm -p
  moddil-wasm` runs their crates' tests.
