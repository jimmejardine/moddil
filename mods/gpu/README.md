# gpu

## What it is for

The names of `core::gpu` a program draws with, and the machine's GPU: the root capability `GpuRoot`.

## What it does not do

- It does not compile a kernel: `crates/gpu` does.
- Images, tiles, the `Gpu` effect and the CPU simulator are the `core` mod's, which this mod names.

## Where to start reading

- `src/lib.moddil`: what is re-exported, and `GpuRoot`.

## What must stay true

- Where there is no GPU, `launch` runs the kernel on the CPU `simulator()`, and the image is the
  same on every such machine.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^gpu::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
- The compiler's side is tested by `conformance/2027/gpu` and the CLI's `gpu` tests.
