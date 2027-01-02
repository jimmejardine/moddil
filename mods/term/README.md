# term

## What it is for

A terminal (`Tty`, and `Terminal`, a session over one), a screen of cells (`Buffer`), and a
declarative text UI over them (`ui`).

## What it does not do

- It does not open the OS's terminal unasked: the root capability `TermRoot` does.

## Where to start reading

- `src/lib.moddil`: `Tty` and `Terminal`.
- `src/key.moddil`: input decoded into events.
- `src/buffer.moddil` and `src/style.moddil`: cells, and the styles written.
- `src/ui.moddil`: `Element`s, their layout, and `run`.
- `src/os.moddil` and `src/mem.moddil`: the two terminals, `OsTty` and `MemTty`.

## What must stay true

- Dropping a `Terminal` puts the terminal back as it was, when the code using it fails too.
- Only the cells that changed since the last frame are written.
- `src/widths.moddil` is generated, by `tools/width_data.py`: it is not edited.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^term::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
