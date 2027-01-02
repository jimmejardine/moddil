# moddil-show

## What it is for

Shows a value as the interpreter writes it (`Point { x: 1, y: 2 }`, `Some(3)`), from its bytes and a
description of its type. Compiled code has only bytes; this is how a test's `// =>` and `main`'s
result are written from them.

## What it does not do

- It does not make the description: `moddil-cranelift` does, from its layouts
  (`crates/backend/src/show.rs`).
- It does not run `Display`: it writes the structure, as the interpreter's own printing does.

## Where to start reading

- `Types` and `Node` in `src/lib.rs`: the table, and `Types::encode` and `Types::decode`, which
  carry it into a built program.
- `Memory`: what holds the bytes.

## What must stay true

- The text is the interpreter's, character for character: the conformance suite compares a `// =>`
  value on every runner.
- It depends on `moddil-num` only, so a built program can link it.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-show`
  runs this crate's own tests.

## In more detail

Values shown as the interpreter writes them (`Point { x: 1, y: 2 }`, `Some(3)`, `"text"`), from
their bytes and a description of their types: `Types`, a table of `Node`s, each a type's layout
as showing needs it, its parts by index (so a type can hold itself through a pointer).

## Rules

- **No compiler types here.** It depends on `moddil-num` alone (for numbers' text), so the
  runtime library can show values without the item tree or the layouts.
