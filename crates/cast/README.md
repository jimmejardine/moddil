# moddil-cast

## What it is for

Conversions between number types that say, where they are written, what becomes of a value that
does not fit: `n.fit::<u32>()` panics, `n.low::<u32>()` keeps the low bits,
`nearest_f32(x)` rounds, and `whole::<u64>(x)` cuts the fraction of a float. An `as` says neither, and drops bits and signs unseen.

## What it does not do

- It does not convert where nothing can be lost (`u64::from(n)`), or between a signed type and
  the unsigned one of its width (`n.cast_signed()`, `n.cast_unsigned()`): the standard library's
  say what they do.
- It does not report an error: a number that comes from a program, which may be any, is given to
  `T::try_from`, and the error is the caller's.

## Where to start reading

- `Fit`: for a count, an index or an offset the compiler made.
- `Low`: for a value's bits, and for a word of the runtime's ABI.

## What must stay true

- The workspace's crates have no `as` that can drop bits or a sign: the lints
  `cast_possible_truncation`, `cast_possible_wrap` and `cast_sign_loss` are on for all of them
  (`Cargo.toml`), and only this crate turns them off, for each `as` it is made of.
- It depends on no crate, and is built for WebAssembly with the runtime.

## How to check a change

- `cargo nextest run -p moddil-cast`.
