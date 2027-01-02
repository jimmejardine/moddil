# Types

**type.int.1** `int` is a signed 64-bit two's-complement integer, from −2⁶³ to 2⁶³ − 1, on every
target; `i64` names it too. The other integer types and the floats are in [Numbers](numbers.md).

**type.bool.1** `bool` has two values, `true` and `false`.

**type.unit.1** `()` has one value, also written `()`. It is the type of blocks without a final
expression, of assignments, and the result type of functions that do not declare one.

**type.never.1** `!` is the type of expressions that never produce a value, such as `return`. An
expression of type `!` fits where any type is expected. `!` meets a bound on a trait each of whose
functions, its supertraits' included, is a method, as it has no value to call one on. One on a
trait with a const, or a function without `self`, it does not meet (E0402).

**type.tuple.1** A tuple type `(T₁, …, Tₙ)` with `n ≥ 2`, or `(T,)` with one element, holds one
value of each element type, in order. `()` is the tuple with no elements, and `(T)` is `T`.

**type.tuple.traits.1** A tuple is `Copy`, and `Clone` by copying, if every element is `Copy`, at
any size. A tuple of 2 to 12 elements is `Clone`, `Debug` and `Hash` if every element is, through
the prelude's impls: each element in order. So `(String, int)` clones, and `.clone()` on a
`&(String, int)` gives a `(String, int)`.

**type.array.1** An array type `[T; N]` holds `N` values of type `T`, in order; `N` is a length
known when compiling, an integer literal or a const parameter ([Generics](generics.md)). An array
is `Copy` if `T` is and it is within the size cap ([Ownership](ownership.md)), and `Clone` then too.
Otherwise it is `Clone` if `T` is, through the prelude's impl: each element cloned, in order.

**type.size.1** A type has fewer than 2^32 bytes, on every target: a value of a type of more
(an array of arrays, a struct of large arrays) is an error where the value is (E0233), whether the
value is held there, behind a borrow or in a collection (`Vec<[[u8; 65536]; 65536]>`). In generic
code it is an error for each instance the program reaches whose type is too large, which the
message names.

**type.size.2** A value's type, written out in full, holds at most 16,384 types: one a `let`
infers that holds more is an error (E0233). Only a type that doubles at each step gets there
(`let b = P { a: &a, b: &a }; let c = P { a: &b, b: &b };` and so on, fourteen deep), and what is
done with such a value would take as long as its type is.

**type.slice.1** A slice type `[T]` is a run of values of type `T` whose length is known only when
the program runs. It has no size of its own, so it is named only behind a borrow (`&[T]`,
`&mut [T]`) or as the type an impl is for (E0901). `xs.len()` is its length.

**type.slice.coerce.1** A `&[T; N]` (or `&mut [T; N]`) is converted to a `&[T]` (or `&mut [T]`) of
its elements where a slice borrow is expected.

**type.adt.1** Each struct and enum declares a new type ([Structs](items/structs.md),
[Enums](items/enums.md)); a generic one, a type for each list of type arguments
([Generics](generics.md)): `Pair<int, bool>`. Types are **nominal**: two structs with the same
fields are different types.

**type.match.1** Where an expression of one type is expected, an expression of another type is an
error (E0201); `!` fits everywhere, and a refined value fits where its base is expected
([Refinements](refinements.md)). No other conversions are implicit but five of borrows: `&mut T` to
`&T` ([Borrows](borrows.md)), a borrow to a `dyn` borrow (**type.dyn.coerce.1**), `&String` to
`&str` ([Text](text.md)), an array borrow to a slice borrow (**type.slice.coerce.1**), and a
borrow to a borrow of what it dereferences to (**type.deref.coerce.1**).

**type.deref.coerce.1** Where a `&B` is expected, a `&A` or a `&mut A` is converted to a `&B` if
`A` implements the prelude's `Deref` with `Output = B`, as `a.deref()` gives it: a `&Box<T>` or a
`&Rc<T>` is a `&T` there. Where a `&mut B` is expected, a `&mut A` is converted through `DerefMut`,
as `a.deref_mut()`, if `A` implements it. It looks through one `Deref`, as a field and a method
do ([Fields](expressions/fields.md), [Methods](expressions/methods.md)): a `&Rc<Box<T>>` is not a
`&T` (E0201). It does not apply where `A` is already what is expected, where `B` is a `dyn` type,
or where the type expected is still being inferred: given `fn f<T>(x: &T)`, `f(&b)` with `b` a
`Box<int>` makes `T` a `Box<int>`.

**type.dyn.1** `dyn Trait` is the type of a value of some type that implements `Trait`, known only
through it. It has no size of its own, so it is written behind a borrow, `&dyn Trait` or
`&mut dyn Trait`, and names one trait (E0605). The trait must be able to be used as `dyn`: it has
no associated types, and each of its methods, its supertraits' included, takes `&self` or
`&mut self`, has no type parameters of its own, and names `Self` only as `self` (E0605). None of its
supertraits is of `Self` (`trait Alike: Same<Self>`), which each value has its own of (E0605). A
method of
the trait, or of a supertrait, called on a `dyn` borrow runs the method of the type of the value it
points to.

