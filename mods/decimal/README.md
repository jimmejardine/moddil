# decimal

## What it is for

Decimals for money: `Fixed<S>`, an `int` scaled by a power of ten in its type, and `BigDecimal`, of
any size.

## What it does not do

- It has no binary floating point, and no currencies: those are `mods/units`'s.

## Where to start reading

- `src/fixed.moddil`: `Fixed`.
- `src/big.moddil`: `BigDecimal`, over `mods/num`'s `BigInt`.
- `src/round.moddil`: the rounding both share.

## What must stay true

- Rounding is always stated, with the prelude's `Round`: no operation rounds unasked.
- An overflow of a `Fixed` traps, as an `int`'s does.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^decimal::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
