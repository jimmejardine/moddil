# SIMD

```rust
let a: Simd<f32, 4> = Simd::from_array([1.0, 2.0, 3.0, 4.0]);
let b = a * Simd::splat(2.0) + a;              // [3.0, 6.0, 9.0, 12.0]
let big = b.gt(Simd::splat(5.0));              // a Mask<4>: [false, true, true, true]
let kept = big.blend(b, Simd::splat(0.0));     // [0.0, 6.0, 9.0, 12.0]
let total = kept.sum();                        // 27.0, the same bits on every target
```

A `Simd<T, N>` is `N` lanes of a number type `T`, and its operations work on every lane at once.
Its meaning is the lane-by-lane one this chapter gives; a target with vector instructions uses
them, with the same results (`specs/numerics.md`, `specs/determinism.md`). Both types are in the
prelude ([`simd.moddil`](prelude/simd.moddil)).

**simd.type.1** `Simd<T, N>` is a struct of one field, `lanes: [T; N]`. `T` is a number type of
at most 64 bits but `f16` and `bf16` (`int`, `i8` to `i64`, `u8` to `u64`, `isize`, `usize`, `f32`,
`f64`), and `N` is from 1 to 64 (E0230 otherwise). A lane count that is a const parameter's is asked
of each instance the program reaches (E0230, where a value of the type is, naming the instance: "in
`f::<100>`"), and a lane type that is a type parameter's has the bound **simd.lane.1** says. It is `Copy` while its lanes fit the copy limit, as an array is. A GPU kernel
may not use a `Simd` (E0221).

**simd.lane.1** `Simd`'s `T` is bounded by the prelude's trait `SimdLane` (`trait SimdLane:
Number {}`), which the number types **simd.type.1** lists have, and no other type: an impl of it is
an error (E0406), and a refinement does not have it, as it is not a `Number` (**refine.base.1**). So
generic code that holds or makes a `Simd<T, N>` says so, `fn sum<T: SimdLane>(x: [T; 4]) -> T`, and is
given nothing else for `T` (E0402): an operation on lanes is one on numbers, and would compute with
a borrow's address, or give a refined value its predicate does not hold of.

**simd.make.1** `Simd::splat(x)` has every lane `x`; `Simd::from_array(a)` has `a`'s elements,
and `to_array()` gives them back. `Simd::from_slice(s)` has the first `N` elements of `s`, and
`write_to(s)` writes the lanes to the first `N` elements of `s`: each traps if `s` has fewer.
`a[i]` is lane `i`, and `len()` is `N`. The lane count comes from the type, written or inferred.

**simd.ops.1** `+ - * / %` and unary `-` work lane by lane, each lane as its scalar operator
does: an integer lane traps where its scalar would, on overflow or division by zero.

**simd.ops.2** `wrapping_add`, `wrapping_sub` and `wrapping_mul` are lane-wise `+% -% *%`: an
integer lane wraps instead of trapping.

**simd.ops.3** `abs`, `min`, `max`, `clamp(lo, hi)`, and for float lanes `sqrt`, `floor`,
`ceil` and `trunc`, apply the scalar function to each lane, with its rules (`num.float.fn.1`).
An integer lane's `abs` traps where its scalar's would.

**simd.mask.1** `eq`, `ne`, `lt`, `le`, `gt` and `ge` compare lane by lane and give a
`Mask<N>`, `N` lanes of `bool`. `m.blend(a, b)` has `a`'s lane where `m`'s is `true` and `b`'s
where it is `false`. A mask has `any()`, `all()`, `count()`, `and`, `or` and `!`, and
`Mask::splat`, `from_array` and `to_array`.

**simd.reduce.1** `sum`, `product`, `min_lane`, `max_lane`, and for integer lanes `and_lanes`,
`or_lanes` and `xor_lanes`, combine the lanes in a fixed order: the first half's lanes with the
second half's, lane by lane (an odd lane out kept at the end), until one is left. So a float sum
has the same bits on every target. An integer lane's `sum` and `product` trap on overflow at
any step.

**simd.shuffle.1** `reverse()` has the lanes in reverse order; `rotate_left(k)` has lane `i`
from lane `(i + k) mod N`, and `rotate_right(k)` rotates the other way. `a.interleave(b)` gives
the lanes `a₀ b₀ a₁ b₁ …` as two `Simd`s, and `deinterleave` undoes it.
