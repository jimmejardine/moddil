# regex

## What it is for

Regular expressions that match in linear time, and the literal `re"…"`, a pattern compiled when
compiling.

## What it does not do

- It has no backreferences and no lookaround, which cannot match in linear time: a pattern with them
  is refused.

## Where to start reading

- `src/syntax.moddil`: a pattern parsed.
- `src/program.moddil`: it compiled to a program for a Pike VM.
- `src/matching.moddil`: the program run over a text.
- `src/lib.moddil`: `Regex`, and the literal.

## What must stay true

- Matching takes time linear in the text, whatever the pattern: every thread of the program goes on
  in step, and none is gone back to.
- Of the matches that start first, the one the pattern prefers is given.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^regex::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
