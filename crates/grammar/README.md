# moddil-grammar

## What it is for

The owner of `reference/grammar/moddil.ebnf`: it parses the grammar's EBNF dialect, checks that the
grammar is LL(k), and generates from it the parser's test corpus and the grammars for other tools
(tree-sitter, Lark, GBNF).

## What it does not do

- It does not parse Moddil for the compiler: `moddil-syntax`'s hand-written parser does. This
  crate's recogniser is only the measure the parser is held to.
- Nothing in the compiler depends on it: it is a tool, run by `python tools/ci.py grammars`.

## Where to start reading

- `check` and `generate` in `src/lib.rs`; `src/main.rs` is the command.
- `src/parse.rs` and `src/expand.rs`: the dialect read, and its flags expanded.
- `src/ll.rs`: the LL(k) check, which also proves the grammar unambiguous.
- `src/treesitter.rs`, `src/lark.rs`, `src/gbnf.rs`: one file a generated grammar.

## What must stay true

- The reference grammar is LL(k) with no conflict (`tests/reference_grammar.rs`).
- The generated files under `reference/grammar/` are what `generate` gives today: `generate --check`
  fails otherwise (`src/main.rs`).

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-grammar`
  runs this crate's own tests.
- `python tools/ci.py grammars`.

## In more detail

The tool that owns [`reference/grammar/moddil.ebnf`](../../reference/grammar/README.md): it checks
the grammar is LL(3) and generates the parser corpus and the grammars other tools use.

```text
cargo run -p moddil-grammar                        # check reference/grammar/moddil.ebnf at k = 3
cargo run -p moddil-grammar -- other.ebnf -k 2     # another file, another k
cargo run --release -p moddil-grammar -- generate  # write the generated files (--check: verify)
```

## Does

- **Parses the EBNF dialect** (`src/parse.rs`), including flags, guards and greedy optionals, and
  the character-level subset of token rules (`src/tokens.rs`)
  ([`reference/grammar/README.md`](../../reference/grammar/README.md)).
- **Expands flags** (`src/expand.rs`): every rule reachable from `file` gets one copy per flag set it
  is used with, and groups and quantifiers become helper rules, so each decision is a choice between
  productions.
- **Checks LL(k)** (`src/ll.rs`), which also proves the grammar unambiguous. Each decision's
  productions are explored as a parser would see them (positions plus a stack of return points,
  following every caller at the end of a rule) and compared token by token up to `k`. It reports
  each conflict with the token sequence and the productions involved, unreachable rules, undefined
  rules and left recursion. The approximations only ever add conflicts, so a pass is a proof.
- **Recognises** (`src/recognise.rs`): a deterministic LL(3) recogniser that chooses productions as
  the hand-written parser must. It is the executable definition of which token sequences the grammar
  accepts.
- **Generates** (`generate`):

  | Module | Writes |
  |---|---|
  | `src/corpus.rs` | `reference/grammar/tests/valid.moddil` (cases that together use every reachable production, judged by the recogniser) and `invalid.moddil` (single-token edits it rejects) |
  | `src/gbnf.rs` | `reference/grammar/generated/moddil.gbnf`, for constrained decoding |
  | `src/lark.rs` | `reference/grammar/generated/moddil.lark`, for Python tooling |
  | `src/treesitter.rs` | `editors/tree-sitter-moddil/grammar.js` (the C scanner beside it is hand-written) |

## Tests and CI

- `tests/reference_grammar.rs`: the checked-in grammar is LL(3), and not LL(1), so a checker that
  accepts everything cannot pass.
- A unit test reads the generated GBNF back and runs every valid case and every sample through an
  Earley recogniser (`src/gbnf_check.rs`).
- `python tools/ci.py grammars` (the `grammars` workflow): the generated files are current
  (`generate --check`), and Lark and tree-sitter accept every valid case and sample
  (`tools/check_grammars.py`).
