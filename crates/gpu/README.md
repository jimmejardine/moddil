# moddil-gpu

## What it is for

Lowers a Moddil kernel (`#[kernel]`) from MIR to naga's IR, validates it, and writes it as WGSL: a
compute shader with a workgroup for each tile.

## What it does not do

- It does not run a shader or talk to a GPU: the runtime launches what this crate writes.
- It checks only what a kernel may not do on a GPU; everything else was checked by `moddil-sema` and
  `moddil-mir`.

## Where to start reading

- `wgsl` and `check` in `src/lib.rs`.
- `src/function/`: a MIR function to a naga function.
- `src/structure.rs`: control flow rebuilt as `if` and `loop`.
- `src/types.rs` and `src/memory.rs`: how values and the CPU's memory look in a kernel.
- `src/write.rs`: the WGSL written.

## What must stay true

- Every module it writes is one naga validates (`module` in `src/lib.rs`); `src/tests.rs` keeps the
  text of one whole.
- A body whose shape does not fit gets no structure, never a wrong one (the tests of
  `src/structure.rs` walk both graphs).
- A kernel traps where the CPU would: `conformance/2027/gpu`.
- An `int` is 64 bits, as on the CPU, though WGSL has none: two words.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-gpu` runs
  this crate's own tests.
- `cargo nextest run -p moddil-cli --test gpu` lowers the kernels of whole programs, and `python
  tools/ci.py quick gpu` holds what they compute to the reference.

## In more detail

Lowers a Moddil kernel (`#[kernel]`, `reference/2027/gpu.md`) to naga's IR, validates it, and
writes it as WGSL: a compute entry point `main`, a workgroup of `W` x `H` invocations per tile
(`core::gpu::Tile<P, W, H>`, known by its struct).

- **One thread per pixel:** a kernel that draws with `Tile::each` runs on every thread of its
  tile's workgroup (it is pure, so each computes the same values), and each thread runs the
  closure `each` is given for its own pixel. A kernel that only uses `Tile::set` runs on the
  workgroup's first thread.
- **From the MIR**, specialised: the kernel and each function (and the `each` closure) it
  calls, with concrete type arguments, become naga functions. Their control flow is rebuilt as
  `if` and `loop` (`structure`); a body whose shape does not fit is a loop over a switch on
  its current block, which is structured whatever the MIR's control flow.
- **Values:** `int` is 64 bits, as on the CPU: WGSL has no 64-bit integers, so it is
  `core::gpu::WideInt`, its two words, and each operation on it a call of that module's
  functions for it (`gpu.int.1`); `f32` and `bool` are themselves, `i8` to `i32` an `i32`, `u8`
  to `u32` a `u32`; structs and tuples are structs, an enum a struct of its tag and every
  variant's fields (read from the parameters' bytes by its tag or its niche); an array an array; a borrow is the value it borrows, a `&mut` one a copy
  written back where it was borrowed after each change through it (`gpu.borrow.1`,
  `function::borrow`), and the tile (`&mut Tile`) is its position.
- **Closures** (`gpu.closure.1`): a closure is what it captured, a tuple, and a call of one is
  a call of its body, which its type names, whatever value keeps it. A field with no value (a
  closure that captured nothing, a `()`) is no member of its struct.
- **Slices:** every array in a kernel is the kernel's own or part of its parameters, so a
  slice is the array it is part of (its capacity: found from where the slice is made, and a
  function taking slices is lowered for each capacity it is given), where in it the slice
  starts, and how long it is.
- **Text** (`gpu.text.1`): a `&str` is its bytes, memory a kernel reads as a `Vec<u8>`'s: the
  parameters' are a buffer of the host's, and a literal's are constants of the module, an
  array of words each thread has (`texts`), which the function that reads a byte reads as
  the buffer after the host's four. Comparing, and the check of a part of a text, are
  `core::gpu`'s functions for them.
- **The CPU's memory:** a `Vec` in the parameters (a `Buf`, its memory, as a `Box`'s is) and
  a slice a view of them borrows crosses in one storage
  buffer, `@binding(4)`, which the host fills with the memory the program
  gives it beside the parameters (`memory_slots` says where they keep it). In the kernel
  it, and a slice of it, is
  which buffer, where it starts and its length (`memory`); an element is read from the
  buffer's words in Moddil's own layout, after its bounds check, as on the CPU
  (`gpu.memory.1`).
- **Traps** are checked as on the CPU (`gpu.trap.1`): a failed check writes its site (one more
  than its index in the sites `wgsl_sites` gives) to the trap word, `@binding(3)` (the
  greatest, if several instances trap), and the instance stops: each call is followed by a
  return if the callee trapped. The host reads the word back and traps there, on the CPU. A
  check in tracked code (`#[track_caller]`, the prelude's) is where the kernel's own code
  called it, as on the CPU: such a function is lowered for each place it is called from, if
  it makes a check. So is a function with a `requires`: one that is broken is its caller's
  (`contract.requires.1`).
- **A function that fails** (`err.fail.1`) leaves its error in a variable of the thread's
  own, of the error's type, sets `failed` and returns; its caller takes the call's error
  edge, where the error is read: passed on by `?`, caught, or an unexpected error that `?!`
  said would not happen, a trap where the `?!` is. What the GPU has itself (a conversion)
  does not fail there.
- **Bindings:** the parameters (`@binding(0)`, words in Moddil's own layout, which the
  generated code reads), the image's pixels (`@binding(1)`, packed RGBA8 row by row), its
  width and height (`@binding(2)`), the trap words (`@binding(3)`), and the parameters'
  `Vec`s' memory, one after another (`@binding(4)`).

This file holds the crate's vocabulary and its entry points; the work is a module a concern:

- `types`: each Moddil type's naga type, made once, and how WGSL lays it out.
- `bindings`: the buffers the module shares with its host, and each thread's own variables.
- `write`: a naga function being written, its expressions emitted where they are made.
- `memory`: the CPU's memory a kernel reads, a buffer a `Vec` of its parameters.
- `entry`: the entry point, which reads the parameters from their words and calls the kernel.
- `function`: one function instance from its MIR (its places, rvalues, calls, `int`s, text,
  checks and the tile's pixels, a module each).
- `structure`: a body's control flow as `if` and `loop`.
