# compress

## What it is for

Compression and archives: DEFLATE, gzip, zlib and Zstandard, and the formats tar and zip, all
written in Moddil.

## What it does not do

- It opens no file itself: `src/stream.moddil` reads and writes the `fs` mod's.
- It reads no Zstandard frame that needs a dictionary.

## Where to start reading

- `src/flate.moddil`: DEFLATE, which gzip, zlib and zip use.
- `src/zstd.moddil`: Zstandard.
- `src/tar.moddil` and `src/zip.moddil`: the archives.
- `src/stream.moddil`: files a piece at a time.

## What must stay true

- What is read is not trusted: a stream that ends early, or whose checksum is not its bytes', fails.
- Every reader has a bounded form (`inflate_within`, `decompress_within`), so a small message that
  unpacks to gigabytes is refused.
- An archive's names are checked with `safe_path` before they are a path.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^compress::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
