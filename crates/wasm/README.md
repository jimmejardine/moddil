# moddil-wasm

## What it is for

The WebAssembly backend: the Cranelift IR that `moddil-cranelift`'s lowering builds is translated to a
core WebAssembly module by this crate's own emitter, packaged with the runtime and its JavaScript
host, and run in Node or a browser.

## What it does not do

- It does not lower MIR: `moddil-cranelift` does, into a `WasmModule` of this crate.
- It is not the runtime: `moddil-rt-wasm`, which its build script builds.

## Where to start reading

- `compile` and `compile_main` in `src/compile.rs`.
- `src/clif.rs`: a Cranelift function to WebAssembly: its calls, its exceptions and its blocks.
  `src/clif/code.rs`: the code written and the locals its values are in, which the operators
  (`src/clif/numbers.rs`, `src/clif/simd.rs`) add to. `src/clif/frame.rs`: its frame on the
  shadow stack. `src/cfg.rs`: its control flow, structured from the dominator tree.
- `src/module.rs`: the module. `src/package.rs`: the files of a package.
- `src/js/` and `src/host.cjs`: the JavaScript host, a module a subject, joined by `src/js.rs`. `src/run.rs`: a run in Node.

## What must stay true

- A WASM run gives what a native run gives, but where the reference says a pointer's width shows:
  the conformance suite's `wasm` runner.
