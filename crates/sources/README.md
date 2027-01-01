# moddil-sources

## What it is for

The Moddil sources every implementation reads, as text: the prelude (`reference/2027/prelude/`) and
the built-in `core` mod's modules (`reference/2027/core/`). It is the one list of them.

## What it does not do

- It holds data only: no parsing and no checking. `moddil-sema` takes the text from here.

## Where to start reading

- `src/lib.rs`: the lists, and `file_at`.

## What must stay true

- A file added to either directory is listed here once, and nowhere else (`src/lib.rs`).

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-sources`
  runs this crate's own tests.
- A change to the prelude reaches every conformance area: `python tools/ci.py quick` runs them all.

## In more detail

The Moddil sources every implementation reads, as text: the prelude
(`reference/2027/prelude/`) and the built-in `core` mod's modules (`reference/2027/core/`).

The compiler (`moddil-sema`) takes them from here, so a file added to either directory is
listed once. This crate holds data only.
