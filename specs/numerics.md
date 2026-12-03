# Numerics and Data

Units of measure are in [`units.md`](units.md).

## Summary

| Rule | One line |
|---|---|
| **Overflow traps** | In every build, as in Swift, with no opt-out per build, mod or block. Wrapping is explicit: `+%`, `-%`, `*%` or `Wrapping<T>`. |
| **`int` for lengths and indices** | A signed 64-bit `int` on every target; `len - 1` on an empty list is `-1`, not 2^64−1. |
| **Exact literals** | A literal is an exact number until it is used, then checked to fit: `300` into a `u8` is a compile error; `0.10` into a decimal is exact. |
| **Lossless widening only** | `i32 → i64` and `f32 → f64` are implicit; anything that can lose information is an explicit, named conversion. No `as`. |
| **Strict IEEE floats** | `f16`, `bf16`, `f32`, `f64`; IEEE comparisons, `total_cmp` for sorting, a `Finite` refinement that is totally ordered. |
| **Decimals for money** | `Fixed<S>`, an i64 scaled by 10^S with the scale in the type, and `BigDecimal`, in `moddil/decimal`. Rounding is always stated; money is `Fixed<4>[USD]`. |
| **SIMD in the core** | `Simd<T, N>` and masks are core primitives; tensors are a mod. |
| **Layout under control** | Field reordering unless `#[repr(C)]`; packed structs and bitfields; endian types (`u32be`); a comptime struct-of-arrays container. |

## Problem

- **Silent overflow**: C's signed overflow is undefined behaviour; Rust wraps in release builds;
  most languages' integers silently produce wrong answers.
- **Unsigned indices**: in Rust and C++, `len - 1` on an empty collection wraps to a huge number.
- **Lossy implicit conversions**: C silently truncates and changes sign.
- **Float literal surprises**: `0.1` is not 0.1; money stored in floats loses cents.
- **NaN breaks ordering**: in Rust, `f64` can't be sorted with `sort()`.
- **Layout**: performance code needs struct-of-arrays, packed wire formats and explicit endianness.

## State of the art

| Topic | Approaches |
|---|---|
| **Overflow** | **Swift** traps in every build (`&+` wraps). **Rust** traps in debug and wraps in release. **Zig** traps in safe modes (`+%` wraps). **Carbon** plans to trap. **C/C++**: signed overflow is undefined. |
| **Literals** | **Go**'s untyped constants are exact (arbitrary precision) until used; **Zig** has `comptime_int` and `comptime_float`; **Rust** types literals immediately. |
| **Conversions** | **Rust**: none implicit (`as` truncates silently). **C#, Zig, Kotlin**: implicit lossless widening. **C**: implicit and lossy. |
| **Index type** | **Rust, C++**: unsigned `usize`. **Swift, Go, Carbon, Java**: signed `Int`. |
| **Float ordering** | IEEE 754 defines a `totalOrder` predicate; Rust exposes it as `total_cmp`. |
| **Decimals** | **C#** `decimal` (128-bit); **Java** `BigDecimal`; IEEE 754-2008 decimal128; scaled integers (fixed point) in trading systems. |
| **Layout** | **Zig** `MultiArrayList`; **Jai** built-in SoA; Rust `#[repr(C)]`, `#[repr(packed)]`. |

## Specification

### Integer types

- `i8`–`i128` and `u8`–`u128`.
- **`int` is i64 on every target**. It is the type of lengths, indices and counts, and the default
  for an integer literal with no other constraint.
