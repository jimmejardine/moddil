# Tour

The **dogfood tour**: one small, complete Moddil program whose documentation is the tour of the
language ([`specs/tour.md`](../specs/tour.md)).

**Status:** the tour is the [`shorty/`](shorty/README.md) mod; `python tools/ci.py tour` checks it,
and its tests pass natively, on the MIR interpreter and as WASM, over the standard mods
([`mods/`](../mods/README.md)).

## Gates

- The tour parses and passes the type, effect and ownership checks, in CI.
- Its tests pass, including the simulated-network test under `moddil/runtime-sim`.
- A failing tour blocks a release: it is the first program written in Moddil.
