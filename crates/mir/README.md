# moddil-mir

Moddil's **mid-level IR**, built from the typed HIR, and the passes over it
([`specs/mir.md`](../../specs/mir.md)).

**Status:** slices S0 to S11: the `mir(owner)` query builds a body from the typed HIR, for files
without errors (a string literal is a constant whose text the body holds, and `fmt"…"` a run of
`String` and `Display` calls; an element is a place with an `Index` projection, checked to be in
bounds first, and a collection literal a call of `FromArrayLiteral`), once for a generic function: calls name their callee and its type arguments, and a
trait's method is resolved when the call runs. Values that need dropping get `Drop` terminators at
the end of their scope, before assignments, and at the end of a temporary's statement: as built,
a `Drop` drops what its place still holds, which `mir_for` then works out
([Drop elaboration](#drop-elaboration)). A call of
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
of values with destructors. A borrow written through what reaches a place (a borrow, a field, an
element, a closure's capture) is held by each place that reaches it (`view.borrow.2`). A call is
taken to do everything its callee's signature permits, and a body is held to what its own
permits (`view.borrow.3`): both ask one function from a signature to what it permits
(`ownership/permits.rs`, `Permits`: what the result, the error and each argument's places may
hold of each argument, by the declared types, the `from` clause, which type parameters reach
which through the bounds, and for a closure the bound it was written for). An impl's method is
held to its trait's declaration, and a closure written for no bound to the strictest reading.
A type a signature does not know (a type parameter, an associated type, a `dyn` or `impl Trait`
value) may keep and hold any borrow unless the signature shows it cannot (`view.borrow.4`):
`Reach` is the graph of what shows it, over the type parameters, the borrows as written and
the hidden values, with an edge only where a rule of the reference gives one (a type parameter
with no bound is only moved; a bound ties the types its trait's declaration names; a closure
bound says which borrows it lends). What a closure's `escape` values hold of its captures is
part of what its check gives (`Checked::escapes`), and the function it is written in checks
that as a value it returns (`view.borrow.8`). A local is live at its drop only if dropping it
may read a borrow it holds (`drop_reads`, `view.borrow.9`). A local that holds a loan of
itself is not moved (`view.borrow.10`, in `access`): the loan would go with it. What the
types at a call say a borrow can be of (`may_hold`, `ItemTree::may_borrow_of`) is not asked
of an argument whose declared type the callee does not know (`unknown_to`).
Nothing is changed through a `&mut` borrow reached through a shared one (E0302, in
`access`), so a shared borrow of a place shows all that may change through it. Every question
the check asks of a type (is it a view, may it hold a `dyn` value, does its drop read a
borrow) is answered by `ItemTree::held` (`moddil-sema`, `held.rs`): the parts a value of the
type may hold or reach, each with how (`Via`), and "anything" where that is not known. A
struct that holds a `dyn` value is asked as the value is (`view.2`).
Memory an allocator gave borrows the allocator (`alloc.view.1`): the builder marks what a
`with Alloc` block's calls and destructors are given and give (`Statement::AllocTaint`), the
check makes each a loan of the allocator that flows as any borrow does, and a second
liveness (`frees_out`) counts the drop of a local that owns memory as a use, so the allocator
is not reset, moved or dropped while a value it gave lives. In every body, a loan of a place
whose type may be an allocator (`ItemTree::may_allocate`: an impl of `Alloc`, a `dyn` of it,
a bound) is an allocator's (`Loan::gives`): it stays with a value that may own memory taken
out of a view (`flows`), and a call gives the loans of the memory its arguments hold
(`memory_in`, which leaves out the borrow the callee declares as one) to its result, its
error and the places its arguments give a way to write (`writable`, `alloc_into`). A loan a
value holds as its memory's allocator is told from a borrow it points through by its type
(`points`, `ItemTree::may_write_of`). What cannot be followed (a place the caller lent, state
shared with a value made outside) is refused (E0317), and a result or an error that holds
memory of an allocator the function was given as a borrow (E0310); memory of what a
parameter's value holds is the caller's to follow.
A parameter's borrows arrive as loans of what the caller passed and of what that holds, so a
body keeps or gives back what it is lent only where its callers see it. A closure that moves a
capture out owns its captures (they are dropped where its body ends), so a reborrow through
one that has a destructor ends there.
`diagnostics(file)` combines it with the front end's.

`call_graph(program)` also says which instances reach what can differ for the same value (the
time, a count of owners, a buffer's capacity, a cell, a C function: `observes`, `observer`), which
the interpreter's checks ask of each refinement's predicate (`refine.pure.1`, E1102).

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
(what `mir_for` gives a runner) or `Instance` (a body whose types are concrete: what
`Mono::code` gives, an item's instance or a type's glue).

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
| `Call` | The callee exists and gets as many arguments as its parameters and effects; the call has no error edge if the callee cannot fail, and one (of the errors' type) if it can, where its errors are known without the instance. A `scope` call with none gives `const false` for `isolate` (`SCOPE_ISOLATE`), and then its `Trapped` does not count: the builder says so for a call the checker found not isolated. On an instance, the call's result place has the type the callee gives |
| `Fails` | A `Fail` raises an error of the body's error set (`Body::fails`), where the types are known |
| `Select` | A `select`'s arm has an `int` for the arm chosen, a `bool` for whether it failed, and the `Option` holding the value to send exactly when it sends; cleanup code has none |
| `CleanupChain` | Unwinding from cleanup code (from a call, a drop or an assertion of it) begins at cleanup code that does not come back to it |
| `Scopes` | The lexical scopes are a tree (the first the body's own, each other in one before it and covering source its parent covers), and a local's scope is one of them |
| `TargetDecided` | For a target, no `if const` condition on the target is left; as built, one is only a branch's condition |
| `Concrete` | On an instance, no type holds a `Param` or an `Assoc`, and an array's length is a number |
| `DropFlag` | For a target, no `Holds` is left, and a drop flag is a `bool` local after the arguments, for a path of fields and variants into a local, assigned `bool` constants only |
| `DropInit` | For a target, a `Drop` of a place not reached through a borrow runs only where the place holds a value on every path there, or behind a branch on its drop flag, which the body set and cleared with the place |
| `Inlined` | The blocks of a call put in place (`Body::inlined`) are the body's, not cleanup code and no other call's; control comes into them at the first alone and leaves from the last alone, but for a call put in inside it, which is one after it in the table |
| `Mark` | An `Assume` (a mark, below: [What a refinement's predicate proves](#what-a-refinements-predicate-proves)) reads a `bool` local that one call alone writes, the call that ends the one block before the mark's: of a refinement's predicate or `Refined::__keeps`, with no error edge, given a borrow made for it in its block. No mark is in cleanup code, and an instance has none |

It checks what is certain on the body of a generic function and guesses nothing: types that
hold an associated type are not compared, and a call whose errors depend on a type parameter
may or may not have an error edge. MIR has one storage marker, `StorageDead`, so there is no
pair to check. It does not check that unwinding from inside cleanup code goes on down the chain.
`DropInit` follows the body itself, not how it was elaborated: each local a drop names and each
part with a flag or moved out of, together with the flag that speaks for it, through every edge
and every point unwinding may begin at: from a `Drop` itself with its place emptied, a part as
a local. An array a pattern took apart holds no value once an element is moved out of it.

Where it runs:
- in a debug build, on every body the `mir` and `mir_for` queries give, and on every instance's
  body and every glue `Mono::code` gives, as an instance (so in every test of every crate, and
  in `moddil` built for debugging): a violation panics, with the body's text.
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
  target (suspension, layouts, ABI). *Built* (`mir`) is checked for ownership, and `mir_for`
  gives it with its target decided and its drops elaborated: the body every instance shares,
  which the interpreter runs, asking `Mono` what a call runs and what a type is in an
  instance. `Mono::code` gives an instance's own body, in its own types, which the compiled
  back ends lower ([Instances](#instances)).

## Drop elaboration

[`src/elaborate.rs`](src/elaborate.rs) makes explicit what a `Drop` as built leaves to whoever
runs it, so that no runner keeps track of what was moved:

- It follows each local whose type may need dropping, and each part of one (a path of fields
  and variants) that is moved out of or dropped by itself (an assignment to a field drops
  what the field held), through the body: a move empties a place, an assignment or a call's
  result fills it and its parts, a drop empties it. Unwinding may begin at any statement or
  terminator: from a `Drop` itself with its place emptied, so what a destructor that traps
  took is not dropped again (`own.drop.trap.1`).
- A `Drop` of a place that holds a value on every path stays, unconditional; one of a place
  that never does is removed; one in doubt is behind a branch on the place's **drop flag**, a
  `bool` local (`Body::flags`, printed as `// drop flag of _3`) that the body sets where the
  place is filled and clears where it is emptied. An assignment of a flag that nothing reads
  is taken out again.
- A place whose parts all hold their values is dropped whole. One with parts out is dropped
  part by part: a struct's or tuple's fields last
  first, an enum's by its discriminant in the variants that have such parts, an error set
  whole unless the member it holds was moved out, or has such parts: that member is dropped
  by its parts where the set holds it (`ErrorIs`). Its own destructor does not run.
- A statement whose scope node's cleanup would begin by dropping places that hold nothing
  there gets the node of the cleanup after those. So unwinding from past a local's last move,
  or past its drop, does not pass by its drop, the cleanup that drops a local is reached only
  from where the local may hold a value, and a flag is left only where two paths disagree: a
  value moved in one branch of an `if`, or in a loop.
- `Holds` (an `errdefer` asking whether a linear local is still there) becomes the flag, or
  the constant.
- A block nothing reaches any more is emptied, and a block the pass makes follows the block
  it was made for: the blocks stay in the order control passes through them, which Cranelift's
  lowering reads a loop's back-edge from.

Whether a type needs dropping is asked of the caller. `mir_for` asks of the types as written,
so its one body serves every instance (a type parameter may need dropping): the interpreter
and the collector read that. An instance's body (`Mono::code`) asks of the instance's own types, so
a local whose type has nothing to drop there has no drop and no flag: Cranelift's lowering and
the GPU's read that. A `select`'s builder says what the terminator does to its arms' places in
ways the pass follows with no rule of its own: the arm chosen moves the result or the error
out of where it was written, and a value to send is held as a `Some` that the `select` leaves
`None`.

An instance's body also opens the drop of `self`'s fields that ends a destructor (a
`Drop` with `glue_only`) into the drops of the fields that need one, a struct's last first, an
enum's by its discriminant, all unwinding as the one drop did; so an instance's body has no
`Drop` of fields alone. The body every instance shares keeps it, for the interpreter.

## Reuse of an `Rc`'s allocation

[`src/reuse.rs`](src/reuse.rs) is a pass over a body whose drops are elaborated (`mir_for`'s,
and an instance's), so every runner runs what it gives (`rc.reuse.1`). A body that calls
`Rc::try_unwrap` and may go on to call `to_rc()` for a value of the same type keeps the
allocation between the two, in a local of its own, the **spare** (the prelude's `RcSpare<T>`,
one for each such type):

- the entry block becomes a call of `__rc_spare`, which gives a spare that holds nothing, and
  the entry's own code follows it;
- the `Rc::try_unwrap` becomes `__rc_unwrap_keep`, given a `&mut` borrow of the spare, which
  leaves the allocation there instead of freeing it (if the spare holds none, no `Weak` holds
  the allocation, and it is not queued to its owner's task);
- the `to_rc()` becomes `__rc_make_in`, which makes the `Rc` in the spare's allocation if it
  holds one, or `__rc_make_in_checked` in a program that installs an allocator
  (`moddil_sema::installs_alloc`), which uses the allocation only where the allocator it came
  from is the one in scope (`alloc.make.1`), and frees it otherwise;
- before each `return`, `fail` and `resume` a call of `__rc_spare_free` frees what the spare
  still holds. The call before the `resume` has a scope node of its own, whose cleanup is the
  `resume` alone.

Only a `to_rc()` that control can reach from an `Rc::try_unwrap` of the same type, and an
`Rc::try_unwrap` that can reach one, are changed, and neither in cleanup code; a body without
both is left as it is. The blocks the pass makes follow the blocks they were made for, as
drop elaboration's do. It is by type, not by value: the `Rc` made need not hold the value
taken. `moddil/collections`' persistent collections are written for it: an update takes a
node out of its `Rc` and puts it back in one function.

## Checks a condition proves

[`src/proven.rs`](src/proven.rs) is a pass over an instance's body and over glue (`Mono::code`),
so every compiled back end lowers what it leaves
([`specs/performance.md`: Checks and their elision](../../specs/performance.md#checks-and-their-elision)).
It removes each `Assert` whose condition must hold wherever control reaches it, with the
statement that computed the condition if nothing else reads it. The body `mir_for` gives, which
the interpreter runs, keeps every check.

It follows **facts** through the blocks that are not cleanup code, each holding on every path
to a point:

- A **term** is the `int` at a place, the length of the slice a borrow at a place points to,
  or the length of a `Buf` at a place (what `Buf`'s `len` gives, and the length of the slice
  its `as_slice` gives); the place is a local or a part of one reached by fields, variants
  and borrows. A term is
  **in memory** if its place is reached through a borrow or is in a local whose address is
  taken (`Body::address_taken`), and the body's own otherwise.
- A fact is `x - y <= c` for two terms (or zero), `x = y + c` for a term of the body's own, or
  `x != c`. For a `bool` local that a later block branches on (an `&&`'s or an `||`'s) there
  are the facts that hold where it is true and where it is false; for an enum's local that
  paths gave different variants (the `Option` a `next` put in place gives), the facts that
  hold where it is each variant, which the branch on its discriminant lets out.
- Facts come from assignments (`a = b`, `a = b + 1` where that cannot wrap, a length read, a
  borrow or a part of a slice of known length, a tuple's or a struct's fields), from the side
  of a branch taken, and from each `Assert` passed, of any class: an index in bounds, a sum
  that did not overflow, an `assert`, a `requires`.
- A write ends the facts of what it may change. An assignment ends those of the place
  assigned, and, if it is through a borrow or to a local whose address is taken, those of
  every term in memory but another field of the same value, and but what the value written
  cannot hold: a number, or a struct, a tuple or an array of numbers, written through a
  borrow changes no length and no integer of a type it has none of, so `v[i] = x` leaves
  what is known of `v.len()`. A call, a drop or a `select` ends
  those of every term in memory. The length of a slice is in its borrow, so that of a borrow
  in a local of the body's own outlives calls and writes to the slice's elements.
  `x = x + c` that cannot wrap moves `x`'s facts by `c`.
- Where paths meet, what both give is kept, with the weaker constant: a counter that starts
  at 0 and only grows is not negative at its loop's head. The blocks are followed in
  reverse postorder, so each after those that go to it, wherever a pass put it in the body.
  A fact that weakens each time around a loop (on an edge that goes back in that order) is
  dropped, and then each block's facts are made again from what its predecessors give, which
  finds again what holds all the same (a counter below a length is below the greatest
  `int`).

What is proven: an index (`0 <= i < len`), a part (`0 <= a <= b <= len`), a divisor that is
not zero, the overflow check of a sum, a difference or a product whose operands' ranges keep
it in its type (of a division: not the least value by -1), and any other comparison of
integers asserted. A quotient and a remainder are bounded by their operands' ranges, and a
number as a wider type is the number it was. A conversion writes nothing: `to` gives the
number it was given where it returns, `truncate`, `wrap` and `saturate` give it where it is
one of the type they name, and `saturate` otherwise one between the ends it is clamped to.

Its limits, each of which keeps the check:

- **Integers of 64 bits at most.** `int`, and a sized integer (`u8`, `i32`, `u64`, one of an
  odd width, `usize` and `isize` at the target's width), each within its own type's bounds.
  Not the 128-bit ones, and no float; and nothing through a raw pointer or an element of a
  slice. The checks that cannot pass (E1104) are found for `int` alone.
- **One function, with the small ones put into it** ([Small bodies put into their
  callers](#small-bodies-put-into-their-callers)): an index into a `Vec` under a comparison
  with its `len`, and the position of a slice's iterator, are checks of the caller's body by
  the time the pass runs. A call left a call is not looked into, but those the pass knows by
  what they do, found in the prelude by their traits and types or as intrinsics, not by
  name: a slice's `len` (`SliceOp::Len`); a `Buf`'s `len` and `as_slice` (`BufOp`), which
  write nothing; and `Range`'s `next` with an iterator's `into_iter`, for a `for` over
  `a..b` in a body nothing is put into (a GPU kernel's): the `int` in the `Some` it gives is
  at least what `start` was and less than `end`. A test holds the pass to what the prelude's
  `next` does (`a_ranges_next_is_as_the_pass_knows_it`).
- **A length in memory ends with a call or a write.** A `Vec` is reached through a borrow, or
  is a local whose address its methods take, so its length is a term in memory: a call
  between the comparison and the index (a `push`, or any function left a call), or a write
  to an element, ends what was known of it, and the check stays.
- **Cleanup code** is not followed and keeps its checks: unwinding may begin anywhere.
- A point keeps a bounded number of facts, so the pass's cost is the body's size times a
  constant; a body with more loses facts, not soundness. A point's facts are a graph, kept
  with what was asked of it (how far each term is from the terms asked from) until a fact
  changes: the facts are changed through one function, which ends what was kept.

`Mono::elided()` counts the checks removed and left in the bodies given so far
(`cargo bench -p moddil-native --bench compiled -- --checks` shows them for each kernel). In a
debug build of the compiler with `MODDIL_VERIFY_ELIDED` set, the proven checks are kept
instead, with the trap class `Proven`: a run traps with "a check proven to pass failed (a bug
in moddil)" where the pass was wrong. `python tools/ci.py verify` runs the conformance suite
and the native and WASM back ends' tests that way, as CI does.

### Checks that cannot pass

[`src/proven/certain.rs`](src/proven/certain.rs) asks the same facts the other way
(`contract.certain.1`): where they refute a check's condition on every path to it, the check
traps whenever it runs, and that is error E1104. `certain_checks(db, owner)` is a query over
the body every instance of a function shares (`mir`), so it is one of the program's
diagnostics, with the ownership checks': `moddil check`, the language server and a build
report it. Nothing is removed from that body.

- **A check in several places:** the builder copies a `defer`'s body to each way out of its
  scope, and an `ensures` and a method's invariant checks to each `return`, so one check
  written is several in the body, at one range. The pass keeps each copy a path comes to
  (`Seen`), refuted or not, and `reports` gives a diagnostic only for a range and class
  (and, for a call, a callee) whose every copy is refuted, one of them in a block every
  target reaches, and which cleanup blocks have no copy of: they are not followed. Copies
  that know different values give one message with each.
- **What is reported:** an `Assert` of the classes the language makes (an index or a part, a
  divisor, an overflow, an invariant), at its own place; and a call whose arguments break a
  `requires` of the function it runs, at the call. That check is in the callee's entry, so
  `summary(db, owner)` reads it there: the pass follows the callee's blocks from its entry
  while one way alone leads on, and keeps each precondition that is a comparison of `int`s
  and lengths over the parameters as they were given (none written yet, nothing in memory
  written before a clause that reads memory). At the call each clause is asked of the
  caller's facts for the arguments, through a borrow made in the block (`f(&mut acct, 50)`
  reads `acct.balance`). A struct's one invariant is read the same way, as the comparison
  its `__holds` returns: the call's result is then known to be false, and the `Assert` of it
  in the next block is the one reported.
- **What keeps it from a check that may pass.** The pass only loses facts (where paths meet,
  where a loop's fact weakens, where a point has no room), and with fewer facts fewer
  conditions are refuted; only the last time the body is followed reports, when each block's
  facts hold on every path. A value the facts do not speak of may be anything: one of a type
  parameter, a length that is a const parameter, a call's result, another number type's.
- **What keeps it from code no path reaches.** A state is **dead** where the facts show no
  path comes: the side of a branch its condition never takes (a constant, a `bool` local
  assigned one, a comparison the facts decide), what follows a check that cannot pass or a
  call of a function returning `!`, and a point whose facts contradict each other (a way
  round them shorter than nothing) or prove the check too. Nothing is reported of a dead
  state. Blocks no edge reaches are never followed.
- **Where nothing is reported** (`contract.certain.2`): a test's body and a closure's, a const
  item, code a derive or a template made, cleanup code, an `assert` or an `ensures`, and a
  block that is not reached whatever the target is (a branch of an `if const`: with up to
  six of them in a body every way through them is tried, with more only what none leads to
  counts).
- The pass that reports follows a little more than the one that removes: a `bool` copied
  from a constant, a read through a borrow made in the block of a place that stays where it
  is, and a struct copied into a local whose address is taken. The pass that removes checks
  is as it was: its bodies and snapshots do not change.

### What a callee ensures

[`src/proven/ensured.rs`](src/proven/ensured.rs) makes a callee's `ensures` a fact where a
call of it returns (`contract.ensures.1`: the function checks each before it returns), so the
pass removes the checks it implies in the caller: `xs[find(xs, x)]` under
`ensures 0 <= result && result < xs.len()`.

- **What is read:** `ensures(db, owner)`, a query, reads a function's clauses from the body
  its instances share (`mir`), where that body asserts them (`TrapClass::Postcondition`), as
  the facts have each condition there: a comparison of `int`s and lengths, or the comparisons
  an `&&` of them gives. A side is a constant and at most one value the caller can name: the
  result (`result`, a field of it, the length of a slice it borrows), which the body moves
  into a local of its own to be checked; a parameter or what fields and borrows reach from
  it, of a parameter the body never writes and whose address it never takes; or a value kept
  on entry (`old(e)`: a local that is no parameter, written once, before any way there wrote
  a parameter or anything in memory).
- **What makes a clause one to give.** Every way to a `return` passes its check, and after
  it writes nothing it read: not the result's local, but to move it back, and, for a clause
  that reads memory, nothing in memory (the clauses are checked once the body's scopes are
  left and their `defer` blocks have run, but before the parameters are dropped: a clause
  that reads through a borrow is not given by a function with a parameter that has something
  to drop). This is asked of the body's blocks, so a body that does not
  check a clause where it returns gives nothing of it, whatever the builder does.
- **Where it is noted:** at a call the pass that removes checks follows, which names an
  instance of a function with a body that no runner does itself (`Call::Direct` without a
  `Builtin`: not a `dyn` method, a `fn` value, a closure, an intrinsic, a C function or a
  stub). A generic callee's clauses are those its shared body gives, which hold of every
  instance; a method called through a bound has the clauses of the impl's method the
  instance resolves to. What a clause reads of the arguments (a parameter by value, an
  `old`) is taken before the call: as the facts' own term if the call and the write of its
  result cannot change it, and by the least and the greatest it can be if they can
  (`ensures c.n == old(c.n) + 1` after `0 <= c.n && c.n < 10` gives `1 <= c.n <= 10`). The
  result and what is read through a borrow are terms past the call, after everything in
  memory is taken to be written, and past the edge an error leaves by, which is given
  nothing.
- **A function's own `ensures` at a call of itself** is a fact too, and may prove the check
  of the same `ensures`. If a check removed were to fail, the first to in a run was proven
  from calls that had returned, each with its own checks passed: so none does.
- **Not read:** a trait's method's clauses (`contract.trait.1`), which a function of their
  own checks, called from each impl's method (a clause names an impl's parameter as the
  impl's body left it, so each impl would have to be read); a
  clause with `||`, a call or arithmetic of two values; any number type but `int`; a `Vec`'s
  length. The pass that reports the checks that cannot pass does not note them (a call's
  result stays unknown to E1104).
- **Which clause proved a check:** `Mono::checks_ensured(instance)` follows the body again
  without each clause noted (and without any), and gives each check proven only with them,
  with the clauses it needs, for `moddil perf checks`.

### What a refinement's predicate proves

[`src/marks.rs`](src/marks.rs) makes a refinement's predicate a fact where a value was just
found to be of the refinement, so the pass removes the checks it implies: `a[i]` into a
`[int; 10]` after `let i = Index::new(n)?` under `where 0 <= self && self < 10`, a division
by a `NonZero`, the sum of two `Percent`s.

- **The invariant: a mark, never the type.** The pass learns a predicate from a mark
  (`Statement::Assume`) the builder made, and from nothing else: not from the type of a
  place. A place of a refined type is not taken to hold a value its predicate holds of. Safe
  code keeps it so: what a function of the base's trait made (`refine.base.2`) and a refined
  value a call was lent as its base (`refine.base.3`) are asked the predicate when the call
  returns. But `unsafe` code writes anything through a raw pointer, and MIR holds a refined
  value as its base, in its place before it is asked. So nothing is marked because of its
  type: not a parameter on entry, a call's result, a field, an element, what a borrow
  reaches, a `static`, or what C or a builtin gave.
- **Where a mark is made**, each a place where the body itself has just seen the predicate
  hold of the value, with nothing run between that and the mark:
  - the result of the refinement's `new` (and of `Refined::refine`, which is it) where the
    call returns without an error: the compiler writes `new`'s body, which gives the value
    back only once the predicate held of it (`refine.new.1`). A function that only gives a
    refined value back is not `new`, and is not marked;
  - what a function of the base's trait made or changed, **after** the `Assert` that it is
    still of the refinement (`TrapClass::Refinement`), one mark for the refinement and one
    for each it is of: between the base's write and that check there is none, so a trap,
    an unwinding or a `defer` that reads the place there reads it with no fact. Not in
    generic code, where the type is not known to be a refinement;
  - a refined value a call was lent as its base, or a part of which was written, past the
    check that follows the call or the write (`refine.base.3`);
  - the value a pattern `q: X` matched, on the way its predicate held (`refine.pat.1`).

  A literal of a refined type needs none (its value is a constant), and a `let x: X;`
  assigned later is marked where the `new` that gives its value returns. Cleanup code (a
  `defer`'s body as unwinding runs it) has no mark: its checks stay.
- **What a mark is**, in the body every instance shares: `_b = &place`, a call
  `_c = check(move _b)` of the refinement's predicate (of the refinement alone, not of those
  it is of) and, where the call returns, `assume(_c, of X)`. The call is made for the mark
  alone (`Body::mark_call`): the MIR interpreter does not run it, `collect` reaches nothing
  through it, the borrow takes no address (`Body::address_taken`) and holds nothing against
  the place for the ownership checks, and the passes that report (E1104, `ensures`) take it
  to write nothing and learn nothing from it.
- **What becomes of it in an instance.** The predicate's body is put in the call's place
  like any small body. The mark is kept for the pass only if the borrow is then gone (the
  predicate reads the place itself) and the code put in is plain: assignments to its own
  locals of comparisons, `&&`, `||` and the bitwise operators, with no `Assert`, no call,
  no borrow and no arithmetic (what is left of it without a check wraps, `+%`, and the
  pass's facts are of sums that do not). Such code reads the place as the check before
  it did, so it gives what that check gave, and running it or not is the same. Any other
  mark is taken out before the pass with its call: a predicate that calls a function
  (`self.len() <= 4`, a `const fn`), does arithmetic, checked or wrapping, is no fact, and is
  never run a second time. So is every mark of a body put into its caller, and of a body
  compiled for a GPU.
- **What the pass does with one:** the condition is a fact where the mark is, as a branch's
  is, and ends as any fact does (a write to the place; for a place in memory, a call left a
  call or a write through a borrow). For it the pass follows a refined `int` as an `int`,
  a `bool` copied to another, and `x != c` kept in a `bool` (`where self != 0`).
- **A mark makes no code.** After the pass the marks kept are taken out with the code of
  their predicates: a back end is given no `Assume`. Where the proven checks are kept to be
  checked (`MODDIL_VERIFY_ELIDED`), a mark kept is an `Assert` of `TrapClass::Proven` with
  the predicate's code before it, and the MIR interpreter runs each mark's call and traps
  the same way: a mark that was wrong traps where it is.
- **Not read:** a predicate of any number type but `int` (`u8 where self <= 100`), one
  with a call or arithmetic, and a mark in generic code past
  `refine.base.2`. The pass that reports the checks that cannot pass and the reading of
  `ensures` do not follow refined `int`s and read no mark's predicate; the first reports
  nothing past a mark of a value its facts speak of, which the predicate may not hold of
  (the arm of `q: Low` for a `y` that is 100 is never run: `contract.certain.1`).
- **Which refinement proved a check:** `Mono::checks_ensured` follows the body again
  without the marks, and gives each check proven only with them, named with the
  refinement (`` `where self != 0` of `NonZero` ``), for `moddil perf checks`.

## Small bodies put into their callers

[`src/inline.rs`](src/inline.rs) runs on an item's instance (`Mono::code`) before the checks
are removed, so what a caller knows reaches the checks of what it calls. `Mono::with_calls_kept`
turns it off (the GPU back end, which lowers its own subset, keeps its calls).

**Which calls** is a rule on the callee's body as its instance has it, not on its name:

- it is **tracked code** (`#[track_caller]`, the prelude's or derived code). A trap in such
  code is reported where untracked code called it, so the code put in takes the call's
  source for its own (each statement's, each assert's, each call's) and every report is what
  it was. The program's own functions stay calls: their lines are theirs, for a trap's
  report and for a debugger;
- it **cannot fail**, and has no cleanup code that does anything, no drop flag, no loop, no
  `select`, no `escape`, and nothing with a site of its own (an error's trace, an
  observation, an `assert` that shows its parts, a `const { }` block);
- it is at most 8 blocks and 24 statements, with at most 2 calls.

A call in a callee put in may be put in too, three deep; an instance is never put into
itself, directly or through the calls around it. A `#[bounded]` body takes only such bodies.

**What stands in the call's place** (`Body::inlined`, one `Inlined` for each): a block that
gives the arguments to locals made for the callee's parameters, the callee's blocks with their
locals and blocks renamed, and a block that gives the result to the call's place and goes on
where the call did. The printed MIR names them (`bb24 (the call of Vec<T>::len)`,
`(in Vec<T>::len)`, `(the return of Vec<T>::len)`). The compiled back ends **still count the
call**, in the first block and the last, so a run is as deep as it was, a call too deep
traps where it did, and the count is a loop's safe point as a call's is. Unwinding from the
code put in is unwinding from the call: the callee had nothing to clean up.

**An argument that is a borrow** need not become a local:

- a borrow in a local of the caller's whose address is not taken *is* that local, in a callee
  that only reads its parameter (`Vec::len(v)` reads `(*v).buf`);
- a borrow made just before the call for the call alone (`_9 = &mut _6; next(move _9)`), in a
  callee that only looks through its parameter, is not made: what the callee reaches through
  it is the place (`(*_1).pos` is `_6.pos`). The place is a local's or a part of one by
  fields, or what a borrow in a local whose address is not taken points to. So an iterator in
  a local that only its `next` borrowed is a local nothing borrows, which the pass that
  removes checks follows as the body's own: a slice's iterator's position starts at 0, only
  grows, and is below the length where `next` reads the element.

## Instances

`Mono::code(&Code::Item(instance))` is an instance's own body: the item's body as built, with
- its target's branches decided, as `mir_for` decides them;
- **its types its own**: each type the body names (a local's, a conversion's, a closure's, a
  const argument, a callee's type arguments) as the instance has it (`Mono::concrete`), so
  none holds a type parameter or an associated type, and a back end reads types straight off
  the body. A call's callee resolves with no type arguments (`mono.call(callee, &[])`: a
  function's `Call` at once, a trait's method by one lookup `Mono` keeps), and
  `mono.fails(callee)` is what it can fail with. Only a field's type, which the items give in
  terms of its struct's arguments, may still name an associated type (`concrete(ty, &[])`);
- **its error sets viewed as the member the item's body views them as** (`err.set.2`): a set
  that names an associated type (`F::Fails | Trapped`) is another set in an instance (its
  members in another order, more of them where `F::Fails` is a set), or the member alone
  (`F::Fails` is `!`, or that member), so a place's `Downcast` of the set is to the member
  where it is in the instance's set, or goes where there is no set;
- **an error edge only where the call can fail**: a call whose callee's errors are `!` for
  these types (a closure that does not fail, given to a function that lets one) has none,
  and the blocks only that edge reached are emptied;
- its drops elaborated for those types ([Drop elaboration](#drop-elaboration));
- the small bodies it calls put into it
  ([Small bodies put into their callers](#small-bodies-put-into-their-callers));
- the checks its own conditions prove removed ([Checks a condition proves](#checks-a-condition-proves)).

`Mono` builds it the first time it is asked for and keeps it (an `Rc<Body>`), as it keeps a
type's glue, so declaring a function, compiling it and lowering a kernel once for each of its
slices' capacities build it once. In a debug build each is validated as an instance. A
`const { }` block's value (`Rvalue::StaticBlock`) is still found by the instance's type
arguments, which a back end has from the `Code`. The interpreter runs the body every instance
shares, with its frame's type arguments: it instantiates as it runs.

## Drop glue

What a `Drop` runs is the type's **drop glue**, a body ([`src/glue.rs`](src/glue.rs),
`Mono::code(&Code::Drop(ty))`) for the compiled back ends, which lower it like any other; the
interpreter walks the value instead (its values are not typed memory, and its walk is flat
where frames would meet the depth limit). The body takes a `&mut` borrow of the value:

| The type | Its glue |
|---|---|
| has a destructor (`Drop::drop`, a linear type's `abandon`, a handle's built-in one, `Intrinsic::DropHandle`) | calls it with the value, moved out of the borrow; the destructor drops the fields |
| a struct, a tuple, a closure or an anonymous impl (seen as the tuple of its captures) | a `Drop` of each field that needs one, last first |
| an enum; an error set | the same for the variant it holds, by `Discriminant`; a `Drop` of the member it holds, by `ErrorIs` |
| an array, a slice | a loop over an index: a `Drop` of each element, first to last |
| a `Buf<T>` | that loop over `Buf::as_mut_slice`, then `Buf::__free`, a built-in function (`BufOp::Free`) glue alone calls: the storage back to the allocator it came from |
| a `Buf<dyn Trait>` (a `Box<dyn Trait>`'s) | a `Drop` of its one element if it holds it, a `dyn` place, then `Buf::__free` |
| anything else | returns |

A `Drop` of a `dyn` place is the one drop with no glue body: it calls the glue in the value's
vtable (the header's second word), and `Buf::__free` of a `Buf<dyn Trait>` reads the size and
alignment after it. When the drop of a part unwinds, the parts after it are dropped still, and a `Buf`'s
storage given back (`own.drop.trap.1`): the body's cleanup code is the rest of the walk. It is validated as an instance (`Phase::Instance`) in a debug build.
`Box`, `Rc`, `Vec` and `String` are the prelude's code over `Buf`, so their glue is a
destructor's call or their fields'.

**A refinement's `dyn` method** (`Mono::code(&Code::KeptThunk(ty, method, args))`,
`glue::kept_thunk`; `refine.base.2`) is the body a refinement's vtable holds for a method of
its base's trait that takes `&mut self` (`Slot::Kept`, from `Mono::kept`): it calls the base's
method with what it was given, then asks the refinement's predicate of what `self` borrows
(the prelude's `__inherited`), on the way the call returned, on the way it failed and in the
cleanup unwinding out of it runs, and traps `TrapClass::Refinement` if it does not hold. The
MIR interpreter, which calls a `dyn` method by its instance, runs this body for such a call
(`CallPlan::Kept`), so the trap is reported at the `dyn` call on every runner.

**What a call was lent** (`refine.base.3`, `refine.base.2`) is asked on each way out of the
call: after it, on its error edge, and in the cleanup of a scope item held for the call alone
(`ScopeItem::Lent`), which unwinding from the call runs. What a `&mut` borrow lends is
recorded where the borrow is made (`Cfg::mut_borrow_of`: a local assigned once, by a `&mut`
borrow), so the other arguments' blocks do not lose it.

**Rebias glue** (`Mono::code(&Code::Rebias(ty))`; `rc.task.2`) is the same walk with
another leaf, for a value a task was moved: on each part that can own an `Rc`
(`Mono::holds_rc`) it calls the prelude's `__rebias` (`MemOp::Rebias`) with a borrow of the
part. What that call runs, and what a back end runs on the value itself, is
`Mono::rebias(ty)`: the prelude's `__rc_claim` for an `Rc`, the type's rebias glue for another
type that can own one, nothing otherwise. A channel's end is a part like an `Rc`: its leaf is
the prelude's `__sender_held` or `__receiver_held` (`__sender_lent`, `__receiver_lent` for a
borrow of one), which tells the scheduler the task holds it (`task.sched.1`). On a `dyn` part
the call runs the glue of the type it holds, the fifth word of its vtable
(`vtable::MOVED`), null for a type with nothing to hand over. It calls no destructor, frees
nothing, and does not look behind a borrow.

**What an `Rc` shares** (`Mono::code(&Code::Shared(ty))`) is the walk a third time, read
only: `__rc_claim` calls the prelude's `__shared` (`MemOp::Shared`) on its `Rc`'s value, and
what that runs is `Mono::shared(ty)`: `__sender_shared` or `__receiver_shared` for an end,
the type's glue for a type that can own one where nothing changes it while it is shared
(`Mono::shares_end`: not in another `Rc`, a `dyn` value or an `UnsafeCell`), nothing
otherwise.

**Shims** ([`src/shim.rs`](src/shim.rs)) are the functions the host, the runtime and C
call a program's code through, each in the platform's C convention and catching whatever
unwinds out of the code it calls: an entry point's trampoline and the drop of its result, a
task's code, a type's drop for the runtime, and the wrapper of a function C calls (one given
as a function pointer, or an `#[export]`). A shim has no MIR body: C's convention, and how a
struct crosses it, are the platform's, so a back end writes each in its own instructions.
What is said here is the rest: its symbol (`Shim::symbol`), what it does (`Mono::shim`: the
instance it calls, what a task is moved its captures by, the glue, what a wrapper does when
its function traps), and which a program needs: `collect_for`'s `Reached::shims` lists each
task's code, each drop the runtime is handed and each function C is given, and the entries'
and exports' are the roots'.

**What a body can do, and its frame.** `Mono::effects(code)` says whether running it can
leave by unwinding and whether its task can give way while it runs
([`src/effects.rs`](src/effects.rs)): facts of the body alone, since every call is counted
(and traps one too deep) and is a safe point, so the bodies that do neither are the leaves.
Cranelift's lowering makes no landing pad for a call of one that cannot unwind, and a debug
build checks the code it made for such a body has no way out but its return.
`Body::layouts` is each local's layout as a table by the local's index, and
`Body::variables` the source's variables (name, declaration, scope, which parameter) for
debug info ([`src/frame.rs`](src/frame.rs)).

**An anonymous impl's method as a vtable calls it** (`Mono::code(&Code::AnonThunk(ty, k))`;
`expr.anon-impl.2`) is a body too: given `self` by borrow and the method's other arguments,
as any method through a `dyn` value is, it calls the method for the type (`Call::AnonMethod`:
its closure, given the impl's value as its captures and the arguments as a tuple) and raises
its error again.

## What it makes explicit

- **Ownership:** moves, drops, linear consumption and second-class borrows are checked here.
- **Suspension:** a suspension point is a call of a runtime operation that suspends
  (`runtime_op.rs`), or a `select`: each ends its block (`specs/mir.md`: Concurrency).
- **`select`** is a terminator (`Terminator::Select`) that names its arms (`SelectArm`): each
  one's operation (`SelectOp`: a receive, a send, a join, a request to stop, a receiver only
  waited on, a stub), the borrow of the handle it is on, the place of the `Option` holding the
  value it sends, and the places its result, its error and whether it failed are written to if
  it is chosen. It writes the chosen arm's index to a place and goes on to one block, where the
  body branches on the index. Every runner reads the arms there: none finds them by tracing
  temporaries.
- **A body's errors** are on the body (`Body::fails`): the error set of what its `Fail`s raise,
  for its target and, in an instance, its types; `!` for a body that cannot fail. The text form
  shows it after the result (`-> int fails Missing`).
- **Scopes, for debug info:** a body has its lexical scopes (`Body::scopes`, a tree: the
  body's own first, then each block, loop, `with` and `catch` arm inside one before it, with
  the source it covers), and each local says where it is declared (`LocalDecl::span`, a
  binding's name or what a temporary was made for) and in which scope (`LocalDecl::scope`).
  The builder makes them: a `defer`'s block, built again wherever its scope is left, is one
  scope, in the scope it is written in. Drop elaboration and an instance's types keep them (a
  drop flag is declared where what it flags is; a temporary of elaboration or of glue is the
  body's own, with no span). `Body::scope_tree()` prints them, apart from the body's text. No
  back end reads them yet: the DWARF written is line tables.
- **A body's facts**, which a back end reads in place of an analysis of its own:
  `Body::can_fail()` (whether it raises anything), and `Body::address_taken()`, for each local
  whether something other than the body's statements may read or write it through a pointer:
  a local borrowed itself or in part (not what a borrow it holds points to), and one a
  `select` writes for an arm. Cranelift's lowering keeps the others in variables.
  `Body::used_whole()` is, for each local, whether it is only ever used whole: its address
  not taken, never projected into, dropped or looked into, and assigned only by a copy, a
  move or a call's result; Cranelift's lowering keeps a `Simd` that is in vector variables.
  `Mono::mask_lanes(body, word)` is how wide each `Mask` local's lanes are, in bits (as wide
  as the `Simd`s it is compared from or blends, where they agree), which a `Mask<N>` does not
  say: Cranelift's lowering keeps such a mask in vector variables too.
  Whether a body can trap, suspend or unwind is not said yet: no back end asks, each assumes it can.
- **Effects:** handlers are hidden parameters (evidence passing); known handlers become direct calls;
  `fail` is a second exit edge on calls.
- **Checks:** overflow, bounds, refinements (what a function of its base's trait made or
  changed of one, `refine.base.2`: a call of the prelude's `__inherited` after the call, which
  an instance whose type is no refinement does not have), `?!` and contracts are `Assert` statements with a trap
  class and a source span. An instance's body is without those its own conditions prove
  ([Checks a condition proves](#checks-a-condition-proves)).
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
  its instances see it. A `Code` is a function a back end compiles: an `Instance` (a
  function, test or closure with its type arguments), a type's drop glue (`Code::Drop`), its
  rebias glue (`Code::Rebias`) or an anonymous impl's method as a vtable calls it
  (`Code::AnonThunk`), and `code(code)` is its body, built the first time it is
  asked for and kept ([Instances](#instances)). `concrete(ty, targs)` is a type in an instance (its parameters
  replaced, its associated types worked out, an opaque type shown), and `call(callee, targs)`
  is what a call runs there, resolved once: a `Call` is a function's body (`Direct`), an
  intrinsic, a C function, a stub, a `fn` value, a method through a `dyn` value's vtable (with
  its slot), a closure, an anonymous impl's method, a method of an error set's members, a
  method of what a borrow points to, or the built-in copy. `slots(ty, trait)` is a vtable's
  methods, `vtable(ty, trait, …)` the vtable itself and `error_vtables(set, …)` an error set's
  table of `Error` vtables, each as bytes and the addresses in them (`moddil-layout`'s `Data`,
  of `DataRef`s: a `Code` or another vtable), for a back end
  to write out ([`src/data.rs`](src/data.rs); the sites a lowering numbers, `Site`, and the
  tables a built program reports a trap from, `site_tables`, are in
  [`src/site.rs`](src/site.rs)), `destructor(ty)` a type's own destructor and `constant(callee, targs)` the const
  item a use reads. Every runner asks these, and none selects an impl itself.
- **The instances a program reaches** ([`src/collect.rs`](src/collect.rs)):
  `collect(mono, roots, cap)` walks from the roots (`roots(db, program)`: `main`, the root
  mod's tests and exports) through what each instance's body runs: its calls as `Mono`
  resolves them, the closures it makes, the consts and `const` blocks it reads, the functions
  whose address it takes, the vtable of each type it makes a `dyn` value of (and the
  supertraits'), the `Error` vtable of each error it raises, and the drop glue of what it
  drops, whose body it walks like any other (the destructor it calls, the parts it drops);
  and what a runner does for a form no call names: the prelude's functions it calls itself
  (`Helper`), the claim or rebias glue of what a task is moved, and the drops the runtime is
  handed (a task's result and error, a suppressed error, an entry point's result).
  The walk stops at an instance whose type arguments nest more than 64 deep or hold more
  than 16,384 types, and at the 4,097th instance of one function in a row, each reached
  from the last, as it does past `cap` instances: `grows(mono, roots, cap)` gives that instance, or the function of the program's
  own that reached it if it is the prelude's (a destructor's), a function that calls itself
  with type arguments that grow, which the interpreter's checks report (`generic.grow.1`).
  It gives the code in the order first reached (breadth first, a body's in the body's
  order) and the C functions. `Instances` is that set of `Code`: each has an index and a
  symbol name (`symbol`: `_M`, the mod, the module's path, the type and trait, the name, the
  type arguments, and a hash of what those letters do not say; `_M$drop.`, `_M$rebias.` or
  `_M$thunk` and the method's number, and the type, for what is made for a type), which depends on the function alone and which no other in the set has.
  The interpreter's check of generic code's literals (`refine.generic.1`) reads the list;
  `reached_c` and `reaches_c` (`ffi.native.1`, `ffi.c.1`) read the C functions, so C counts
  as reached by the types a program uses, not by every impl of a trait it calls.
  `call_graph(mono, roots, cap)` is the same walk kept as a graph (`CallGraph`): an edge for
  each call that may run an instance (a `dyn` method's to each type's the program makes a
  `dyn` of, a `fn` value's to each function whose address is taken), and each place storage is
  asked for, by a form that traps or one that fails; `allocating` says which instances may
  reach one and `path` how. The interpreter's checks read it for `#[no_alloc]` and a manifest's
  `alloc = "checked"` (`alloc.none.1`, `alloc.checked.1`).
  `collect_for(mono, roots, cap, lowering)` is the list for a back end that compiles: it
  walks each instance's own body (`Mono::code`), which is without the calls its types prove
  away, and asks the back end (`Lowering`) what it does itself, so that the list is what it
  compiles and no more: a call it does in place reaches no instance (an atomic's), a const
  whose value it computed when compiling reaches only the functions the value points to, a
  closure is reached where it is called, put in a vtable or run as a task, and the runtime
  is handed the glue of what each operation gives it (a sent value's drop, a received
  value's and a joined result's rebias), not every type argument's. The list says the forms
  each function is compiled in too (`Reached::own`, as itself; `Reached::in_slot`, the second
  form a vtable's slot calls where its calls expect a status the function does not give:
  `Mono::returns_status`, `Mono::slot_fails`), and the shims (`Reached::shims`). Cranelift's lowering
  declares the list first, in its order, and then compiles (a body it lowers finds what it
  names declared, and would declare what is not: a debug build checks that there is none,
  and that nothing listed goes unused). A value computed when compiling is evaluated once,
  for the list and for the data. The prelude's functions a runner
  calls for a form no call names have keys (`Helper`: a `Buf`'s storage from an installed
  allocator, an `Rc`'s bias claimed, a decimal literal's check), which the runners find them
  by; the list does not hold them yet.

It is the single input to every backend: the MIR interpreter now; Cranelift, LLVM, the own WASM
emitter and GPU backends later ([`specs/compiler.md`: Backends](../../specs/compiler.md#backends)).
