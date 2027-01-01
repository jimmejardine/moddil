# Tests

```rust
test "gcd of coprime numbers" {
    gcd(9, 4)        // => 1
}
```

**item.test.decl.1** `test "name" block` declares a test. `moddil test` runs a module's tests; each
runs its block and passes unless it traps.

**test.for.1** `test "name" for subject block` says what the test is for: `subject` names a
function, a function of a type (`Account::withdraw`) or a trait's method (`Shout::shout`), which
must exist (E0101). It runs as any test does.

**test.for.2** `test "name" for subject with T in [A, B] block` runs the test once for each listed
type, each a test of its own named `name [T = A]`: in each, `T` names that type, and the block is
checked and run for it.

**test.cap.1** A test gets no root capabilities (**main.root.1**) unless it takes them, named as
`main`'s parameters are: `test "name" with files: FsRoot block`. Each must be a root capability,
taken once (E0608). Such a test runs with the operating system, as `main` does (not as
**os.test.1** says), and `moddil test` reports the capabilities it used under its result.

**test.out.1** What a test writes to standard output and to standard error (through `Stdio`,
which it takes: **os.stdio.1**, **os.stdio.2**; and its log's events, which go to standard
error where no logger is installed, **obs.log.1**) is kept while it runs and shown under its
result, each under its name and four spaces in: `  standard output:`, then `  standard error:`,
whether the test passes or fails, and neither if it wrote nothing there. So the tests that run
at the same time do not write into each other's lines. A test run under several seeds shows
what it wrote under the last, or under the one it failed with. What a test wrote before its
process ended (a crash, or a native test stopped for its time limit) is not shown.

**test.property.1** `property "name" for subject (p₁: T₁, …, pₙ: Tₙ) block` is a test that runs
its block for many values of its parameters. `subject` is as a test's (**test.for.1**). Each
parameter is a pattern with its type (E0405), and the types' values are made by the mod `prop`,
which the property's mod must depend on by that name (E0101): each type implements its
`Arbitrary` (derived, for a struct or an enum, by `#[derive(Arbitrary)]`), and `Clone` and
`Debug` (E0402). The block is run for a hundred values, small ones first. A value it traps for,
or leaves with an error for, **breaks** the property: smaller values are then tried in its
place, as its type's `shrink` gives them, for as long as one breaks it too. The smallest value
found is told to the log, as `Debug` shows it (the parameters' as a tuple, if there is more than
one), with how it broke the property and what it was drawn with (its seed and its size); and the
test ends as its block does for that value: with the trap itself, where it traps, or with
`prop::Failed { property, input, why, passed, shrunk, seed, size }`, `why` being the error. It is
the test `prop::holds("name", |(p₁, …, pₙ): (T₁, …, Tₙ)| block)?`. A test may do the same with `prop::check("name", |x: T| …)?`, which fails with
`prop::Failed` whatever breaks it.

**test.property.2** A property's values are drawn from a seed made of the run's hash seed
(**coll.hash.2**) and the property's name, so a run's values are drawn again under `moddil test
--hash-seed n`, on every implementation. `prop::assume(c)` **leaves out** the value being tried
when `c` is `false`: it neither keeps nor breaks the property, and another is drawn. A property
that leaves out ten times the values it is to hold for fails.

**test.property.3** A parameter of a refined type ([Refinements](../refinements.md)) is a value
of its base that is within it; one that is not is left out (**test.property.2**). So is a field
of a refined type in a derived `Arbitrary`, and a refinement inside another type (a
`Vec<Even>`): every refinement whose base is `Arbitrary` is.

**test.property.4** A property whose block is empty calls `subject` with its parameters, in
order, its receiver first, each borrowed as `subject` takes it (`&` or `&mut`). So there are as
many as `subject` takes, each a name (E0202). A value that breaks a `requires` of that call
(**contract.requires.1**) is left out. What is tested is then the function's own contracts: that,
called as it asks to be, it does not trap and keeps its `ensures` and its invariants.

**test.property.5** `moddil test --cases n` runs each property for `n` values, not a hundred. A
property whose `prop::Config` a test writes itself runs as that says.

