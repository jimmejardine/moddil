# Calls and `return`

**expr.call.1** `f(a₁, …, aₙ)` calls the function `f` (E0203 if `f` is not a function). It passes
an argument for each of `f`'s parameters (E0202), each of its parameter's type (E0201), but for
those it names or leaves out (**expr.call.named.1**, **expr.call.rest.1**,
**expr.call.default.1**). The arguments are evaluated left to right, as written, then `f`'s body
runs with its parameters bound to them; the call's value is `f`'s result.

**expr.call.named.1** An argument may be passed by its parameter's name, `connect(host, port:
8443)`: positional arguments come first, for the first parameters in order, then named ones, in
any order. A name that is not a parameter's, a parameter given twice, or a positional argument
after a named one is an error (E0215). A method call names its arguments as a function call does;
a closure's call names none.

**expr.call.rest.1** A function marked `#[rest(p)]` takes named arguments of any name: `p`, its
last parameter, of type `Vec<(&str, T)>`, is passed those whose name is no parameter's, each as
its name and its value, in the order written. Each is a `T`, or a value of a type that
implements the prelude's `Into<T>` (`fn into(self) -> T`), which the call converts; a number
literal that is not to be a `T` is an `int` or an `f64` first. With none, `p` is empty, unless it
has a default. `p` may be given whole by its own name instead, and then no other name is taken.
The arguments are evaluated once, in the order written, as any call's are. A name given twice
is an error (E0215), as is a `#[rest(p)]` whose `p` is not the function's last parameter or
not such a `Vec` (E0215); a value that is neither a `T` nor `Into<T>` is E0201. A method has one
as a function does; a trait's method and a closure have none.

**expr.call.default.1** A parameter may have a default, `fn connect(host: &str, port: int =
443)`: a call that leaves it out passes the default. The default is compile-time code
([Compile-time evaluation](../comptime.md)), naming no parameter. Where its type names a
type parameter of the function, its impl or its trait (`more: Vec<T> = Vec::new()`, `or: T =
T::default()`), the default may name them too, with their bounds, and is the one for the call's
type arguments. One whose type is `Copy` is computed once, when compiling, as a const item's
value is, for each instance if it is generic (`comptime.static.1`), so one that is a borrow (`fields: &[int] = &[]`) is a borrow of
that. Any other is computed at each call that leaves the argument out, and holds no borrow of a
value made for it (E0308). A trait's method's defaults are its impls' (`syntax.md`'s rule): an
impl's method writes none of its own (E0216).

**expr.return.1** `return e` ends the function, with `e` as its result; `e` must have the result
type (E0201). `return` alone means `return ()`. `return` has type `!`.
