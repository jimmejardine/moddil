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
