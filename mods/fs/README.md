# fs

## What it is for

The file system as an effect, `Fs`: files read and written, directories, metadata and links.

## What it does not do

- It does not reach the OS's files itself: the root capability `FsRoot`, in `mods/runtime`, handles
  `Fs`.
- It does not simulate a disk's faults: `SimDisk` in `mods/sim` does.

## Where to start reading

- `src/lib.moddil`: the `Fs` effect and the functions over it.
- `src/file.moddil`: `File` and `Writer`.
- `src/narrow.moddil`: `Narrowed`, a handler kept to a directory, or to reading.
- `src/mem.moddil`: `MemFs`, a file system in memory.

## What must stay true

- A `Writer` is linear: it is closed or aborted on every path.
- A narrowed handler leads nowhere outside its directory, through a symbolic link either
  (`os.file.root.1` in the reference).
- `MemFs` behaves as the OS's does, so that a test over it means something.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^fs::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
