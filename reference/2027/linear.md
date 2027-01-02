# Linear types

A **linear** value must be consumed explicitly, on every path, and is never dropped: a
transaction committed or rolled back, a file closed or aborted, so that the cleanup's error is
always reported ([`specs/resources.md`](../../specs/resources.md)).

**lin.1** `linear struct T { … }` declares a linear type. A type that holds a value of a linear
type is linear too: a struct or enum with a field of one, a tuple or array of one, and so an
`Option<Txn>`, or a closure that captures one. A type parameter is not linear by itself.

**lin.consume.1** A linear value is **consumed** by moving it: into a call that takes it by value,
into a field, or out as a result, each of which hands the duty to consume it on. A pattern that
takes it apart (`let Txn { id } = self`) consumes it; its fields that are linear are then left to
be consumed in turn. An array of linear values is consumed by a pattern that takes it apart
(**own.move.array.1**), `let [a, b] = txns;`: each element is then consumed in turn, so one the
pattern does not bind is an error (E0318). Outside its type's module its private fields cannot be named, so code there
consumes it by calling the methods that take it by value (`commit(self)`, `rollback(self)`). A
place that may still hold a linear value where it would be dropped is an error (E0318): at the end
of its scope, on a `?` or `return` path, where it is assigned again, or where an expression that
makes one is discarded.

**lin.cancel.1** A task is cancelled only where it suspends (task.cancel.1). So at each call that
may suspend, the linear values held must be consumed on the cancellation path too, which runs the
scopes' `errdefer` blocks and drops (E0318 at the call): typically by an `errdefer` that consumes
them.

**lin.errdefer.1** An `errdefer` whose body names a local of a linear type runs only if that local
still holds its value: where it was consumed already, as by a `commit` that then failed, there is
nothing for it to clean up. So `errdefer { txn.rollback(); }` before the work and `txn.commit()?`
after it consume the transaction on every path.

**lin.forbid.1** A linear type cannot be `Copy` or `Clone`, which would make a second value to
consume, nor implement `Drop`, whose destructor would end a value without consuming it; nor is it
the base of a refinement (**refine.1**), a value the predicate does not hold of being dropped; and
a linear value cannot become a `Box<dyn Trait>`, which is dropped without its type being known
(E0319).

**lin.generic.1** A type parameter may be given a linear type unless the generic code may drop a
value of it: found from its body, as the body drops a value holding one (on any path, a
cancellation's included) or gives one to a function or type that may (E0320). So `Option<T>` and
`fn keep<T>(x: T) -> T` take a linear type, and `drop`, `Vec<T>`, `Box<T>` and `Rc<T>` (so
`to_rc`) do not: a `Vec`'s or `Box`'s buffer drops its elements, and an `Rc` its value. A trait's
method called on a type parameter is the impl's, checked where the impl is written.

**lin.abandon.1** Each `linear struct` implements the prelude's `Abandon`, `fn abandon(self)`
(E0321 without one, and for any other type). It is checked as a destructor is: written beside
the struct, for all its type arguments (E0411), and it cannot fail. When a trap in an isolated
scope (task.isolate.1) unwinds a task, each linear value it still holds is abandoned where an
ordinary value would be dropped: a `linear struct` by its `abandon`, and a value that holds
linear ones by abandoning those. That is the only place a linear value is ever dropped: every
other path consumes it. A `linear struct` taken apart by a pattern in its own module has its
fields moved out, so nothing is left to abandon.
