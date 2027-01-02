# Attributes

**attr.list.1** One `#[…]` may hold several attributes, separated by commas: `#[a, b]` before an
item means what `#[a]` and then `#[b]` before it do, and so does `#![a, b]` in a file. Each
attribute of a list is read where a `#[…]` of its own would be, and a problem with one is
reported at that attribute.

```rust
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Version { major: int, minor: int }
```

**attr.derive.1** `#[derive(T₁, …, Tₙ)]` before a struct, enum or view implements the traits named,
from its fields. The traits that can be derived are `Copy`, `Clone`, `PartialEq`, `Eq`, `PartialOrd`, `Ord`,
`Hash`, `Debug` and `Default` ([Prelude](prelude.md)). The impls are **structural**:

- `clone` clones each field (or, for a `Copy` type with no type parameters, copies the value);
- `eq` holds when both values are the same variant and their fields are equal, field by field;
- `partial_cmp` and `cmp` order values by variant, in the order the variants are declared, and
  then by their fields, in declaration order, as the first field that differs does;
- `hash` hashes an enum's variant's index, then each field in order (**coll.hash.derive.1**);
- `fmt` (of `Debug`) writes the value as Moddil source writes it (**attr.derive.debug.1**), and
  `default` makes one of its fields' defaults (**attr.derive.default.1**).

The prelude writes these impls in Moddil, as templates
([`prelude/derives.moddil`](prelude/derives.moddil)): each of `Clone`, `PartialEq`,
`PartialOrd`, `Ord`, `Hash`, `Debug` and `Default` names its own with `#[derive_by]`
(**attr.derive-by.1**). `Copy` and `Eq`, which have no methods, and the copying `Clone` of a `Copy`
type with no type parameters are built in.

For a generic type, the impl has the type's parameters: each type parameter bounded by the
trait (`impl<T: Clone> Clone for Pair<T>`), and each const parameter as it is declared
(`impl<const S: int> Clone for Fixed<S>`).

**attr.derive.debug.1** A derived `Debug` writes `Point { x: 1, y: 2 }` for a struct with named
fields, `Pair(3, true)` for one with positional fields, and `Mode::On(4)` or `Mode::Off` for an
enum's variant, each field by its own `Debug`.

**attr.derive.default.1** A derived `Default` makes a struct of each field's
`Default::default()`. An enum derives it from the one unit variant marked `#[default]`, which it
must have (E0416).

Every field must implement the trait derived (E0402), except one whose type is a type parameter:
the derived impl of a generic type bounds each type parameter by the trait
(`impl<T: Clone> Clone for Wrap<T>`). A derive also needs the trait's supertraits (E0402), so
`Eq` comes with `PartialEq` and `Ord` with `PartialOrd` and `Eq`. `Copy` is described in
[Ownership](ownership.md).

**attr.derive-by.1** `#[derive_by(f)]` before a trait names its derive function `f`, declared in
the same module ([Compile-time evaluation](comptime.md)), E1006 otherwise. `#[derive(Tr)]` on a
struct, for such a trait `Tr`, instantiates `f`'s template for the struct (**comptime.template.1**),
whichever mod the struct is in, and names the trait as any other code there does, by its name or by a
path (`#[derive(codec::Encode)]`): the impl asks of the fields only what the template's code does,
so the rule above, that every field implement the trait, does not apply to it. It does apply to
the traits of **attr.derive.1**, whose templates are the prelude's.

**attr.reads.1** `#[reads(name(k₁, k₂: ty, …))]` before a derive function names the attributes
its template reads, each key with the type of its value if it declares one, a function's
signature among them (`default: fn() -> Self`), and what it is written on if it says
(`tag: str on enum`), and
`#[name(key = literal, key = path::to::function, key = Type::function, key = CONST, key = Type, flag)]` on a type that derives its trait, or on
a field or a variant of one, gives them (**comptime.derive.reads.1**,
**comptime.derive.reads.2**, **comptime.derive.reads.3**, **comptime.derive.reads.4**,
**comptime.derive.reads.5**, **comptime.derive.reads.6**, **comptime.derive.reads.7**,
[Compile-time evaluation](comptime.md)). A
field has no other attribute but `#[default]` and `#[deprecated]`, and a variant none but
`#[default]` (E1013).

