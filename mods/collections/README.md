# collections

## What it is for

Collections beyond the prelude's: `Map` and `Set`, `Deque`, `RingBuffer`, `BinaryHeap`, `EnumSet`,
sorted and insertion-ordered maps and sets, `Interner`, and the persistent collections; and
`Split`, by which the entries of a hash map or a tree are taken by tasks that run together.

## What it does not do

- `Vec`, `String` and the hash maps are not here: they are the prelude's and the `core` mod's.

## Where to start reading

- `src/lib.moddil`: what the mod offers, and `Map` and `Set`.
- `src/tree.moddil` and `src/persistent_tree.moddil`: the sorted ones.
- `src/persistent_map.moddil`, `src/persistent_vec.moddil` and `src/persistent_list.moddil`: those
  whose updates leave the old one as it was.
- `src/split.moddil`: `Split`, which each walk over a hash map or a tree implements beside itself.

## What must stay true

- An update of a persistent collection never changes the one it was made from
  (`tests/src/persistent.moddil`).
- A `try_` form that fails with `OutOfMemory` leaves the collection holding what it held
  (`tests/src/no_room.moddil`).
- The halves a walk is split into give what it would have, in its order, each item once
  (`tests/src/split.moddil`).

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^collections::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
