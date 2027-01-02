# Environment variables

The environment variables `moddil` reads, and the programs it builds. One set to nothing is as one
that is not set.

This page is made from [`crates/env`](../../crates/env/README.md), which names each variable and reads
it: `cargo run -p moddil-env` writes it.

## For running `moddil` and its programs

- **`MODDIL_CACHE`**: The directory of the per-user cache: fetched sources, built C code, checked mods and
  compiled code. Without it: `%LOCALAPPDATA%\moddil\cache` on Windows,
  `$XDG_CACHE_HOME/moddil` or `~/.cache/moddil` elsewhere.
- **`MODDIL_CACHE_CHECKED`**: `off`: nothing checked or compiled is read from the cache or kept in it.
- **`MODDIL_CACHE_DAEMON`**: `off`: no command asks the cache process: each checks the program itself.
- **`MODDIL_CACHE_DAEMON_IDLE`**: How many seconds the cache process waits for work before it ends.
- **`MODDIL_LLVM_DIR`**: The directory LLVM is installed in, for release builds, looked in before the usual
  places. `none`: no LLVM is used, though one is installed.
- **`MODDIL_NODE`**: The Node that runs WebAssembly, in place of the `node` on the path.
- **`MODDIL_PYTHON`**: The Python a wheel is built for, looked for before `python3` and `python`.
- **`MODDIL_RT_LIB`**: The runtime library built programs are linked with, in place of the one beside the
  `moddil` executable.
- **`MODDIL_FILE_IO`**: `threads`: file reads, writes and syncs are done by threads, not by the operating
  system's own completions (`io_uring`, I/O completion ports). A built program reads it
  too.
- **`MODDIL_NET_IO`**: `epoll`: connections wait for readiness on Linux, and not for `io_uring`'s completions. A
  built program reads it too.

## For finding faults in `moddil`

- **`MODDIL_CODE_PARTS`**: `off`: a program's code is compiled and kept as one object, not an object a mod.
- **`MODDIL_LAYERS`**: `off`: a program is collected whole, not over the collected mods beneath it.
- **`MODDIL_LLVM_IR`**: Set to anything: the LLVM IR of each module is written to standard error before LLVM
  optimises it.
- **`MODDIL_VERIFY_ELIDED`**: Set to anything, for a debug build of moddil: the checks the compiler proves are kept in
  the code, so a run traps where a proof was wrong.

## For `moddil`'s own tests and tools

- **`MODDIL_CHROME`**: The Chrome, Chromium or Edge the browser tests run, looked for before the usual places.
- **`MODDIL_EDITS`**: How many random edits of the grammar's corpus the parser is tried on.
- **`MODDIL_SEED`**: The seed those edits are made from.
- **`MODDIL_STRESS_SEEDS`**: How many seeds each stress test runs with.
- **`MODDIL_STRESS_TREES`**: How many random trees of tasks the stress tests run.
- **`MODDIL_STRESS_RACE`**: Set by a stress test for the process it starts, which is the one that races.
- **`MODDIL_TEST_CONSOLE`**: Set by the test of a console for the process it starts, which has the console.
- **`MODDIL_TEST_PANIC`**: Set by the test of what a panic of moddil's own looks like for the `moddil` it starts,
  which then panics.
- **`MODDIL_TEST_TRUST`**: Set by a test of what the cache trusts for the process it starts: the cache's directory.
- **`MODDIL_RT_FILES_CHILD`**: Set by a test of the runtime's files for the process it starts.
- **`MODDIL_LLVM_FIXTURES`**: A directory with the unwinder's fixtures as another machine compiled them, for a machine
  without a `clang`.
- **`MODDIL_LLVM_OBJECTS`**: Set by the build script of the LLVM backend for its tests: where the unwinder's fixtures
  are.
- **`MODDIL_LLVM_REQUIRED`**: Set to anything where LLVM is to be found, as on the runners CI installs it on: a test
  fails if it is not, or if the unwinder's fixtures were not built.
- **`MODDIL_STDOUT_LINES`**: Set by moddil for the Node it starts: what the program writes to standard output comes
  at each line, as for a terminal.
- **`MODDIL_WSL_DISTRO`**: The WSL distribution `tools/ci.py --wsl` runs the checks in.
