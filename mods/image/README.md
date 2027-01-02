# image

## What it is for

Pictures: `Pixels` in memory, read from and written as PNG and JPEG, all in Moddil.

## What it does not do

- It needs no GPU, and draws nothing: a `gpu::Image` is made from a `Pixels` and into one.
- It keeps 8 bits a channel: a PNG of 16 is read as its high bytes.

## Where to start reading

- `src/lib.moddil`: `Pixels`.
- `src/png.moddil` and `src/jpeg.moddil`: the formats.

## What must stay true

- What is read is not trusted: a file that ends early or is not its format's fails, and one of more
  pixels than `decode_within` allows is refused before room is made for it.
- A JPEG is decoded in integer arithmetic, so its pixels are the same to the bit on every target.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^image::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
- The pictures the tests read are made by the scripts in `tests/gen`.
