# Numbers

```rust
let a: u8 = 250;
a + 5                          // 255
a + 10                         // traps: overflow at u8's width
a +% 10                        // 4: wrapping is written
let x: f32 = 0.1;              // the literal is an f32
let n: int = a;                // u8 widens to int: every value fits
let b = n.to::<i8>()?;         // fails with RangeError: 250 is not an i8
```

The sized integers and the floats ([`specs/numerics.md`](../../specs/numerics.md)). `int`
([Types](types.md)) is one of the integer types.

**num.types.1** The integer types are `i8`, `i16`, `i32`, `i64` (which is `int`) and `i128`,
signed two's-complement, and `u8`, `u16`, `u32`, `u64` and `u128`, unsigned; each has the width
its name says on every target. The float types are `f32` and `f64`, IEEE 754's binary32 and
binary64, and the 16-bit `f16`, IEEE 754's binary16, and `bf16`, bfloat16 (an `f32`'s top half:
its exponent, with 7 bits of fraction) (**num.float.half.1**). Each is `Copy`, and has `Clone`, `PartialEq`, `PartialOrd`, `Display`, `Debug` and
`Default` (zero); the integers are also `Eq` and `Ord`, the floats not, as NaN is unordered.

**num.types.2** `usize` (unsigned) and `isize` (signed) are integers as wide as a pointer on the
target: 32 bits on wasm32, 64 on the native targets. They are for memory-level code and C's `size_t`
and `ptrdiff_t` (**ffi.types.1**); `int` is the type of counts, lengths and indices. They have
everything **num.types.1** gives the other integers, and their own conversions
(**num.convert.1**).

