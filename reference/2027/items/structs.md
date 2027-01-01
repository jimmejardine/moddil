# Structs

```rust
struct Point { x: int, y: int }
struct Pair(int, bool);
struct Marker;
```

**item.struct.decl.1** `struct Name { f₁: T₁, …, fₙ: Tₙ }` declares a struct with **named fields**;
`struct Name(T₁, …, Tₙ);` one with **positional fields**, named `0` to `n − 1`; and
`struct Name;` a **unit struct**, with no fields and one value. A struct is a type
([Types](../types.md)), and its value holds one value of each field's type. A struct may have type
parameters, `struct Pair<A, B> { first: A, second: B }`, which its fields' types may use
([Generics](../generics.md)).

**item.struct.fields.1** The fields of a struct have distinct names (E0103).

**item.struct.default.1** A named field may have a **default value**, `port: Port = 8080`, in a
struct or in an enum's variant: a literal that leaves the field out gives it that
(**expr.struct.1**). The value is compile-time code ([Compile-time evaluation](../comptime.md))
of the field's type (E0201), a literal of a refinement checked as any is (E1101); it names
none of the other fields. Where its type names a type parameter (`items: Vec<T> = Vec::new()`,
`at: T = T::default()` with `T: Default`), the value may name the struct's type parameters too,
with the bounds the struct gives them, and is the one for the literal's type arguments. One whose
type is `Copy` is computed once, when compiling (for each instance, if its type names a type
parameter, as a generic const is, **comptime.static.1**), and the others where the literal is,
each time, after the fields written: each literal has its own value. A positional field has none.

**item.struct.recursive.1** A struct or enum may not contain itself, directly or through other
structs, enums and tuples, since its values would be infinitely large (E0211).

**item.struct.recursive.2** A struct or enum with type parameters may hold itself behind a
`Box`, a `Vec` or another type that keeps its values elsewhere, with the type arguments it was
given, in any order (`struct Tree<T> { kids: Vec<Tree<T>> }`): not with type arguments that
grow, directly or through the other types it names
(`struct S<T> { v: Vec<S<(T, T)>> }`, `enum E<T> { Leaf(T), Node(Box<E<Option<T>>>) }`), since
each of its types would then hold another, larger one, without end (E0211).