**test.property.6** What a value that broke a `property` was drawn with is kept in the project, in
`moddil.failures` beside its manifest (for a program of one file `x.moddil`, in `x.failures`), a
line each with the property's name and what was found: each later `moddil test` runs the property
for the values kept for it first, beside the others. A line is never removed; one of a property
there is no more is passed over. What is kept is the draw, not the value, so a line draws another
value once the property's parameters, or how their types are made, have changed.

**test.property.7** An attribute on a parameter of a property says where its values come from.
With `#[prop(range = low..high)]`, or `low..=high`, they are numbers of that range, each as likely
(of its base's, for a refined type, and then those within it), and one that breaks the property is
made smaller within the range. With `#[prop(by = f)]` they are what `f` gives, a function of a
`&mut prop::Gen`, and are not made smaller. Any other attribute there, or a second one, is an error
(E1014).

**test.property.8** In a mod whose manifest has `contracts = "tested"` under `[mod]`, which must
depend on `prop` (E0704), each function with a `requires` or an `ensures` is tested as by a property
with an empty block (**test.property.4**), named `` `f` keeps its contract ``, without one written. A
function that fails with an error keeps its contract. Tested are its free functions and those of its
types' own impls that are not generic, take at most six parameters, need no handler, control effect
or `unsafe`, and whose parameters' types are `Arbitrary`, `Clone` and `Debug` (of `&str`, as a
`String`; of a slice, as a `Vec`), if no property with an empty block is for them. A function marked
`#[prop(skip)]` is left out. If too few values are made that it can be called with, the log says
that it is not tested, and the test passes. `moddil doc` says of each public function whose
contracts are tested that they are.

`moddil test --timeout d` gives each test a time limit (`500ms`, `30s`, `2m`; a bare number is
seconds), under each seed it runs with: one still running when it is up is stopped, reported as
`timed out after d` (with its seed, as a failure is), and fails, and the other tests run on. Every
runtime keeps it alike: natively the test's process is ended (and the tests it was running beside
are run again), the MIR interpreter stops between steps, and as WebAssembly its host is ended.
Without `--timeout` a test may run for ever. The interpreter reads the clock between steps, so a
test waiting on the OS (a real connection, under **test.cap.1**) stops only once the wait ends.

**item.test.value.1** A test's block, and the statements in it, may have values of any type; they
are not returned anywhere. (Conformance tests and documentation examples state such values with
`// =>`.)

**item.test.value.2** Under the parallel runtime (**task.runtime.1**) a test's tasks run in
whatever order the machine gives, so a value that depends on it may differ: `// => v (in
parallel, also w; x)` says it may then also be `w` or `x`; `// => v (in parallel, in any order)`
that its parts (a tuple's or an array's elements) may come in another order; and `(in parallel,
in any order, also w)` both. Under the deterministic runtime only `v` is right.

**item.test.value.3** A value that depends on the width of a pointer (**num.types.2**) states
wasm32's last: `// => v (on wasm32, w)` says it is `w` on wasm32 and `v` on the other targets.

**item.test.fail.1** `// => fail(E)` says the line fails with an error that `Debug` shows as `E`:
the line is `try { e? }` (its `?` added unless it ends with one), its value an `Err` of that
error, and a line that gives a value, or another error, is wrong. So an example shows a call
that fails without handling its error: `withdraw(&mut a, 100)  // => fail(Overdraft)`.

**test.doc.1** An example in a doc comment is a test. In the `///` comment of an item, the lines
after a `# Example` or `# Examples` heading, up to the next heading, are Moddil without their
`///` (and without any ` ``` ` fence lines): `moddil test` runs them as a test named `example of`
the item, in the item's module, so it can use the module's private items. Each line that ends
with `// =>` is a statement of its own, its value checked against what the comment says, and a
problem is reported at its line in the comment.

```rust
/// Doubles `x`.
///
/// # Example
/// twice(2)                        // => 4
/// twice(-3)                       // => -6
fn twice(x: int) -> int { x * 2 }
```

**test.doc.link.1** In a doc comment (`///` or `//!`), `[[path]]` whose text is a path of names
(`[[Account::open]]`, `[[Kind]]`) links to code: it names an item or a module from where the
comment is, or a method, field or variant of a type, or a trait's method (E0113 if it names
nothing). Other links (`[[ADR-12]]`) are left as they are.
