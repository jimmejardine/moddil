# moddil-py

## What it is for

Python bindings for a Moddil mod (`moddil build --wheel`): from its `#[export(python)]` functions
and structs, three generated texts: Moddil shims, C glue against CPython's stable ABI, and `.pyi`
stubs.

## What it does not do

- It builds nothing: the CLI compiles the texts and makes the wheel (`crates/moddil/src/wheel.rs`).
- It does not embed Python in a Moddil program: the bindings go one way.

## Where to start reading

- `generate` in `src/lib.rs`, and the shims it writes.
- `src/glue.rs`: the C.
- `src/pyi.rs`: the stubs.

## What must stay true

- A `fail` becomes a Python exception and a trap another: a status of 0, 1 or 2 from every shim
  (`src/lib.rs`).
- A type that does not cross is refused by name, with every other such problem, and nothing is
  written (`src/tests.rs`, which keeps the three texts of a small mod).
- An instance that a trapped call could have changed is given up, so Python never sees a value its
  refinements or invariants do not hold of (`call_body` in `src/glue.rs`, `ffi.python.2`).
- A wheel built from the texts imports and runs: `crates/moddil/tests/python.rs`.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-py` runs
  this crate's own tests.
- `cargo nextest run -p moddil --test python` builds a wheel, installs it and runs it, where there is a
  Python.

## In more detail

Python bindings for a Moddil mod (`moddil build --wheel`, `reference/2027/interop.md`): from
its `#[export(python)]` functions and structs, three generated texts. Those of a module inside
the mod are in a Python submodule of the same path.

- **Moddil shims**, a mod of their own over the user's: an `#[export(status)]` C function for
  each Python function, method, property and value conversion, taking C pieces (scalars,
  pointers and lengths, handles: a `Box`'s raw pointer) and giving a status (0 ok, 1 a `fail`
  error, 2 a trap) with its results through out-parameters.
- **C glue** over them, against CPython's stable ABI (3.11): the module, its functions, its
  classes, its exceptions, and the conversions between Python values and C pieces (any
  C-contiguous buffer of the right format crosses without a copy).
- **`.pyi` stubs**, the module's types for editors and type checkers.
