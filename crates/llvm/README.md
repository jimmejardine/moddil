# moddil-llvm

The LLVM release backend ([`specs/compiler.md`: Backends](../../specs/compiler.md#backends);
[`specs/roadmap.md`](../../specs/roadmap.md): P43). It has no lowering yet. What it has is how
its code will unwind.

- **Frames from an object** ([`src/eh.rs`](src/eh.rs)). LLVM's code leaves by `invoke` and
  `landingpad`, with a personality of ours that nothing calls: for a personality it does not
  know, LLVM writes the Itanium ABI's call-site tables, on Windows too (with the MSVC triple,
  after a function's unwind codes), so there are landing pads and no funclets on every OS.
  `frames` reads, for each function of an object, its range, where its frame is from its
  frame pointer (its canonical frame address and the slot of each callee-saved register its
  prologue saved: from `.eh_frame`'s call frame instructions in an ELF object, from `.xdata`'s
  unwind codes in a COFF one) and its call sites with landing pads; `table` writes them as an
  object whose one symbol is the table [`moddil_rt::landing`](../rt/src/landing.rs) reads,
  each function's address a relocation against its symbol. So a function with a frame is a
  global symbol, and one that keeps no frame pointer is refused. Read: ELF for x86-64 and
  AArch64, COFF for x86-64; not Mach-O.
- **The fixtures** ([`tests/eh/frames.ll`](tests/eh/frames.ll)) are functions as the lowering
  will write them. [`build.rs`](build.rs) compiles them for each machine whose objects are
  read, with the `clang` of the LLVM in `MODDIL_LLVM_DIR` or of the default install; a machine
  without one takes another's objects from `MODDIL_LLVM_FIXTURES`, and with neither the tests
  say they are skipped. [`tests/unwind.rs`](tests/unwind.rs) reads each object, and on x86-64
  links this machine's with its table and throws through it: each cleanup runs with the
  values its frame kept in callee-saved registers (a `double` in `xmm6` under Windows), a
  trap that ends the run runs none, a shim catches either, and the same on a coroutine's
  stack, as a task's code runs. Run on Windows and on Linux.
