# cli

## What it is for

A command line read as a value of a type: `#[derive(Cli)]` makes a struct's fields flags and
positions, and an enum's variants subcommands.

## What it does not do

- It does not read the process's arguments, write or exit: `Args::parsed` in `mods/runtime` does,
  for a `main`.

## Where to start reading

- `src/lib.moddil`: the `Cli` trait and its derive, a template.
- `src/command.moddil`: a command as its type describes it, its help and its usage line.
- `src/found.moddil`: a command line scanned (`scan`), and `CliError`.

## What must stay true

- An error names the argument it is about, and the nearest flag or subcommand to one not known.
- Help is the doc comments of the type and its fields: nothing else describes an argument.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^cli::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