**num.types.3** `uN` and `iN`, for a width `N` from 1 to 127 other than 8, 16, 32 and 64 (written
without a leading zero), are integers of that width: `u3` holds 0 to 7, `i24` -8388608 to
8388607. Each width is a type of its own, with everything **num.types.1** gives the integers
(their operators, traps, wrapping, conversions and methods), all at its width: `u3`'s `7 + 1`
traps, `7 +% 1` is 0, and `!` and `count_ones` count its 3 bits. It widens as **num.widen.1** says
of any integer, by its width (`u3` to `u8`, `i24` to `i32`), and a wider type converts to it only
as written (**num.convert.1**). It is stored in the next standard width of its signedness (`u3` in
a `u8`'s room, `i24` in an `i32`'s; a signed one past 32 bits in an `int`'s), and packed to its bits
only in a `#[repr(packed)]` struct, so a typo never changes a layout unseen; as a field of any
other struct or enum it is warned of (W0202), as `u9` there is more likely a typo for `u8`. It is
not a C type (E0222), nor a `Simd`'s lane (E0230).

**num.packed.1** A struct marked `#[repr(packed)]` packs its fields to their bits: each, in the
order declared from the lowest bit, takes its width (an integer's, odd widths included, `int`'s
64, a `bool`'s 1, a packed struct's fields' together), with nothing between them, at most 128
bits in all, and the struct is the unsigned integer of that width, stored as **num.types.3**
says. It is not generic, its fields are integers, `bool`s and packed structs, and it has no
invariants, as `from_bits` makes one of any bits (E0231). It
implements the prelude's `Packed`: `s.to_bits()` is that integer, its `Bits` (`u9` for fields
of 9 bits), and `S::from_bits(b)` the struct whose bits are `b`, so a register, a header or a
packet reads and writes as one. A field is read and assigned as any struct's; it is some of the
struct's bits, at no address of its own, so a `&` of one borrows a copy of it, and a `&mut` of
one is an error (E0231).

```rust
#[repr(packed)]
struct Flags { kind: u3, level: i4, on: bool }

let f = Flags { kind: 5, level: -2, on: true };
f.to_bits()              // => 245
Flags::from_bits(245).level       // => -2
```

**num.lit.1** A literal, and an operator whose operands are all literals (or such operations,
in parentheses), is an exact number until it gets a type, so `200 + 100` is `300` and `0.1 * 3.0`
is `0.3` exactly; a shift, a quotient of fractional literals, and anything that would overflow
`i128`, are left to the type. It gets its type from what it is used as (an
annotation, a parameter, a field, an operand of another number), or else `int` for an integer
literal and `f64` for a fractional one (`1.5`, `2e-3`). An integer literal may be of any number
type, a fractional one of a float type, and either of a type that makes it (**num.lit.3**); there
are no suffixes. An integer literal must fit its type
(E0204); a fractional one is rounded to the nearest value of its type, once.

**num.lit.3** A number literal, or arithmetic on literals (**num.lit.1**), where a type that
implements the prelude's `FromDecimalLiteral` is expected (an annotation, a parameter, a field, or
a function's result) is made by its `from_decimal(units, scale)`, given its exact value as
`units` × 10^-`scale` with `scale` at least 0: `let p: Fixed<2> = 0.10;` is `from_decimal(10, 2)`,
ten cents exactly. Compiling checks each literal is a value of its type: E0204 if `from_decimal`
gives `None` for it (`0.105` as a `Fixed<2>`) or if its digits do not fit an `int`, E1004 if
checking it fails; one whose type names a type parameter is checked for each instance of the code
it is in.

**num.lit.2** A literal of type `usize` or `isize` must fit it at any pointer width, as a `u32`
or an `i32` does (E0204), so a program means the same on every target: `usize`'s greatest value
is `usize::MAX` (**num.limits.2**).

**num.ops.1** The arithmetic operators (`+ - * / %`), the comparisons and, on the integers, the
bitwise operators and shifts apply to two operands of one number type (E0201), giving that type.
On the integers they trap as `int`'s do ([Arithmetic](expressions/arithmetic.md)), at the type's
width: on overflow, on division by zero, and on a shift by a negative amount or by the width or
more; `-` applies to the signed integers and the floats, `!` to the integers (E0205). On the
floats they follow IEEE 754: division by zero gives an infinity or NaN, nothing traps, `==` is
false for NaN and true for `-0.0 == 0.0`, and a float has no bitwise operators (E0205).

**num.wrap.1** `a +% b`, `a -% b` and `a *% b` (and `+%=`, `-%=`, `*%=`) on integers wrap around
the type's width instead of trapping: the result is the exact one modulo 2ⁿ, as the type holds it.

**num.wrap.2** `Wrapping<T>`, in the prelude, is an integer whose `+`, `-` and `*` all wrap, for
hashes, checksums and sequence numbers: `Wrapping(x)`, its value `.0`, for `T` any integer type
(the prelude's trait `WrappingInt`). It compares, hashes and prints as its value does (`Debug`
shows `Wrapping(1)`). `WrappingInt`'s methods, `wrapping_add`, `wrapping_sub` and
`wrapping_mul`, are each integer's `+%`, `-%` and `*%`. Its operands are both `Wrapping`s:
`h * Wrapping(31)`, `x += Wrapping(1)`.

**num.wrap.3** An integer literal where a `Wrapping<T>` is expected is that `T`, wrapped:
`let seq: Wrapping<u32> = last + 1;`, `let start: Wrapping<u8> = 250;`, `w += 1`. It must fit
`T` (E0204).

**num.checked.1** On every integer type, `a.checked_add(b)`, `a.checked_sub(b)` and
`a.checked_mul(b)` are `Some` of the result, or `None` where the operator would trap on
overflow.

**num.minmax.1** On every integer type, `a.min(b)` and `a.max(b)` are the lesser and the greater
of the two, and on the signed ones `a.abs()` is `a`'s distance from zero: of the least value
it traps, as `-a` does (**expr.arith.overflow.1**).

**num.limits.1** `T::MIN` and `T::MAX`, for `T` an integer type, are the least and the greatest
`T`: constants of the type (`int::MAX` is `9_223_372_036_854_775_807`, `u8::MIN` is `0`, `i24::MAX`
is `8_388_607`).

**num.limits.2** `usize`'s and `isize`'s are those of the target's width (**num.types.2**):
`usize::MAX` is `4_294_967_295` on wasm32 and `18_446_744_073_709_551_615` on the native targets.
Compile-time code works with them, and with every `usize` and `isize`, at that width too, so a
const made of one agrees with the code that reads it. Since its value, or whether it has one, may
differ by the target, a program whose code names either type is checked for a target
of each width, as one that asks the target is (**comptime.config.check.1**): a const `usize` sum
that fits 64 bits and not 32 is an error (E1004).

**num.bits.1** On every integer type, `a.count_ones()` is how many of `a`'s bits are 1, as an
`int`, in the type's width and two's complement: `(-1i8).count_ones()` is 8.

**num.widen.1** A number converts implicitly where a number of another type is expected only if
that type holds every value of its own exactly: a signed integer to a wider signed one, an unsigned
integer to a wider unsigned or a strictly wider signed one, `f32` to `f64`, `f16` and `bf16` to
`f32` and `f64` (but neither to the other), and an integer to a float whose significand holds it
(up to 8 bits for `f16` and `bf16`, 16 for `f32`, 32 for `f64`). A conversion to or from
`usize` or `isize` is implicit only if it holds whatever a pointer's width, 32 or 64 bits: `u8`,
`u16` and `u32` to `usize`, `usize` to `u64`, `u128` and `i128`; `i8`, `i16`, `i32`, `u8` and
`u16` to `isize`, and `isize` to `int` and `i128`. So `u64` to `usize`, `int` to `isize`,
`usize` to `int`, and either to the other or to a float are written. Every other conversion is
written (**num.convert.1**); there is no `as`.

**num.convert.1** On every number type, with `T` a number type (the prelude's trait `Number`, which
no other type implements, **item.impl.closed.1**): `x.to::<T>()` is `x` as a `T`,
failing with the prelude's `RangeError` if `x` is not one exactly (an integer outside `T`'s range,
a float that is not a whole number in it, or a value a float `T` cannot hold exactly);
`x.checked_to::<T>()` gives it as an `Option`. On the integers, `x.truncate::<T>()` keeps `x`'s low
bits, `x.wrap::<T>()` reads them as two's complement, and `x.saturate::<T>()` is the nearest value
of `T`.

