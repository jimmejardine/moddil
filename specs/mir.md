# MIR: the Mid-Level IR

Expands [`compiler.md`: Backends](compiler.md#backends).

## Summary

| Topic | Rule |
|---|---|
| **Pipeline** | Canonical AST → **typed HIR** → **MIR** (built → analysed → runtime) → per-target lowering → backends |
| **Form** | **Places and a control-flow graph**, as Rust's MIR: locals, places, statements and terminators in basic blocks; not SSA |
| **Ownership** | Moves, drops, linear consumption and second-class borrows are **checked on MIR**, and drops are elaborated there |
| **Suspension** | Every suspension point **ends a block**: a call that may suspend, or a `select`, so every suspension point is visible to checks, lints and lowerings |
| **Effects** | Handlers are hidden parameters (evidence passing); a pass turns statically known handlers into direct calls; `fail` is a second exit edge on calls |
| **Checks** | Overflow, bounds, refinements, `?!` and contracts are explicit `Assert` statements with a trap class and a source span; those a function's own conditions prove are removed from its instances |
| **Reference counting** | `Rc`'s counting is prelude code, called; a reuse pass on MIR keeps the allocation of an `Rc` taken apart for the next one made (Perceus's reuse tokens) |
| **Generics** | Bodies stay polymorphic with witness tables; monomorphisation is a pass |
| **Identity** | A canonical, deterministic text form and a hash per body; never a stable public format |

## Problem

The MIR has more consumers than any other part of the compiler, and each needs something different:

