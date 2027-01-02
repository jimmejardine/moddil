# Errors

```rust
struct TooBig { n: int }

fn check(n: int) -> int with fail(TooBig) {
    if n > 9 { fail(TooBig { n }); }
    n
}

fn doubled(n: int) -> int with fail(TooBig) {
    check(n)? * 2                     // the error goes on to the caller
}

let r = try { doubled(12)? };        // Err(TooBig { n: 12 })
let n = try { doubled(12)? } catch { TooBig(t) => t.n };   // 12
```

An **error** is a value that a function fails with instead of returning. It is not a trap
([Traps](traps.md)): the program handles it, and every error is handled somewhere, so none can
crash the program.

**err.fail.1** `fail(e)` fails with the error `e`, and has type `!`. An error is a value of a
struct or enum (E0508), or of an error set (**err.set.1**), which `fail(e)` fails with again.

**err.set.1** A function lists the errors it can fail with after its result type:
`-> T with fail(A | B)`, each a struct or enum, at most one instance of a generic one (E0508):
also where a call makes the set, of a generic function's (`fail(F::Fails | Wrapper<T>)`, given
an `F` that fails with another `Wrapper`), of an adapter's `Fails`, or of errors inferred,
which is an error at that call; and where what a type parameter of the set stands for there is no
struct or enum (`fail(E | Low)`, or a result `Option<E | Low>`, given a `&str`). What a generic
function raises and handles within its own body may be of any type. A
private or `pub(mod)` function's errors are inferred: those it lists, and those that reach the end of
its body ([Effects](effects.md)). A function whose errors are written out (a `pub` function, `main`, a
trait's method or an impl's, and every function of the prelude, which a program names as it does
a dependency's `pub` ones) fails only with those it lists: an error that reaches the end of it
must be one it lists (E0502), and without `with fail(…)` it cannot fail (E0501). An impl's method
fails with no error its trait's does not list ([Impls](items/impls.md)). Errors of several types together form an **error set**, written
and shown `A | B` (**err.set.2**).

**err.set.2** An error set is a type wherever a type is written: a `let`'s, an alias's
(`type Problem = NotFound | Denied;`, which `fail(Problem)` names), a type argument's
(`Result<T, A | B>`, `Vec<A | B>`). Its members are as `fail(…)`'s (E0508). A member, or a set of
some of its members, is a value of the set, also as a part of what is built where a type
holding the set is expected: a field of a struct or a variant (`Some(e)` as an `Option<A | B>`),
an element of a tuple or an array; and where a block, or a branch or arm of an `if`, `match` or
`catch`, ends in it (`if c { Some(a) } else { Some(b) }`). A type parameter, or a closure's `F::Fails`, is a member of a
set that lists it (`Some(e)`, for an `e` of type `EA`, as an `Option<EA | EB>`), whatever it
stands for: a set's members are then the larger set's, a type listed twice is one member, and
`!` adds none. A set is matched by its members' patterns: `T(p)`,
for a member `T` (a struct with named fields or none, or an enum), matches a value that is a `T`
as `p`, and `T { … }` or `T::V(…)` matches one that is a `T` as written. A member that is not in
the set is an error (E0201), and a `match` covers a set when it covers each member (E0208).

**err.question.1** A call of a function that can fail is marked: with `?`, `?!` or inside `try`
(E0501). `x?` is the value of the call if it returns; if it fails, the error goes on, to the
innermost enclosing `try` block or out of the function. On a `Result`, `x?` is the `Ok` value, or
fails with the `Err` value; on an `Option`, it is the `Some` value, or else the function returns
`None` (it must return an `Option`) or the enclosing `try` block is `None` (E0506). `?` on
anything else is an error (E0504). A string after `?`, `x? "loading the config"`, or a formatted
one, `x? fmt"loading {name}"`, is a note for the error's trace (**err.trace.1**), and does not change
it: a formatted note is evaluated only when an error passes there.

**err.bang.1** `x ?! "reason"` is as `x?`, except that an error (or `None`) does not go on: it
traps, with the reason ([Traps](traps.md)). It says the error cannot happen there; the reason is
required.

**err.try.1** `try block` is a `Result` (`prelude.result.1`): `Ok` of the block's value, or `Err`
of the first error its `?`s raise, which leaves the block. Its error is the error set of everything
its `?`s and `fail`s can raise. A `try` block whose `?`s are on `Option`s is an `Option` instead:
`Some` of the value, or `None` (E0506 if it mixes both). `return`, `break` and `continue` leave it
as they leave any block.

**err.catch.1** `try block catch { arms }` handles the block's errors: it is the block's value, or
the value of the first arm that matches its error. An arm `Type(p)` matches an error of that type
that `p` matches; any other pattern is matched against the error as usual, so `Parse::Empty`
matches that variant and `e` any error. An arm for a type the block cannot fail with is an error
(E0505), as is a `catch` on a block that cannot fail (E0505). An error no arm matches goes on, as
from `?`: the errors left are those of the types the arms do not cover. The arms have the block's
type (E0201).

**err.unused.1** A `Result` is not dropped unused: an expression statement, or `let _ =`, of type
`Result` is an error (E0503).

**err.discard.1** `discard(r, "reason")` drops the `Result` `r` on purpose, with the reason why.

**err.entry.1** An error cannot leave an **entry point**: `main` cannot declare errors (E0507),
nor can a `defer` block or a destructor fail (E0501). A test can fail.

**err.test.1** An error that leaves a test fails it, as a trap does, and is reported where it left
the test body.

**err.trace.1** An error has a trace: where it was raised (a `fail`, or a `?` on a `Result`'s
`Err`), then each `?` that passed it on from a call, with the note written after that `?`. The
trace is the task's, not part of the error's value: a new error starts it again, and an error
handled (by a `catch` arm, or as a `try` block's `Err`) leaves it empty, so an error the runtime
gives begins at the `?` that passes it on. An error another task fails with goes on with that
task's trace, and the errors suppressed with it: in the task that joins it, and in the one whose
scope it fails.

**err.trace.2** `Error`'s `e.notes()` (**err.suppressed.2**) gives the notes of the trace of the
error the innermost `catch` arm running caught, as a `Vec<&str>` in the order of the trace
(nearest where it was raised first), as `e.suppressed()` gives its suppressed errors: none outside
a `catch` arm, and none for a suppressed error. An `errdefer` block's own
errors do not touch the trace of the error going on. An error that leaves a test is reported with
its trace, innermost first, in every build.

**err.suppressed.1** An error is **suppressed** with another that goes on in its place: a scope's
failures after its first (**task.error.1**), with the error the scope fails with, and an error
raised in an `errdefer` block (**stmt.errdefer.1**), with the error the block runs for. A
suppressed error is kept until the error it goes with is handled, then dropped; an error that
leaves a test is reported with its suppressed errors, each shown as Moddil source, under its
trace.

**err.suppressed.2** Every error is an `Error`, the prelude's trait (every type is: no error type
is set apart). In a `catch` arm, `e.suppressed()` gives the errors suppressed with the error the
arm caught, as a `Vec<&dyn Error>` in the order they were suppressed (**err.suppressed.1**): the
arm keeps them while it runs, and they are dropped when it is left. Outside a `catch` arm an
error has none, as has a suppressed error itself; an error handled another way (as a `try`
block's `Err`) has its suppressed errors dropped there.
