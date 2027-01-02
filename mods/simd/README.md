# simd

## What it is for

Slices worked on several elements at a time: `sum`, `dot`, `axpy`, `scale` and `add`, in the lanes
of a `Simd`.

## What it does not do

- `Simd` and `Mask` themselves are the prelude's (`reference/2027/simd.md`).

## Where to start reading

- `src/lib.moddil`: the `Lane` types (the prelude's `SimdLane`s with a zero), then each function.

## What must stay true

- A function gives the same bits on every target: a sum's order is fixed.
- An integer that overflows traps, as it would one by one.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^simd::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