**type.box.1** `Box<T>`, the prelude's, owns one value of type `T` kept apart from it, on the heap:
`Box::new(x)` makes one, `b.into_inner()` takes the value out again, and the value is dropped
with the box. `*b` is the value, as a place (it reads it, changes it where `b` is `mut`, and
borrows it with `&*b` and `&mut *b`), through the prelude's `Deref` and `DerefMut`: `*x` on a type
other than a borrow is `*x.deref()`, or `*x.deref_mut()` where it is changed. A value cannot be
moved out through `*`, as out of a borrow ([Ownership](ownership.md)). A struct or enum may contain
itself through a `Box` (`enum List { Cons(int, Box<List>), Nil }`), which is not an infinite size
(E0211).

**type.box.2** `Box<T>` is `Clone` if `T` is, its clone a new box of a clone of the value, and
`Debug` if `T` is, shown as the value.

**type.box.dyn.1** `Box<dyn Trait>` owns a value of some type that implements `Trait`, known only
through it: a `Box<T>` can be used where a `Box<dyn Trait>` is expected if `T` implements `Trait`
(E0402), as a borrow is converted to a `dyn` borrow (**type.dyn.coerce.1**). `*b` is the value as a
`dyn Trait` place: its methods run those of its own type, and dropping the box drops the value as
its own type. `dyn` is written without a borrow only as an argument of `Box`, `Rc` or `Weak`
([Rc](rc.md), **rc.dyn.1**; E0605).

**type.box.dyn.owned.1** A `dyn` value may hold a borrow, unless its trait has `Owned` as a
supertrait (**alloc.owned.1**) or its type says `+ Owned` after the trait: `Box<dyn Fn() -> int +
Owned>`, `Rc<dyn Shape + Owned>`. Such a type is `Owned`, so a struct that
holds one may be and a channel carries it (**task.channel.4**), and what is made one must be (E0402):
a closure that borrows nothing and uses no handler from around it. It is another type than `dyn Shape`,
but is used as one where that is expected, in the same `Box`, `Rc` or `Weak` or behind a borrow
(`&*b` as a `&dyn Shape`); not the other way (E0201). No other bound follows the trait (E0605).

**type.impl.ret.1** `-> impl Trait` (or `impl A + B`, with associated types fixed as in a bound:
`impl Get<Out = T>`) as a function's result type is an **opaque** type: the function's body gives
a value of one type of its choice, its **hidden** type, which must meet the bounds (E0402), and a
caller sees only the bounds: it can call the bounds' methods and pass the value where they are
required, but not use what else the hidden type has (E0403). So a value of it is copied only if a
bound says `Copy` (`impl Shape + Copy`), and is otherwise moved, whatever its hidden type
(E0303 for a use after the move). Each call of a generic function, for
its type arguments, gives one opaque type. For now the result type is `impl Trait` itself (or
`(impl Fn() with E)`, parenthesised), not a type containing one. A trait's method may have one
(**type.impl.ret.3**). A closure the function returns as `impl Fn…` owns what it captures
(**expr.closure.result.1**); otherwise the hidden type may hold borrows only as
**type.impl.ret.2** says.

**type.impl.ret.2** The hidden type may hold borrows of the function's borrowed parameters, as a
borrowed result does (**item.fn.ret-borrow.1**, [Functions](items/functions.md)): those a `from` clause names
(E0310 for another), or else any of them (`fn evens(v: &Vec<int>) -> impl Iterator<Item = &int>
{ v.iter().filter(…) }`). A call's result then borrows those arguments, and is used while they
live and are not changed (E0308, E0305). It may hold closures and functions named as values that
met their needs where they were written (**expr.closure.effects.1**), so they hold the function's
handlers: `fn app() -> impl Handler with Links { Router::new().get("/{code}", follow) }`. A
call's result then borrows the handlers its caller passed too, so it is used while they are
installed, inside the `with` that installs them, and not after (E0308). It may hold no other
borrow: not one of the function's locals (E0308).

**type.impl.ret.3** A trait's method may return `impl Trait` (`trait Source { fn items(&self) ->
impl Iterator<Item = int>; }`): each impl's method gives a type of its own, its own `impl Trait`
or a type written out, which meets the trait's bounds and fixes its associated types as they do
(E0409). A call sees only the bounds, through a bound on a type parameter (`fn total<S: Source>`)
or on a known type alike; it runs, and gets the result of, the method of the impl for the type
the call is for. A default body gives its own hidden type, for the impls that keep it. Such a
trait cannot be used as `dyn` (E0605), since each impl's result is a type of its own.

**type.impl.ret.4** A function returning `impl Trait` may call itself: a call with its own type
parameters gives the type its body gives (`fn count(n: int) -> impl Display { if n == 0 { 0 }
else { count(n - 1) } }`). Functions returning `impl Trait` may call each other, and give each
other's results, so long as one of them gives a type of its own: a cycle in which each only gives
another's result, so that none has a type, is an error (E0211).

**type.dyn.coerce.1** A `&T` can be used where a `&dyn Trait` is expected if `T` implements `Trait`
(E0402), and so can a `&dyn Sub` of a subtrait `Sub` of `Trait`; likewise for `&mut`, which can also
be used where the shared form is expected.
