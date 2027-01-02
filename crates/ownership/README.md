# moddil-ownership

## What it is for

The checks of a program's bodies that are made on the MIR: that what was moved is not used again,
that borrows do not conflict or outlive what they borrow, that a linear value is consumed, and that
a call gives no type without a size, and no length, that the body it calls cannot take.

## What it does not do

- It builds no MIR and changes none: `moddil-mir` does, and a runner needs nothing that is found
  here.
- It does not decide which borrows a signature lets a result or an argument hold: `moddil-sema`
  reads that (`held.rs`, and `Permits` in `permits.rs`), and this crate holds each body to it.
- It does not find the checks that cannot pass: the facts of `moddil-mir`'s removal of proved checks
  do (`certain_checks`), and `diagnostics` only reports them with its own.

## Where to start reading

- `diagnostics` and `has_errors` in `src/lib.rs`: what the front end and these checks find in a
  program.
- `src/borrowck.rs`: moves and loans, followed through a body from block to block. What it asks is
  in `src/borrowck/`: `src/borrowck/facts.rs` (what each loan is of, and what a value may hold),
  `src/borrowck/calls.rs` (what a call keeps and gives back), `src/borrowck/keeping.rs` (what a
  place comes to keep), `src/borrowck/leaving.rs` (what may leave the body),
  `src/borrowck/memory.rs` (where an allocator's memory goes) and `src/borrowck/escapes.rs`.
- `src/linear.rs`: values that must be consumed.
- `src/sized.rs` and `src/lengths.rs`: the types and the lengths a call gives.

## What must stay true

- The checker follows cleanup code from each point unwinding can begin at, as it does any other
  code (`src/borrowck/unwind.rs`): cleanup code uses only what holds a value there
  (`conformance/2027/statements/defer-unwind-errors.moddil`).
- What it accepts and refuses is `conformance/2027/borrows`, `conformance/2027/ownership` and
  `conformance/2027/linear`.
- The prelude's own bodies pass: a program's diagnostics leave them out, so a test of this crate
  checks them (`the_prelude_passes_the_ownership_checks` in `src/tests.rs`).
- A body is checked alone: what a call does is read from the signature of what it calls.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p
  moddil-ownership` runs this crate's own tests.
