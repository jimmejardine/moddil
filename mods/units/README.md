# units

## What it is for

The packs of units of measure a program names its units from: `si`, `information`, `angle`,
`currency` and `imperial`.

## What it does not do

- It checks and converts nothing: units are the type checker's (`specs/units.md`), and nothing here
  exists at run time.

## Where to start reading

- `src/lib.moddil`: the packs.
- `src/si.moddil`: the SI's dimensions, and its units with their scales.
- `src/si/prelude.moddil`: what `use …::prelude::*` brings of it; each pack has one.

## What must stay true

- A unit's scale is exact, and its dimension's base unit has the scale one.
- Each currency is a dimension of its own, so no two are added.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^units::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
