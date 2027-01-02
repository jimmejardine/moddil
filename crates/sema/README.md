# moddil-sema

## What it is for

Semantic analysis: names, types, traits, effects and error sets. It turns a program's syntax trees
into the typed HIR and the diagnostics of everything wrong with it, as Salsa queries over a
`Program`.

## What it does not do

- Moves and borrows are not checked here: they are checked on MIR, in `moddil-ownership`.
- It does not run code. Compile-time evaluation is the interpreter's (`moddil-interp`), which this
  crate asks through what the database is given.
- It does not know how a value sits in memory: `moddil-layout`.

## Where to start reading

- `src/lib.rs`: the queries (`parse`, `item_tree`, `body`, `infer`, `effects`, `diagnostics`).
- `src/db.rs`: the database and `Program`, the input.
- `src/collect/`: the items and their signatures. `src/lower/`: bodies to HIR. `src/check/`:
  inference and the checks of a body.
- `src/items.rs` and `src/ty.rs`: the item tree's data and the types; `src/items/questions.rs`:
  what is asked of the tree.
- `src/ids.rs`: the id of each kind of item (`FnId`, `AdtId`, `TraitId`, …), and `IdVec`, the
  table one indexes.
- `src/permits.rs`: which borrows a signature lets a call keep and give back (`Permits`).
- `src/diag.rs`: every diagnostic code (`CODES`).

## What must stay true

- Every analysis is a query: it reads its inputs through the database, so an edit recomputes only
  what depends on it (`src/tests.rs`).
- Invalid source gives diagnostics, never a panic; a type that could not be found is `Ty::Error`,
  which raises no second diagnostic.
- An item is named by an id of its kind, never by a number: a table of items is an `IdVec`, which
  only its own kind's id indexes, so taking a function for a type does not compile.
- No signature C sees lets it leave, or give, behind a pointer a refined value or a struct with
  invariants, which nothing would ask (`unasked_of_c` in `src/items/questions.rs`,
  `ffi.refine.2`): `conformance/2027/ffi/refined-errors`.
- A type has a trait by another type's impl (a refinement by its base's, an error set by its
  members') only where all a bound on the trait says holds of it too: the supertraits, the
  associated types' bounds and what they fix (`Solver::unmet` in `src/traits.rs`):
  `conformance/2027/refinements/not-inherited-implied-errors.moddil`.
- No borrow of a refined value outlives the check of a function its base's trait gives it: a trait
  whose signatures permit one (`Permits` in `src/permits.rs`, the borrow checker's own reading) is
  not inherited (`src/traits/inherited.rs`):
  `conformance/2027/refinements/not-inherited-kept-errors.moddil`.
- Which structs a function of a struct's own impls may leave broken is one answer, `own_structs` in
  `src/check/lent.rs`: the check of `&mut` borrows that could outlive a check
  (`contract.invariant.2`) and the builder of MIR, which asks them, both read it
  (`conformance/2027/contracts/invariants-own-errors.moddil`).
- A template's `t.new(t { … })` calls the struct's hidden function (`AdtDef::made`), which asks its
  invariants of the fields' values before there is a struct: what they say wrong is reported of
  `__holds` alone (`conformance/2027/comptime/template-new.moddil`).
- A diagnostic's code is one of `CODES`, and each has a test under `conformance/2027` that expects
  it.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-sema`
  runs this crate's own tests.
- A file here that neither `tools/reach.json` nor `ci.py`'s `REACH` has reaches every conformance
  area.

## In more detail

Semantic analysis: names, types, effects and error sets. Produces the typed HIR.

Every analysis is a Salsa query over a `Program` input (its files and mods), so results are
memoised and recomputed only when what they read changes:

- `parse`: the syntax tree;
- `item_tree`: the program's items with their signatures: the prelude's, the file's, and the
  impls the derives expand to;
- `body`: one function's or test's body in HIR;
- `infer`: the types of a body's expressions, patterns and locals, and what its calls and
  operators run;
- `effects`: every function's effects and errors, inferred for private functions;
- `diagnostics`: everything wrong with a file.


Semantic analysis: everything Moddil checks before code runs. It produces the **typed HIR**:
desugared and name-resolved, carrying inferred types, effects and error sets. The language server,
`moddil explain` and MIR building all read it
([`specs/mir.md`: Pipeline](../../specs/mir.md#pipeline)). Ownership is checked later, on MIR.

## Queries (Salsa)

Every analysis is a query over `SourceFile` inputs, memoised and recomputed only when what it read
changes:

| Query | Result |
|---|---|
| `parse(file)` | The lossless syntax tree |
| `item_tree(file)` | The functions, tests, structs and enums, with their signatures. The prelude's items, and those derived for them, are collected and checked once a process: a program's tree starts as a copy of them, and only its own items are collected and checked (`collect/mod.rs`). A program with tagged literals whose tag's value implements `TagFields` is collected twice: first without their hidden items, to find each tag and call it through the database's `Evaluator` (`comptime.tag.fields.2`, `collect/tags.rs`), then with them. The calls in lengths (`[int; table_size()]`) are found in the files' syntax and evaluated through it before anything is collected (`generic.const.4`, `collect/lengths.rs`). The attributes a derive reads on a type, its fields and its variants (`comptime.derive.reads.1`) are kept with them (`collect/attrs.rs`), checked against what the type's derive functions declare once the impls are collected, and read by the template when it is lowered (`lower/templates.rs`). A part of templates (`comptime.template.part.1`) has its parameters kept in its signature (`collect/parts.rs`), and its body is lowered in each call's place (`lower/parts.rs`). The values const items give const arguments of other types (`File<UTF8>`, a struct's) are folded from their syntax once the fields are known (`generic.const.5`, `constvalue.rs`); one whose initialiser is code (`const MADE: Point = made();`) and whose name a const argument may reach was run through the `Evaluator` with the lengths' calls, and its value is read by the type it declares; so is a call that is all of a const argument (`at::<{ made() }>()`), read by the type its function gives. A length that is another operation on const parameters than a sum (`N * M`, `N / 2`) is a `Ty::LenOp`, equal only to the same operation and worked out when its parameters are given; `check_lengths` reports a call whose lengths leave a type of the function's signature without one |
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
  [`specs/resources.md`](../../specs/resources.md), but checked on MIR (`moddil-ownership`), where the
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
