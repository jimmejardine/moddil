# serde

## What it is for

Values as text and back: `Serialize` and `Deserialize` with their derives, and the formats JSON,
TOML, CSV and CBOR.

## What it does not do

- It reads and writes values in memory, not files or connections.

## Where to start reading

- `src/lib.moddil`: the two traits, their derives (templates), and what `#[serde(…)]` changes.
- `src/json.moddil`, `src/toml.moddil`, `src/csv.moddil` and `src/cbor.moddil`: a format each.

## What must stay true

- Reading is validation: a refined value is made with its refinement's `new`, and one that breaks it
  is a `DecodeError`; so are fields that break an invariant of their struct
  (`tests/src/invariants.moddil`).
- A type derives the traits once and is written in every format.
- A key of `#[serde(…)]` written where it means nothing is refused when compiling.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^serde::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
