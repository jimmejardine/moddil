# reflect

## What it is for

A type's description at run time, for a type that asks for it: `#[derive(Reflect)]` and
`#[derive(ReflectMut)]`.

## What it does not do

- It tells nothing of a type that does not derive it.
- It is not what a derive reads when compiling: that is the language's (`comptime` in the
  reference).

## Where to start reading

- `src/lib.moddil`: `TypeInfo`, `Visit`, and the two derives, templates.

## What must stay true

- Only what any code may see is reflected: a struct's `pub` fields, and an enum's variants'.
- Values are written only through `ReflectMut`.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^reflect::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