**num.convert.2** `x.nearest_f32()`, on an `f64`, is the `f32` nearest `x`, a tie going to the one
whose last bit is 0, as IEEE 754 rounds: an infinity for a value past the greatest `f32`, a zero of
`x`'s sign for one nearer zero than the least, and NaN for NaN. It is the one conversion that
rounds a float to a narrower one; `to` gives only what is exact.

**num.round.1** `f.round::<T>(mode)`, on a float, is the whole number `mode` rounds `f` to, as a
`T` (as `to` gives it, so it fails with `RangeError` if it is not one): `Round::NearestEven` and
`Round::NearestAway` round to the nearest, a tie to the even one or away from zero; `Round::Down`
and `Round::Up` round toward −∞ and +∞; and `Round::TowardZero` drops the fraction. NaN and the
infinities fail.

**num.float.1** A float's value is written as the shortest decimal that reads back to it: `0.3`,
`0.30000000000000004`, `1.0`, `inf`, `NaN`.

**num.float.fn.1** The floats have the methods `sqrt`, `sin`, `cos`, `tan`, `asin`, `acos`,
`atan`, `atan2`, `exp`, `ln`, `log2`, `log10`, `powf`, `powi`, `abs`, `floor`, `ceil`, `trunc`,
`fract`, `min`, `max`, `clamp`, `is_nan` and `is_finite`. They give the same bits on every
machine; `sqrt` is correctly rounded, as IEEE 754 requires, and the others are within an ulp or so,
until correctly rounded ones replace them.

**num.float.half.1** `f16` and `bf16` have what the other floats do: the arithmetic and
comparisons (**num.ops.1**), literals rounded once (**num.lit.1**), the conversions
(**num.convert.1**), **num.round.1**, text (**num.float.1**, so `65504.0`, the greatest `f16`, is
written `65500.0`, the shortest decimal that reads back to it) and reading from text
(`text.fromstr.1`). Each value is an `f64` exactly, and each operation's result is the exact one
rounded once to the type, so `+ - * /` and `sqrt` are correctly rounded, as IEEE 754 requires; the
other float functions (**num.float.fn.1**) are the `f64`'s, rounded to the type. A 16-bit float is
not one of C's types (**ffi.types.1**) nor a `Simd`'s lane (**simd.type.1**).

**num.float.bits.1** `x.to_bits()` is an `f32`'s IEEE 754 bits as a `u32` (an `f64`'s as a
`u64`, an `f16`'s or `bf16`'s as a `u16`), and `f32::from_bits(b)` the float with bits `b`: a NaN's payload and sign included.
`x.total_cmp(&y)` orders floats by IEEE 754's total order: a NaN with its sign bit set first, then
`-inf`, the negatives, `-0.0`, `+0.0`, the positives, `+inf`, and a NaN without it.
