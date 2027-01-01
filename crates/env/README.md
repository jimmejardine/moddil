# moddil-env

## What it is for

The environment variables moddil reads (`MODDIL_CACHE`, `MODDIL_LLVM_DIR`, …). Each is named,
described and read here, and nowhere else: a crate asks `moddil_env::CACHE.path()`.

## What it does not do

- It does not read the variables of other programs (`PATH`, `HOME`, `XDG_CACHE_HOME`): the crate
  that wants one reads it.
- It does not decide what a value means beyond its form: the crate that asks does.

## Where to start reading

- `vars!` in `src/lib.rs`: the list, each variable with its doc comment and who it is for.
- `Var`: what is asked of one.

## What must stay true

- Every `MODDIL_…` name in the sources of the crates, the mods and the tools is in the list, and
  no other crate reads one from the environment by its name as text: a test reads them all.
- `reference/2027/environment.md` is what `page` gives: a test compares them, and
  `cargo run -p moddil-env` writes it.
- It depends on no crate of the workspace, so every crate can ask it, and build scripts too.

## How to check a change

- `cargo nextest run -p moddil-env`, after `cargo run -p moddil-env` if a variable changed.
