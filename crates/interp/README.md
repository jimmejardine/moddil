# moddil-interp

## What it is for

The MIR interpreter. It runs a program's MIR directly: for compile-time evaluation, for tests with
no backend, and as the checker that sees what compiled code cannot (a use of freed memory, a read of
a value that is not there).

## What it does not do

- It compiles nothing. `moddil-native`, `moddil-llvm` and `moddil-wasm` do.
- It does not schedule tasks or talk to the OS itself: `moddil-sched` and `moddil-os`, which the
  native runtime shares.
- The cache of checked mods lives here today (`src/checked.rs`) and is not the interpreter's
  business: the roadmap moves it out.

## Where to start reading

- `run_test`, `run_main` and `call_fn` in `src/lib.rs`.
- `src/machine.rs` and `src/machine/`: the machine, its frames and its steps.
- `src/value.rs`: `Value` and `Pointer`.
- `src/natives/`: the prelude's functions the interpreter does itself.
- `src/frozen.rs`: a value made a compile-time one (`moddil_mir::FrozenValue`), and back.
- `src/checked.rs`: the cache of checked mods.

## What must stay true

- It runs calls on its own stack of frames, not the host's: deep recursion is a `StackOverflow`
  trap, never a crash (`src/tests.rs`).
- Its results are the measure: every conformance test runs here and on each backend, and a
  difference fails the test.
- A run is deterministic: one task at a time, in the scheduler's order (`src/sched.rs`).

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-interp`
  runs this crate's own tests.

## In more detail

The MIR interpreter: runs analysed or runtime MIR for compile-time evaluation, tests before
any backend, the Miri-style checker and the playground.

It runs calls on its own stack of frames, not the host's, so deep recursion in a Moddil
program is a `TrapClass::StackOverflow` trap and never crashes the interpreter. A borrow is
a pointer to a frame's local and a path of fields in it; borrows cannot outlive what they
point to (the borrow checker sees to that), so the frame is always there. See this crate's
`README.md`.

Generic code runs once for every type: each frame carries its type arguments, and a call of a
trait's method is resolved from them, through a **witness table** built the first time a type
is asked for that trait (`types.md`: Generics). Moving a value out of a place leaves the place
empty, which is the drop flag: dropping an empty place does nothing.

The **MIR interpreter**, part of the compiler. It runs *analysed* or *runtime* MIR and never needs
target lowering ([`specs/mir.md`: Pipeline](../../specs/mir.md#pipeline)).

```text
moddil_interp::call_fn(&db, file, index, &args, &mut |_, _, _| {}) // -> Result<Value, Stop>
moddil_interp::run_test(&db, file, index, TestOptions::default(), &mut |file, range, value| …) // observed values
```

## Layout

| Module | Owns |
|---|---|
| `lib.rs` | The public API: `Value`, `Pointer`, `Trap`, `Stop`, `call_fn`, `run_test` |
| `machine.rs` | The loop: one statement, terminator or destructor call per step, using the parts below |
| `stack.rs` | The frame stack and all memory: locals, places, loads and stores through borrows, pending destructors, and where a trap is reported |
| `dispatch.rs` | The program's instances (`moddil-mir`'s `Mono`: types as a frame runs them, what a call runs) and drop glue |
| `calls.rs` | What a call runs, where the values decide: the type a `dyn` value holds, which member an error is, what a `fn` value names |
| `natives/` | The prelude's `#[intrinsic]` functions: the core ones, `Buf`'s and the text types' |
| `ops.rs` | The operators on values |
| `value.rs` | `Value`, `Pointer`, and how values are shown |

## Used for

- Running programs and tests before any backend exists.
- **Compile-time evaluation** ([`specs/comptime.md`](../../specs/comptime.md)), and, through the
  `Evaluator` its [`database()`](src/tags.rs) gives sema, the tags a tagged literal's fields come
  from (`comptime.tag.fields.2`), each run in a program of its own mod and its dependencies, and
  the calls in lengths (`generic.const.4`, [`src/lengths.rs`](src/lengths.rs)), each run as a
  const item in a copy of the program, in rounds until the ones whose code needs another's are
  known; with them, the const items whose code gives a const argument's value
  (`generic.const.5`), each run as it is written, and the calls that are all of a const
  argument, each in a function whose observed value it is. The copy is built for the program's
  target, and is told the values found so far (`Known`), for the code that names them.
  Compile-time code is run for the program's target, not the host's.
- The **Miri-style `unsafe` checker** ([`specs/unsafe.md`: Checking](../../specs/unsafe.md#checking)).
- The **playground** ([`specs/toolchain.md`](../../specs/toolchain.md)).
- A deterministic scheduler for tasks, the start of `moddil/runtime-sim`.
