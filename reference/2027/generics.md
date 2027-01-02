# Generics

```rust
struct Pair<A, B> { first: A, second: B }

fn largest<T: PartialOrd>(a: T, b: T) -> T {
    if a < b { b } else { a }
}

largest(3, 9)                    // => 9
```

**generic.1** Functions, structs, enums, traits and impls may declare **type parameters**:
`fn f<T, U>`, `struct Pair<A, B>`, `impl<T> Wrap<T>`. A type parameter is a type within the item.
A generic struct or enum is a type only with its type arguments: `Pair<int, bool>`. An item takes
exactly as many type arguments as it has type parameters (E0404), and the parameters of one item
have distinct names (E0104).

**generic.infer.1** The type arguments of a call of a generic function, and of a generic struct or
enum built by a struct expression or a constructor, are inferred from how they are used: from the
arguments, and from the type the result is expected to have. They may also be written, after `::`:
`f::<int>(x)`, `Tree::<int>::Leaf`. A type that cannot be inferred must be written (E0405), with a
type annotation on `let` (`let x: Option<int> = None;`) or as type arguments; in a type annotation,
`_` stands for a type to infer.

**generic.bound.1** A **bound** `T: Trait` requires the type argument for `T` to implement the trait
([Traits](items/traits.md)), and is written after the parameter (`<T: Clone + PartialEq>`) or in a
`where` clause after the signature (`where T: Clone`, which may end with a comma before the body;
a bound's type there is not an anonymous record, as a `{` after it starts the body). A generic item is checked once, as written:
its body may use only what its bounds give a type parameter (the traits' methods, and their
operators: E0205, E0403). A use with a type argument that does not implement a bound's trait is an
error (E0402). A bound also gives the trait's supertraits.

**generic.bound.2** A struct's or an enum's type parameters may have bounds too, after the
parameter or in a `where` clause before its body: `struct EnumSet<T: Variant> { bits: T::Bits }`.
Its fields' types see them. The bounds hold wherever the type is named, with what is in scope
there: a type whose arguments do not meet them is an error (E0402), in a signature, a field, an
impl's header, or a body's expressions and patterns. So an impl for the type, and an item naming
it with its own type parameters, repeat the bounds (`impl<T: Variant> EnumSet<T>`). A derive's
impl has them, and a destructor may have them and no others (`impl<T: Variant> Drop for
EnumSet<T>`).

**generic.default.1** A trait's, a struct's or an enum's type parameter may have a **default**,
`<T, U = T>` or `trait Add<Rhs = Self>`: an argument left out is its default, which may name the
parameters before it and, in a trait, `Self`, the type the bound or impl is for. So `Pair<int>`
is `Pair<int, int>`, and `T: Add` is `T: Add<T>`. The parameters with defaults come last, and a
function's or an impl's has none (E0404).

**generic.assoc.1** `T::Name`, for a type parameter or `Self`, is the associated type `Name` of a
trait in `T`'s bounds ([Traits](items/traits.md)) (E0413 if none has one). A bound may fix an
associated type: `T: Add<Output = T>`; `T::Output` is then that type. For a type that implements
the trait, the associated type is the one its impl defines: a field of type `T::Bits` of an
`EnumSet<Color>` is of `Color`'s `Bits`. `T::Name::f` names function `f` of the associated type,
as `T::f` does of `T`.

**generic.grow.1** A generic function is compiled once for each choice of type arguments the
program reaches, so the choices it reaches are finitely many: a function that
calls itself with type arguments that grow at each call
(`fn f<T>(t: T, n: int) { if n > 0 { f(Some(t), n - 1) } }`, which reaches `f::<Option<int>>`,
`f::<Option<Option<int>>>` and so on) is an error at the function, where the program reaches
it (E0211). A `Box<dyn Trait>` or an enum takes the place of the type that grows. The type
arguments are taken to grow once they nest more than 64 deep, and deeper than those of the
instance of the same function it was reached from (a type a program writes 70 deep grows
nothing), or, written out, hold more than 16,384 types (`f::<T>` calling `f::<(T, T)>`, or a function that gives itself a closure that
captured the one it was given, doubles them at each call); and at most 4,096 instances of one
function reach each other in a row, which one that counts a const argument up passes
(`f::<N>` calling `f::<{ N + 1 }>`). It is found however many instances each one reaches
(`f::<T>` calling `f::<(T, int)>` and `f::<(T, bool)>`), and is then the one error there is of the
program's instances.

**generic.borrow.1** A type argument may be a borrow, or hold one: `Some(&x)` is an
`Option<&int>`. A type with such an argument is a view ([Views](views.md)), second-class as a
borrow is.

**generic.dyn.1** A type parameter may be given a type that has no size of its own, a `dyn
Trait` (as `T` of an `Rc<dyn Trait>` is), only where the function uses it behind a pointer alone:
each of its parameters, its result and the values its body holds has the parameter only behind
`&`, `&mut`, `*const`, `*mut`, `Box`, `Rc` or `Weak`, and each function it passes the parameter to
does the same. A call that gives such a type to a function that uses it by value is E0605. This
is found from the function's body; nothing is written for it.

**generic.const.1** A **const parameter**, `const N: int`, stands for a length: it is given by an
array type's length (`fn len<T, const N: int>(a: &[T; N]) -> int`), inferred from the arguments as
a type parameter is, or written as an integer (`f::<3>()`). In the item it is the length of array
types (`[T; N]`), and its value as an `int` where it is named in an expression.

**generic.const.2** A const parameter is a length, not a type, and a type parameter a type, not a
length: naming one where the other is expected is an error (E0102, E0201). A const parameter of
another type is a value (**generic.const.5**).

**generic.const.3** A length (an array type's, `[x; n]`'s, or a const argument) is an integer
literal, a const parameter, or a const expression: the name of a free `int` const item, a call
(**generic.const.4**), or `+ - * / % << >> & | ^` on literals and such names, in parentheses or a
block for a const argument (`[int; SIZE * 2]`, `Grid<SIZE>`, `f::<{SIZE + 1}>()`). The const
items' initialisers are themselves such expressions, worked out when compiling, before the
program is checked. A
const expression may name const parameters too. With `+`, `-` and an integer times one
(`[T; N + 1]`, `Fixed<{S + T}>`, `[int; 2 * N]`) such lengths are the same when they are as
sums (`N + 1` is `1 + N`), and inference finds a parameter from them (`[int; N + 1]` given a
`[int; 3]` has `N` 2). Another operation on a const parameter (`[int; N * M]`, `[T; N / 2]`,
`Bits<{N << 3}>`) is kept as it is written: it is the same length as another only when that is
the same operation on the same lengths (`N * M` is `M * N`, as the sides of `*`, `&`, `|` and
`^` may be swapped, but `N / 2` is not `(N + N) / 4`), and inference finds no parameter from
it, so the parameters are found from other arguments or written (`f::<2, 3>(a)`). Each is
worked out for each instance. A length that overflows, divides by zero, shifts bits out or is
negative is an error (E0201): where it is written if it names no const parameter, and else at
the call that gives the lengths for which it has no value, whether the length is in the
function called, in a struct it uses, or in a function that one gives its lengths to.

**generic.const.4** A call in a const expression (`[int; table_size()]`, `Grid<{side(2) * 2}>`,
`const DOUBLE: int = table_size() * 2;`) is compile-time code
([Compile-time evaluation](comptime.md)), run before the program is checked, and its value, an
`int`, is the length. It names no const parameter or local. It is run for the target and the
configuration the program is checked for (**comptime.config.check.1**), so an `if const` in the
code it runs goes as it does in the program built. A `const fn`'s own code may need such a
length, or a const item that is run for its value (**generic.const.5**), which is then worked
out first. One that cannot be (calling a function that is not a
`const fn`, trapping, running out of steps, or needing a length that needs it) is an error at
the length (E0201).

**generic.const.5** A const parameter may have type `bool`, `char`, `&str`, or a struct or enum
without type parameters whose fields are all `int`s or of these types (`const LOUD: bool`,
`const NAME: &str`, `const M: Mode`, `const P: Point`). Its argument is a value of that type:
`true` or `false`, a character or string literal, one of the enum's variants without fields named
by its path, the name of a const item holding such a value, or, in a block, a struct literal or a
variant with its fields (`pick::<true>()`, `Format<"utf-8">`, `Queue<Mode::Safe>`,
`File<UTF8>`, `at::<{Point { x: 1, y: 2 }}>()`, `area::<{Shape::Circle(2)}>()`). A field's
value is such a value too, or an `int` const expression (**generic.const.3**), whose calls are
run (`area::<{Shape::Circle(size())}>()`). Such values are worked out when compiling, from how
they are written. A const item whose initialiser is code, a call of a `const fn`, an `if` or a
`match` (`const MADE: Point = made();`), is run for its value instead, before the program is
checked as a length's call is (**generic.const.4**), and gives the value it would have been
written as. A call of a `const fn` that is all of the argument's block gives its value too, of
whatever type the function gives (`at::<{ made() }>()`); a call in a field gives an `int`. Two
arguments are the same when their values are equal, so `Format<"utf-8">` is one
type wherever it is written and `File<UTF8>` is `File<{Encoding { bits: 8, bom: false }}>` when
`UTF8` is that value, and each value gives an instance of its own. In the item, the parameter
named in an expression is its value, of the type it declares. An argument of another type, a value
given for a type parameter or an `int` one, a type given for such a parameter, or a value that
cannot be worked out (a field missing or given twice, a call or a const item whose code traps,
runs out of steps or calls a function that is not a `const fn`) is an error (E0201). For now a const parameter of another type (a float, or a
struct or enum with type parameters or with a field of another type) is not supported (I0001).
