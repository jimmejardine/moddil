# moddil-lsp

## What it is for

The Moddil language server (`moddil lsp`): diagnostics as you type, hover, go to definition, inlay
hints, completion and formatting, over the same queries `moddil check` uses.

## What it does not do

- It has no analysis of its own: every answer is a query of `moddil-sema`.
- It is not an editor's extension: those are under `editors/`.

## Where to start reading

- `Analysis` in `src/lib.rs`: answers by file and byte offset. It is the testable part.
- `src/query.rs`: hover, definition and hints.
- `src/complete.rs`: completion.
- `src/server.rs`: `run`, the protocol over standard input and output.
- `src/text.rs`: UTF-16 positions to byte offsets and back.

## What must stay true

- An edit recomputes only what depends on it (`tests/analysis.rs`).
- A program is checked in every setting its text asks for as it is now, not as it was when the
  program was read (`a_condition_added_while_editing_is_checked_in_each_configuration`).
- An open file's text is its editor's until it is closed, whatever is read from the disk again
  (`an_open_file_keeps_its_text_when_its_program_is_read_again`).
- Positions are converted at the edge: inside, everything is a byte offset (`src/text.rs`).
- The server answers the protocol's requests in order (`tests/server.rs`).

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-lsp` runs
  this crate's own tests.

## In more detail

The Moddil language server (`moddil lsp`, `toolchain.md`: Editor support): live diagnostics,
hover, go to definition, inlay hints (inferred types, parameter names, and the calls that
suspend or spawn), completion, and formatting.

- `Analysis` answers by file and byte offset, over the same salsa queries `moddil check` uses,
  so an edit recomputes only what depends on it. It is the testable part.
- `run` speaks LSP over standard input and output (`lsp-server`), converting between its
  UTF-16 positions and byte offsets.
