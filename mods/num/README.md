# num

## What it is for

Numbers of any size: `BigInt`, and `Rational`, an exact fraction.

## What it does not do

- Decimals are `mods/decimal`'s.

## Where to start reading

- `src/mag.moddil`: magnitudes as words, where the arithmetic is.
- `src/lib.moddil`: `BigInt`, a sign and a magnitude.
- `src/rational.moddil`: `Rational`.

## What must stay true

- A number has one form (no leading zero words, a fraction in lowest terms), so equal numbers are
  equal values with equal hashes.
- No operation overflows.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^num::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
