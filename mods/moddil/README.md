# moddil

## What it is for

The **umbrella** for the standard mods: it re-exports them ([`mods/`](../README.md)), so a
program names them as `moddil::net`, `moddil::root` and so on, with one dependency.

## What it does not do

- It has nothing of its own: each module is a re-export of another mod's.
- It does not hold every mod there is: one joins it once it is released with the others.

## Where to start reading

- `src/lib.moddil`: the modules, each with what it re-exports.

## What must stay true

- The mods check together through it: nothing else checks them as a whole.
- A mod named by it is the same mod by its own name, so the types of the two are one.

## How to check a change

- `python tools/ci.py tour` checks it, and with it every mod it has.

## In more detail

| Module | Re-exports |
|---|---|
| `root` | `runtime::root`: the root capabilities `Args` (with `parsed`, the command line as a type that derives `cli::Cli`, and `configured`, with the file and the environment too, as one that derives `config::Config`), `Env`, `Stdio`, `FsRoot`, `NetRoot`, `Clock`, `Entropy`, and `Port` |
| `io` | `runtime::io`: `Stderr` and `eprintln` |
| `runtime` | `serve_until_stopped` and `Signal`; `Duration` is the prelude's |
| `collections`, `sync`, `rand`, `serde`, `net`, `sim`, `cli`, `config` | The mods of the same names |
