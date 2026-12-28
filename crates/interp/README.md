# moddil-interp

The **MIR interpreter**, part of the compiler. It runs *analysed* or *runtime* MIR and never needs
target lowering ([`specs/mir.md`: Pipeline](../../specs/mir.md#pipeline)).

**Status:** slices S0 to S11 (traps, errors and observed values say which file of the program
they are in, and a trap in a `#[track_caller]` function where its caller called it): a closure's
call runs its own body, with its captures and its arguments as two tuples; `char` and `&str` (its
text) are values, a `String` is the prelude's struct over `u8` bytes (S11), and the prelude's
`#[intrinsic]` methods run built in; an array
is a value of its elements, a `Buf` its capacity and elements, and a slice borrow points to either; a function's handlers arrive as hidden arguments after the others,
and a `dyn` borrow carries the type of what it points to, which chooses the methods called through
it; errors return through the error edge of the call that raised them
(a test, or a function the interpreter is asked to run, that an error leaves reports
`Stop::Failed`); `int`, `bool`, `()`, tuple, struct and enum values, borrows as
pointers into frames, places with projections, generic code run once for every type (each frame
has its type arguments, and what a call runs for them is `moddil-mir`'s `Mono`'s answer, found
on first use), drops (a `Drop` drops the value its place holds, the MIR's drop elaboration having
said where there is one, and destructors run as calls), calls on its own frame stack (so deep recursion is a `stack overflow` trap at 10,000
frames, never a host crash), and every trap class. A failed `assert` returns the value of each part
of its condition with the trap. It runs every M0 slice, since no code-generation backend exists
until M1.

```rust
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
- A deterministic scheduler for tasks (slice S9), the start of `moddil/runtime-sim`.