**attr.no-alloc.1** `#[no_alloc]` before a function promises that it asks no allocator for
storage, which is checked ([The allocator in scope](alloc.md), **alloc.none.1**, E0614). It takes
no arguments.

**attr.track-caller.1** `#[track_caller]` before a function makes a trap in it be reported where it
was called ([Traps](traps.md)), and through a tracked caller, where that one was called, up to the
first function that is not tracked. The prelude's functions that can trap are tracked, and so is
derived code. Where it was called is the call itself, not what is written around it: the `v[i]`
of `&v[i]` or of a `fmt"… {v[i]} …"`, the `s[a..b]` of `&s[a..b]`, on the line and at the column
it starts. The attribute takes no arguments.

**attr.unsafe.1** `#[unsafe]` before a free function marks it as one that relies on what its
caller gives it, which nothing checks: a raw pointer that points to a value, memory that holds
none. A call of it is written only in an `unsafe("why") { … }` block (E0218), as a dereference
and a call of a C function are, so the mod that calls it lists the `unsafe` capability
(**mod.caps.1**). Its own body is checked as any other's: what it does with a raw pointer is in
an `unsafe` block of its own. A program's methods are not marked (E0218): what relies on its
caller is a free function. `core`'s functions that read, write or free through a raw pointer are
marked (**core.ptr.1**, **core.atomic.1**, **ffi.core.1**), and so are the prelude's `claim_memory`
and `release_memory` (**alloc.claim.1**) and two methods of its `Alloc`, in every impl of it
(**alloc.trait.2**). The attribute takes no arguments.

**attr.rest.1** `#[rest(p)]` before a function has its last parameter `p` take the call's named
arguments that are no parameter's (**expr.call.rest.1**).

**attr.bounded.1** `#[bounded]` before a function says its loops are short: a runtime that runs
tasks in parallel does not preempt them, as it may other loops at their back-edges, so a hot
path pays no check ([`specs/runtime.md`](../../specs/runtime.md)). What the function does is
unchanged. The attribute takes no arguments. Besides these two, a function may have the wrappers
below, and a C function `#[blocking]` (**ffi.blocking.1**); other attributes on functions are not
supported yet (I0001).

## Wrappers

```rust
fn twice<A: Clone>(f: &FnInfo, args: A, inner: impl Fn(A) -> int) -> int {
    inner(args.clone()) + inner(args)
}

#[around(twice)]
fn add(a: int, b: int) -> int { a + b }

add(1, 2)                                          // 6
```

**attr.around.1** `#[around(w)]` before a function **wraps** it in the function `w`: its body is
the call `w(&INFO, f::Args { p₁, … }, |f::Args { p₁, … }| body)`, where `p₁, …` are its
parameters, `body` its body as written, and the call's errors pass on, as a call marked with `?`
passes them ([Errors](errors.md)). `w` is an ordinary function, and the call is checked as any
other, its problems reported at the attribute: `#[around]` without a wrapper, or with one that is
not a function's path or a call of one, is an error (E1005).

**attr.around.info.1** `INFO` is the function's description, a const `FnInfo` of the prelude
([The prelude](prelude.md)): `path`, the function's path in its mod (`accounts::transfer`);
`params`, each parameter's `name`, `ty`, its type as written, and `attrs`
(**attr.around.info.2**); `attrs`, its attributes, each as
written inside `#[…]` (`track_caller`, `around(trace)`); and `effects`, what its `with` clause
lists, each as written (`fail(Late)`). `&INFO` is static data
([Compile-time evaluation](comptime.md)).

**attr.around.info.2** A parameter of a wrapped function may have attributes, written before
it: `fn login(user: &str, #[secret] password: &str)`. The compiler gives them no meaning and
checks nothing of them: `INFO.params` gives each parameter's, in `attrs`, each as written inside
`#[…]` (`secret`, `log(level = "debug")`), in the order written, for the function's wrappers to
read as they read the function's own. A receiver has none. An attribute on a parameter of a
function that is not wrapped, which nothing would read, is not supported (I0001). A wrapper
shows the arguments of the parameters it chooses with `DebugArgs` (**attr.around.args.3**).

```rust
fn audited<A, R>(f: &FnInfo, args: A, inner: impl FnOnce(A) -> R) -> R {
    for p in &f.params {
        if p.attrs.iter().any(|a| a.as_str() == "secret") { … }
    }
    inner(args)
}
```

