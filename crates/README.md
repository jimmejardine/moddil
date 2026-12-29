# Crates

The **Rust implementation** of Moddil: the stage-0 compiler and its tools, in one Cargo workspace
whose `Cargo.toml` sits at the repository root
([`specs/compiler.md`](../specs/compiler.md), [Repository layout](../specs/compiler.md#repository-layout)).

**Status:** the grammar checker and the parser cover the whole grammar; the rest covers M0 to M2
and M3 so far, and what is still to build is in the
[roadmap](../specs/roadmap.md#on-the-horizon).

## Building and checking

```
cargo build --workspace
cargo run -p moddil -- --version
python tools/ci.py             # every CI step on this machine: fmt, clippy, deny, test, links
python tools/ci.py --wsl       # the same steps in WSL (Linux); --all runs both
```

- **Toolchain:** pinned to Rust 1.100.0 in [`rust-toolchain.toml`](../rust-toolchain.toml); rustup
  installs it on first use.
- **Dependencies** are declared once, in the root [`Cargo.toml`](../Cargo.toml) under
  `[workspace.dependencies]`; a crate takes one with `name.workspace = true` when a slice needs it.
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
| [`sources/`](sources/src/lib.rs) | `moddil-sources` | The prelude's and the `core` mod's sources, as text: the one list of them, which the compiler and the tools read |
| [`sema/`](sema/README.md) | `moddil-sema` | Names, types and effects; produces the typed HIR |
| [`mir/`](mir/README.md) | `moddil-mir` | The MIR, its phases, and ownership checking ([`specs/mir.md`](../specs/mir.md)) |
| [`layout/`](layout/README.md) | `moddil-layout` | How values sit in memory and cross calls: layouts, the Moddil and C ABIs' classification and a vtable's order, in no backend's types |
| [`interp/`](interp/README.md) | `moddil-interp` | The MIR interpreter |
| [`conformance/`](conformance/README.md) | `moddil-conformance` | The conformance runner |
| [`native/`](native/README.md) | `moddil-native` | The native backend: MIR to Cranelift, run by its JIT (M1) |
| [`wasm/`](wasm/README.md) | `moddil-wasm` | The WASM backend: the native lowering's Cranelift IR translated to core WebAssembly modules, run in Node (M1) |
| [`rt/`](rt/README.md) | `moddil-rt` | The runtime native code calls: traps, the heap, tasks, numbers and text |
| [`rt-main/`](rt-main/README.md) | `moddil-rt-main` | A built program's `main`: the static library `moddil build` links with |
| [`show/`](show/README.md) | `moddil-show` | Values shown as the interpreter writes them, from a description of their types |
| [`ffi/`](ffi/src/lib.rs) | `moddil-ffi` | C interop for the runtimes: a mod's `[[c]]` parts built (compiled, by CMake, or prebuilt), C libraries loaded, calls into C from the MIR interpreter (M3a), and how a variadic C function is called on each target |
| [`py/`](py/src/lib.rs) | `moddil-py` | Python bindings: the Moddil shims, the C glue and the stubs that `moddil build --wheel` builds (M3b) |
| [`gpu/`](gpu/src/lib.rs) | `moddil-gpu` | Kernels (`#[kernel]`) to WGSL: their MIR built as naga IR, with structured control flow and a thread per pixel, validated by naga, and written out (M2e, M2g); the `Vec`s of a kernel's parameters as buffers of their own, and text a kernel reads, a literal's bytes constants of its WGSL (P21) |
| [`lsp/`](lsp/src/lib.rs) | `moddil-lsp` | The language server (`moddil lsp`): diagnostics, hover, go to definition, inlay hints (types, parameter names, suspension points), completion and formatting over the compiler's salsa queries (M2f) |
| [`sched/`](sched/src/lib.rs) | `moddil-sched` | The task scheduler the runtimes written in Rust share (the MIR interpreter's and `moddil-rt`'s, natively and in WebAssembly), generic over their values, traps, drop glue and OS, so a native run's task order is the interpreter's |
| [`os/`](os/src/lib.rs) | `moddil-os` | The host's side of `core::os` for the runtimes written in Rust (the MIR interpreter, and moddil-rt natively): sockets, arguments, standard error, randomness and signals |
| [`rt-wasm/`](rt-wasm/README.md) | `moddil-rt-wasm` | `moddil-rt` built for wasm32: the runtime a WASM module shares its memory with |
| [`project/`](project/README.md) | `moddil-project` | Reads a program from disk: the manifest, the module tree, dependencies by path |
| [`moddil/`](moddil/README.md) | `moddil` | The `moddil` command |
| [`test-support/`](test-support/src/lib.rs) | `moddil-test-support` | What the crates' tests share, a dev-dependency only: the repository's root, directories and files to write into, the walk over `.moddil` files, the grammar corpus's cases, and the probes for Node with JSPI, Chrome and Python (each asked once a process). It depends on no crate of the workspace, so every crate's tests can take it |

## Rules

- **Query-based and incremental** (Salsa), demand-driven, down to individual declarations.
- **Many small crates:** start coarse and split as they grow, so the compiler itself builds fast.
- **Interpreter first:** no code-generation backend exists until M1 (Cranelift, then LLVM and the own
  WASM emitter).
