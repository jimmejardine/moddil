# alloc

## What it is for

Arenas: `Arena`, a bump allocator that gives its memory back at once, and `Scratch`, an arena reset
after each scope. Both are installed with `with Alloc = …`.

## What it does not do

- It is not the default allocator, which is the runtime's, nor the `Alloc` effect, which is the
  prelude's.

## Where to start reading

- `src/lib.moddil`: `Arena`, its blocks, `reset` and `bounded`; then `Scratch`.

## What must stay true

- What a block allocates is a view of the arena, so nothing outlives it or is used after `reset`
  (`alloc.view.1` in the reference).
- A `bounded` arena has one block and then no room: it never asks for another.
- It declares `unsafe`: every `unsafe` block says why it holds.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^alloc::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
