# moddil-num

## What it is for

Moddil's numbers as functions of their bits, which the compiler, the interpreter and the runtime
each call, so that they agree: the conversions between number types (`num.convert.1`), how a
number is written and read, the float functions, and the 16-bit floats.

## What it does not do

- It has no runtime in it, no state, and only `moddil-cast` of the workspace below it: `moddil-rt`
  gives these functions to compiled code, and `moddil-mir` to the compiler and the interpreter.
- It does not know the compiler's type of a number (`Num`, `moddil-sema`'s): a number type is a
  code here, 0 for `int` (an `i64`, its bits in the low 64), then `NUMS`' from 1.

## Where to start reading

- `src/lib.rs`: `NUMS`, the types by their codes; `convert`; `text`.
- `src/half.rs`: `f16` and `bf16`.

## What must stay true

- Every platform and runner gives the same bits: the float functions are `libm`'s, in Rust, not
  the platform's.
- A type keeps its code: compiled code has it written in, and a built program is linked with a
  runtime that reads it.

## How to check a change

- `cargo nextest run -p moddil-num` runs this crate's tests.
- `python tools/ci.py quick numbers text moddil-num` runs the conformance areas that reach it.
