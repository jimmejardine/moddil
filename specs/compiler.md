# Compiler and bootstrap

How the compiler is built, structured and bootstrapped, and which backends it uses. The work still
to do is in [`roadmap.md`: Roadmap](roadmap.md#roadmap). WASM support facts were verified in
November 2026 ([WASM support: verified status (November
2026)](#wasm-support-verified-status-november-2026)).

## Answers in brief

**Implementation language.** The compiler is written in **Rust**, at least until v1. Self-hosting,
rewriting the compiler in Moddil, comes **after v1**: until then the language is dogfooded through
the standard mods and the reference examples, not the compiler. A self-hosted compiler bootstraps
from a checked-in WASM build of itself (Zig's approach), with the Rust compiler kept alive to
cross-check it ([Staged bootstrap](#staged-bootstrap)).

**Backends.** Moddil uses **existing backends, except for WASM**. Moddil owns its front end and
its mid-level IR (where all the Moddil-specific checking and lowering happens). Cranelift does fast
debug builds, LLVM does optimised release builds and broad target coverage, `naga` and LLVM handle
GPUs, and Moddil writes its **own WASM backend** because WASM is central (R1) and needs proposals
that LLVM lags on.

**The first WASM lowering.** The first WASM lowering is **JSPI**. It is a finished standard in every
major browser and in Node 26, on every operating system. **WASM stack switching** is the preferred
long-term lowering and is added for Wasmtime and other WASI hosts once it leaves Tier 3
([WASM concurrency lowering](#wasm-concurrency-lowering)).

**No reference interpreter.** The conformance suite's hand-written expectations are the check
that does not share the compiler's code, and generated programs compare the runners with each
other ([The interpreter and differential testing](#the-interpreter-and-differential-testing)).

---

## Stage 0 language: Rust

**Why Rust:**
- **Ecosystem fit.** Most of the infrastructure Moddil needs already exists as Rust crates:
  - `cranelift`: fast code generation for debug builds.
  - `wasmtime`: the WASM runtime ([Risks](#risks)), embeddable in the compiler.
  - `wasm-encoder`, `wasmparser`, `wit-parser`, `wit-component`: WASM and Component Model (R1).
  - `naga`: shader translation between WGSL, SPIR-V, MSL and HLSL ([Concurrency across GPUs and
    accelerators](accelerators.md)).
  - `gimli`: DWARF debug info.
  - `salsa`: query-based incremental compilation, as used by rust-analyzer ([Build
    times](build-times.md), compiler-as-a-service [LLMs as first-class
    programmers](agent-interface.md)).
  - LLVM, through bindings of our own to its C API, loaded when a build asks for it.
  - `lsp-server` with `lsp-types` (rust-analyzer's synchronous loop, which suits salsa),
    `ariadne`/`codespan-reporting`, `logos`: language server, diagnostics, lexing.
- **Familiarity.** The project owner works in Rust daily (Hashiverse).
- **Translation path.** Rust's ownership model is close to Moddil's, so rewriting the compiler in
  Moddil later is largely mechanical, which suits LLM-assisted porting.

**Accepted cost:** stage 0 itself builds at Rust speed. The workspace is split into many small
crates to limit this, and the compiler's own debug builds use Cranelift.

## Staged bootstrap

```
 stage 0  (Rust)     compiles Moddil-core ───────────────┐
                                                         ▼
 stage 1  (Moddil)   compiler source, compiled by stage 0
 stage 2             stage 1 compiling itself
 stage 3             stage 2 compiling itself    →  stage 2 == stage 3 (bit-identical)
```

- **Stage 0** implements **Moddil-core**: the subset needed to write a compiler. That is types, sum
  types, generics, ownership, modules and mods, basic effects and handlers. It is not the full
  language.
- Stage 0 includes an **interpreter for MIR** (the mid-level IR, [Backends](#backends)).
  Compile-time evaluation ([Metaprogramming](comptime.md)) needs one anyway, and it lets the
  language run tests before any backend exists.
- **Dogfood early.** The first standard mods (`moddil/collections`, `text`, `serde`, `test`) are
  written in Moddil while the compiler is still in Rust.
- **Fixed-point check**: stage 2 and stage 3 must be bit-identical. This runs in CI, and also checks
  reproducible builds ([Package management and supply-chain
  security](packages-and-supply-chain.md)).
- **When to self-host: after v1.** Until then the Rust compiler is *the* compiler, and stages 1–3
  above describe the eventual plan. *Why:* self-hosting too early means rewriting the compiler
  every time the language changes, and it competes with the first audiences (Python bindings,
  backend services; [`adoption.md`](adoption.md)) for effort.

## Bootstrapping after self-hosting

*Applies only once the compiler is self-hosted (after v1). Until then the Rust compiler is built
reproducibly with Cargo, and the playground uses the Rust compiler compiled to WASM.*

**Zig's trick, applied to Moddil.** Zig commits a WASM build of its compiler (`zig1.wasm`). Building
Zig from source then needs only a C compiler and a small WASM-to-C translator. Moddil already has a
first-class WASM target (R1), so it can do the same: `bootstrap/moddil1.wasm` plus a minimal runner
(Wasmtime, or a `wasm2c` path).

**Trusting trust.** A checked-in binary raises Ken Thompson's "Reflections on Trusting Trust"
problem, which is exactly the supply-chain concern of [Package management and supply-chain
security](packages-and-supply-chain.md). Mitigations:
- The WASM blob must be **reproducible**: anyone can rebuild it from source and get the same bytes.
- Keep the **Rust stage 0 buildable** so the compiler can be built by two independent paths and the
  results compared (**diverse double-compiling**, David A. Wheeler).
- **No C backend.** *Why:* self-hosting comes after v1, and Cranelift, LLVM and WASM reach every
  target a C backend would.

## Compiler architecture

- **Query-based and demand-driven** (Salsa, as in rust-analyzer), with dependencies tracked down to
  individual **declarations** (Zig's incremental compilation goes to the same granularity). Only
  queries whose inputs actually changed are recomputed.
- **Lazy compilation:** only code reachable from a root (a binary, a test) is analysed and compiled,
  as Zig does. Unused parts of large mods cost nothing.
- **Parallel at every stage:** mods in DAG order; functions within a mod during code generation.
- **Content-addressed, layered cache** ([Cached builds](build-times.md#cached-builds)).
- **No link step in dev builds:** functions are reached through an indirection table and compiled by
  Cranelift in process, which also enables **live update** ([Live update (debug
  builds)](build-times.md#live-update-debug-builds)). Release builds link normally with `lld` or
  `mold`, with split debug info.
- **Traps in compiled code leave by exceptions:** native code's found through tables, WASM's by
  the engine. A failed check records its site with the runtime, which says whether an isolated
  scope takes the trap.
  - **Outside an isolated scope** the trap ends the run: the code throws an exception that no
    frame of Moddil code handles, so no cleanup runs, and the nearest place the host or the
    runtime called compiled code catches it and returns "trapped". A trap in a test or a
    `moddil run` leaves the compiler running; a process built to run on its own ends, as
    [`mir.md`: Ownership and resources](mir.md#ownership-and-resources) says.
  - **Unwinding:** a cancelled task, or one that traps in an isolated scope, unwinds. A frame
    runs the MIR's cleanup code for the point it is at, then throws on in its caller, so
    destructors run as the interpreter runs them. A call at a point with cleanup is a
    `try_call` whose handler is that cleanup; a call at a point without is a plain call, which
    the exception passes through. A call that returns pays nothing for either: no branch, only
    a table.
  - **Throwing and catching natively:** the code calls the runtime with the exception's status
    (its tag) and its frame pointer. The runtime walks the frames by their frame pointers, looks
    each return address up in the tables the JIT registers as it finishes a module (a built program,
    as it starts), and goes on at the first handler for the tag. Each place the host, the runtime or
    C calls compiled code (an entry, a task's code, drop glue, an `#[export]`) is a shim that
    catches any exception and returns its status, so unwinding never crosses a frame of Rust or C,
    and a trap at the C ABI is as before (`ffi.export.3`).
  - **Through LLVM's code** the same exceptions are `invoke` and `landingpad`, with a
    personality of ours that nothing calls: LLVM then writes the Itanium ABI's call-site
    tables on every OS (under Windows after a function's unwind codes, with no funclets), and
    the runtime's own unwinder lands at the pads. Once an object is generated, the compiler
    reads out of its unwind sections (`.eh_frame`; `.pdata` and `.xdata`) where each
    function's frame is from its frame pointer and where its prologue saved each
    callee-saved register, and its call sites with pads, and writes them as the table the
    runtime walks by: LLVM keeps values in those registers across a call that may unwind, so
    a pad is given them back as its frame had them. The runtime reads no DWARF and calls no
    system unwinder, so the walk is the same on a task's stack. The task's block is not in a
    register reserved for it there (LLVM reserves none on x86-64): it is a parameter every
    function passes on in a register of its own (`swiftself`: `r13`, `x20`), which is
    callee-saved, so a pad has it back with the rest. And a trap's call sites are not read
    from return addresses there, since LLVM inlines calls and lays frames out as it likes:
    each call stores its site at its depth in the task's block, as WASM's code does.
  - **On WASM** the exceptions are the exception-handling proposal's (exnref), with two tags, a
    trap's that ends the run and unwinding's, each carrying the status. The runtime's `throw`
    is translated to a `throw`, and a `try_call` to its call in a `try_table` that catches the
    tags its handlers name: a frame's cleanup catches unwinding's, a shim both, and an
    exception never reaches JS. Where one lands, the frame takes its shadow stack back (the
    frames left did not give theirs back). An exception thrown in a task after it suspended
    (JSPI) unwinds the task's own stack.
  - **How deep the calls are** the code counts itself, in a word of its task's: a call adds
    one, having compared it with the limit, and takes one off once it has returned, so the
    runtime is called only for the call too deep, and every runner traps at the same call
    (the interpreter's limit). The word is in a block each task has, whose address is in a
    register no compiled function uses for anything else (`r15` on x86-64, `x21` on AArch64;
    a word of a WASM module's data): a shim asks the runtime for it, a coroutine keeps the
    register while its task waits, and the unwinder sets it where it lands. A frame an
    exception lands in writes back the depth it began with, which it kept: nothing counts
    the frames left, so a code generator that inlines a call, leaving no frame for it, is
    still right.
  - **A trap's call sites** (it is reported where untracked code made the innermost call)
    are not kept as the program runs. Natively the frames are walked by their frame
    pointers, from the one the code stored before it called the runtime, and each return
    address that is a counted call's gives its site, from the module's table. A shim's frame
    returns into Rust or C, which cannot be walked: the shim linked the compiled frame that
    called out, and the walk goes on there. On WASM, where no return address can be read,
    a call stores its site at its depth in the task's block; the counting there is two
    functions of the program's module, which each call calls, since inline it is many
    times the bytes it is natively.
  - **The ways out of a function that are not a return** are shared in it: a check that
    fails, a call too deep and a throw each jump, with the site, to one block of the
    function for that way out and that cleanup, which calls the runtime. A function has a
    check or a call at most of its statements, and each way out is a call and a few
    instructions: inline at each, they were a third of the code. In an object with line
    tables, the block that records a trap is one for each statement that can trap, not one
    for the function: about 1% more code at most (measured on the examples), so that the
    call's address is the statement's.
  - **The statuses:** a function that can fail returns one before its result, 0 (returned) or
    2 (failed, the error written where its last parameter, the caller's error pointer, says),
    and a call checks for 2 only where it has an error edge. A function that cannot fail (its
    body in the instance raises nothing) returns its result alone and takes no error pointer:
    it leaves by returning, or by an exception. A call through a pointer cannot ask the body:
      - a call through a `dyn` value's vtable has the status if the trait declares that the
        method can fail (`with fail(…)`, whatever the errors are for the type). A function
        that differs from its slot is compiled a second time for the vtable, with a status
        that is always 0 (its name with `$status`): a method whose body cannot fail, of a
        trait's method declared to (whether or not it declares errors itself), and a
        closure. A call that names the method has no status to check;
      - a closure's body, and an anonymous impl's method, goes by what it does, as a call
        that names it is the common one; `Fn`'s methods are declared to fail with the
        closure's errors, so a `dyn Fn`'s vtable holds the second form of one that cannot
        fail. An anonymous impl's method as a vtable calls it (a body of its own) has the
        status as its slot does;
      - drop and rebias glue never has it;
      - a function pointer, an `#[export]` and a task's code are shims in C's convention,
        each made for the one function it calls.
    The host, the runtime and the shims also use 1 (trapped) and 3 (unwinding).
- **`moddil build`.** The same lowering writes an object file with
  `cranelift-object`.
  - **Linking:** the object is linked with `moddil-rt-main`, the runtime as a static library,
    which gives the process its `main`. The linker is MSVC's `link.exe` on Windows and the
    system's `cc` elsewhere.
  - **Release builds:** `moddil build --release` links
    with `lld`, the toolchain's `rust-lld` (or `mold` where it is installed). It writes DWARF
    line tables, from the source location the lowering gives each statement's code: split into
    `name.debug` on Linux, left for `dsymutil` on macOS, and none yet on Windows (PDB).
    - **A trap in a debugger:** a trap ends the program by unwinding, not by a signal, so a
      debugger stops at one with a breakpoint where it is recorded: `break moddil_rt_trap`
      (in code that reports at its caller, `moddil_rt_trap_tracked`; for a call too deep,
      `moddil_rt_too_deep`). The frame above is the function that trapped, at the line of
      the statement that failed, and the frames above it are at their calls' lines; so it is
      where the trap is then thrown (`moddil_rt_throw`). Code the function shares between
      statements (the landing of an exception) has the line of the function's name.
  - **`moddil build --wasm`:** core modules plus generated
    JS glue, as below. The glue is an ES module that runs `main` in a browser or in Node, and it
    shares its core with the test host.
  - **The object's exports:** the program's entry, its exit code for `main`'s result
    (`lifecycle.md`), and the tables a trap is reported from (each site's class and its file,
    line and column), since a built program has no compiler to ask.
  - **What native code calls** is exported by name (`moddil_rt_*`) from `moddil-rt`, so the JIT
    binds and the linker resolves the same symbols.
- **Check-only mode:** type, effect and ownership checking without code generation, powering the
  language server and agents ([LLMs as first-class programmers](agent-interface.md)).
- **Test impact analysis:** the query graph knows which tests depend on a change, so only those run.

### Building M0

- **Grammar first.** The machine-readable grammar is written before the parser, and the parser is
  **hand-written** against it (for good error recovery and diagnostics), with the grammar's
  generated tests keeping them in step ([`definition.md`: One grammar
  source](definition.md#one-grammar-source)).
- **Syntax tree:** a lossless tree (every token, whitespace and comment, with error
  nodes) with a typed AST over it, in our own small implementation rather than a library; the
  parser recovers from errors from the start, so a tree always exists. The formatter, the language
  server and agents edit the same tree the compiler reads
  ([`crates/syntax`](../crates/syntax/README.md)).
- **Queries from the first slice:** the compiler is built on Salsa from slice S0, with coarse
  queries (parse a file, its items, each body's HIR, types and MIR) that each slice refines.
  *Why:* the query structure is never retrofitted
  ([`crates/sema`](../crates/sema/README.md)).
- **Vertical slices.** The language grows slice by slice, each running end to end
  ([`roadmap.md`: How work is built](roadmap.md#how-work-is-built)).
- **Interpreter first.** Every slice runs on the MIR interpreter; no code-generation backend exists
  until M1.

### The interpreter and differential testing

The **MIR interpreter**, part of the compiler, runs target-independent MIR before per-target
lowering ([`mir.md`: Pipeline](mir.md#pipeline)). It is used for compile-time evaluation, fast tests
before any backend, the Miri-style `unsafe` checker
([`correctness.md`: A Miri-style checker](correctness.md#a-miri-style-checker)) and the playground.

- **The MIR interpreter is not the reference.** The prose reference is
  ([`definition.md`](definition.md)), and the conformance suite's expectations, written from it,
  are the check that shares no code with the compiler: every runner (the MIR interpreter, native
  code under each runtime, WASM) is compared with them, never only with each other.
- **Differential testing:** generated programs run on the MIR interpreter and every backend, and
  must give the same results. That catches lowering and code-generation bugs. Bugs in checking
  and MIR building, which every runner shares, are caught by the conformance suite and by
  metamorphic testing: rewriting a program into equivalent forms must not change its result
  ([`roadmap.md`](roadmap.md), P108).
- **No reference interpreter.** One was built beside the compiler and removed. It checked no types
  of its own, so it shared the front end's judgement of what a program is, and it ran only tests
  whose results the suite already pins. An independent implementation written from the reference
  is for when Moddil is standardised ([`definition.md`](definition.md)).

## Repository layout

**One main repository** holds the language, its toolchain, the reference, the conformance
suite, the standard mods and the tour.

```
moddil/
├─ specs/                 design documents (an Obsidian vault)
├─ reference/             the normative reference, versioned by edition
│  └─ grammar/moddil.ebnf the one grammar source (definition.md)
├─ conformance/           the shared test suite: <edition>/<feature>/*.moddil
├─ Cargo.toml             the Rust workspace root
├─ crates/                the Rust implementation
│  ├─ grammar/            EBNF tool: LL(k) and ambiguity checks, generated tests and grammars
│  ├─ syntax/             lexer, parser, AST
│  ├─ fmt/                the canonical formatter (toolchain.md)
│  ├─ sema/               names, types, effects; the typed HIR (split as it grows)
│  ├─ mir/                the MIR, its phases and ownership checking (mir.md)
│  ├─ layout/             layouts and the ABIs, in no backend's types
│  ├─ interp/             the MIR interpreter
│  ├─ native/, wasm/      the backends: Cranelift, and its IR as WebAssembly
│  ├─ rt/, sched/, os/    the runtime compiled code calls
│  ├─ conformance/        the conformance runner (// =>, //~ E…, //~ trap)
│  ├─ moddil/             the `moddil` command
│  └─ …                   the rest, one line each in crates/README.md
├─ mods/                  standard mods written in Moddil: collections, text, net, …
├─ tour/shorty/           the dogfood tour, from M0 (tour.md)
├─ examples/              the reference examples as programs, from M3
├─ model/                 the Lean core model, from slice S5
├─ editors/               the generated tree-sitter grammar, editor extensions
├─ tools/                 repository scripts, such as the link checker
└─ bootstrap/             the WASM bootstrap blob, only after self-hosting
```

- **Why one repository:** during M0 the language changes weekly, and a change to the grammar, the
  parser, the conformance tests and a standard mod should land as one commit that CI checks as a
  whole. Rust, Go and Zig keep their standard libraries in their main repositories.
- **Standard mods release independently anyway.** Each is released with a path-prefixed tag
  (`mods/net/v0.3.1`) and reached through a vanity name (`moddil.com/net`)
  ([`packages-and-supply-chain.md`: Versions and
  majors](packages-and-supply-chain.md#versions-and-majors)); only the prelude and the `core` mod
  (`reference/2027/`) ship inside the toolchain ([`stdlib.md`: Distribution and
  versioning](stdlib.md#distribution-and-versioning)).
- **Crates** are published as `moddil-<name>`. They start coarse and split as they grow (`sema` into
  names, types and effects), following the many-small-crates rule in
  [Stage 0 language: Rust](#stage-0-language-rust).
- **The Rust toolchain is pinned** in `rust-toolchain.toml` (1.100.0, also the workspace's
  `rust-version`), and every dependency is declared once in the root `Cargo.toml`. CI is defined
  once, in `tools/ci.py`: GitHub Actions runs it on Linux, Windows and macOS, and it runs locally
  on Windows and in WSL. `cargo-deny` checks licences, advisories and sources.
- **The reference examples become code in `examples/<name>/`**, built and tested in CI on every
  change, so a language change that breaks one is caught at once. `specs/examples/*.md` stay their
  design documents; Hashiverse may move to its own repository once it ships.
- **Separate repositories:** Moddil Evolution proposals
  ([`governance.md`: Moddil Evolution](governance.md#moddil-evolution)) and security advisories
  ([`governance.md`: Security response](governance.md#security-response)), created when governance
  needs them.
- **Every directory has a `README.md`** describing its role, status and rules; contents land slice
  by slice, starting with the grammar.

## Backends

```
 source ─► parse ─► canonical AST (agent-interface.md, semantic-vcs.md)
                       │
                       ▼
     typed HIR: names · types · effects · placement · capabilities
                       │
                       ▼
                    ┌──────┐  Moddil mid-level IR (mir.md): ownership, linearity
                    │ MIR  │  and drops checked here; handlers, task scopes and
                    └──┬───┘  suspension points lowered here, per target
     ┌─────────┬──────┼──────────┬───────────────┐
     ▼         ▼      ▼          ▼               ▼
 interpreter Cranelift LLVM   own WASM       GPU: naga /
 (comptime,  (debug)  (release, emitter      LLVM NVPTX /
  tests)              all targets) (+ wasm-opt) AMDGPU
```

| Backend | Role | Own or reuse | Notes |
|---|---|---|---|
| **MIR + front end** | All Moddil-specific semantics | **Own** | This is where the language's value lies |
| MIR interpreter | Compile-time evaluation, fast tests | **Own** | Needed anyway for [Metaprogramming](comptime.md) |
| **Cranelift** | Debug/dev builds | Reuse | Fast compile; x86-64, AArch64, RISC-V 64, s390x |
| **LLVM** | Release builds; iOS/Android/embedded; mature optimisation | Reuse | Pin one major version, upgraded about once a year in one change with the full suite on every runner; use via its C API, by bindings of our own |
| **WASM** | Browser, Node, WASI, components, bootstrap | **Own** emitter (`wasm-encoder`), translating the native lowering's Cranelift IR (one lowering for both), + Binaryen `wasm-opt` | WASM is simple; needs stack switching, JSPI glue, exnref, GC and Component Model earlier than LLVM provides them; binary size matters |
| **GPU** | Kernels | Reuse | `naga` for WGSL/SPIR-V/MSL/HLSL; LLVM NVPTX/AMDGPU for CUDA/ROCm-class targets. **No MLIR export**: tensors go through `moddil/tensor`; revisited only if an NPU or vendor graph compiler target needs it |
| **C** | Third bootstrap path, odd platforms | Own (optional) | Not decided ([Open questions](#open-questions)) |
| Native backends of our own | Faster compiles, full control | **Not now** | Go and Zig did this at great cost; revisited only if Cranelift + LLVM block the build-time goals |

**LLVM is lowered from MIR**, in a lowering of its own beside Cranelift's, not from the
Cranelift IR as WASM is:
- the Cranelift IR has lost what LLVM optimises with: its addresses are integers, each aggregate
  is a stack slot already split into words, a copy is a loop of loads and stores, a `Simd` is
  cut into 128-bit parts, and a borrow is a pointer like any other, so nothing says what cannot
  alias or be null;
- a lowering from MIR builds each feature twice only while the MIR leaves a backend to work
  Moddil out for itself. So the MIR first gives instances: bodies with concrete types, calls
  resolved, drops elaborated and intrinsics named ([`mir.md`](mir.md)), which
  Cranelift's lowering, the interpreter and LLVM's lowering all read. What is then built twice
  is the choice of instructions.

**LLVM is found where the build runs, not built in.** The compiler links no LLVM: its
bindings look each function up in LLVM's shared library the first time a release build asks
(the directory `MODDIL_LLVM_DIR` names, or where LLVM installs itself), and take only the
pinned major version. So the compiler builds, and checks, runs and tests programs, on a
machine with none. `moddil build --release` is LLVM's code, and fails where there is no LLVM or
it does not compile all the program reaches, saying that `--backend cranelift` builds it:
a release build is never silently the slower backend's. With that flag the two can be
compared, and the conformance suite and the benchmarks run both.

**A build's target is one description** (`moddil-layout`'s `TargetSpec`): its triple, its
processor and features (the target's baseline, or the building machine's own on request), its
word, its C ABI, its object format and its linker. Each backend, the C compiler for a mod's C
parts and the link read it, so none of them asks what machine the compiler runs on; LLVM takes
its triple, CPU and features from it as Cranelift takes its ISA
([`targets.md`: Target names and tiers](targets.md#target-names-and-tiers)).

**Linkers:** `lld` or `mold` for native code; `wasm-ld` or a Moddil linker for WASM modules and
components. **Cross-compilation ([Cross-compilation and deployment](targets.md)):** LLVM plus
bundled libc/sysroots, as Zig does ([`targets.md`](targets.md)).

## WASM concurrency lowering

Moddil's concurrency semantics (structured tasks, the `suspend` effect, no function colouring,
[Concurrency across CPUs](concurrency.md)) are target-independent. The backend chooses how to
implement suspension:

| # | Lowering | Where | Status |
|---|---|---|---|
| 1 | Native stacks | Native targets | Always available |
| 2 | **WASM + JSPI** | All major browsers, Node ≥ 26, every OS | **Built first.** Each Moddil task is a separate `WebAssembly.promising` entry with its own suspended WASM stack; switching goes through a JS-side scheduler promise. Slower per switch, but works everywhere now. |
| 3 | **WASM stack switching** (`cont.new` / `resume` / `suspend`) | Wasmtime (Tier 3, x86_64 Linux), Wasmer; browsers when shipped | **Preferred long-term** lowering; added for WASI hosts once Wasmtime's support leaves Tier 3 |
| 4 | CPS / Asyncify-style transform | WASI runtimes without stack switching | **Not built.** WASI concurrency waits for stack switching; MIR's suspension points, each ending its block, keep this lowering possible if a host never gets it. |

The dependency on the stack-switching proposal stays isolated in the task/continuation runtime, so
changes to the proposal stay local.

Output formats: **core modules plus generated JS glue** for browsers and Node (which do not run
components natively); **components** (WIT interfaces, WASI 0.2/0.3) for Wasmtime and other component
hosts.

## Wasmtime as the short-term reference runtime

Wasmtime is the reference runtime for **WASI components and the Component Model**. Concurrency on
WASI waits for its stack switching to mature; the first WASM lowering is JSPI ([WASM concurrency
lowering](#wasm-concurrency-lowering)).

**Why:**
- It is the only mainstream runtime that implements **stack switching** today, so Moddil builds its
  *intended* concurrency lowering first rather than a workaround.
- It is the most complete runtime for the **Component Model and WASI 0.3 async** (on by default),
  with GC, exnref and memory64 at Tier 1. This makes it the natural home for WIT interop and
  capability mapping (R1).
- It is Rust, so it embeds in the compiler. The compiler can use it to run WASM test builds,
  `moddil/runtime-sim` on WASM, and, after self-hosting, the WASM bootstrap blob ([Bootstrapping
  after self-hosting](#bootstrapping-after-self-hosting)).
- It shares Cranelift with the native debug backend.

**Caveats:**
- **Stack switching in Wasmtime is Tier 3 and x86_64 Linux only.** Development on Windows needs WSL2
  or Linux CI for that path. Tier 3 means incomplete fuzzing and no C API yet, so expect bugs.
- A recent Wasmtime version is pinned (the docs reference ~47; a local Windows install was 37.0.1).
- Wasmtime does not cover the browser; JSPI does, from the first WASM milestone.

## WASM support: verified status (November 2026)

Sources: [WebAssembly proposals](https://github.com/WebAssembly/proposals),
[webassembly.org features data](https://github.com/WebAssembly/website/blob/main/features.json),
[Wasmtime proposal stability](https://docs.wasmtime.dev/stability-wasm-proposals.html), and local
probes on Node v24.16.0 (V8 13.6).

| Feature | CG phase | Chrome | Firefox | Safari | Node | Wasmtime |
|---|---|---|---|---|---|---|
| **Stack switching** | 3 | flag only | ✗ | ✗ | ✗ | Tier 3, x86_64 Linux only |
| **JSPI** | 5 (standard) | 137 | 153 | 27 | 26.0 (24.x: flag only) | n/a (JS API) |
| Exceptions (exnref) | standard | 137 | 131 | 18.4 | 24.15 | 47 |
| GC, typed function refs | standard | 119 | 120 | 18.2 | 22 | 47 |
| Tail calls | standard | 112 | 121 | 18.2 | 20 | 22 |
| Memory64 | standard | 133 | 134 | Technology Preview only | 24 | 30 |
| Threads | 4 | 74 | 79 | 14.1 | 16.4 | Tier 2 |
| SIMD / relaxed SIMD | standard | 91 / 114 | 89 / 145 | 16.4 / flag | 16.4 / 21 | yes |
| Component Model | **1** | ✗ (transpile with `jco`) | ✗ | ✗ | ✗ | Tier 1, on by default (incl. async / WASI 0.3) |
| Shared-everything threads | 1 | ✗ | ✗ | ✗ | ✗ | ✗ |

**Local probes (Node v24.16.0, V8 13.6):**
- `WebAssembly.Suspending` / `WebAssembly.promising` are undefined by default and present with
  `--experimental-wasm-jspi`.
- A hand-assembled module using a `cont` type and `cont.new` is rejected by default ("core stack
  switching not enabled"). With `--experimental-wasm-wasmfx`, V8 accepts the `cont` type but rejects
  `cont.new` ("Invalid opcode 0xe0"), so the prototype in this V8 version is incomplete.

**Consequences:**
- Stack switching is not assumed in browsers or Node yet; JSPI is the browser baseline ([WASM
  concurrency lowering](#wasm-concurrency-lowering)).
- Memory64 is not available in Safari: `wasm32` is the browser default.
- Browser threads need cross-origin isolation (COOP/COEP headers).
- The Component Model is only Phase 1 and absent from browsers, so the web gets core modules + JS
  glue.

## Risks

- Stack switching may change shape before standardisation, or arrive late in Safari. The
  dependency stays isolated in the task runtime ([WASM concurrency
  lowering](#wasm-concurrency-lowering)).
- **JSPI's per-switch cost** is measured, not assumed: JSPI stays the browser lowering until
  browsers ship stack switching, and its cost is measured on the game client (P51), which is when
  it could matter.

## Open questions

- **Whether to self-host at all.** Self-hosting waits until after v1, and the bootstrap above
  applies once it happens; whether the compiler is rewritten in Moddil after v1 is not settled.

## Alternatives considered

- **OCaml** as the stage 0 language: a classic compiler language (Rust's first compiler was in
  OCaml), but a weaker fit with the WASM, Cranelift and GPU ecosystems Moddil needs.
- **C++** as the stage 0 language: native access to LLVM and MLIR, but slow builds and no safety.
- **Zig** as the stage 0 language: attractive, but a younger ecosystem with fewer of the pieces
  Moddil needs.
- **Self-hosting before v1:** the compiler would be rewritten every time the language changes, and
  the work would compete with the first audiences. TypeScript (now ported to Go), Gleam and Roc
  show that a language can thrive with a compiler written in another language.
- **A C backend** (Nim has one; Zig's CBE gives a third bootstrap path): not needed while
  self-hosting waits, and Cranelift, LLVM and WASM reach every target it would.
- **`tower-lsp`** for the language server: `lsp-server` is used instead, since rust-analyzer's
  synchronous loop suits salsa.
- **The MIR interpreter as the reference:** a front-end or lowering bug would change the compiler
  and the reference at the same time, and nothing would notice.
- **A CPS / Asyncify-style transform** for WASI concurrency: WASI concurrency waits for stack
  switching instead; MIR's suspension points, each ending its block, keep the transform possible.
- **MLIR export** for tensors: tensors go through `moddil/tensor`; it is reconsidered only for an
  NPU or vendor graph compiler target.
- **Native backends of Moddil's own:** Go and Zig did this at great cost, and Cranelift and LLVM
  serve unless they block the build-time goals.
