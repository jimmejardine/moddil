# moddil-layout

## What it is for

How a value of each type sits in memory and crosses a call, in types of its own, so every runner and
backend reads one answer and turns a `Scalar` into its own type at its edge.

## What it does not do

- It emits nothing and runs nothing.
- It does not build or call C: it only classifies how C passes a struct (`src/c_abi.rs`).
  `moddil-ffi` calls.

## Where to start reading

- `Layouts` and `Layout` in `src/lib.rs`.
- `src/pass.rs`: `pass_of`, how a value crosses a call between Moddil functions.
- `src/c_abi.rs`: how C passes a struct by value, a target at a time.
- `src/target.rs`: `TargetSpec`, what a build is for.
- `src/vtable.rs`: the order of a vtable's words.

## What must stay true

- Every runner agrees on a layout because every runner asks here (`tests/layouts.rs`).
- A field's offset is kept by its declared index, whatever order the fields are stored in (`Layout`
  in `src/lib.rs`).
- The C classification matches the platform's C compiler: `conformance/2027/ffi` calls real C.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-layout`
  runs this crate's own tests.

## In more detail

`moddil-layout`: how values of each type sit in memory (`specs/numerics.md`: Data layout)
and cross calls, in types of its own, so every runner and backend reads one answer and turns
a `Scalar` into its own type at its edge.

- `Layouts` gives each type's `Layout` for a target whose pointers are a word of 8 bytes
  (`NATIVE_WORD`) or 4 (`WASM32_WORD`).
- `error_id` is what says, before an error's value, which type it is of.
- `Pass` (`pass_of`) is how a value crosses a call between Moddil functions.
- `c_abi` is how C passes a struct by value, on each target there are rules for.
- `TargetSpec` (`target`) describes what a build is for: its triple, processor, word, C
  ABI, object format and linker.
- `vtable` is the order of a vtable's words, and `wide` of a wide pointer's.
- `Data` is a datum a backend writes out: bytes, and the addresses in them.

The layouts:

- **Scalars** have their own size and alignment; a borrow of a sized type is a pointer, a
  word: 8 bytes natively, 4 on wasm32, as `usize` and `isize` are (`num.types.2`).
- **Tuples and structs** put their fields in order of alignment, largest first (ties in the
  order declared), so there is as little padding as can be; the layout keeps each field's
  offset by its declared index, which is what code and printing use.
- **Arrays** repeat their element at its stride.
- **Enums** use a niche when they can: one variant has a payload, the others none, and the
  payload has a field with invalid values to spare (a `bool`'s 2 to 255, a `char` past
  U+10FFFF, a borrow's 0, an enum tag's unused values), so the other variants are stored as
  those values and no tag is needed (`Option<&T>` is a pointer). Otherwise a tag, the smallest
  integer that numbers the variants, comes first, then the largest payload.
- **`Buf<T>`** is its memory's address, length and capacity, words; a closure is its captures.

How values sit in memory and cross calls ([`specs/numerics.md`: Data
layout](../../specs/numerics.md)), in types of its own: what every runner and backend must
agree on, said once. It depends on `moddil-sema` (the types) and on no backend.

- **`Scalar`** is what a register or a memory cell holds: an integer of 8 to 128 bits, `f32` or
  `f64`. A pointer is the integer of the target's word. `scalar_of` gives a scalar type's.
- **`Layouts`** gives each type's `Layout` (size, alignment, `Shape`, `Niche`) for a target
  whose pointers are a word: `NATIVE_WORD` (8 bytes) or `WASM32_WORD` (4). Fields are reordered
  by alignment (a `#[repr(C)]` struct's are not), and an enum uses a niche when it can
  (`Tag`).
- **`Pass`** (`pass_of`) is how a value crosses a call between Moddil functions: nothing, a
  scalar, one or two integers, or a pointer to it.
- **`c_abi`** is how C passes a struct by value (`ffi.types.2`): a struct's `CLayout`, and its
  `Arg` and `Ret` on Windows x64, SysV x86-64 and AArch64. `arg` and `ret` take the target,
  which a `TargetSpec` gives (`c_abi()`).
- **`TargetSpec`** ([`src/target.rs`](src/target.rs)) describes what a build is for, the one
  value the lowering, the C compiler and the linker read: the language's `Target` (OS,
  architecture, `debug`: what `if const` decides by, and so what MIR is made for) wrapped with
  the C library its triple names (`Env`) and the processor (`Cpu`: the target's `Baseline`, or
  `Native`, the building machine's own). It wraps, not extends, the language's: a processor
  changes no MIR, so it is no part of that query's key, and `moddil-syntax` knows no C ABI. What
  follows from those is asked for: `triple()`, `word()`, `c_abi()`, `object_format()`,
  `linker()`, `cpu_name()` and `features()` (LLVM's names: `x86-64-v2`'s on x86-64, none on
  AArch64 but an `apple-m1`'s on macOS, `simd128` on wasm32), and the names an executable, an
  object and a library have. `TargetSpec::host()` is the machine the compiler runs on, the one
  place that is read from the compiler's own build; `parse` reads a name (`linux-x86_64`,
  `windows-x86_64+native`, `native`), and `host_only` refuses another machine's target, whose
  runtime library and C compiler are not here.
- **`vtable`** is a vtable's order: its header's words by name (`TYPE`, `DROP`, `SIZE`,
  `ALIGN`, `MOVED`), then the methods (`method(k)`), then the supertraits' vtables
  (`supertrait(methods, k)`). **`wide`** is a wide pointer's words: `DATA`, `META` (a length or
  a vtable) and, for a `[dyn Trait]`, `VTABLE`.
- **`Data<R>`** is a datum a program holds beside its code, as a backend writes it out: its
  bytes (or so many zero bytes), its alignment, whether the program writes it, the symbol it is
  exported under if any, and each word that is an address, with what it is the address of
  (`R`, as whoever describes the datum names functions and data). `map` turns those names into
  a backend's. **`statics`** is the slot of a static computed when it is first used: its
  state's byte, where its value is, and the slot as a datum.

## Rules

- **No backend's types here.** A backend turns a `Scalar` into its own type at its edge
  (Cranelift: `moddil_ffi::clif`), so the LLVM backend reads the same layouts and ABI as the
  Cranelift one, the MIR interpreter and what shows values.
- **One answer.** The MIR interpreter asks allocators for an element's size from here, and
  reads and writes C's memory by these layouts, so it agrees with native code by construction.
- The 64-byte cap on a `Copy` type is not a layout: it is the count the reference gives
  (`own.copy.derive.1`), the same on every target, and `moddil-sema`'s (`ItemTree::size_of`).

## Tests

`cargo test -p moddil-layout`: the C ABI's classification on each target, and the layouts of a
program's types on each word size. The conformance suite checks the rest: every runner's
results must be equal.
