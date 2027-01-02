# moddil-cli

## What it is for

The `moddil` command: it checks programs, runs them and their tests, builds them into executables,
libraries and wheels, formats and documents them, and starts the language server.

## What it does not do

- It decides nothing about the language: each command calls the crate that does the work, and
  reports.
- `python tools/ci.py quick` does not run this crate's tests: run the ones a change reaches by name.

## Where to start reading

- `src/main.rs`: the commands and their options.
- `src/program.rs`: a program loaded and checked, which every command begins with.
- `src/run.rs`, `src/test.rs`, `src/build.rs`, `src/link.rs`: the commands.
- `src/cache.rs` and `src/cache_process.rs`: the caches, and the process that keeps a compiler warm.
- `src/report.rs`: diagnostics as the user sees them.

## What must stay true

- Exit codes are `specs/lifecycle.md`'s: 70 after a trap (`src/run.rs`).
- A command gives the same result on every runner it offers (`tests/cli/`, `tests/stdio.rs`).
- Each mod, example and tour project checks, tests and builds (`tests/projects.rs`).

## How to check a change

- `cargo nextest run -p moddil-cli -E 'test(<name>)'` for the tests a change reaches; the whole of it is
  `python tools/ci.py test`.

## In more detail

The **`moddil` command**: one tool for building, testing, formatting and everything else
([`specs/toolchain.md`](../../specs/toolchain.md)).

