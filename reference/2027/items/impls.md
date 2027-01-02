# Impls

```rust
impl Point {
    fn new(x: int, y: int) -> Point { Point { x, y } }
    fn norm(&self) -> int { self.x * self.x + self.y * self.y }
}

impl Shape for Square {
    fn area(&self) -> int { self.side * self.side }
}
```

**item.impl.1** `impl Type { … }` adds functions to a struct or enum declared in the same module,
or to a refinement declared in the same file (**refine.own.1**; E0414 for other types): **methods**, whose first parameter is `self`, `&self` or `&mut self`
(taking the value, a shared borrow or an exclusive borrow of it), and functions without `self`. In
the impl, `Self` is `Type`. A type's inherent functions have distinct names (E0103), but for
**item.impl.same-name.1**.

**item.impl.same-name.1** A type's inherent impls may define one function without `self` and one
method of the same name (two of either kind are E0103): `Type::name(…)`, and `Type::name` as a
value, name the function; `e.name(…)` the method ([Methods](../expressions/methods.md)).

**item.impl.trait.1** `impl Trait for Type { … }` implements a trait for a type: it defines each of
the trait's methods without a default, may define the others, and defines each associated type
(`type Item = int;`) (E0407). It defines nothing the trait does not declare (E0408). Each method
has the trait's signature, with `Self` replaced by `Type`: the same way of taking `self`, and the
same parameter and result types (E0409). It asks no more of its callers than the trait's does: a
bound of its own (`where Self: Shown`, or `T: Shown` where the trait's `T` has none) is E0409.

**item.impl.closed.1** Some of the prelude's traits say of a type what the compiler relies on, so
only the compiler or the prelude implements them, and a program's impl of one is an error (E0406),
for whatever type: `Number` (**num.convert.1**), `SimdLane` (**simd.lane.1**), `RadixText`
(**expr.fmt.spec.4**), `Packed` (**num.packed.1**), `Refined` (**refine.trait.1**), `Owned`
(**alloc.owned.1**), and `Fn`, `FnMut` and `FnOnce` (**prelude.fn.1**). An anonymous impl of one, or
of a trait that has one as a supertrait, is the same error; with `Owned` as a supertrait it is asked
what it captures instead (**alloc.owned.1**). A program bounds by them and has them as supertraits:
`trait Whole: Number {}`, implemented for the numbers it chooses. (`Alloc` and `KeepsNothing` are
implemented in unsafe code only, **alloc.trait.1** and **alloc.handler.2**.)

**item.impl.coherence.1** A program has at most one impl of a trait for a type (E0406): two impls
of a trait may not apply to the same type, for any type arguments. This includes the prelude's
impls ([Prelude](../prelude.md)). An impl applies only where its bounds hold, so one whose bound no
impl meets for a type does not apply to it: `impl IntoIterator for &Bag` stands beside the
prelude's `impl<I: Iterator> IntoIterator for I`, as no impl makes `&Bag` an `Iterator`. So do
`impl<T: Wet> Made for T` and `impl<T: Dry> Made for T` when no type is both `Wet` and `Dry`:
neither an impl's type nor a `dyn` type (a trait's with both as supertraits). Each type
parameter of an impl is used by the type or by the
trait's type arguments (E0415), so that the impl's type arguments are known wherever it applies.
