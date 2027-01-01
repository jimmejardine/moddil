# moddil-sema

Semantic analysis: everything Moddil checks before code runs. It produces the **typed HIR**:
desugared and name-resolved, carrying inferred types, effects and error sets. The language server,
`moddil explain` and MIR building all read it
([`specs/mir.md`: Pipeline](../../specs/mir.md#pipeline)). Ownership is checked later, on MIR.

**Status:** slices S0 to S11: functions and tests, `let`, `int`, `bool` and `()`, operators, `if`,
blocks, calls and `return` (S0); tuples, structs, enums, patterns, `match` with exhaustiveness
checking, `if let`, `let … else`, loops and `assert` (S1); borrow types and their mutability
rules, `*`, binding modes, `Copy` and `defer` (S2; moves and borrows are checked on MIR); type
parameters and bounds, traits, impls, methods, operators through traits, derives (expanded to
Moddil source and checked like it), destructors and the prelude, inference by unification, trait
solving and the one-impl-per-trait-and-type check (S3); error sets, `fail`, `?`, `?!`, `try` and
`catch`, `errdefer`, unused `Result`s and entry points (S4); effects in signatures, `with`
handlers, where each call's needs are met, the inference of private functions' effects and errors
(the `effects` query: each is checked once, and again when what a function it calls needs has
grown since, the functions called before their callers; `infer` gives the last check's types), and `dyn` borrows (S5); programs of
several files and mods (a `Program` input), the module tree, names per module with `use` and
paths, visibility and what `pub` items may expose (S6); closures (checked with their enclosing
body, their captures and kind found at its end), `impl Fn` parameters, closure bounds, anonymous
impls and `#[track_caller]` (S7a); `char`, `str` and `String`, text literals and blocks, `fmt"…"`
with its holes checked against `Display`, and character and string patterns (S7b); arrays,
slices and const parameters, views and borrows as type arguments, `for` (lowered to
`IntoIterator` and `Iterator`), ranges, indexing through `Index`, collection literals typed by
context, `Buf`, `#[derive(Hash)]`, the built-in `core` mod, and borrows of static data (S7c);
const items, `const fn` and `const { }` with the rules of compile-time code, and the `Debug` and
`Default` derives (S8a); refinements (`type X = T where p`, with `X::new`, refined literals and
patterns) and contracts (`requires`, `ensures`, `old`) (S8b); function wrappers (`#[around(w)]`,
expanded to a call of `w` with `&INFO`, `f::Args` and the body as a closure, on free functions
and inherent methods, its compile-time arguments frozen once) (S8c); properties (`property "…"
for f (…) { }`, a test whose body is a call of the mod `prop`'s `holds` with the block as a
closure over a tuple of its parameters, `test.property.1`; and those not written, of the functions
with contracts of a mod whose manifest asks for them, `test.property.8`, `collect/implied.rs`); `explain`, the expansion
of a program's own items; the control
effects `suspend` and `spawn`, and the prelude's `scope`, `spawn` and `join` (S9a); named and default arguments, `select`, and
the prelude's channels, `Trapped` and stop (S9b); functions as values (as closures calling
them), opaque `impl Trait` results, `test … for`, `main`'s root capabilities and `#[selectable]`
(S9c), with the
diagnostics of
[`reference/2027/diagnostics.md`](../../reference/2027/diagnostics.md). Valid Moddil beyond S11 is
reported as "not supported yet" (`I0001`). It starts as one crate and
splits as it grows (names, types, effects).

## Queries (Salsa)

Every analysis is a query over `SourceFile` inputs, memoised and recomputed only when what it read
changes:

| Query | Result |
|---|---|
| `parse(file)` | The lossless syntax tree |
| `item_tree(file)` | The functions, tests, structs and enums, with their signatures. The prelude's items, and those derived for them, are collected and checked once a process: a program's tree starts as a copy of them, and only its own items are collected and checked (`collect/mod.rs`). A program with tagged literals whose tag's value implements `TagFields` is collected twice: first without their hidden items, to find each tag and call it through the database's `Evaluator` (`comptime.tag.fields.2`, `collect/tags.rs`), then with them. The calls in lengths (`[int; table_size()]`) are found in the files' syntax and evaluated through it before anything is collected (`generic.const.4`, `collect/lengths.rs`). The attributes a derive reads on a type, its fields and its variants (`comptime.derive.reads.1`) are kept with them (`collect/attrs.rs`), checked against what the type's derive functions declare once the impls are collected, and read by the template when it is lowered (`lower/templates.rs`). The values const items give const arguments of other types (`File<UTF8>`, a struct's) are folded from their syntax once the fields are known (`generic.const.5`, `constvalue.rs`); one whose initialiser is code (`const MADE: Point = made();`) and whose name a const argument may reach was run through the `Evaluator` with the lengths' calls, and its value is read by the type it declares; so is a call that is all of a const argument (`at::<{ made() }>()`), read by the type its function gives. A length that is another operation on const parameters than a sum (`N * M`, `N / 2`) is a `Ty::LenOp`, equal only to the same operation and worked out when its parameters are given; `check_lengths` reports a call whose lengths leave a type of the function's signature without one |
| `body(owner)` | A function's or test's body in HIR, with names resolved and sugar removed |
| `infer(owner)` | The types of the body's expressions, patterns and locals; type errors; exhaustiveness (Maranget's usefulness algorithm, with integer ranges split at their bounds) |
| `diagnostics(file)` | Everything wrong with the file, in source order (only syntax errors if there are any) |

An `Owner` is a function or a test. In a `test`, an expression statement or final expression
followed by `// =>` on its line is marked as **observed**, so the test harness sees its value.

## Does

- **Names and modules:** the file tree is the module tree; visibility (`pub`, `pub(mod)`)
  ([`specs/modules.md`](../../specs/modules.md)). The names that start with `__` are the
  compiler's and the prelude's: a program's files (and their doc examples) are checked for them
  as they are parsed (`reserved.rs`, `names.reserved.1`), so the prelude and the derived source
  never are; a mod with the `runtime` capability may name the prelude's.
- **Types:** traits, generics checked once at the definition, coherence and bridges, refinements
  ([`specs/types.md`](../../specs/types.md)).
- **Effects and errors:** effect sets inferred inside a mod and explicit at `pub`, handlers, `fail`,
  R3 entry points ([`specs/effects-and-capabilities.md`](../../specs/effects-and-capabilities.md),
  [`specs/error-handling.md`](../../specs/error-handling.md)).
- **Ownership rules** are specified in [`specs/memory.md`](../../specs/memory.md) and
  [`specs/resources.md`](../../specs/resources.md), but checked on MIR (`moddil-mir`), where the
  control-flow graph makes moves and drops precise.
- **Capabilities:** mod ceilings and root capabilities.
- **Derived source:** the code the compiler writes for a program (derived impls, a wrapped
  function's hidden items, a tagged literal's, a component's client) is Moddil source in the
  module of what it is written for, resolved as any other. What the program wrote is copied into
  it as written, and what it names of the prelude it names from the prelude's module
  (`__prelude::Clone`, `moddil_syntax::PRELUDE_ROOT`), what it names of the built-in `core` mod from that mod (`__core::text::Match`,
  `moddil_syntax::CORE_ROOT`), and what it names of another mod from its mod's dependencies
  (`__deps::remote::Remote`, `moddil_syntax::DEPS_ROOT`), which no name of the module shadows.
- **The prelude's own items:** what the compiler does for an item of the prelude or of `core` it
  asks of that item, never of a name, so a program's `Option`, `Drop` or `Scope` is never taken for
  one: `ItemTree::lang` (a type or trait of the prelude's module, by its `Lang` key), `prelude_fn` (a function of it),
  `core_item` and `core_module` (the built-in `core` mod's, the last of the mods).
- **Components:** each component's placement and the effects it allows (`check/placement.rs`),
  its generated client and `serve` added to the derived source (`components.rs`), and calls
  across components only through a client (E0708).

Query-based (Salsa), so the language server and agents get check-only results fast
([`specs/compiler.md`: Compiler architecture](../../specs/compiler.md#compiler-architecture)).
