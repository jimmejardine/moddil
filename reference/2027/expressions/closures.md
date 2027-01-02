# Closures and anonymous impls

```rust
fn each(f: impl FnMut(int), a: int, b: int) {
    f(a);
    f(b);
}

let mut total = 0;
each(|n| total += n, 4, 5);              // total is 9

let k = 10;
let scaled = |x: int| -> int { x * k };
scaled(3)                                 // 30

with Time = impl Time {                   // a handler written where it is installed
    fn now(&self) -> int { 100 }
} {
    run_once()
}
```

**expr.closure.1** `|p₁, …, pₙ| body` is a **closure**: a value that runs `body` when it is called,
with its parameters bound by the patterns `p₁, …, pₙ` (which cannot fail, E0209). A parameter may be
written with a type, `|x: int|`, and the closure with a result type, `|x| -> int { … }`. Each
closure has a type of its own, which cannot be written. In its body, `return` leaves the closure,
`?` raises an error from it ([Errors](../errors.md)), and no `break` or `continue` leaves it.

**expr.closure.param.1** A parameter of type `impl Fn(A₁, …, Aₙ) -> R` takes a closure: the
function is generic over the closure's type ([Generics](../generics.md)). `F: Fn(A₁, …, Aₙ) -> R`
bounds a type parameter the same way (`-> R` left out means `-> ()`), with `FnMut` and `FnOnce` in
place of `Fn`; only these three traits are written with `(…) -> …` (E0401). A closure passed for
such a parameter takes its parameters' and result's types from the bound, and what the bound leaves
to the call's other arguments from them, whether they are written before it or after (`fn
along<T>(f: impl Fn(&T) -> int, v: T) -> int`, called `along(|x| x.len(), v)`). The closure traits
are the prelude's ([The prelude](../prelude.md)): every closure implements `FnOnce`; one that does
not move out what it captures, `FnMut` too; one that does not change it either, `Fn` too. A closure
passed where a kind it does not have is needed is an error (E0801).

**expr.closure.call.1** `f(a₁, …, aₙ)`, for `f` a closure or a value of a type parameter bounded by
a closure trait, calls it with the arguments (E0202 for their number, E0201 for their types): it
borrows `f` for `Fn`, borrows it with `&mut` for `FnMut`, and moves it for `FnOnce`. A borrow of
such a value is called as what it points to (`for h in hs.iter() { h(x) }` of a `Vec<Box<dyn
Fn(int)>>`): a `FnMut` only through a `&mut` borrow (E0302), and a `FnOnce` through none (E0304).
Any other value called is an error (E0203). A closure parameter can be called with `&mut` without being
declared `mut`.

**expr.closure.capture.1** A closure **captures** the locals of the enclosing body that its body
names: by a shared borrow if it only reads one (or by a copy, **expr.closure.capture.2**), by an
`&mut` borrow if it changes it (or calls it
through `&mut`), and by moving it in if it moves it out, which makes the closure `FnOnce`: called,
it drops the captures it did not move out when it returns or unwinds, each once, and dropped
without being called it drops them all. A closure that owns a capture it does not move out (one a
function returns, which owns what it took from the function) keeps it through a call by borrow
(`Fn`, `FnMut`) and drops it, once, after a call by value (`FnOnce`: a generic `f()`, a
`Box<dyn FnOnce()>`, a task's closure), however that call is left. A closure
is second-class, as a borrow is ([Borrows](../borrows.md)): a value holding one is a view
([Views](../views.md)), a field of a struct or enum that is not a view cannot hold one (E0309), and
the borrows it holds last as long as it does.

**expr.closure.capture.2** A closure holds a copy, not a borrow, of a local it reads that is
`Copy`, is not declared `mut`, and is only used by value in its body: named as a value, or a
`Copy` field of it read (`k + p.y`). Such a local never changes, so the copy is the local's value
whenever the closure runs, and the closure may outlive it: a task started in a loop holds the
loop body's locals (`for i in 0..n { let k = i * 2; s.spawn(|| k + i); }`). A local declared
`mut` is borrowed, as one the body borrows is (`&k`, `k.len()`, `xs[i]`). An anonymous impl
holds copies by the same rule (**expr.anon-impl.2**).

**expr.closure.copy.1** A closure is `Copy` and `Clone` if it is `Fn`, changing nothing it holds,
and each value it holds is `Copy`: shared borrows of what it reads, `Copy` values it owns, and
handlers. So `let f = |x: int| x + k;` can be passed by value twice, stored in an array
(`[f; 3]`) and cloned. A closure that changes what it holds (`FnMut`), or holds a value that is not
`Copy` (a `String` moved in), is moved, and is not `Copy` where a bound asks for one (E0402). The
size cap of **own.copy.derive.1** applies to what it holds.

**expr.escape.1** `escape v` in a closure leaves the function the closure is written in, which
returns `v` (of its result type, E0201), through the functions that called the closure, however
many, and the closures in between: `items.visit(|x| if x.ok { escape Some(x.id) });`. `escape`
alone is `escape ()`. Each frame on the way is left as an error leaves it: its values are
dropped, and its `defer` and `errdefer` blocks run; then the function's own are, what it
ensures is checked of `v` (**contract.ensures.1**), and it returns.
It has no label: it always leaves the function, and a part of one that must stop early goes in a
function of its own. A closure that escapes keeps a shared borrow of where the value goes, so it
stays `Fn` and is a view, and cannot outlive the function. In the function's own body, outside a
closure, `escape v` is `return v`.

**expr.escape.2** A closure may `escape` only while the function it is written in runs: not from
a stored closure (`Box<dyn Fn…>`, a returned `impl Fn`), which may run after it has returned, nor
from a `defer` block, an anonymous impl's method, a test or a const, which have none to leave
(E0803).

**expr.escape.3** A task of a scope may `escape` to a function outside the scope, from the
closure it runs or one that closure calls: the first task to escape wins. Its value is the
function's result, the scope's other tasks are cancelled, as a failing task cancels them
([Concurrency](../concurrency.md)), and the scope's call is left as the closures in between are.
The other tasks' `escape`s, made before they see they are cancelled, are not taken. It is not an
error: nothing is reported. A parallel search is so an ordinary function:
`scope(|s| { s.spawn(|| visit(left, |x| if x.ok { escape Some(x) })); … }); None`.

**expr.closure.diverge.1** A closure whose body never gives a value (`|| escape 7`,
`|| loop { … }`) gives `()` where nothing else says what it gives.

**expr.closure.fails.1** A closure's errors are those its body raises. A function with a closure
parameter can fail with that closure's errors (written `F::Fails` when shown); a call of the
parameter that is not marked passes them on, as `?` would, so they are its callers' to handle: a
call that passes a closure that can fail is marked like any call that can fail (E0501),
`apply(|x| check(x)?, 1)?`.

**expr.closure.fails.2** A bound on a closure parameter's errors, `where F::Fails: Trait`,
says the function takes them: they do not pass on to its callers, and a call passing a closure
that can fail is not marked for them. The function deals with them itself (a router answering
each with a response), so a call of `f` in its body must handle them: letting them leave, with
`?` or unmarked, is an error (E0502). An error set meets the bound when each of its members
does, and a closure that cannot fail meets it too (**type.never.1**). What runs is the method of
the member called on, so a set meets no bound on a trait that is of more than that value: one,
or a supertrait, with a function without `self`, a const, an associated type, or a method that
names `Self` other than as `self` (`PartialEq`, whose `other` may be another member; `Clone`
gives its own back, and is met), or a supertrait of `Self` (E0402).

**expr.closure.effects.1** A closure's effects are met where it is written ([Effects](../effects.md)):
by the `with`s around it there, and the enclosing function's own effects, not by those of the
function that calls it.

**expr.closure.effects.2** A closure bound may name the closure's effects after `with`:
`impl Fn(&T) -> U with E`, `F: FnMut(I::Item) -> B with E`, `F: Fn(int) with fail(Missing)`; a
bare effect has no `&T`, which is parenthesised. Named so, the closure's errors are what the bound
says, and a closure passed for it that can fail with others is an error (E0502); `with suspend` and
`with spawn` are allowed, and the bound with no `fail` takes a closure that cannot fail. An
**effect variable** is a type parameter named after `with`, standing for the errors of the closures
whose bounds name it: the function's `with E` passes them on, and a call of such a closure that is
not marked passes them on as **expr.closure.fails.1** says; a function whose errors are written that
names `E` in a bound but does not list it handles them itself (E0501, E0502). A closure's other
needs are met where it is written, so the bound of a closure parameter lists no handler's effect
(E0609).

**expr.closure.control.1** A closure bound that lists control effects (`F: Fn(&Request) -> Response
with suspend`) takes them, as **expr.closure.fails.2** takes errors: a closure passed for it, or a
function named as a value for it, may suspend (or spawn) as listed without the function it is
written in doing so, since it suspends where it is called. A call of a parameter so bounded has
those effects, so the function that makes it lists them (E0603), as a router's `handle` does; one
the bound does not list is an error in the closure (E0603). A bound that lists none leaves a
closure's control effects to the function it is written in, which may call it during the call.

**expr.closure.stored.1** A closure is kept beyond the call it is passed to as a
`Box<dyn Fn(A₁, …, Aₙ) -> R with …>` (or `FnMut`, `FnOnce`), a **stored closure**: a
`Box::new(|…| …)` written where one is expected takes its parameters' and result's types from it,
and one bound to a local first (`let c = || …; Box::new(c)`) meets them where it is boxed: its
control effects are then the box's, not the function's.
Its type names its effects, as a bound does (**expr.closure.effects.2**): the closure can fail only
with the errors it lists, or not at all if it lists none (E0502), and suspend or spawn only if it
lists `suspend` or `spawn` (E0603). It may run after the function it is written in has returned, so
it owns what it captures: each local it uses is moved in (copied, if it is `Copy`), and one that
holds a borrow is an error (E0802). Its handler needs are met where it is written
(**expr.closure.effects.1**), and its type lists no handler (E0609). A handler it uses from around
it is borrowed, so the box is a view of it ([Views](../views.md)): it cannot outlive the `with`
that installed it (E0308), nor leave the function that was given it (E0310). A handler it installs
inside itself is its own.
`f(a₁, …, aₙ)`, for `f` such a box, calls the closure through it: the call can fail with its
errors; one of a `Box<dyn FnOnce…>` gives up the box, which is moved.

**expr.closure.result.1** A function whose result type is `impl Fn(A₁, …, Aₙ) -> R` (or `FnMut`,
`FnOnce`) returns a closure: one it gives as its value, or returns, or binds to the local it gives
(`let f = |x| x + 1; f`), takes its parameters' and
result's types from that type, and is a stored closure (**expr.closure.stored.1**), since it may
be called after the function has returned. So it owns what it captures (E0802), but for the
function's handlers, which it borrows as its caller lent them (**type.impl.ret.2**): its type
lists none (E0609); and for its borrowed parameters (**expr.closure.result.2**). Its result type names its other effects, parenthesised
after the return arrow: `-> (impl Fn(int) -> int with fail(Missing))`; with none, it cannot fail
(E0502). An effect variable of the function may name them (`with E`), so a closure it is
given and moves into the one it returns passes its errors on. A call of the result is a call of
the closure (**expr.closure.call.1**): it can fail with the errors its type lists, and borrows,
borrows with `&mut` or moves the value as the type is `Fn`, `FnMut` or `FnOnce`.

**expr.closure.result.2** The closure a function returns may capture a borrowed parameter
(`fn counter(v: &Vec<int>) -> impl Fn(int) -> int { |k| … v … }`): it keeps the borrow, so the
result borrows that argument, as a borrowed result does (**type.impl.ret.2**), and the caller
uses it while the argument lives and is not changed (E0308, E0305). A local of the function
holding a borrow is still owned by it, so capturing one is E0802.

**expr.fn-value.1** A function named as a value, not called (`apply(inc, 41)`, `let f = mul;`,
`Shout::shout`), is a closure that takes the function's arguments and calls it: it implements the
closure traits with the function's parameters and result, fails with its errors
(**expr.closure.fails.1**), and the needs of its effects are met where it is named
(**expr.closure.effects.1**). A generic function's type arguments are inferred where it is named,
from what the closure is used as. A type's function (`Point::at`, `Vec::new`) and a tuple variant
(`Some`) are values too, the variant a closure that builds it.

**expr.anon-impl.1** `impl Trait { fn … }` as an expression is a value of a type of its own that
implements the trait, and its supertraits, each method a closure over the enclosing body's locals
(**expr.closure.capture.1**). Each method takes `&self` or `&mut self`, as its trait's method does
(E0409), and cannot name `self` yet; it defines each method of the trait and its supertraits that
has no default (E0407), and none they do not declare (E0408); a method fails only with the errors
its trait's method lists (E0502). The trait must be one that can be used as `dyn`
([Types](../types.md)). It can be installed as a handler (`with Time = impl Time { … } { … }`) or
used as a value of its trait, as a `dyn` borrow (`&dyn Trait`, or `&mut dyn Trait` for its
`&mut self` methods) or in a `Box<dyn Trait>`.

**expr.anon-impl.2** An anonymous impl captures once for all its methods: each local any of them
uses, as the strongest of those uses needs (a shared borrow, an `&mut` borrow, or the value), is
one capture the impl's value holds and every method reaches through `self`, so what one method
changes the others see. A `Copy` local not declared `mut` that every method using it only uses by
value is held as a copy (**expr.closure.capture.2**), so the impl may outlive it: be a function's
result, or what a task started in a loop holds; if one method borrows it, it is borrowed for
them all. Boxed as a `Box<dyn Trait>` it owns what it captures, moved in (copied,
if `Copy`) as a stored closure's are (**expr.closure.stored.1**, E0802 for a capture that holds a
borrow). A `&self` method may change a local the impl borrows `&mut`, but not one it owns, which
only a `&mut self` method may change; and no method moves out of what the impl captures (E0801).