- Control flow that is not reducible is still translated (`src/cfg.rs`).
- Without Node the tests that need it say so and pass (`host_available` in `src/run.rs`).

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-wasm`
  runs this crate's own tests.
- The browser's tests are the CLI's `tests/web.rs` in `crates/cli`.

## In more detail

The WASM backend. The native lowering
([`moddil_cranelift::backend`](../cranelift/src/backend.rs)) builds Cranelift IR into a `WasmModule`,
which translates each function to core WebAssembly with our own emitter, on `wasm-encoder`
([`specs/compiler.md`](../../specs/compiler.md)). The module runs in Node.

- **One lowering for both backends:** [`module.rs`](src/module.rs) implements
  `cranelift_module::Module`, so the lowering builds into it as it builds into the JIT, and
  each function is translated as it is defined ([`clif.rs`](src/clif.rs)).
- **Values:**
  - each Cranelift value is a wasm local;
  - `i8` and `i16` are kept zero-extended in an `i32`;
  - `i128` is two `i64`s, with what WASM has no instructions for done by the runtime;
  - pointers, `usize` and `isize` are `i32`s (`num.types.2`): the lowering lays memory out for
    wasm32's 32-bit words, so a borrow is 4 bytes, a `&str` or a slice 8 and a `Buf` 12.
- **Stack slots** are a frame on a shadow stack, which grows down. A function's first
  instructions check that the stack has room for its frame: if not, it is a stack overflow
  the runtime records as a trap at the call that ran it (`moddil_wasm_no_room`), or, with no
  such call (an entry's own frame, a task's first), at the start of the first file. The
  lowering says of each function what it returns (`backend::Returns`): one of Moddil code
  throws the trap, a shim the host or the runtime calls returns its status, and one in C's
  convention returns none, so the engine stops the run there.
- **Traps and unwinding are exceptions** ([exnref](https://github.com/WebAssembly/exception-handling)),
  as native code's are (`specs/compiler.md`: Traps in compiled code):
  - two tags of the module's own, a trap's that ends the run and unwinding's, each carrying
    the status;
  - the runtime's `throw` is a `throw`, never a call of the runtime;
  - a `try_call` is its call in a `try_table`, in a `block` the exception leaves with its
    status: a frame's cleanup catches unwinding's tag, a shim both, so an exception never
    reaches JS. The block holds the code the call returns to, as an `if` holds a branch's, and
    the code the exception lands at follows it ([`cfg.rs`](src/cfg.rs));
  - where one lands, the frames left have not given their shadow stack back: the frame takes
    its own back, from its own address, so a function with a handler has a frame of its own.
- **How deep the calls are** is counted by the code, in a block of words the runtime gives
  each shim ([`moddil_rt::frames`](../rt/src/frames.rs)); the module keeps the block's address
  in a word of its data, WASM having no register to pin. A call stores its site there at its
  depth before it counts itself, which is what a trap's call sites are read from (no return
  address can be read here), and a frame an exception lands in writes back the depth it began
  with. The counting is two functions of the program's module (`moddil_count`,
  `moddil_uncount`) that each call calls: inline it made the modules two fifths larger, and
  the engine inlines what is worth it. The runtime is called only for the call too deep.
- **Control flow** is structured from the dominator tree ([`cfg.rs`](src/cfg.rs), after Ramsey's
  "Beyond Relooper"): a `loop` for each loop header, a `block` for each merge node, and each
  branch either the code it goes to or a `br` to the label that leads there. A branch's
  arguments are stored on its edge.
- **The runtime** is `moddil-rt` built for wasm32 ([`moddil-rt-wasm`](../rt-wasm/README.md), by
  [`build.rs`](build.rs)). It shares the module's memory, and its allocator is the heap.
  - A call to it is adapted to its wasm32 signature where the two differ.
  - The host gives `observe` and `log`.
  - It calls the program's task code and drop glue through a shim module (`module::shim`),
    which shares the program's table (the host's), so a task never has a JS frame on its stack.
- **Memory** ([`module.rs`](src/module.rs)), from the bottom:
  - the runtime's static data;
  - the program's scratch: each entry's result and error, the run's record and `i128` results;
  - its data objects at fixed addresses;
  - a 16 MiB shadow stack.
  - The heap grows above all that.
- **The core** ([`core.mjs`](src/js/core.mjs) and the modules beside it, joined into one by
  [`js.rs`](src/js.rs)), an ES module for any JS engine:
  - it instantiates the shim, the runtime and the program, and runs entries and tasks;
  - the host's imports are a function a module (tasks, the OS, the file system, the GPU and the
    window, Web Crypto; what the runtime reports is the core's own), each giving its part of
    the import object;
    what they share (the memory, the OS's and the tasks' state, the modules' exports) is one
    context object;
  - a kernel launch (`gpu.launch.1`) is started and not waited for: it has a set of buffers of
    its own, kept for a later launch once it is given up, and its completion is one more of the
    OS's events, which the scheduler's poll brings to the task waiting;
  - a launch's start copies its parameters, and the memory of each `Vec` in them to a buffer of
    its own (`gpu.memory.2`): it is given that memory beside the parameters, a slice each, so
    it reads no address from their bytes and knows no layout of theirs, and it binds each
    buffer as long as its slice is, so the kernel reads nothing the launch was not given;
  - the test host and the generated glue both use it.
- **Built for the web** ([`package.rs`](src/package.rs)): `moddil build --wasm` writes
  `name.mjs`, `name.wasm`, `moddil-rt.wasm` and `name.html`.
  - `name.mjs` is the glue: the core, the layout, the shim, and `run()`.
  - `run()` fetches the modules beside it in a browser and reads them in Node, then runs `main`
    and gives its exit code; `run({ args })` gives the program its arguments, which a page has
    none of otherwise.
- **Running:** [`host.cjs`](src/host.cjs) runs modules in a worker thread with a deep stack,
  as [`run.rs`](src/run.rs) says over a pipe.
  - A host (`Hosts`) is kept from one program's tests to the next's: its files are written and
    the runtime compiled once, and each program is loaded over the pipe into instances, a memory
    and a table of its own.
  - A run's module is kept (`compile_kept`) with what a run reads beside it (its layout, its
    entries' types, its sites) in the cache of what a compiler made, under the key of the
    program whole, as a native run's object is: the next run of the program as it is lowers
    and generates nothing. `MODDIL_CACHE_CHECKED=off` keeps none.
  - A program with the OS (`main`, or a test that takes root capabilities) has a host of its
    own, and a host the engine stopped a run in runs nothing more: what those leave in the
    process is no other program's to find.
  - Before each entry, the data is restored as it was, so one entry's `const` items aren't
    another's.
  - The exchange (a command a line, a JSON object a line) is described at the top of
    [`host.cjs`](src/host.cjs). The renderer ([`moddil_backend::show`](../backend/src/show.rs))
    shows a value here, from its bytes. `run.rs` says, with the program, which observations are
    shown from their own bytes alone (`Show::in_place`: numbers, and structs, enums, tuples and
    arrays of them), and with a run whether its result is: the host sends those bytes with the
    observation, and a result's with the run's status, having dropped it and counted the
    allocations left, so such a run is one command and one answer. For a value that points
    elsewhere (a `String`, a `Vec`, a borrow) the host waits while its memory is read, a page
    at a time.
  - Results, errors, failed `assert`s' parts, leaks and traps are reported as the JIT runner
    reports them.
  - Node is found on the path, or where `MODDIL_NODE` says.
- **Tasks** (JSPI):
  - Each entry of a module with tasks, and each task, is a promising call.
  - A task handing over the turn suspends in the host's `switch` until its turn comes again.
  - Each task has its own program and runtime shadow stacks (4 MiB and 256 KiB, pooled),
    swapped on each switch, with the program stack's limit (`sp_limit`).
  - JSPI's stacks are made growable, set inside the host, so recursion reaches the
    interpreter's limit in a task too.
  - A module without tasks runs as plain calls, but its imports that wait (the OS, files, the
    GPU) suspend all the same: an engine without JSPI (a Node before 26) runs no module, and
    is reported as too old (`Wasm::OldHost`), not as no host.

## Rules

- **Checked by the conformance suite:** a fourth runner, `Wasm`, runs every file this backend
  compiles and needs its results to equal the interpreter's. The files it does not compile yet
  are those `conformance/2027/skips.toml` lists under `[wasm]`, each with what the backend says
  of it: one it refuses that is not listed fails, and so does a listed one that runs
  ([`moddil-conformance`](../conformance/README.md)). Without Node, the runner and the tests
  that run modules skip, saying so.
- **Every module validates:** the tests check emitted modules with `wasmparser` before they run.
