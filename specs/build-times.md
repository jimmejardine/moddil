# Build Times

## Summary

Build speed is decided mostly by **language rules**, not by compiler cleverness. Go is fast because of
what it forbids; Rust and C++ are slow largely because of what they allow.

| Rule | One line |
|---|---|
| **Language rules for speed** | No cycles between mods, explicit interfaces at mod boundaries, generics checked once, pure comptime, local inference, canonical-AST cache keys ([Language rules that decide build speed](#language-rules-that-decide-build-speed)). |
| **Debug generics** | Witness tables for your own generics, with the same semantics as release; generics from optimised dependencies are specialised and cached even in debug builds. |
| **Live update** | Debug programs are updated while running; additive layout changes migrate automatically; production hot upgrades are a non-goal ([Live update (debug builds)](#live-update-debug-builds)). |
| **Four cache layers** | A warm cache process, a local content-addressed store, a team cache and trusted shared artefacts; a hit can never be stale ([Cached builds](#cached-builds)). |
| **Prebuilt dependencies, verified** | Only from sources you configure, signed, with a sample of hits rebuilt and compared ([Prebuilt dependencies](#prebuilt-dependencies)). |
| **Optimised dependencies in dev** | The default dev profile optimises dependencies and builds your workspace fast ([Profiles](#profiles)). |
| **Budgets** | < 100 ms keystroke to diagnostics; < 1 s from a body edit to a runnable test; regressions are bugs ([Budgets](#budgets)). |

The compiler itself is query-based and lazy, and skips linking in dev builds
([`compiler.md`: Compiler architecture](compiler.md#compiler-architecture)).

## Where build time goes today

| Cost | Where it bites |
|---|---|
| Front end re-checking | C++ re-parses headers and re-checks templates in every translation unit |
| Monomorphisation feeding LLVM | Rust: every generic instantiation becomes separate machine code; usually the dominant cost |
| Linking | Often the slowest single step for large binaries |
| Build scripts and proc macros | Run arbitrary code, are opaque to caching, and pull in heavy dependencies (`syn`) |
| Dependency count | Hundreds of packages, each compiled from scratch on a cold cache |
| Coarse invalidation | Editing one function re-checks or regenerates far more than that function |

**Evidence from Hashiverse** (Rust, about 573 packages in `Cargo.lock`):
- `Cargo.toml` sets `[profile.dev.package."*"] opt-level = 3`: every dependency is optimised even in
  dev builds, because unoptimised hash and crypto code is too slow to use.
- Tests run under a custom `profiling` profile (release optimisation plus debug info), not the default
  dev profile, because proof-of-work in debug builds is too slow.

Both are workarounds that every serious Rust project rediscovers. Moddil makes them unnecessary.

## Language rules that decide build speed

Each is very hard to add later, so each is part of the language from the start.

1. **No cycles between mods** (as in Go). Mods form a DAG and compile in parallel. Cycles between
   modules inside a mod are allowed ([`modules.md`: Cycles](modules.md#cycles)).
2. **Explicit interfaces at mod boundaries.** Public signatures, effects and error sets are written
   out; nothing is inferred across mods (consistent with [`error-handling.md`: Error types](error-handling.md#error-types)).
   Each mod produces a small **interface artefact** (like OCaml's `.mli` or Go's export data).
   Dependents are checked against that artefact only, so **editing a function body never re-checks
   dependents**.
3. **No inlining across mods in debug builds.** Cross-mod optimisation (LTO, ThinLTO) happens only in
   release builds.
4. **Generics are checked once, at their definition** ([`comptime.md`: Generics are bounded](comptime.md#generics-are-bounded)).
   No per-instantiation re-checking as with C++ templates.
5. **Generics compile differently in debug and release, with identical semantics**
   ([`types.md`: Generics](types.md#generics)).
   - Debug: one copy of the code, receiving a hidden **witness table** of type information and
     operations (size, alignment, copy, drop, trait methods).
   - Release: a specialised copy per type (monomorphisation).
   - The semantics are identical because everything layout-dependent lives in the witness table.
     Swift's value witness tables show this works at scale.
   - **Generics from optimised dependencies are specialised even in debug builds.** When workspace
     code instantiates a generic from an optimised dependency (collections, iterators, hashing,
     crypto), that instantiation is specialised and optimised, and cached under the key (generic,
     type arguments, dependency version), so it is compiled once. The workspace's own generics keep
     witness tables, so editing them stays fast.
   - Trivial functions are inlined at the MIR level even in debug builds.
   - **Target:** debug code runs at most about 3× slower than release on the benchmark suite
     ([Budgets](#budgets)).
6. **Pure, sandboxed, cached comptime** ([`comptime.md`](comptime.md)). No build scripts, no
   proc macros with I/O.
7. **Local type inference only.** Function signatures are explicit; there is no whole-program
   inference.
8. **Trait implementations are checked locally** (an orphan-style coherence rule,
   [`types.md`: Coherence: one impl per trait and type](types.md#coherence-one-impl-per-trait-and-type)), with no global
   search across all mods.
9. **Cache keys are hashes of the canonical AST**, not of text, so formatting and comment changes
   invalidate nothing ([LLMs as first-class programmers](agent-interface.md), [Diffs, code review and version control](semantic-vcs.md)).

## Live update (debug builds)

Change code while the program keeps running. Release builds may compile slowly; the debug loop must
not.

**Mechanism**
- In debug builds every function is called through an **indirection table**. Release builds have no
  table.
- A changed function is recompiled by Cranelift into new executable memory, and its table entry is
  swapped.
- Updates are applied in **batches at safe points**, the preemption safe points of
  [`runtime.md`: Tasks, threads and executors](runtime.md#tasks-threads-and-executors): all tasks pause briefly, the batch is swapped atomically,
  and tasks resume.
- **Frames already running finish on the old code** (Erlang keeps a "current" and an "old" version
  in the same way). Old code is freed once no task's stack refers to it; stackful tasks make that
  checkable.
- Cost: one indirect call per call and no inlining across functions, in debug builds only.
- There are no mutable globals (state is reached through capabilities), so no hidden global state
  is left stale.

**What can change while running**

| Change | Live? | How |
|---|---|---|
| Function body, same signature | Yes | Swap the table entry |
| Signature (parameters, effects, error set) | Yes | Recompile the callers incrementally and swap them together in one batch |
| New functions, types, modules | Yes | Added to the table |
| Layout of a type with live values | Partly | **Automatic:** added fields with defaults, removed fields, reordered fields, new enum variants. **Renames and type changes** need an explicit `migrate(old) -> new` hook (like Erlang's `code_change`); otherwise the affected task scope restarts and replays. Migration reaches **nested values**: it walks containers through the witness table, so every live `Old` in a `Vec<Old>` or a map is rewritten; values it cannot walk (raw pointers in `unsafe` code) fall back to a restart. |
| Effect handlers, scope structure | Restart | The affected scope restarts |

**Restart plus replay.** A restarted scope can rebuild its state by **replaying its recorded effects
through the new code** ([`determinism.md`: Record and replay](determinism.md#record-and-replay)). If the replay diverges, the tool
reports exactly where. Even layout changes then feel live in most development loops.

**Targets**
- Native: new code in executable memory; table entries swapped.
- WASM (browser and Wasmtime): calls go through a function table (`call_indirect`). New code is a new
  module instantiated against the same memory and table, then its entries are swapped in.

**Staging.** Built in this order, each step usable on its own:
1. **The MVP:** native debug builds, single-threaded, changed bodies with the same signature:
   the indirection table, `moddil run --watch` re-checking on save through the incremental
   queries, swaps at suspension points, and running frames finishing on the old code.
2. Signature changes (callers swapped in one batch) and new functions, types and modules.
3. Automatic layout migration of live values.
4. `migrate(old) -> new` hooks.
5. Restart plus replay, once record and replay are built
   ([`determinism.md`: Record and replay](determinism.md#record-and-replay)).
6. WASM: a new module against the same memory and table.

**Scope:** debug builds only. **Production hot upgrades are a non-goal**
([`requirements.md`: Non-goals](requirements.md#non-goals)): production uses rolling
deploys with compiler-checked compatibility between versions
([Distributed and multi-tier programs](distribution.md)).

## Cached builds

**Four layers, nearest first**

| Layer | What it holds | Prior art |
|---|---|---|
| 1. Compiler cache process | The warm query graph, shared by builds, the language server, tests and live update | rust-analyzer, Bazel server, Gradle daemon |
| 2. Local content-addressed store | Results on disk; survives restarts; shared across branches and worktrees, so switching branches does not rebuild; garbage-collected by size and age | ccache, sccache, Nix store |
| 3. Team / CI remote cache | Results uploaded by CI, downloaded by developers | Bazel remote cache, Turborepo, Nx |
| 4. Trusted shared artefacts | Signed, prebuilt dependency artefacts per mod version, target and profile, only from sources the user configures (there is no central registry, [`packages-and-supply-chain.md`: The source is the release](packages-and-supply-chain.md#the-source-is-the-release)); off by default ([Prebuilt dependencies](#prebuilt-dependencies)) | Nix binary cache |

**Keys and granularity**
- Key = hash of (the item's canonical AST, the interface artefacts it depends on, toolchain version,
  target, profile, flags).
- Granularity: per declaration for checking; per function for debug code generation; per mod for
  release objects, with ThinLTO summaries cached separately.
- **A hit cannot be stale.** Builds are hermetic by language design: comptime is pure, there are no
  build scripts and no environment access. Bazel achieves this only when every rule is written
  carefully; in Moddil it is not optional.

**Where the local layers are, and when the cache process runs**
- The checked mods are rows of one SQLite database a compiler, not a file each: commands
  that run at once read and write it together, and a compiler that is gone takes one file
  with it.
- A program checked whole with no errors is kept whole too (its items, its effects, its
  diagnostics), under the key of all its mods: the unit that is cheap to make and to find
  again, and what a test's child process and a second run of a command start from. The
  dependencies kept as a layer of their own, for a program that changed, come after.
- A program is two layers, the mods its own depends on and that mod on top, as every
  program is on the prelude: the items of the first are the start of each list of the
  program's, so they keep their indices whatever the mod on top holds, and what is kept of
  them (collected, settled) serves every state of that mod. One layer and not one a mod: it
  is the mod being built that changes between two commands.
- A program found whole reads nothing of the layer beneath it until something looks into a
  body of those mods (code generated for it, a run on the interpreter): what is kept of the
  layer is then read, in place of its mods collected from their files (1.2 s of a run or a
  test on the umbrella mod). A second run whose code is kept never reads it.
- A build's objects are kept under the program whole: a second build of a program is the
  common case a cache answers with one row.
- A debug build's code is an object a mod too, linked: the same units under the same kind of
  key as a run's, but not the same objects, since an executable's code is position
  independent and for the build's target, which the key says. What a run's loader gives,
  the link gives from one more object, made on every build of a changed program (a few
  tables, no code of the program's): for each object a word that holds where its sites
  begin, which its code reads where a run's adds a constant; the list of the objects'
  unwinding tables, which the program registers as it starts, each with that number; the
  table of sites, `main`'s exit code and the run's options. A vtable's type number is not
  the program's in such an object: only showing `main`'s result reads it, so a program
  whose `main` gives a value with a `dyn` in it is built as one object, as a release
  build by Cranelift and a library are.
- A release build's code, by LLVM, is an object a mod the same way, with two differences.
  - **The list comes from lowering the program once as one module**, of which nothing is
    compiled: LLVM's lowering names what it compiles as it goes, and a module for each unit
    is then made of the unit's functions in the order of their names. The key of a module
    is a hash of its text before any pass runs, with the machine and the options: the
    passes and the code generation, which are nearly all the time, are what a hit spares.
  - **Inlining across mods is kept**: where a unit's code calls a small function of another
    unit (48 statements, and the small functions those call), the function's body is in
    the unit's module too, for LLVM to inline and not to emit (`available_externally`, as a
    build with ThinLTO imports one). What is copied in is in the module's text, so in its
    key: a change to a function another mod's code had inlined makes that mod's object
    again. So a change to a mod beneath the program's own makes its object and those of
    the mods that had its small functions copied in, which is most often the program's
    own too.
  - Measured on five programs built both ways (two of the examples and three written for
    it with hot loops over another mod's functions and the prelude's `Vec`), the run time
    of a program built from parts was within 2% of the one object's, which is what two
    runs of one program differ by here.
- A run's and a test's code is objects, loaded into the compiler's process in place of code
  made in memory: one format for what is linked and what is run, and a loader small enough
  to own (the relocations of one code generator's objects). A `--wasm` run's and test's
  module is kept whole, with what a run reads beside it.
- A run's and a test's code is kept a mod at a time: an object for each mod that has some of
  what the entries reach (and one of the prelude's), loaded together, so a program that
  changed generates the code of the mods whose code changed and reads the others'. A test's
  worker keeps the objects of its share of the tests.
  - **Whose a function is.** An instance that names anything of the program's own mod (its
    item, or a type among its type arguments) is of that mod's object, which is the one that
    changes; any other is of the mod its item is written in, a type's glue of the last mod
    its type names, and what names no mod the prelude's. So `Vec<Order>::push` is in the
    object of the mod that declares `Order` when that is the program's own, and the objects
    of the mods beneath hold only what is made from them.
  - **The key** of an object is a hash of what the code generator is given for it: each
    function's IR, each datum, every symbol declared with its linkage and signature, the
    processor and its features. It is known before anything is compiled, and it is of all the
    bytes come from, so no key is needed for what the IR was made from (a body, a layout, what
    was inlined, a check proven): a hit is an object the compiler would have made again to
    the byte. Every function is lowered to IR on every run to know it, a tenth of the time
    compiling it takes.
  - **Nothing in an object is a number of the whole program.** Another mod's function is a
    symbol by its name; a trap's or a call's site and a vtable's type are numbered in the
    object from 0, and added to a symbol whose value the loader gives (where the object's
    begin among the program's); a `const`'s slot is a symbol of the object that has its
    function. Where a site is (its file, its lines) is not in the object at all: the list
    is made with the IR on every run, so a mod whose lines moved keeps its code.
  - A program as it was run before is found by one row under the key of the program whole,
    which names its objects: nothing is lowered, as before.
  - What it does not spare: checking the changed mod, the MIR and the IR of all the program
    reaches (0.15 s of the 0.5 s a small program on the standard mods took to generate),
    and a mod's object whole when the program reaches one more function of it.
- The local store is in the per-user cache directory (`MODDIL_CACHE`, or the platform's: the
  one fetched sources are kept in), so branches and worktrees share it: a key is made from a
  mod's contents, not from where it is.
- The cache process runs only when asked for (`moddil cache start`): no command starts a process
  that outlives it. It ends after 30 minutes without a command, when it is stopped, or when
  the compiler it was started from is replaced.
- A command reaches it over a named pipe on Windows and a Unix socket elsewhere, named for the
  user, the compiler and the cache directory.
- It learns of an edit by reading the program's files again for each command, and gives the
  files that differ their new text in the database it kept: no file watcher.

**Trust**
- A shared cache is a supply-chain risk (cache poisoning).
- Remote and shared-artefact entries are **signed**; only trusted CI writes, developers read.
- Builds are reproducible, so independent rebuilders and random sampling can verify hits
  ([`determinism.md`: Reproducible builds](determinism.md#reproducible-builds), [Package management and supply-chain security](packages-and-supply-chain.md)).

### Prebuilt dependencies

Prebuilt artefacts are **opt-in and verified**.

- They come **only from sources the user configures**: the team's CI, or a foundation-run cache.
  With nothing configured, only the local store and the team cache are used.
- Every artefact is **signed by its builder**.
- **A fraction of hits is rebuilt and compared** byte for byte; reproducible builds make that
  possible. The defaults: developer builds rebuild 1% of hits in the background, and CI
  rebuilds every artefact not yet verified for that cache, so each artefact is checked once per
  cache. A mismatch is a hard error naming the artefact and its signer, and a security alert
  reported like an advisory by `moddil audit`.
- A project can require mods holding `unsafe` or `ffi` to be **built from source**.

**Release builds** may be slow. Their optimised artefacts are cached per mod, and profile-guided
optimisation profiles are just more inputs to the key. Dependencies normally arrive optimised from the
cache and are never rebuilt locally ([Profiles](#profiles)).

**Visibility:** `moddil build --timings` shows hit and miss rates per layer and, for each miss, which
input changed.

## Profiles

**The default dev profile:**
- **dependencies optimised** and fetched from the cache;
- **your workspace** built with fast, unoptimised code generation and full debug info.

*Why:* unoptimised hash and crypto code is too slow to use, and Hashiverse needed a manual
override to get this; in Moddil it is the default. Per-mod overrides remain available (for
example, optimising one hot mod of your own in dev builds).

Other profiles: `release` (full optimisation, LTO), `profiling` (release plus debug info), `fuzz`.
PGO from recorded runs and the debug-build speed target are in [`performance.md`: Optimisation control](performance.md#optimisation-control).

## Budgets

Tracked in CI as benchmarks. A regression is a bug.

A program on the umbrella mod `moddil` (27 mods, about 64k lines) is checked in 12 s or more
the first time, in about 1.5 s when its mods are in the local store, and in 0.1 s by a cache process
that knows it (a debug build of the compiler, late 2026).

| Operation | Target |
|---|---|
| Keystroke to diagnostics (language server) | < 100 ms |
| Edit one function body → runnable test | < 1 s, independent of project size |
| Interface change | Proportional to direct dependents, not project size |
| Clean debug build, warm dependency cache | At least 100k lines per second per core on the reference examples, comparable to Go |
| Release build | Slower is acceptable; always cacheable |
| Debug-build run time | At most about 3× slower than release on the benchmark suite |

Supporting tools:
- a public performance dashboard, as perf.rust-lang.org does for Rust;
- `moddil build --timings`, showing time per mod and per query, so authors can see which generics or
  comptime code are expensive.

## Agents

Agents rebuild dozens of times per task ([LLMs as first-class programmers](agent-interface.md)), so the following matter even more for them
than for humans:
- check-only mode for fast feedback on types, effects and ownership;
- test impact analysis;
- the shared cache;
- structured diagnostics streamed as soon as they are available.

## Fit with the reference examples

| Example | What it needs |
|---|---|
| [Game](examples/multiplayer-game.md) | Live update of game rules and rendering in the browser, keeping game state |
| [HFT](examples/hft-platform.md) | A fast dev loop; long release builds are acceptable if cached |
| [Web store](examples/web-store.md) | Large-team iteration; sub-second rebuilds; patching an API handler without dropping sessions; a shared team cache |
| [Hashiverse](examples/hashiverse.md) | Fast hash and crypto code in dev builds without manual overrides; tests in the default profile; live-patching one node of a running simulation |

## Background

The problem and the state of the art that led to this design.

**Problem.** Slow builds damage the edit-compile-test loop for humans, and are worse for LLM agents
that iterate dozens of times per task.

**State of the art.**
- **Go**: designed for fast compilation (no circular imports, simple type system, export data per
  package). It is the benchmark.
- **Zig**: incremental compilation and its own fast backends; it aims for sub-second rebuilds.
- **Jai / D / Delphi**: famously fast compilers.
- **Rust**: Cranelift backend for debug builds, incremental compilation, parallel front end (in progress).
- **Bazel/Buck2**: content-addressed, hermetic, remote-cached builds at monorepo scale.

**What still hurts.**
- **C++**: textual `#include`, template instantiation in every translation unit; modules are arriving slowly.
- **Rust**: monomorphisation and LLVM optimisation are the dominant costs, and proc macros are opaque
  to caching.
- Macro and compile-time evaluation systems that can run arbitrary code break incremental caching.
- Linking is often the slowest single step (mold and lld help).

## Alternatives considered

- **Cycles between mods**: they would stop mods compiling in parallel as a DAG.
- **Inferring signatures, effects or error sets across mods**: an edit to a body could then
  re-check its dependents.
- **Re-checking generics per instantiation**, as C++ templates: the cost grows with every use.
- **Monomorphising everything in debug builds**, as Rust: it is the dominant build cost.
- **Build scripts and proc macros with I/O**: they are opaque to caching and break hermetic
  builds.
- **Production hot upgrades**: a non-goal; production uses rolling deploys with compiler-checked
  compatibility between versions.
- **Prebuilt artefacts on by default, or from a central registry**: a shared cache is a
  supply-chain risk, so they come only from configured sources, signed and sampled.

## Prior art

- Go: package DAG, export data, fast compiler.
- Zig: incremental compilation, lazy analysis, in-place binary patching.
- Rust: Cranelift backend, incremental compilation, parallel front end; rust-analyzer and Salsa.
- Swift: value witness tables, specialisation.
- OCaml: separate interface files.
- Jai, D, Delphi: fast compilers.
- Bazel, Buck2, sccache, ccache, Turborepo, Nx, Nix binary cache; Gradle daemon.
- Live update: Erlang/OTP hot code loading; Smalltalk and Lisp images; .NET Hot Reload; JVM HotSwap;
  Dart/Flutter stateful hot reload; Live++; Rust `subsecond` (Dioxus).
- `lld`, `mold`.
- perf.rust-lang.org.