```text
moddil check file.moddil           # report errors (exit 1 if any)
moddil contracts dir               # record its components' contracts in contracts/*.json
moddil fetch dir                   # fetch the C sources its [[c]] parts pin, into the cache
moddil lock dir                    # record each mod's capabilities and C code in moddil.lock
moddil audit dir                   # list them; fail on a new capability or C code since the lock
moddil doc dir [-o out]            # its API pages, a Markdown file a module (target/doc)
moddil explain file.moddil [item]  # what its derives, wrappers and tagged literals expand to
moddil --timings check dir         # and how long it took, and what the cache of checked mods gave
moddil cache start|stop|status    # a process that keeps checked programs, which check, run, build and test ask
moddil cache show                  # what the per-user cache holds: entries, size, age
moddil cache clean [checked|src|c] [--older-than DAYS]  # remove it, or parts of it
moddil perf checks file.moddil [fn] # the checks left in its compiled functions, and why each
moddil run file.moddil             # run `fn main()` natively and print its result (70 on a trap)
moddil test file.moddil            # run the file's `test` items natively, checking `// =>` values
moddil run --interp file.moddil    # the same on the MIR interpreter (and `test --interp`)
moddil run --topology local dir    # its components as topology.toml's `local` says
moddil build file.moddil [-o out]  # an executable: `main`'s exit code, 70 on a trap
moddil build --release file.moddil # optimised by LLVM; linked with lld (or mold)
moddil build --release --backend cranelift file.moddil  # Cranelift's code, with line tables
moddil build --target native file  # for this machine's own processor, not its target's baseline
moddil build --wasm file.moddil    # name.mjs, name.wasm, moddil-rt.wasm, name.html
moddil build --lib dir             # a mod's `#[export]` functions: a shared library and name.h
moddil build --lib --static dir    # the same as a static library, with name.link for the link
moddil build --wheel dir           # its `#[export(python)]` ones: a Python module, stubs, a wheel
moddil fmt [paths]                 # rewrite .moddil files in canonical format (moddil-fmt)
moddil fmt --check [paths]         # list the files that are not, and fail if any are
moddil lsp                         # the language server, on standard input and output
moddil run --wasm file.moddil      # `main` as WebAssembly, in Node (and `test --wasm`)
```

- **Native by default.** Native code compiles every checked program; one it could not would be
  reported as a bug in moddil (it once ran on the MIR interpreter instead). The native tests run
  in a process of their own ([`test/child.rs`](src/test/child.rs)), which checks the program
  once and compiles the tests together; if compiled code crashes it, the tests it was running
  are run again alone, so the crash fails one test, reported as a bug in the backend.
- **A value that broke a property is tried again.** What `prop` drew it with is kept beside the
  project's manifest (`moddil.failures`, [`test/failures.rs`](src/test/failures.rs)), and is told
  to the next run's properties with `--cases`, as numbers each runtime gives them
  (`test.property.5`, `test.property.6`).
- **A module a job** under `src/`: `main.rs` is the commands and their dispatch,
  `program.rs` reads and checks a program, `report.rs` shows diagnostics and how a run stopped
  (the same for every runtime), and `run`, `test`, `build`, `topology`, `lock`, `contracts`,
  `explain`, `perf` and `doc` are a command each.
- **A mod checked before is not checked again** (`moddil_check::cache`): what
  checking a mod's bodies found is kept in `checked/` of the per-user cache (`MODDIL_CACHE`,
  or the platform's), in one SQLite database a compiler (the file it runs from: a compiler
  built again starts another), under a hash of the target, the
  mod's manifest settings and files (their texts and module paths, not where they are) and
  the keys of the mods it depends on. So every command that checks a program (`check`, `run`,
  `build`, `test`), in any worktree, checks only the mods that changed and those that depend
  on them, and shows what was kept for the rest. Only a program checked whole, with no
  errors, leaves entries (its warnings); the items and the effects of every mod are still
  collected and settled each time. An entry nothing read for 14 days is removed, and
  the database of a compiler no command ran for 3 days, and those used longest ago while they
  come to more than 8 GiB (looked for once a day, and by the first
  command of a compiler built again). A program checked before as it is now (every
  mod of it, with no errors) is kept whole beside them, its items, effects and diagnostics:
  the next command on it collects and checks nothing, and checks the functions it runs as
  it reaches them (the last four states of a project are kept). The mods a program's own
  depends on are kept the same way, as they are collected (their items, their effects, their
  derived source): a program that changed is collected on top of them, from the files of its
  own mod alone (`MODDIL_LAYERS=off` collects every mod together, as a program is whose own
  mod has what only that finds). The objects `moddil build` generates
  are kept the same way, under the program whole and the build's options (debug or release,
  the backend and its LLVM, the threads): a second build of the program as it is links them,
  and `--timings` says whether the code was generated or the cache's, and how long the link
  took. The code `moddil run` and each worker of `moddil test` generate is kept too, as an
  object the next run of the program as it is loads in place of generating it (on x86-64
  Windows and Linux; `--timings` says which it was, and how long it took). It is kept a mod
  at a time, so a run after a change generates the code of the mods whose code changed and
  reads the rest: `--timings` names the mods whose code was generated and those whose code
  was read, with how many functions each way (`timings: the code of 1 mod (greet: 8
  functions) generated, of 3 mods (moddil.com/cli, moddil.com/runtime, the prelude: 125
  functions) from the cache`; a test's workers say it each). A debug `moddil build` keeps
  and links the same objects a mod, and says the same; so does a release build by LLVM,
  whose objects are its own. The C functions
  a program reaches are kept with them (which mods' C code `run` and `test` load and `build`
  links, and whether it runs as WebAssembly): finding them walks all the program reaches, which a
  program that did not change is spared. A method a derive function's template
  makes for another mod's type is checked every time, and a mod with a warning in a method
  made from a template has no entry. `MODDIL_CACHE_CHECKED=off` reads and writes none, and a program of one
  file has none. `--timings` (before the command) shows on standard error how long reading
  and checking took, how many mods the cache gave, and which were checked with why each was
  (a module of it changed, a mod it depends on did, this compiler never checked it).
- **`cache show`** lists what the per-user cache holds, a line a part (`checked`, the checked
  mods; `src`, the fetched sources; `c`, the built C code) and under it a line a mod: how many entries (for the checked mods, how many mods of how many
  compilers, and how much of it is the mods, the programs kept whole and the built code), how large, how long since the one read longest ago was. **`cache clean [parts] [--older-than DAYS]`** removes the entries of the
  parts named (all, by default), or of those the ones nothing read for that long; nothing else in the
  directory is touched ([`src/cache.rs`](src/cache.rs)).
- **Built C code is kept in `c/`** of the per-user cache (`moddil_ffi::build`), an entry what
  it was made of: a part moddil compiles by the text of its sources and of every header they
  include, wherever the mod is; a CMake project in a fetched source by the archive's SHA-256;
  one in a directory of the mod's by where that is, and its files' sizes and times. Once a
  day a command that checked something removes the entries nothing read for 14 days, those
  read longest ago while the rest come to more than 4 GiB, what a build that was stopped
  left, and the fetched sources that no entry left is of and nothing read for as long
  (`moddil_ffi::sweep`).
- **The cache process** ([`src/cache_process.rs`](src/cache_process.rs)) keeps the programs it checked, in the
  database each was checked in: `moddil cache start` starts one, `moddil cache stop` ends
  it, `moddil cache status` says whether one runs, and it ends by itself after 30 minutes
  without a command, or when the `moddil` it was started from is written again. None runs
  unless started. `moddil check` asks one that runs (and checks by itself with
  `MODDIL_CACHE_DAEMON=off`, or a program the cache process cannot read): the cache process reads the program's
  files again, gives those that differ their new text, and answers with what the command
  would have shown. A command reaches it over a named pipe (Windows) or a Unix socket, named
  for the user, the compiler and the cache directory.
  - `run`, `build` and `test` ask it too, for a program the cache of checked mods does not
    have whole as it is now (`moddil_check::cache::checks_anew`; an unchanged program, and
    a command with no cache process, pay nothing). It checks, and on a program with no errors
    also finds the C functions the program reaches for this machine or for WebAssembly; both
    are then rows of the cache, which the command reads as it reads any program checked
    before. So the command shows the warnings, generates the code, and loads, runs or links
    the program itself: its input and output, arguments, environment, directory and exit code
    are its own. Errors are shown as the cache process gave them, the command's own text.
    `--timings` says `checked by the cache process`.
  - Rows and not bytes over the pipe: the command reads the same rows by the same code
    whether a cache process wrote them or an earlier command did, and the processes
    `moddil test` runs its tests in, which ask nothing, find them there too.
  - No command starts a cache process.
- **`build`** links the program's object with the runtime library `moddil-rt-main`
  ([`link.rs`](src/link.rs)): with MSVC's `link.exe` on Windows, the system's `cc` elsewhere. The
  library is found beside the `moddil` executable (`cargo build -p moddil-rt-main` puts it
  there), or where `MODDIL_RT_LIB` says. The object is a file while the link runs, beside the
  output under a name no file there has (`app.exe.0.obj`), and is removed however the link ends.
- **`build --target`** names what is built for: `os-arch` (`linux-x86_64`, `windows-x86_64`,
  `macos-aarch64`), by default the machine `moddil` runs on, and the only one yet: another's
  runtime library, C library and linker are not here, and it is refused before anything is
  compiled. The code is for the target's baseline processor (x86-64-v2; ARMv8.0, or an Apple M1
  on macOS), whatever the building machine has, so the program runs on every machine of its
  target. `+native` after the name, or `native` alone, is the building machine's own processor
  instead: every feature it has, in the Moddil code and in the C sources `moddil` compiles
  (GCC's and clang's `-march=native`; MSVC has no such flag, and a CMake part keeps its own).
  `run` and `test` compile in process, always for the machine's own. The target is one
  description ([`moddil_layout::TargetSpec`](../layout/src/target.rs)) that the lowering, the C
  compiler ([`moddil-ffi`](../ffi/src/build.rs)) and [`link.rs`](src/link.rs) read: its triple,
  linker and file names are the description's, not `moddil`'s own build's.
- **`build --release`** is LLVM's code ([`moddil-llvm`](../llvm/README.md)), where an LLVM 22
  is installed (in the directory `MODDIL_LLVM_DIR` names, or where LLVM installs itself);
  with none, or where its lowering does not compile something the program reaches, the build
  fails and says so: it is never Cranelift's unless asked. `--backend cranelift` builds
  Cranelift's whatever is installed, so the two can be compared. It links
  with the Rust toolchain's `rust-lld`, found in the sysroot and under the host `rustc --print
  sysroot --print host-tuple` names (or with `mold`, where it is installed). Cranelift's code
  has DWARF line tables, split into `name.debug` on Linux (`name` is the executable's whole
  file name); LLVM's has none yet, and on Windows there are none.
- **`build --wasm`** writes the files that run the program in a browser or in Node
  ([`moddil-wasm`](../wasm/README.md)): `node name.mjs`, or serve the directory over HTTP and
  open `name.html`. The tests run the page in headless Chrome, found as `MODDIL_CHROME`, on the
  path or in its usual place.

Diagnostics are rendered in the rustc style with `ariadne`; `--format json` comes later.

## Rules

- **A closed command set**, the same everywhere; third-party tools are pinned mods run with
  `moddil tool <name>` ([`specs/toolchain.md`](../../specs/toolchain.md)).
- **Diagnostics** in the rustc and Elm style for people, structured for agents
  ([`specs/agent-interface.md`](../../specs/agent-interface.md)).
