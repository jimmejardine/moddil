# config

## What it is for

A program's configuration read as a value of a type: `#[derive(Config)]` makes a struct's fields
the keys of a TOML file, the environment's variables and the command line's flags.

## What it does not do

- It does not read the process, write or exit: `Args::configured` in `mods/runtime` does, for a
  `main`.
- It does not read a command line itself, nor describe one in help: `mods/cli` does both.

## Where to start reading

- `src/lib.moddil`: the `Config` trait, what it is given (`load`), and its derive, a template.

## What must stay true

- A field is what the last layer that says anything of it says, and a `Vec` is one layer's whole.
- An error names the layer, and the key, the variable or the flag, it is about.
- A secret is no flag, and no help, error or `Debug` shows its value.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^config::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
