# moddil-check

## What it is for

Checking a program whole, as every command does before it runs or builds one: the front end's and
the ownership check's diagnostics, and those that only evaluating finds (a const that traps, a
literal its type refuses). It keeps what it found, and what was made of a program, in the cache of
this compiler.

## What it does not do

- It infers no type and builds no MIR: `moddil-sema` and `moddil-mir` do, and the front end's
  diagnostics and `moddil-ownership`'s are the first of a program's.
- It does not evaluate: `moddil-interp` does, which knows nothing of diagnostics or the cache.
- It does not run or compile a program. The backends, the language server and the CLI are above it.

## Where to start reading

- `database`, `diagnostics` and `has_errors` in `src/lib.rs`.
- `src/consts.rs`: the checks made by evaluating, for each instance the program reaches.
- `src/cache.rs`: the cache of checked mods and of what was made of a program (`made`,
  `keep_made`), its keys, and what removes its entries.

## What must stay true

- A mod read from the cache gives the diagnostics that checking it would
  (`crates/conformance/tests/trust.rs`), and a key has all that an entry depends on.
- Two commands at once may read and write the cache: an entry is whole or not there. Where one
  waits for another to check the same mods, the turn is a row of the database they share, and that of
  a process that was killed is taken by the next (`src/cache/turn.rs`).
- A command that opens its compiler's database marks it as used, though it only reads: one not used for
  three days is removed, and past 8 GiB those used longest ago are, but none used within the hour
  (`src/cache/expiry.rs`).
- What generic code holds is checked for each instance, and where there are too many to walk, that
  is said (`src/tests.rs`). What a part of the program calls says all it may run only if none of it
  calls through a `dyn` or a `fn` value (`Walks::calls_of`).
- The program's instances are walked once, and their calls once more where a check reads them
  (`Walks` in `src/consts.rs`).

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-check`
  runs this crate's own tests, and `cargo nextest run -p moddil-cli -E 'test(cache)'` the cache's
  through the CLI.