| Consumer | Needs |
|---|---|
| **MIR interpreter**: comptime ([`comptime.md`](comptime.md)), tests before any backend, the playground | Simple, directly executable bodies; target-independent |
| **Miri-style checker** ([`correctness.md`: A Miri-style checker](correctness.md#a-miri-style-checker)) | A precise memory model: places, provenance, validity |
| **Ownership and resource checking** | A control-flow graph: moves, drop flags, "consumed on every path" |
| **Backends**: Cranelift, LLVM, the own WASM emitter, GPU ([`compiler.md`: Backends](compiler.md#backends)) | Explicit drops, checks, layouts and calls; suspension made concrete per target |
| **Edition migration** ([`evolution.md`](evolution.md)) | A canonical form, so "the migrated program has the same MIR" is a meaningful check |
| **Build cache and live update** ([`build-times.md`](build-times.md)) | Per-item bodies with stable hashes; inlining of trivial functions even in debug builds |

The canonical AST is the source of truth for formatting, diffs and cache keys, but it has no
control-flow graph, no drops, no explicit checks and no resolved handlers, so none of these can
work on it directly.

## State of the art

| IR | Shape | Lesson for Moddil |
|---|---|---|
| **Rust MIR** | Places and a CFG; built, analysis and runtime phases; borrow checking on MIR since non-lexical lifetimes; Miri interprets it | The closest model: checking, interpretation and drop elaboration on one IR |
| **Swift SIL** | SSA with ownership annotations; raw and canonical SIL; ARC optimisation and witness tables | Shows witness tables and generic code without monomorphisation at scale; SSA-based ownership is powerful but a larger design |
| **Koka, Lean 4 IR** | Explicit `dup`/`drop`, reuse tokens (Perceus) | Reference-count operations made explicit in the IR, then optimised |
| **Zig ZIR / AIR** | Untyped IR from the AST, typed IR after semantic analysis; comptime runs during analysis | A small, fast pipeline; comptime on an intermediate form |
| **MLIR** | Extensible dialects | A possible later bridge for GPU and tensor work, not the core IR |
| **Cranelift CLIF, LLVM IR** | SSA, low level | The targets: both build their own SSA from what they are given |

## Design

### Pipeline

```
canonical AST ──► typed HIR ──► MIR (built) ──► MIR (analysed) ──► MIR (runtime) ──► lowered MIR ──► backend
                   names,        from HIR        ownership and      checks made        per target:
                   types,                        drops checked,     explicit, handlers suspension,
                   effects,                      drops elaborated   resolved, RC ops,  layouts, ABI
                   error sets                                       generics resolved
                                                      ▲                   ▲
                                                      └── interpreter ────┘ (comptime, tests, checker)
```

- **A typed HIR** sits between the canonical AST and MIR: desugared and name-resolved,
  carrying inferred types, effects and error sets. Salsa queries, the language server and
  `moddil explain` read it ([`agent-interface.md`](agent-interface.md)). The canonical AST stays the
  source of truth for formatting, semantic diffs and cache keys.
- **MIR is built per item** (function, closure, constant, comptime block) from the HIR, on demand,
  through the same query system.
- **Phases**, after Rust's: *built*, as lowered from HIR, its target conditions undecided and its
  types naming its type parameters; *for a target*, with no target condition left and its drops
  elaborated; and *instance*, a body for one set of concrete type arguments, which every runner
  lowers or runs. The interpreter runs instances as the backends compile them; it never needs
  target lowering
  ([`compiler.md`: The interpreter and differential
  testing](compiler.md#the-interpreter-and-differential-testing)).
- **Lowered MIR** is per target: suspension, layouts and calling conventions are made concrete for
  native, JSPI, WASM stack switching or GPU.
- **A validator checks each phase's invariants** between passes: ids in range, cleanup blocks
  reached by unwinding alone, well-typed places and operands, no error or inference type, an
  error edge exactly when the callee can fail, and, on an instance, no type parameter. It runs
  in debug builds of the compiler and in the conformance runner. *Why:* every backend reads the
  same MIR and assumes the same things of it, so a broken body is found where it is made, not
  as a miscompile in one backend.

### Core shape

- **Places and a CFG, not SSA.** A body has typed **locals** (parameters, temporaries,
  user variables), **places** (`_3.field[_5]`), **statements** (assign, `Assert`, a place read
  without using its value, a pattern taking a value apart, a step of an error's trace, storage
  markers) and one **terminator** per basic block (goto, a switch on a `bool`, call, `select`,
  drop, fail, trap, return, resume, escape). Dropping a value is a terminator, since it runs
  code that may fail or unwind; counting an `Rc` is a call
  ([Reference counting](#reference-counting)). *Why:* Cranelift and LLVM build SSA themselves, so
  optimisations that need SSA stay in the backends.
- **Types in MIR** are Moddil types with layouts available on demand. Units of measure and
  refinements are **erased to their base types** ([`units.md`](units.md),
  [`correctness.md`](correctness.md)); what they checked becomes explicit `Assert`s or disappears.
- Every statement and terminator carries a **source span**, for diagnostics, traces and debug info.
  A body has its **lexical scopes**, a tree, and each local says where it is declared and in
  which scope, for a debugger's variables.

```
// illustration only: `fn make_code() -> Code with rand: Rand` from the tour
fn make_code(_ev_rand: &dyn Rand) -> Code {
    bb0: _1 = call collect_pick(_ev_rand, ALPHABET, 6) -> bb1
    bb1: _2 = call Code::try_new(move _1) -> [ok: bb2, err: bb3]
    bb2: _0 = move _2; return
    bb3: trap CannotFail("built from ALPHABET")            // ?! (class 3), span tour.md:105
}
```

### Effects

The lowering of [`effects-and-capabilities.md`:
Compilation](effects-and-capabilities.md#compilation):

- **Handlers are hidden parameters** (evidence passing): a function `with Net, Time` receives one
  evidence argument per effect trait, as a `&dyn Trait`. Context data is a hidden `&T` parameter.
- **Devirtualisation** is a pass on instances: where the handler is known statically (production
  `main`), calls through evidence become direct calls and the parameter disappears.
- **`fail` is a second exit edge**: a call to a function that may fail has `[ok: bbA, err: bbB]`
  targets, compiled to the ordinary return channel. A body says what it can fail with (its
  error set, `!` if it cannot fail). Error sets are tagged layouts; the error return
  trace is a debug-build side table ([`error-handling.md`: Summary of the
  model](error-handling.md#summary-of-the-model)).
- **`escape`** is a further exit edge through effect-polymorphic calls
  ([`closures.md`: Control flow out of a lambda](closures.md#control-flow-out-of-a-lambda)).
- **Ambient effects** (`log`, `span`, `metric`, `Contracts`) are calls to the ambient handler
  slot of the current task; they never return values into the program.

### Concurrency

- **A suspension point is a terminator.** It is a call that may suspend (a runtime operation
  that suspends, or a function that may, through its callees) or a `select`, and either one ends
  its block, with the block it resumes in as its target. A task cancelled while it waits there
  unwinds from that terminator through its cleanup chain; the lint for locks held across
  suspension reads the same points, and any CPS lowering
  ([`compiler.md`: WASM concurrency lowering](compiler.md#wasm-concurrency-lowering), lowering 4)
  starts from them. On native targets a suspending call is an ordinary call into the runtime.
  *Why not a `Suspend` terminator of its own:* a call already ends its block, so a second kind
  would only repeat what the callee says.
- **Task scopes are structured regions**: `ScopeEnter`, `Spawn` and `ScopeExit`
  terminators, so ownership checking knows which borrows children hold and that they end at
  `ScopeExit` ([`concurrency.md`: Tasks and borrowing](concurrency.md#tasks-and-borrowing)).
  `select` is a terminator that names its arms (each one's operation, its handle, the value it
  sends, and where its result or its error goes); as built, it gives the chosen arm's index and has
  one target, where the body branches on the index.
- **Generators** use the same one-shot suspension, with a yield value
  ([`stdlib.md`: Generators](stdlib.md#generators)).

### Ownership and resources

- **Checked on MIR**, as Rust's borrow checker has been since non-lexical lifetimes:
  - moves and copies are explicit operands; use after move is an error on the CFG;
  - **second-class borrows** need no lifetime inference: the check is that a borrow never flows into
    a place that outlives its scope, never crosses a `ScopeExit` it started outside, and never
    reaches a stored closure ([`memory.md`](memory.md));
  - **linear values must be consumed on every path**, including `fail` and `escape` edges
    ([`resources.md`: Resources: affine and linear](resources.md#resources-affine-and-linear));
  - drop bodies are checked to have an empty effect set ([`resources.md`:
    Destructors](resources.md#destructors)).
- **Drop elaboration** follows the check, on the same graph: a drop of a place that holds a
  value on every path is unconditional, one of a place that never does is removed, and one in
  doubt is behind a **drop flag**, an ordinary `bool` local that the body sets and tests, where
  a value is moved on only some paths. A value with parts moved out of is dropped part by part, and
  so is one a field of which was being dropped when its destructor trapped. A point past a value's
  last move, or past its drop, unwinds past the cleanup that drops it, so that cleanup needs no
  flag. A type parameter may need dropping, so the body every instance shares keeps its drops; an
  instance's own body has none for a type with nothing to drop. No runner keeps track of what was
  moved. `defer` and `errdefer` become cleanup blocks on the normal and error/cancellation edges
  ([`resources.md`: Cleanup that can fail](resources.md#cleanup-that-can-fail)).
- **Drop glue is a body.** What a `Drop` of a value of a concrete type runs is MIR, one body
  a type: a call of its destructor, which drops the fields, or a `Drop` of each part that
  needs one (a struct's fields last first, an enum's by its variant, an array's and a
  `Buf`'s elements in a loop, then the `Buf`'s storage given back). The compiled backends
  lower it like any other body, and a `dyn` value's is found in its vtable. In an instance's
  body the drop of `self`'s fields that ends a destructor is those fields' drops. The MIR
  interpreter walks the value instead: its values are not typed memory. The glue that hands
  a task the bias of the `Rc`s in a value it is moved is a body of the same kind. *Why:* a
  backend then knows nothing of how a type is dropped, and every backend drops alike.
- **Unwind edges exist only inside isolated scopes.** A trap elsewhere ends
  the process, so ordinary code has no landing pads; inside `scope(…, isolate: true)` a trap
  unwinds, running drops, poisoning held sync cells and calling `abandon` on linear values
  ([`lifecycle.md`: Traps](lifecycle.md#traps-the-process-by-default-isolated-scopes-on-request)).
  Unwinding is **table-based on every target**, with exnref on WASM, and a CI benchmark guards
  the cost of isolated scopes.

### Reference counting

- After drops are elaborated, a pass threads **reuse tokens**, as Perceus does: a function that
  takes a value out of an `Rc` no one else holds (`Rc::try_unwrap`) and then puts one of the same
  type in an `Rc` (`to_rc()`) keeps the allocation between the two, so a functional update of a
  node with one owner allocates nothing ([`reference/2027/rc.md`](../reference/2027/rc.md),
  **rc.reuse.1**; [`memory.md`: Biased reference counting](memory.md#biased-reference-counting)).
  The persistent collections' updates that take the collection are written for it.
- **Reuse analysis runs on MIR**, not in the backends. *Why:* it is done once for every runner, so
  its effect is the same everywhere and the MIR interpreter can test it.
- **There is no `dup`/`drop` pass.** Counting is the prelude's `Rc` code (`share`, the drop),
  biased counting included, which MIR calls as it calls any function. *Why:* a borrow of an
  `Rc` touches no count and a move is not a count, so the pairs such a pass removes in Koka or
  Lean are not written here in the first place.
- **Reuse stays inside one function.** A helper that takes a node apart for its caller to put
  back shares no allocation. *Why:* crossing a call needs either inlining, which takes the
  helper's frame out of a trap's trace and the limit on nested calls, or a second form of each
  such function; it would save an allocation, not a copy of the path.
- **The value is moved out of the allocation and back**, not changed in it: for a collection's
  node that is a few words.

### Explicit checks

- **`Assert` statements** make every class-3 check visible: overflow, division, bounds,
  refinement validation, `?!` and contracts. Each carries its **trap class**, a message and the
  span.
- **Contracts** are asserts tagged `requires`, `requires always`, `ensures` or `invariant`; the
  `Contracts` policy strips or keeps them per scope, and `requires always` is never stripped
  ([`correctness.md`: Checking policy](correctness.md#checking-policy-the-contracts-handler)).
- Optimisation may remove an assert only when it is proven redundant (bounds-check elimination);
  `moddil verify` reads the same asserts as proof obligations.
- **Proven asserts are removed on an instance's body.** As built: a pass follows what a
  function's branches, assertions and earlier checks say of its `int` values and its slices'
  lengths, and removes each assert they prove (an index below a length the loop's condition
  compares it with, a divisor a branch showed is not zero, a counter's step under a bound:
  [`performance.md`: Checks and their elision](performance.md#checks-and-their-elision)).
  Before it, the small bodies of tracked code an instance calls are put into it (a `Vec`'s
  `index` and `len`, an iterator's `next`), each still counted as a call and with the call's
  source for its own, so that what a caller knows reaches their checks and a trap's report
  is what it was. A call left a call is not looked into, but a few the pass knows by what
  they do (a slice's `len`, a `Buf`'s `len`). The body every instance shares, which
  the interpreter runs, keeps every assert. *Why on MIR:* every compiled backend then has the
  same checks, and what is known here is not known lower down: the length of a slice cannot
  change while its borrow is held, and a local whose address is not taken is the function's
  alone. *Why the interpreter keeps them:* it is what the compiled code's results are
  compared with. A debug build of the compiler can keep the proven asserts instead, as traps
  that say the compiler is wrong.

### Memory model

- The interpreter gives places **provenance** and checks validity and the scoped-borrow aliasing
  rules for `unsafe` code ([`unsafe.md`: Aliasing: the scoped-borrow
  model](unsafe.md#aliasing-the-scoped-borrow-model)). This is what the Miri-style checker enforces,
  and what backends may assume.
- **Floating point is strict IEEE**; fast-math flags and float atomics appear only as operations
  tagged `nondet`, so replayable code provably contains none
  ([`determinism.md`: The `nondet` effect](determinism.md#the-nondet-effect)).

### Generics

- **Bodies stay polymorphic**: generic code calls through witness tables (size,
  alignment, copy, drop, trait methods), which debug builds run as is
  ([`build-times.md`: Language rules that decide build
  speed](build-times.md#language-rules-that-decide-build-speed)).
- **Monomorphisation is a pass** producing specialised bodies, run for release builds and for
  generics instantiated from optimised dependencies; trivial functions are inlined on MIR in debug
  builds too.
- Comptime runs on MIR before monomorphisation, so the interpreter handles polymorphic bodies.
- **An instance's body is written in its own types.** As built: the compiled backends lower,
  for a function with its type arguments, a body whose types are that instance's (no type
  parameter or associated type is left in a local's type, a conversion's or a callee's type
  arguments), whose calls have an error edge only where the callee can fail for those types,
  and whose drops are elaborated for them. It is built once and kept, and validated as an
  instance. The interpreter runs the one body an item's instances share, with its frame's
  type arguments. *Why:* a backend then substitutes nothing, and every backend sees the same
  instance.

### GPU kernels

- `#[kernel]` bodies are a **restricted MIR subset**: no `dyn`, no suspension point, no
  allocation, no unwind edges, statically known handlers only
  ([`accelerators.md`: Race freedom inside kernels](accelerators.md#race-freedom-inside-kernels)).
  The subset is checked on MIR and lowered to `naga` or LLVM NVPTX/AMDGPU.

### Identity and stability

- **A canonical text form**: deterministic numbering and printing, for
  snapshot tests, `moddil explain --mir` and bug reports. It is **never** a stable public format:
  tools use the compiler's queries and the language server instead.
- **A hash per body** keys the build cache and live update
  ([`build-times.md`: Live update (debug builds)](build-times.md#live-update-debug-builds)): in
  debug builds functions are called through a patchable indirection.
- **Edition-neutral**: editions are a surface concern, so two editions that mean the same thing
  produce the same MIR, which is how edition migrations are checked
  ([`evolution.md`](evolution.md)).

## Fit check against the reference examples

| Example | What the MIR must do |
|---|---|
| [Tour](tour.md) | Evidence parameters for `Links` and `Rand`; `?!` as a trap edge; isolated scopes with unwind edges per connection |
| [HFT](examples/hft-platform.md) | Devirtualise every handler on the hot path; no `Rc` count or allocation left where `#[no_alloc]` is checked |
| [Firmware](examples/sensor-firmware.md) | Static tasks: the suspension points let the compiler size every task's stack at compile time |
| [Game](examples/multiplayer-game.md) | Kernels in the GPU subset; strict floats for bit-identical simulation on WASM and native |

## Open questions

- **The lowerings not yet built.** Devirtualisation, and task scopes as `ScopeEnter`, `Spawn`
  and `ScopeExit` terminators (a spawn is a call into the runtime today), are confirmed only when
  they are built.

## Alternatives considered

- **SSA as the MIR form**, as Swift SIL: SSA-based ownership is powerful but a larger design, and
  the backends build their own SSA anyway.
- **MLIR as the core IR**: kept only as a possible later bridge for GPU and tensor work.
- **Checking ownership and inserting drops on the canonical AST**: it has no control-flow graph, no
  drops, no explicit checks and no resolved handlers.
- **Reuse analysis in the backends**: it would run once per backend and could differ between
  runners; on MIR the interpreter can test it.
- **Unwind edges in all code**: traps end the process outside isolated scopes, so ordinary code
  carries no landing pads.
- **A stable public MIR text format**: tools use the compiler's queries and the language server
  instead, so the MIR stays free to change.

## Prior art

Rust MIR, non-lexical lifetimes and Miri; Swift SIL and value witness tables; Koka and Lean 4
(Perceus, *Reference Counting with Frame-Limited Reuse*); Zig ZIR and AIR; MLIR; Cranelift CLIF;
Koka's evidence passing (Xie and Leijen, *Generalized Evidence Passing for Effect Handlers*).
