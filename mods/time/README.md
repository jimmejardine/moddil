# time

## What it is for

Dates, times of day, instants and time zones, with ISO 8601 and RFC 3339 text, and the clock as an
effect, `Time`.

## What it does not do

- It does not read the system's clock itself: the root capability `Clock`, in `mods/runtime`,
  handles `Time`.
- `Instant` and `Duration`, and timers, are the prelude's.

## Where to start reading

- `src/date.moddil` and `src/instant.moddil`: `Date`, `DateTime` and `Timestamp`.
- `src/zone.moddil`: wall times to instants and back.
- `src/clock.moddil`: `Time`, `Fixed` and `Virtual`.
- `src/tzdata.moddil`: the IANA database.

## What must stay true

- A wall time a zone skips or repeats is never resolved unsaid: the caller says which instant is
  meant.
- `src/tzdata.moddil` is generated, by `tools/zonedata.py`: it is not edited.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^time::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
