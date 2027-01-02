# prop

## What it is for

Property tests: values made from their types (`Arbitrary`), a property run for many of them, and one
it fails for made small.

## What it does not do

- It does not find or run tests: `#[test]` is the language's, and `moddil test` runs them.

## Where to start reading

- `src/lib.moddil`: `Gen`, `Arbitrary` and its derive, then `check` and `check_with`.

## What must stay true

- The same seed makes the same values, so a failure can be run again.
- A smaller value a failure is given as is one the property fails for too.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^prop::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
