# text

## What it is for

Text beyond the prelude's: graphemes, the characters a reader sees, and `diff`, edit scripts and
unified diffs.

## What it does not do

- Characters, bytes and case are the prelude's `str`'s.

## Where to start reading

- `src/lib.moddil`: `Graphemes`, for `str`.
- `src/diff.moddil`: Myers' edit script, hunks and `patch`.
- `src/data.moddil`: Unicode's data.

## What must stay true

- Graphemes are Unicode's extended grapheme clusters (UAX #29): its own cases are in
  `tests/src/cases.moddil`.
- `src/data.moddil` is generated, by `tools/grapheme_data.py`: it is not edited.
- `patch` of a text with its diff to another gives the other.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^text::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
