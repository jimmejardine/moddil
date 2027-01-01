# moddil

The **umbrella** for the standard mods: it re-exports them ([`mods/`](../README.md)), so a
program names them as `moddil::net`, `moddil::root` and so on
([`specs/roadmap.md`: How work is built](../../specs/roadmap.md#how-work-is-built)).

**Status:** every module is a re-export of a mod written in Moddil: this one has no code of its own.

## Modules

| Module | Re-exports |
|---|---|
| `root` | `runtime::root`: the root capabilities `Args` (with `parsed`, the command line as a type that derives `cli::Cli`, and `configured`, with the file and the environment too, as one that derives `config::Config`), `Env`, `Stdio`, `FsRoot`, `NetRoot`, `Clock`, `Entropy`, and `Port` |
| `io` | `runtime::io`: `Stderr` and `eprintln` |
| `runtime` | `serve_until_stopped` and `Signal`; `Duration` is the prelude's |
| `collections`, `sync`, `rand`, `serde`, `net`, `sim`, `cli`, `config` | The mods of the same names |
