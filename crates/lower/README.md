# moddil-lower

## What it is for

MIR's lowering, written once over what a backend emits: what the Cranelift and LLVM backends
share. The order of the steps, the checks, and what is called when are here; only an instruction
that differs is a backend's.

## What it does not do

- It emits nothing of its own and depends on no code generator: `moddil-cranelift` and `moddil-llvm`
  give it their instructions.
- It does not declare functions in a module, make vtables or calls into C, or lay a frame out: those are each
  backend's, and it asks for them (`Emit`).
- It does not use vector instructions: `Lanes` goes lane by lane where `Emit::on_vectors` declines.

## Where to start reading

- `src/ir.rs`: `Ir`, the instructions a backend emits.
- `src/emit.rs`: `Emit`, what a backend knows of the program and does in its own way, and `Ctx`, the
  body being lowered.
- `src/step.rs`: `Steps`, the statements and terminators, from which all the rest is called.
- `src/declared.rs`: `Declared`, the functions a backend has declared and those still to compile.
- `src/made.rs`: `Made`, the data and the shims it has made once for all the code that names them.

## What must stay true

- Compiled code gives what the interpreter gives, through either backend: the conformance suite's
  compiled runners all run this crate's lowering.
- What two backends would do alike is written here, not in both.
- `Simd`'s lanes do what `moddil-mir`'s table says (`Lanewise`), as the interpreter's do.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches, on every runner. Without LLVM 22
  installed, its half is not run.

## In more detail

A backend is two traits:

- **`Ir`** ([`src/ir.rs`](src/ir.rs)) is the instructions it emits: constants, integers,
  comparisons, memory, blocks and a call of the runtime's. Its values, conditions, blocks and
  declared functions are types of its own.
- **`Emit`** ([`src/emit.rs`](src/emit.rs)) is what it knows of the program (its instances,
  layouts, data and functions) and does in its own way: where its locals are, how it makes a
  call, and how it leaves a function. `Ctx` is the body being lowered, and where in it the
  lowering is.

Every `Emit` then has the lowering, a trait for each thing a body is made of:

- `Places` (places and packed fields), `Operands`, `Assigns` (rvalues, aggregates, enums'
  variants), and `Steps` (statements and terminators);
- `Calls` (what a call runs, and its arguments), `Errors` (the error channel) and `Drops` (drop
  and rebias glue, a `Buf`'s storage);
- `Numbers` (operators, their checks, conversions), `Builtins` (the prelude's built-in
  functions), `Bufs`, `Texts` (`str`, `char` and a value's text) and `Lanes` (`Simd` and `Mask`,
  lane by lane);
- `Hosted` (allocators, a `catch` arm's errors, the log, the GPU and the OS) and `Tasks` (tasks,
  scopes, channels and `select`).