- `usize` and `isize` exist only for FFI and memory-level code (allocators, pointer arithmetic in
  `unsafe`; C's `size_t` and `ptrdiff_t`). They are as wide as a pointer: 32 bits on wasm32, 64 on
  the native targets. Their implicit widenings are only those that hold at any width (`u32` to
  `usize`, `usize` to `u64`), and a literal of one must fit 32 bits, so code that compiles for one
  target compiles for the others. A lint flags them in cross-target code ([`determinism.md`: Sources of nondeterminism](determinism.md#sources-of-nondeterminism)).
- **Arbitrary widths** such as `u3` and `i24`, as in Zig ([`freestanding.md`: Hardware access](freestanding.md#hardware-access)).
  They give exact ranges as types (a `u3` holds 0 to 7 and traps beyond it) and bit-packed
  registers, packets and compact state without hand-written masks:
  - an odd width is **stored in the next standard size** (`u3` in a byte, `i24` in four), and
    packed to its bits only in a `#[repr(packed)]` struct, so a typo never changes a layout
    silently;
  - each width is its own type, so a `u9` written for a `u8` is a type error where it meets one;
  - a lint flags an odd width as a field of a struct that is not packed, where it is more likely
    a typo; a local, a parameter or a result of one is a range type, meant.

### Overflow traps

- `+`, `-`, `*`, negation and shifts **trap on overflow in every build**: debug, release and
  every target behave the same. A trap is class 3 in [`error-handling.md`: Three outcome classes](error-handling.md#three-outcome-classes)
  (it terminates the task or process with a trace).
- Negating `MIN` traps; a shift amount equal to or larger than the width traps.
- **Wrapping is explicit**, for hashes, checksums, crypto and sequence numbers:

  ```rust
  let h = h *% 0x100000001b3 ^ byte;         // wrapping operators
  let seq: Wrapping<u32> = last + 1;          // or a wrapping type: every operation wraps
  let n = a.checked_add(b)?;                  // Option, for "might not fit" logic
  let v = level.saturating_sub(drain);
  ```

- **Cost**: typically 1–5% in integer-heavy code before optimisation. Checks are removed where
  range analysis or refinements prove that overflow can't happen (loop counters bounded by a
  length, values of `type Percent = u8 where self <= 100`).
- **No opt-out:** overflow checks are never turned off, not per build, per mod or per
  block; there is no `unchecked` region. The only exits are:
  - explicit wrapping (`+%`, `Wrapping<T>`), where wrapping is the intended meaning;
  - checks the compiler removes because it can prove they never fire: range analysis, refinements,
    or a `requires` or `assert` stating the range before a loop.

  So `+` means the same thing in every file. Overflow is not undefined behaviour even inside
  `unsafe` ([`unsafe.md`: The closed list of undefined behaviour](unsafe.md#the-closed-list-of-undefined-behaviour)).
  `moddil perf checks` reports the checks that remain
  ([`performance.md`: Checks and their elision](performance.md#checks-and-their-elision)).

### Indices and lengths are signed

```rust
let last = xs.len() - 1;       // -1 when xs is empty: an ordinary number
xs[last];                      // traps: index -1 out of bounds (not 18446744073709551615)
for i in (0..xs.len()).rev() { … }
```

- Negative or too-large indices are out of bounds, which is a trap (class 3).
- `int` has the same width everywhere, so index arithmetic behaves identically on wasm32 and
  64-bit targets.

### Exact literals

- A literal is an **exact compile-time number** (arbitrary precision, as Go's constants and Zig's
  `comptime_int`), and so is constant arithmetic on literals.
- It is **checked when it gets a type**:
  - `let b: u8 = 300` is a compile error;
  - `let p: Fixed<2> = 0.10` is exactly ten cents;
  - `let x: f64 = 0.1` rounds to the nearest double, as always.
- Without other constraints, integer literals are `int` and fractional literals are `f64`.
- **No type suffixes:** Rust's `0u8` and `1.5f32` are not used; a literal gets its type
  from an annotation or its context (`let d: u8 = 0`), so there is one spelling.
- This is comptime evaluation applied to numbers ([`comptime.md`](comptime.md)).

### Conversions

- **Implicit only when no information can be lost**:
  - `i32 → i64`, `u8 → u32`, `u32 → i64`;
  - `f32 → f64`;
  - `i32 → f64` and `u32 → f64` (exact), but **not** `i64 → f64`, which can round.
- **Everything else is a named, explicit conversion**:

  | Conversion | Meaning |
  |---|---|
  | `x.to::<u8>()` | Checked: fails with `fail(RangeError)` when the value doesn't fit |
  | `x.truncate::<u8>()` | Keeps the low bits |
  | `x.wrap::<i32>()` | Two's-complement reinterpretation |
  | `x.saturate::<u8>()` | Clamps to the range |
  | `f.round::<i64>(mode)` | Float to integer with an explicit `Round` mode; NaN and out-of-range values fail |

- There is **no `as` for numbers**: Rust's `as` silently truncates and saturates, which is exactly
  the kind of hidden behaviour Moddil avoids.

### Floats

- `f16`, `bf16`, `f32`, `f64`.
- **Strict IEEE 754** ([`determinism.md`: Sources of nondeterminism](determinism.md#sources-of-nondeterminism)): no implicit FMA, no fast-math
  reordering except under the `nondet` effect
  ([`determinism.md`: The `nondet` effect](determinism.md#the-nondet-effect)), and a correctly rounded
  `moddil/math` ([`determinism.md`: Deterministic maths](determinism.md#deterministic-maths)).
- `==` and `<` follow IEEE (NaN is unequal to everything), so floats are `PartialOrd`, not `Ord`.
- **Sorting** uses `total_cmp` (IEEE `totalOrder`).
- **A finite float** is a refinement: `type Finite = f64 where self.is_finite()`. It implements `Ord`
  and `Hash`, so it can be sorted and used as a map key. Constructing one from an `f64` is checked
  ([`correctness.md`](correctness.md)).
- Float division by zero gives ±∞ or NaN, as IEEE says; only integer division traps.
- **Float functions are methods:** `x.sqrt()`, `y.atan2(x)`, `r.powf(n)`, `t.sin()`,
  `a.max(b)`, `v.clamp(lo, hi)` and the rest are inherent methods on `f32` and `f64` in the
  prelude, so numeric code needs no import, on the CPU or in kernels. They are correctly rounded
  ([`determinism.md`: Deterministic maths](determinism.md#deterministic-maths)); the faster
  approximations stay explicit, in `math::fast`.

### Decimals for money

In `moddil/decimal`:
- **`Fixed<S>`**: an i64 holding the value × 10^S. It is exact, fast and allocation-free, which suits
  trading systems.
  - The **scale is part of the type**: adding `Fixed<2>` to `Fixed<4>` is a compile error until one
    is converted.
  - Multiplication widens the scale (`Fixed<2> * Fixed<4> → Fixed<6>`); rescaling takes an explicit
    rounding mode.
  - Overflow traps, like integers.
- **`BigDecimal`**: arbitrary precision with explicit rounding contexts, for accounting.
- Exact literals ([Exact literals](#exact-literals)) make `let price: Fixed<4> = 101.2550` safe.
- **Rounding is always stated.** `+`, `-` and widening `*` are exact and take no mode.
  Anything that can lose digits takes an explicit `Round` mode: rescaling to a smaller scale,
  division (`a.div::<4>(b, Round::HalfEven)`), conversion from a float, and `BigDecimal` operations
  bounded by a precision. There is no default and no ambient context (unlike Python's `decimal`), and
  a type alias cannot carry a mode: as with [conversions](#conversions), nothing is lost silently.
- **One `Round` enum**, in core, shared by `Fixed`, `BigDecimal` and float-to-integer
  conversion: `HalfEven`, `HalfUp`, `HalfDown`, `HalfAwayFromZero`, `TowardZero`, `AwayFromZero`,
  `Floor`, `Ceiling`. The documentation names the IEEE 754 equivalents (`HalfEven` is
  roundTiesToEven, `TowardZero` is roundTowardZero, and so on).
- **Units** go in square brackets after the type: `Fixed<4>[USD]`, `BigDecimal[USD]`
  ([Units of measure](#units-of-measure)).

```rust
let price: Fixed<4>[USD] = 101.2550[USD];
let qty:   Fixed<0>      = 300;
let notional = (price * qty).rescale::<2>(Round::HalfEven);  // Fixed<2>[USD]
```

### Big numbers

`BigInt` and `Rational` live in a standard mod, `moddil/num`.

### SIMD and tensors

- **`Simd<T, N>` and mask types are core primitives** ([`stdlib.md`: The core / mod boundary](stdlib.md#the-core--mod-boundary)), with portable
  lane-wise arithmetic, comparisons and shuffles that lower to the target's vector instructions.
- Higher-level operations live in `moddil/simd`; n-dimensional arrays and tensor expressions in
  `moddil/tensor` ([`accelerators.md`: Level 1: tensor expressions](accelerators.md#level-1-tensor-expressions)).

### Data layout

- **Field order**: the compiler may reorder fields to reduce padding, unless the type is
  `#[repr(C)]`. The native backend puts them largest alignment first, ties in the order declared.
- **Niches**: an enum with one variant that holds data, the others none, stores the others in
  that data's invalid values when it has some: a `bool`'s 2 to 255, a `char` past U+10FFFF, a
  borrow's null, an enum tag's unused values. So `Option<&T>` is a pointer and `Option<bool>` a
  byte. Other enums put a tag, the smallest integer that numbers the variants, before the
  largest variant's payload.
- **Borrows of unsized values** are two words: the address, then a `str`'s or slice's length, or
  a `dyn` value's vtable. A `&[dyn Trait]` is three: the address, the length, the vtable.
- **`Buf<T>`** is three words: its memory's address, its length and its capacity. A
  `Buf<dyn Trait>`, a `Box<dyn Trait>`'s, has its vtable as a fourth. A closure is laid out as
  the tuple of what it captures.
- **Packed structs and bitfields** with arbitrary-width integers
  ([`freestanding.md`: Hardware access](freestanding.md#hardware-access)).
- **Endian types** `u16be`, `u32le` and so on, for wire formats and zero-copy views over network
  buffers ([`memory.md`: Zero-copy I/O](memory.md#zero-copy-io)). Arithmetic converts to the
  native type; the stored bytes are always in the declared order.
- **Struct of arrays**: `Soa<T>` in `moddil/collections` is derived at compile time from `T`'s fields
  (as Zig's `MultiArrayList`), so `orders.price` is one contiguous column. No language feature is
  needed.

## Units of measure

Units are a type-level feature (`f64[m/s]`, `i64[ns]`, `100[cm]`), defined in
[`units.md`](units.md).

**Units are written in square brackets**, after the number or the type: `101.2550[USD]`,
`f64[m]`, `Fixed<4>[USD]`, `Simd<f32, 8>[m]`, `BigDecimal[USD]`. Angle brackets are only for generic
arguments ([`units.md`: Why square brackets](units.md#why-square-brackets)).

## Fit check against the reference examples

| Example | Uses |
|---|---|
| [Multiplayer game](examples/multiplayer-game.md) | `f32` and `Simd<f32, 8>` for physics; strict IEEE for deterministic rollback |
| [HFT](examples/hft-platform.md) | `Fixed<4>[USD]` prices; overflow traps in risk limits; `Soa<Order>` for scans; `u64be` exchange formats |
| [Web store](examples/web-store.md) | `Fixed<2>` or `BigDecimal` for money; exact literals for prices |
| [Hashiverse](examples/hashiverse.md) | `Wrapping<u64>` hashes; `u32be` wire formats; `BigInt` where cryptography needs it |

## Open questions

- Whether `moddil explain` also shows the overflow checks that range analysis and refinements
  leave in place, alongside `moddil perf checks`.
- Whether to add an `f128` type.

## Alternatives considered

- **Wrapping in release builds, as Rust does:** `+` would mean different things in different
  builds, so overflow traps in every build.
- **An opt-out (`unchecked` regions, or turning checks off per build or mod):** `+` would no
  longer mean the same thing in every file; wrapping operators and proven elision cover the need.
- **Unsigned lengths and indices (`usize`):** `len - 1` on an empty collection wraps to a huge
  number.
- **Literal type suffixes (`0u8`, `1.5f32`):** a second spelling for the same thing.
- **`as` for numeric conversions:** it truncates and saturates silently.
- **A default or ambient rounding context, as in Python's `decimal`:** digits would be lost
  without the code saying how.

## Prior art

Swift integer overflow and `&+`; Zig wrapping operators, `comptime_int` and `MultiArrayList`; Go
untyped constants; Rust `total_cmp` and `Wrapping<T>`; Carbon's integer design; IEEE 754-2019
(`totalOrder`) and IEEE 754-2008 decimal arithmetic; C# `decimal`; Java `BigDecimal`; Jai SoA.
