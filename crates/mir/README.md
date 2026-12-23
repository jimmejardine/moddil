# moddil-mir

Moddil's **mid-level IR**, built from the typed HIR, and the passes over it
([`specs/mir.md`](../../specs/mir.md)).

**Status:** slices S0 to S11: the `mir(owner)` query builds a body from the typed HIR, for files
without errors (a string literal is a constant whose text the body holds, and `fmt"…"` a run of
`String` and `Display` calls; an element is a place with an `Index` projection, checked to be in
bounds first, and a collection literal a call of `FromArrayLiteral`), once for a generic function: calls name their callee and its type arguments, and a
trait's method is resolved when the call runs. Values that need dropping get `Drop` terminators at
the end of their scope, before assignments, and at the end of a temporary's statement. A call of
a function that can fail has an error edge, and `Fail` leaves a function with an error; `?`,
`try`, `catch` and `?!` are branches on these, and `errdefer` blocks run on the error exits of
their scope. A function's effects are hidden parameters after the others, each a `&dyn` borrow of
its handler (evidence passing); a call passes its callee's from the caller's own or from a `with`
around it, which holds its handler for the block; `Unsize` makes a borrow a `dyn` borrow. A
closure is a value built from its captures, and has a body of its own whose two parameters are its
captures and its arguments, as tuples; calls of closures go through the closure traits' methods. An
opaque `impl Trait` result is replaced by its function's hidden type wherever it appears. Places are a local with field, downcast and deref projections; operands copy or
move; aggregates build tuples, structs and variants; patterns become tests on places and
discriminants, tried arm by arm, and bind once all of one has matched (an array whose elements it
moves out is moved into a local of its own then, and each element from there into a temporary); loops are back edges; `defer` blocks are emitted on every exit of
their scope, and locals end with `StorageDead`. The `borrowck(owner)` query checks ownership on
it: moves (maybe-moved places), loans (which locals hold which borrows, and which locals are live)
and their conflicts, borrows outliving their locals or temporaries, returned borrows, and moves out
of values with destructors. `diagnostics(file)`
combines it with the front end's.

- **Checks:** `+`, `-`, `*`, `/`, negation and shifts are preceded by an `Overflows` test and an
  `Assert` with the `overflow` trap class; `/` and `%` by a zero test with `division by zero`.
- **Tests:** `Observe` statements carry the values a test's `// =>` lines expect.
- Blocks control never reaches are removed. The text form (`format!("{body:?}")`) is snapshot
  tested in `src/snapshots/`. It shows the cleanup blocks, marked `(cleanup)` (one that only
  goes on to the next on one line), the locals only they use (`// in cleanup`), and, by a
  `// unwind -> bb7` line before the first statement it holds for, where unwinding from a
  statement begins when that is not the body's last cleanup block.

## The validator

`validate(db, program, &body, phase)` ([`src/validate.rs`](src/validate.rs)) checks the
invariants of a body that its consumers rely on, and gives every `Violation`: a `Rule`, the
block and statement, and what is wrong. It reads the body as data, and does not panic on a
broken one. The phase says what the body may still hold: `Built` (what `mir` gives), `ForTarget`
(what `mir_for` gives a runner) or `Instance` (a body whose types are concrete: nothing builds
one yet, roadmap P116).