**attr.around.args.1** `f::Args` is a struct with a field of each parameter's type for each
parameter, named like it; it is a view if a parameter is a borrow ([Views](views.md)), and it
implements `Debug`, `Clone` and `PartialEq` when every parameter's type does. Its `Debug` writes
`f::Args { p₁: …, … }`. In code, `f::Args` names it as a type, at the parameters' types, and for
a generic function it takes the function's type parameters, `f::Args<T>` (E0102 for a function
that is not wrapped, or one with a parameter of type `impl Trait`, which has no type to name).
`#[around(w(c₁, …))]` passes the arguments `c₁, …` before `&INFO`; they are compile-time code
(E1001), each a `const { }` block, and cannot name the parameters (E0101). Each is evaluated
once, when compiling, in a generic function too, as it names none of its type parameters: its
value is static data, as a const's is (**comptime.static.1**), borrowed in place, copied if its
type is `Copy`, or cloned at each call if it is `Clone` (**comptime.block.3**). One neither,
passed by value, would be moved out of static data, and is an error (E1009); a wrapper takes
such a value by reference. One that traps when compiling is an error at the attribute (E1004).

**attr.around.args.2** `f::Args { p₁: e₁, … }` makes the arguments by that name, and
`f::Args { p₁, … }` matches them, as a struct's name does ([Patterns](patterns.md)); a generic
function's take its type arguments, `f::Args::<T> { … }`.

**attr.around.args.3** `f::Args` implements the prelude's `DebugArgs` when every parameter's
type is `Debug`: `args.fmt_arg(i, out)` writes the argument of parameter `i`, counted from 0 as
`INFO.params` lists them (a method's `self` is 0), as `Debug` writes it, and nothing for an `i`
that is no parameter's. A wrapper bounded by it (`A: DebugArgs`) shows its arguments one by one,
and so leaves out the ones a parameter's attribute marks (**attr.around.info.2**), which
`Debug` of all the arguments cannot.

```rust
fn redacted<A: DebugArgs, R>(f: &FnInfo, args: A, inner: impl FnOnce(A) -> R) -> R {
    let mut shown = String::new();
    for (i, p) in f.params.iter().enumerate() {
        if p.attrs.iter().any(|a| a.as_str() == "secret") {
            shown.push_str("…");
        } else {
            args.fmt_arg(i, &mut shown);
        }
    }
    log(&shown);
    inner(args)
}
```

**attr.around.method.1** A method of an inherent impl may be wrapped: its `self` is the field
`this` of its arguments, of the type `Self`, `&Self` or `&mut Self` its receiver has, and in the
body `self` is that field again. Its arguments are `Type::method::Args`, `INFO.path` is
`Type::method` in its mod, and `INFO.params` gives the receiver as the parameter `self`.

**attr.around.method.2** A method of a trait's impl may be wrapped too: its arguments are
`<Type as Trait>::method::Args`, and `INFO.path` is `<Type as Trait>::method` in its mod. Where
`Type` has one method of that name among all its impls, `Type::method::Args` names its arguments
too; where more than one impl has one, it is ambiguous (E0410).

**attr.around.method.3** A method a trait declares with a default body may be wrapped: the
wrapper runs around the default body, for each impl that keeps it, and not around an impl's own
body. Its arguments are `Trait::method::Args<T>` for the type `T` that implements it (the
receiver's field `this` is of type `T`, `&T` or `&mut T`), and `INFO.path` is
`Trait::method` in its mod. A wrapper's bounds on the arguments hold only if the trait's own do:
one that shows them needs `trait Trait: Debug`. A method without a default body is not wrapped
(I0001): each impl's is.

**attr.around.order.1** With several wrappers, the first written is outermost: its closure calls
the second, with the arguments as it gives them, and the last's closure runs the body.

**attr.around.body.1** The closure returns the function's result type. In the body, `return`
leaves the closure, and `?` raises from it: what the wrapper's call of it gives or fails with. So
the body's errors reach the function's callers through the wrapper, and a wrapper adds no error
or effect the function does not have (E0501, E0603): a private function's are inferred.

**attr.around.contracts.1** The function's contracts ([Contracts](contracts.md)) are checked
around its wrappers: its preconditions before the first wrapper runs, and its postconditions on
what the first wrapper returns.

**attr.around.limits.1** For now, a wrapped function is a free function or a method of an impl,
not a `const fn`, whose parameters are names (I0001).
