# rand

## What it is for

Randomness as an effect, `Rand`, and `seeded`, a ChaCha20 stream that makes the same choices every
run.

## What it does not do

- The OS's randomness is not here: the root capability `Entropy`, in `mods/runtime`, handles `Rand`
  with it.

## Where to start reading

- `src/lib.moddil`: `Rand` and its functions, then `Seeded`.

## What must stay true

- Every source is a CSPRNG, the seeded one too.
- `below` is uniform: it rejects, and does not take a remainder.
- The same seed makes the same choices, so a run is replayed from it.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^rand::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
