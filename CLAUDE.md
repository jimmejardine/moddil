# Working in this repository

## Checks

- **While working**, after each change: `python tools/ci.py quick [AREA...]`. It runs what the
  uncommitted changes affect: `cargo fmt`, the layout of the changed `.moddil` files, the tests
  of each crate you changed, and the conformance areas the change reaches, on every
  implementation: those whose files changed, and those that `tools/reach.json` or the table
  `REACH` in `tools/ci.py` gives a changed file of the compiler (every area, under a minute, for
  a file in neither, and for the prelude). It prints what it chose: name more areas or a package
  after it (`python tools/ci.py quick borrows moddil-mir`). `python tools/reach.py` measures
  `tools/reach.json` again, after files are split or moved; add a line to `REACH` when a change
  broke an area it did not choose.
- **Before each commit**: `python tools/ci.py fmt clippy`, and `quick` with the areas or
  packages the change reaches. Not the steps below: they take minutes, and a piece of work is
  many commits.
- **Once, before the work is merged to main**, on its last commit: `python tools/ci.py fmt
  clippy links test tour examples`. CI runs these, and `deny`, `doc`, `machete`, `typos`, `verify` and `grammars`.
  `quick` leaves out clippy, the CLI's tests (its commands, the mods, the tour and the
  examples on each runtime, the browser and Python tests), `tour` and `examples`. If only
  `fmt` or `clippy` fails, fix it and run that step again, not the others. If a test fails,
  run the whole `test` step again once it is fixed: it stops at the first failure, so the
  tests after it did not run.
- If the change touches `mods/`, `tour/` or `examples/`, `quick` runs the CLI's tests of the
  changed project (`compress::native` and so on) and the conformance areas whose tests depend
  on the mod, not what else depends on it. If it touches the CLI (`crates/cli`), `quick`
  does not exercise it: while working, run the CLI's tests the change reaches
  (`cargo nextest run -p moddil-cli -E 'test(<name>)'`), not the whole `test` step.
- If the change touches what removes checks from compiled code (`crates/mir/src/proven.rs` and
  the files under `proven/`, `marks.rs`, `inline.rs`), run `python tools/ci.py verify` too,
  before the merge: the tests that run compiled code, with each check the pass proved kept, so
  a run traps where the pass was wrong.
- Wider checks are not part of a change, and are run when they are asked for: `moddil check`
  or `moddil test` over every mod, tour and example directory by hand (the `test` step runs
  them), a corpus of programs kept outside the repository, a whole workspace in another mode,
  the benchmarks.
- Run the steps inside WSL (`--wsl`) only when the change has Linux-specific parts.
- The `fmt` step also checks the Moddil sources (the prelude, `core`, `mods/`, `tour/`, `examples/`,
  `conformance/`) are in `moddil fmt`'s layout: format a `.moddil` file you write or change with
  `cargo run -p moddil-cli -- fmt <file>`. A conformance marker (`//~ E0201`, `// =>`) goes on the
  line the diagnostic or value is reported at, as the layout breaks it.

## The crates' READMEs

Each crate's `README.md` opens with five sections: what the crate is for, what it does not do,
where to start reading, what must stay true, and how to check a change. It is the crate's
documentation too (`#![doc = include_str!("../README.md")]`), and `crates/README.md` is the map
of the crates.
- Read a crate's README before changing the crate: what it says must stay true is what a change
  may not break, and what it says the crate does not do belongs in another crate.
- Change the README in the same commit as what it describes: a new entry point, a new
  invariant with the test that holds it, something the crate no longer does.
- `python tools/ci.py links` checks the sections, that what they name is in the source, and
  the graph in `crates/README.md` (`python tools/check_crate_readmes.py --write` rewrites the
  graph when a crate's dependencies change).

## The roadmap

`specs/roadmap.md` is one numbered list of the work on the horizon (the numbers are names, not
an order), in sections: "BUGS" for faults found and not yet fixed, "Roadmap" for the language,
its compiler, runtime, tools and mods, and "Showcases" for the applications built with it.
It is not a history: git keeps that. An item says only what is left to do, not what was built.
- When you build something the roadmap lists, remove it from the roadmap: a whole item (`P4`,
  `P42`, …) once it is done, or the parts of one you finished.
- When something you build leaves a part for later, add it to the section "Roadmap": to the
  item it belongs to, or as a new item with the next free number (an M or L item is one an agent
  can finish in one go: a small set of crates, no decision needed first, tests on every runner).
- When you find a bug, in whatever you are doing, and do not fix it there and then, add it to
  the section "BUGS" as an item with the next free P number: what fails, how to see it, and what
  is known of the cause. A test that fails now and then is a bug. Remove the item once it is
  fixed.
- Do not add an entry describing a slice you finished. The commit message, the reference and
  the crates' READMEs describe it.
