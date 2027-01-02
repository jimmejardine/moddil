# Crates

The **Rust implementation** of Moddil: the stage-0 compiler and its tools, in one Cargo workspace
whose `Cargo.toml` sits at the repository root
([`specs/compiler.md`](../specs/compiler.md), [Repository layout](../specs/compiler.md#repository-layout)).

**Status:** the compiler checks, runs, tests and builds programs natively and as WebAssembly, and
what is still to build is in the [roadmap](../specs/roadmap.md#roadmap).

## Building and checking

```
cargo build --workspace
cargo run -p moddil-cli -- --version
python tools/ci.py             # every CI step on this machine: fmt, clippy, deny, test, links
python tools/ci.py --wsl       # the same steps in WSL (Linux); --all runs both
```

- **Toolchain:** pinned to Rust 1.100.0 in [`rust-toolchain.toml`](../rust-toolchain.toml); rustup
  installs it on first use.
- **Dependencies** are declared once, in the root [`Cargo.toml`](../Cargo.toml) under
  `[workspace.dependencies]`; a crate takes one with `name.workspace = true` when it needs it.
- **Lints** are workspace-wide (`[workspace.lints]`); CI denies warnings.
- **Supply chain:** [`deny.toml`](../deny.toml) checks licences, advisories and sources with
  `cargo-deny`.
- **CI** is [`tools/ci.py`](../tools/ci.py), called step by step by five GitHub workflows in
  [`.github/workflows/`](../.github/workflows): `checks.yml`, `grammars.yml`, and `test-linux.yml`,
  `test-windows.yml` and `test-macos.yml`, which share `_test.yml`. Each has a badge in the root
  README.

| Crate | Package | Role |
|---|---|---|
| [`grammar/`](grammar/README.md) | `moddil-grammar` | Checks the EBNF grammar and generates tests and grammars |
| [`syntax/`](syntax/README.md) | `moddil-syntax` | Lexer, parser and AST |
| [`fmt/`](fmt/README.md) | `moddil-fmt` | The canonical formatter: no line width, no settings |
| [`sources/`](sources/README.md) | `moddil-sources` | The prelude's and the `core` mod's sources, as text: the one list of them, which the compiler and the tools read |
| [`sema/`](sema/README.md) | `moddil-sema` | Names, types and effects; produces the typed HIR |
| [`mir/`](mir/README.md) | `moddil-mir` | The MIR and its phases ([`specs/mir.md`](../specs/mir.md)) |
| [`ownership/`](ownership/README.md) | `moddil-ownership` | The ownership and borrow checks, on the MIR, and the program's diagnostics with them |
| [`layout/`](layout/README.md) | `moddil-layout` | How values sit in memory and cross calls: layouts, the Moddil and C ABIs' classification and a vtable's order, in no backend's types |
| [`interp/`](interp/README.md) | `moddil-interp` | The MIR interpreter |
| [`check/`](check/README.md) | `moddil-check` | Checks a program whole: every diagnostic, those of evaluating its consts too, and the cache of what this compiler checked and made |
| [`conformance/`](conformance/README.md) | `moddil-conformance` | The conformance runner |
| [`lower/`](lower/README.md) | `moddil-lower` | MIR's lowering, written once over what a backend emits: what the Cranelift and LLVM backends share |
| [`bench/`](bench/README.md) | `moddil-bench` | The benchmarks of compiled code and of the runtime it runs on, a column a backend |
| [`backend/`](backend/README.md) | `moddil-backend` | What the backends share: how compiled code is run, loaded and reported, whichever code generator made it |
| [`cranelift/`](cranelift/README.md) | `moddil-cranelift` | The native backend: MIR to Cranelift, run by its JIT or written as objects |
| [`llvm/`](llvm/README.md) | `moddil-llvm` | The LLVM backend, for release builds: MIR to LLVM IR, through bindings of our own to its C API |
| [`wasm/`](wasm/README.md) | `moddil-wasm` | The WASM backend: the native lowering's Cranelift IR translated to core WebAssembly modules, run in Node and in browsers |
| [`num/`](num/README.md) | `moddil-num` | Numbers on their bits: conversions, float functions, and how a number is written; what the compiler, the interpreter and the runtime share |
| [`rt/`](rt/README.md) | `moddil-rt` | The runtime native code calls: traps, the heap, tasks, numbers and text |
| [`rt-main/`](rt-main/README.md) | `moddil-rt-main` | A built program's `main`: the static library `moddil build` links with |
| [`show/`](show/README.md) | `moddil-show` | Values shown as the interpreter writes them, from a description of their types |
| [`ffi/`](ffi/README.md) | `moddil-ffi` | C interop for the runtimes: a mod's `[[c]]` parts built (compiled, by CMake, or prebuilt), C libraries loaded, calls into C from the MIR interpreter, and how a variadic C function is called on each target |
| [`py/`](py/README.md) | `moddil-py` | Python bindings: the Moddil shims, the C glue and the stubs that `moddil build --wheel` builds |
| [`gpu/`](gpu/README.md) | `moddil-gpu` | Kernels (`#[kernel]`) to WGSL: their MIR built as naga IR, with structured control flow and a thread per pixel, validated by naga, and written out; the `Vec`s of a kernel's parameters as buffers of their own, and text a kernel reads, a literal's bytes constants of its WGSL |
| [`lsp/`](lsp/README.md) | `moddil-lsp` | The language server (`moddil lsp`): diagnostics, hover, go to definition, inlay hints (types, parameter names, suspension points), completion and formatting over the compiler's salsa queries |
| [`sched/`](sched/README.md) | `moddil-sched` | The task scheduler the runtimes written in Rust share (the MIR interpreter's and `moddil-rt`'s, natively and in WebAssembly), generic over their values, traps, drop glue and OS, so a native run's task order is the interpreter's |
| [`host/`](host/README.md) | `moddil-host` | The host's side of `core::os` for the runtimes written in Rust (the MIR interpreter, and moddil-rt natively): sockets, arguments, standard error, randomness and signals |
| [`rt-wasm/`](rt-wasm/README.md) | `moddil-rt-wasm` | `moddil-rt` built for wasm32: the runtime a WASM module shares its memory with |
| [`project/`](project/README.md) | `moddil-project` | Reads a program from disk: the manifest, the module tree, dependencies by path |
| [`cli/`](cli/README.md) | `moddil-cli` | The `moddil` command |
| [`env/`](env/README.md) | `moddil-env` | The environment variables moddil reads (`MODDIL_CACHE`, …): each named, described and read in one place, and the page of the reference that lists them |
| [`cast/`](cast/README.md) | `moddil-cast` | Conversions between number types that say what becomes of a value that does not fit: no crate writes an `as` that can drop bits or a sign |
| [`test-support/`](test-support/README.md) | `moddil-test-support` | What the crates' tests share, a dev-dependency only: the repository's root, directories and files to write into, the walk over `.moddil` files, the grammar corpus's cases, programs run to their end or talked to while they run, and the probes for Node with JSPI, Chrome and Python (each asked once a process). It depends on no crate of the workspace, so every crate's tests can take it |

Each crate's README opens with the same five sections: what the crate is for, what it does not
do, where to start reading, what must stay true, and how to check a change. It is the crate's
documentation too (`#![doc = include_str!("../README.md")]`). `python tools/ci.py links` checks
the sections, and that what they name is in the source.

## What depends on what

Each crate, and the crates of the workspace it depends on, those that depend on nothing first.
`python tools/check_crate_readmes.py --write` makes it from `cargo metadata`, and
`python tools/ci.py links` fails if it is not current.

<!-- crate-graph:start -->
```text
moddil-cast          (no crate of the workspace)
moddil-env           (no crate of the workspace)
moddil-grammar       (no crate of the workspace)
moddil-sources       (no crate of the workspace)
moddil-test-support  (no crate of the workspace)
moddil-num           cast
moddil-sched         cast
moddil-syntax        cast
moddil-fmt           syntax
moddil-host          cast, env, sched
moddil-project       cast, env, syntax
moddil-show          cast, num
moddil-rt            cast, host, num, sched
moddil-sema          cast, env, project, sources, syntax
moddil-layout        cast, sema, syntax
moddil-py            sema
moddil-rt-main       cast, rt, show
moddil-rt-wasm       cast, rt
moddil-ffi           cast, layout
moddil-mir           cast, env, layout, num, sema, syntax
moddil-gpu           cast, layout, mir, sema, syntax
moddil-ownership     cast, mir, sema, syntax
moddil-interp        cast, ffi, host, layout, mir, ownership, sched, sema, syntax
moddil-lower         cast, gpu, layout, mir, num, rt, sema, syntax
moddil-backend       cast, env, ffi, host, layout, lower, mir, project, rt, sema, show, syntax
moddil-check         env, ffi, gpu, interp, layout, mir, ownership, project, sema, syntax
moddil-bench         backend, check, project, sema, syntax
moddil-cranelift     backend, cast, check, env, ffi, layout, lower, mir, rt, sema, syntax
moddil-llvm          backend, cast, check, env, layout, lower, mir, rt, sema, syntax
moddil-lsp           cast, check, fmt, project, sema, sources, syntax
moddil-wasm          backend, cast, check, cranelift, env, host, layout, mir, rt, sema, syntax
moddil-cli           backend, cast, check, cranelift, env, ffi, fmt, gpu, host, interp, llvm, lsp, mir, project, py, sema, syntax, wasm
moddil-conformance   backend, cast, check, cranelift, ffi, interp, llvm, mir, project, sema, syntax, wasm
```
<!-- crate-graph:end -->

## Rules

- **Query-based and incremental** (Salsa), demand-driven, down to individual declarations.
- **Many small crates:** start coarse and split as they grow, so the compiler itself builds fast.
- **The interpreter is the reference:** it runs the same MIR as the backends, and the conformance
  suite holds each of them to what it does.
