# Traits

```rust
trait Shape {
    fn area(&self) -> int;
    fn twice(&self) -> int { self.area() * 2 }
}

trait Container {
    type Item;
    fn get(&self) -> Self::Item;
}
```

**item.trait.1** `trait Name { … }` declares a trait: a set of methods (and functions without
`self`) and associated types that a type can implement ([Impls](impls.md)). Within the trait,
`Self` is the type implementing it. `type Name;` declares an associated type, which each impl
defines; the trait's signatures name it as `Self::Name`. A method or associated type is declared
once in a trait (E0103). Traits share one namespace with functions, structs and enums
([Names](../names.md)); a name used as a trait that is not one is an error (E0401).

**item.trait.default.1** A method with a body is a **default**: an impl that does not define the
method gets this body, run with `Self` as the impl's type. A method without a body must be defined
by every impl.

**item.trait.assoc.default.1** `type Name = T;` in a trait gives an associated type a default: an
impl that does not define it takes `T` (`Iterator`'s `type Fails = !;`). An impl's definition of
an associated type sees the impl's bounds (`type Fails = I::Fails | F::Fails;`), and may be an
error set, its members separated by `|` (E0508 for a member that is not an error type).

**trait.assoc.cycle.1** An impl's associated type that is defined in terms of itself, alone or
through other impls' (`type X = <T as A>::X;` where `T`'s is `<S as A>::X`), names no type
(E0211).

**item.trait.assoc.bound.1** `type Name: A + B;` **bounds** an associated type: each impl's type
for it, its own or the default, implements `A` and `B`, with the associated types they fix
(`type Name: Source<Out = int>;`) (E0402, at the impl). So where `T: Name`'s
trait is a bound, `T::Name` has `A` and `B` too (a bound that fixes it, `T: Tr<Name = X>`, gives
them to `X`), and code may use their methods: through `T: Variant`, `T::Bits: BitWord`.

**item.const.assoc.1** `const NAME: T = e;` in an impl gives the type an **associated const**,
named `Type::NAME` (or `Self::NAME` inside the impl): a const item ([Comptime](../comptime.md))
of the type. In a trait, `const NAME: T;` declares one each impl defines (E0407 if one does not),
and `const NAME: T = e;` gives it a default an impl may leave out; `T::NAME` for a type parameter
`T` bound by the trait is the const of whatever type `T` is. Its value is computed with `Self` the
implementing type, when compiling, for each type it is used for (**comptime.static.1**).

**item.trait.super.1** `trait Name: A + B` declares **supertraits**: a type implements `Name`
only if it also implements `A` and `B` (E0402, at the impl), so code bounded by `T: Name` may also
use `A`'s and `B`'s methods. What the trait
fixes a supertrait's associated types to (`trait Lists: Source<Out = Vec<int>>`) is asked of the
type too, and known of a `T: Lists`, as where a bound fixes them.