| Rule | What holds |
|---|---|
| `Shape` | An entry block, the return local and a local for each argument; a `let x;` local is not an argument |
| `BlockInRange`, `LocalInRange`, `NodeInRange`, `ConstInRange` | Every block, local, scope node, string and target condition named is in its table; the cleanup table has node 0 |
| `ParallelLengths` | A block has a source range and a scope node for each statement |
| `CleanupTable`, `CleanupEdge` | The cleanup table names cleanup blocks; no edge goes from the other blocks into cleanup code (unwinding alone reaches it) or back |
| `CleanupEnd` | `resume` ends cleanup code only; cleanup code never fails or escapes, and returns only in a body with an escape slot |
| `CleanupLocal` | The cleanup locals are used by cleanup code only |
| `Reachable` | As built, every block is reached from the entry or the cleanup table (`mir_for` leaves the blocks of a branch not taken, emptied) |
| `Type` | No type (a local's, a statement's, a callee's argument) holds `Ty::Error`, an inference variable, a unit of measure, or an opaque result type other than a trait's method's whose `Self` is not known yet |
| `PlaceType` | Each projection applies to the type before it, and an index is an `int` local |
| `OperandType` | A condition is a `bool`, an index an `int`, an aggregate's fields its type's, and the value assigned has the place's type: the same, but that a refined type is its base, an error moves between an error set and its members, a borrow becomes a raw pointer, and an anonymous impl's value is its method's closure's |
| `Call` | The callee exists and gets as many arguments as its parameters and effects; the call has no error edge if the callee cannot fail, and one (of the errors' type) if it can, where its errors are known without the instance. A `scope` call with none is not isolated, and its `Trapped` does not count |
| `TargetDecided` | For a target, no `if const` condition on the target is left; as built, one is only a branch's condition |
| `Concrete` | On an instance, no type holds a `Param` or an `Assoc` |

It checks what is certain on the body of a generic function and guesses nothing: types that
hold an associated type are not compared, and a call whose errors depend on a type parameter
may or may not have an error edge. MIR has one storage marker, `StorageDead`, so there is no
pair to check. It does not check that unwinding from inside cleanup code goes on down the chain.

Where it runs:
- in a debug build, on every body the `mir` and `mir_for` queries give (so in every test of
  every crate, and in `moddil` built for debugging): a violation panics, with the body's text.
  Over the conformance suite that is about two seconds of processor time in all, for 91 000
  bodies, beside the twenty or more that building the MIR takes;
- in the conformance runner, in any build: `validate_all` on each file's own functions, tests
  and closures, as built and for this machine and WASM, a violation failing the file;
- on the prelude, by this crate's tests (`the_prelude_s_mir_is_valid`).

`mir_of_sound_body`, which builds a body in a program that has errors elsewhere, is not
validated.

## Shape

- **Places and a control-flow graph**, as Rust's MIR: locals, places, statements and terminators in
  basic blocks; not SSA.
- **Built per item** (function, closure, constant, comptime block), on demand, through the query
  system.
- **Phases:** *built* (from HIR) → *analysed* (ownership checked, drops elaborated) → *runtime* (checks
  explicit, handlers resolved, reference-counting operations, generics resolved) → *lowered* per
  target (suspension, layouts, ABI). Only *built* exists so far, checked for ownership: drops
  are elaborated by each runner, which asks `Mono` what a call runs and what a type is in an
  instance; the bodies stay generic (roadmap P116).

## What it makes explicit

- **Ownership:** moves, drops, linear consumption and second-class borrows are checked here.
- **Suspension:** a suspension point is a call of a runtime operation that suspends
  (`runtime_op.rs`); the `Suspend` terminator of `specs/mir.md` is not built.
- **Effects:** handlers are hidden parameters (evidence passing); known handlers become direct calls;
  `fail` is a second exit edge on calls.
- **Checks:** overflow, bounds, refinements, `?!` and contracts are `Assert` statements with a trap
  class and a source span.
- **The built-in functions** ([`src/intrinsic.rs`](src/intrinsic.rs)): `intrinsic(items, f)`
  says which one an `#[intrinsic]` function of the prelude or of `core` is (`Intrinsic`), found
  once from its module, the type it is a method of and its name; every runner matches on the
  enum, and one that does not do an intrinsic says so in its match. Each of the prelude's is
  one (a test). `Intrinsic::Runtime` holds the runtime's operations
  ([`src/runtime_op.rs`](src/runtime_op.rs): the `os` and `gpu` modules', the allocators', a
  `catch` arm's, the scheduler's), which the interpreter does itself and the back ends call
  `moddil-rt` for. `builtin(items, f)` names the functions that have a body which a runner may
  do itself (`Builtin`: the `atomic` module's as atomic instructions, `Tile`'s and a number's
  `to` in a kernel).
- **Instances** ([`src/instance.rs`](src/instance.rs)): `Mono` is a program for one target as
  its instances see it. `concrete(ty, targs)` is a type in an instance (its parameters
  replaced, its associated types worked out, an opaque type shown), and `call(callee, targs)`
  is what a call runs there, resolved once: a `Call` is a function's body (`Direct`), an
  intrinsic, a C function, a stub, a `fn` value, a method through a `dyn` value's vtable (with
  its slot), a closure, an anonymous impl's method, a method of an error set's members, a
  method of what a borrow points to, or the built-in copy. `slots(ty, trait)` is a vtable's
  methods, `destructor(ty)` a type's own destructor and `constant(callee, targs)` the const
  item a use reads. Every runner asks these, and none selects an impl itself.
- **The instances a program reaches** ([`src/collect.rs`](src/collect.rs)):
  `collect(mono, roots, cap)` walks from the roots (`roots(db, program)`: `main`, the root
  mod's tests and exports) through what each instance's body runs: its calls as `Mono`
  resolves them, the closures it makes, the consts and `const` blocks it reads, the functions
  whose address it takes, the vtable of each type it makes a `dyn` value of (and the
  supertraits'), the `Error` vtable of each error it raises, and the destructors of what it
  drops, field by field. It gives the instances in the order first reached (breadth first, a
  body's in the body's order), the C functions and the types that need drop glue. `Instances`
  is that set: each instance has an index and a symbol name (`symbol`: `_M`, the mod, the
  module's path, the type and trait, the name, the type arguments, and a hash of what those
  letters do not say), which depends on the instance alone and which no other in the set has.
  The interpreter's check of generic code's literals (`refine.generic.1`) reads the list;
  `reached_c` and `reaches_c` (`ffi.native.1`, `ffi.c.1`) read the C functions, so C counts
  as reached by the types a program uses, not by every impl of a trait it calls; Cranelift's
  lowering, which still finds what it compiles as it lowers (drop glue and vtables are its
  own until drops are elaborated here, roadmap P116), keeps an `Instances` and declares each
  function under its name.

It is the single input to every backend: the MIR interpreter now; Cranelift, LLVM, the own WASM
emitter and GPU backends later ([`specs/compiler.md`: Backends](../../specs/compiler.md#backends)).
