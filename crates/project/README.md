# moddil-project

## What it is for

Reads a Moddil program from disk: one file, or a mod's directory with its manifest (`moddil.toml`),
its module tree and the mods it depends on by path. The result is plain data (`Project`) that the
compiler takes.

## What it does not do

- It does not parse or check Moddil source: it reads manifests and finds files.
- It does not build a mod's C parts (`moddil-ffi`), though it reads their description (`src/c.rs`).

## Where to start reading

- `load` in `src/lib.rs`, and the types it gives: `Project`, `Mod`, `File`, `Problem`.
- `src/manifest.rs`: the manifest's tables.
- `src/audit.rs`: what a mod's manifest allows it (unsafe, the OS, C).
- `topology` in `src/lib.rs`: a program's components.

## What must stay true

- The file tree is the module tree: every `.moddil` file under the source directory is a module
  (`src/tests.rs`).
- Dependencies form a DAG: a cycle is a problem, `E0705` (`src/tests.rs`).
- A problem in a manifest is a `Problem` with its place, never a panic.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-project`
  runs this crate's own tests.
- A change to what a manifest means reaches `conformance/2027/modules` and the CLI's
  `tests/projects.rs` in `crates/moddil`.

## In more detail

Reads a Moddil program from disk: a single `.moddil` file, or a mod's directory with its manifest,
`moddil.toml` ([`specs/modules.md`: The manifest](../../specs/modules.md#the-manifest)), its module
tree and the mods it depends on by path. The result is plain data (files with their mod and module
path, and mods with their dependencies) that the compiler takes.

## Does

- `load(path)` returns a `Project` or the problems found.
- Shows paths relative to the root mod's directory, with `/`.

## Does not

- Resolve names, or check anything about the code: that is `moddil-sema`'s.
- Fetch dependencies, versions or registries (later slices and milestones).
