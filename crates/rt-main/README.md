# moddil-rt-main

## What it is for

A built Moddil program's `main`: the static library that `moddil build` links with the program's
object.

## What it does not do

- It is not the runtime (`moddil-rt`), which it links.
- It is not used by the JIT or the interpreter, which call a program's entry themselves.

## Where to start reading

- `src/lib.rs`: `main`, which registers the program's tables, runs `moddil_entry` and exits as
  `specs/lifecycle.md` says.

## What must stay true

- The exit code is the program's, or 70 after a trap (`TRAPPED` in `src/lib.rs`).
- A built program behaves as a run of it does: `crates/cli/tests/projects.rs` builds and
  runs each project.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-rt-main`
  runs this crate's own tests.
- `cargo nextest run -p moddil-cli -E 'test(built)'` runs built programs.

## In more detail

The static library `moddil build` links a program's object file with: the process's `main`,
and through it [`moddil-rt`](../rt/README.md).

Where the program is linked from an object for each mod, `main` registers each one's
unwinding table with where its sites begin (`moddil_unwind_tables`).

## Rules

- **Nothing here is compiled into the compiler.** The library refers to symbols only a
  program's object defines, so it is a `staticlib` alone, with no tests of its own: `moddil
  build`'s tests build and run programs with it.
