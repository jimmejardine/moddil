# moddil-test-support

## What it is for

What the workspace's tests share: where the repository is, directories and files to write into, the
Moddil sources and the grammar's corpus to walk, and the probes for the tools some tests need (Node,
Chrome, Python).

## What it does not do

- It is a dev-dependency only, and depends on no crate of the workspace: a helper that needed one
  could not be used by that crate's own unit tests.
- It knows no `moddil`: it runs the programs it is given, and a helper that runs Moddil belongs in
  the crate whose tests use it (the CLI's is `crates/moddil/tests/common`).

## Where to start reading

- `src/lib.rs`: `repo`, `fresh_dir`, `write`, `moddil_files`, `corpus_cases`, and the probes `node`,
  `chrome` and `python`.
- `src/run.rs`: `Run` and `Ran`, a command run to its end with its exit code and both streams as text;
  `Running`, a program a test talks to while it runs.

## What must stay true

- A probe that finds no tool gives nothing, and the test that asked skips itself: no test fails for a
  missing tool (`src/lib.rs`).
- No program outlives its test: a `Running` is ended when it is dropped, or at `LIMIT`
  (`src/run.rs`).
- `fresh_dir` gives a directory new and empty: what an earlier run left there is removed.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p
  moddil-test-support` runs this crate's own tests.

## In more detail

What the workspace's tests share: where the repository is, directories and files to write
into, the Moddil sources and the grammar's corpus to walk, and the probes for the tools some
tests need (Node, Chrome, Python).

A dev-dependency only, and of nothing itself: a helper that needed one of the workspace's
crates could not be used by that crate's own unit tests, nor by those of the crates under
it, without the crate being linked twice into the test.
