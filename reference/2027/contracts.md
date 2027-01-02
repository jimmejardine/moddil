# Contracts

Contracts are clauses after a function's signature: what must hold when it is called, and what
holds when it returns ([`specs/correctness.md`: Contracts as syntax](../../specs/correctness.md#contracts-as-syntax)).

**contract.1** `requires e` and `ensures e` follow the signature, any number of each, in the
order they are checked. Each `e` is a `bool` (E0201). A trait's method may have them too
(**contract.trait.1**).
`requires always e` is a precondition no checking policy may switch off; as no policy switches
any off yet, it is checked as `requires` is.

**contract.2** A contract is pure: it assigns nothing, calls no function with an effect or an
error, and lends nothing of the function's by `&mut`: it neither borrows a parameter, or a place
reached through one, by `&mut`, nor gives one to a `&mut` parameter of what it calls (`v.pop()`,
`bump(c)`), which could change it (E1102). A `&mut` borrow of what the clause itself makes
(`xs.iter().all(…)`) changes nothing of the program's.

**contract.3** A `requires` and an `ensures` say what holds at the moment they are checked, and
nothing relies on them past it, so they may ask what differs at another: how much storage a buffer
has (`requires v.capacity() > v.len()`), how many owners a value has, the time. What the compiler
takes from one to leave a later check out is a comparison of numbers and lengths it has read,
until what it read them from is written. A refinement's predicate (**refine.pure.1**) and a
struct's invariants (**contract.invariant.3**) are relied on for as long as the value lives, and
may not.

**contract.requires.1** On entry, after the parameters are bound, each `requires` is evaluated;
one that is `false` traps (a broken precondition), and the trap is reported where the function
was called: a broken precondition is the caller's fault ([Traps](traps.md)).

**contract.ensures.1** When the function returns (at the end of its body, at `return`, by `?`
on `None`, or because a closure `escape`d to it, **expr.escape.1**), each `ensures` is evaluated
with `result` naming the value returned; one that is `false` traps at the clause (a broken
postcondition). The clauses are evaluated once the body's blocks are left, so after their `defer`
blocks have run and their values are dropped, and before the parameters are: they are asked of
what the caller is left with. Leaving with an error checks none.

**contract.invariant.1** A struct's body may hold `invariant e`, any number of them, among its
fields: each a `bool` in which the fields are named as they are, borrowed (`invariant lo <= hi`),
and pure as a contract is (**contract.2**; E1102).
They are checked, in order, after a struct literal makes one (wherever it is written), and when a
function of its impls is left, of each struct of that type it was lent by `&mut` (`self`, for a
method taking `&mut self`, and any other such parameter: `Span::set(&mut s, 5)`); one that is
`false` traps, `invariant broken`, at the literal or at the function's name. Anywhere else, a part
of a struct changed in place checks them too, at the change: a field assigned (`p.lo = 5`,
`p.lo += 1`), a part of one written (`p.items[0] = 5`), or a field or a part of it lent by `&mut` to
a call (`grow(&mut p.items)`, `p.items.push(x)`, `set(&mut p.items[0], 5)`), checked when
the call returns. Each struct the changed place is a part of is checked, innermost first, whatever
it is reached through, a field, an element, what an `Option` holds or a box (`r.span.lo = 10` checks
`r.span`, then `r`; `r.spans[i].lo = 10` checks `r.spans[i]`, then `r`), as each refined value is
(**refine.base.3**); one reached through a borrow (`r.lo`, `r` a `&mut Span`) checks what the
borrow points to, and the struct that was lent it is
checked when the call it was lent to returns. A field a pattern took out and a guard that fails
gives back is a field changed, where its name is bound `mut`: the struct is checked when it has
all its fields again, at the guard.

A function of the struct's own impls (of a trait's impl for it too) may break them while it runs, in
the structs it **holds** and no others: a struct that is one of its locals (`let mut s = self;`), and
the one a parameter borrows (`self`, `s: &mut Span`). Any other struct of the type is changed there
as it is anywhere: an element (`v[0].lo = 99`, `v` a `&mut Vec<Span>`), the value in an `Option`, a
tuple or another struct's field, what a view or a local of another name borrows, and everything
in the body of a closure. So a broken struct is one the function can name, and it is seen by other
code only if the function uses it whole. It is checked before each such use: before it is moved or
copied (returned, itself or in another value, failed with, given to a call or a collection, assigned),
before it is borrowed, by `&` or `&mut`, or its parameter's borrow is used as a value (`Some(&*self)`,
a capture, a `dyn` borrow, `let me = &*self;`, an argument of a function of other code, of a closure
or of a trait's default method), and before its parameter is assigned another borrow. What is changed
through a borrow taken of it is checked at each change. One use checks nothing: the borrow given to
a call, by its name, of a function one of the struct's impls defines (`self.grow()`, `Span::set(self,
5)`), which is again a function that holds the struct and knows it may be broken; but the clone of a
struct that is `Copy` copies it, and is checked first. A part of it is used as it is (`self.lo`, `&mut
self.items`).

What a function of its impls was lent, and what a call was lent a field of, is checked however
the function or the call is left, as a refined value is (**refine.base.3**): where it returns,
where it fails (`?`), and where it unwinds, a closure it was given having `escape`d through it
(**expr.escape.1**) or its task having been cancelled inside it (**task.cancel.1**). A trap
there is a trap while unwinding, which ends the program (**task.cancel.2**). An `invariant broken` trap ends the program
in an isolated scope too (**task.isolate.1**): the struct may live outside the scope, and would
be left with its invariant broken.

**contract.invariant.2** Of a struct with invariants that the function does not hold
(**contract.invariant.1**), which outside the functions of its impls is every one, nothing keeps a
`&mut` borrow of a field past the check (E0322), as nothing does of a part of a refined value
(**refine.base.3**):

- a `&mut` borrow of a field, or of a part of one, is an argument of a call and nothing else
  (`let r = &mut p.lo;` is the error);
- a pattern binds no field of it by a `&mut` borrow (`let Span { lo, .. } = &mut p;`, a `match`
  arm's `Span { lo, .. }` through a `&mut` borrow);
- a call lent a field, or a function of the struct's impls lent the struct, gives back nothing
  that may borrow it still (`p.items.iter_mut()`, `p.items.as_mut_slice()`, a method of its own
  that returns `&mut int`), fails with nothing that may, and is given nothing that keeps it, as
  its signature says (`out: &mut Vec<&mut int>`, `f: impl FnMut(&mut int from self)`). The same
  holds of what is given to a call that may run a function of its impls unseen: one given the
  struct for a type parameter with a bound (`run(&mut p, keep)`, `fn run<T: Each>(x: &mut T, …)`),
  and a method called on a `dyn` value of a trait that a struct with invariants has an impl of.



**contract.invariant.3**) are relied on for as long as the value lives, and
may not.

**contract.requires.1** On entry, after the parameters are bound, each `requires` is evaluated;
one that is `false` traps (a broken precondition), and the trap is reported where the function
was called: a broken precondition is the caller's fault ([Traps](traps.md)).

**contract.ensures.1** When the function returns (at the end of its body, at `return`, by `?`
on `None`, or because a closure `escape`d to it, **expr.escape.1**), each `ensures` is evaluated
with `result` naming the value returned; one that is `false` traps at the clause (a broken
postcondition). The clauses are evaluated once the body's blocks are left, so after their `defer`
blocks have run and their values are dropped, and before the parameters are: they are asked of
what the caller is left with. Leaving with an error checks none.

**contract.invariant.1** A struct's body may hold `invariant e`, any number of them, among its
fields: each a `bool` in which the fields are named as they are, borrowed (`invariant lo <= hi`),
and pure as a contract is (**contract.2**; E1102).
They are checked, in order, after a struct literal makes one (wherever it is written), and when a
function of its impls is left, of each struct of that type it was lent by `&mut` (`self`, for a
method taking `&mut self`, and any other such parameter: `Span::set(&mut s, 5)`); one that is
`false` traps, `invariant broken`, at the literal or at the function's name. Anywhere else, a part
of a struct changed in place checks them too, at the change: a field assigned (`p.lo = 5`,
`p.lo += 1`), a part of one written (`p.items[0] = 5`), or a field or a part of it lent by `&mut` to
a call (`grow(&mut p.items)`, `p.items.push(x)`, `set(&mut p.items[0], 5)`), checked when
the call returns. Each struct the changed place is a part of is checked, innermost first, whatever
it is reached through, a field, an element, what an `Option` holds or a box (`r.span.lo = 10` checks
`r.span`, then `r`; `r.spans[i].lo = 10` checks `r.spans[i]`, then `r`), as each refined value is
(**refine.base.3**); one reached through a borrow (`r.lo`, `r` a `&mut Span`) checks what the
borrow points to, and the struct that was lent it is
checked when the call it was lent to returns. A field a pattern took out and a guard that fails
gives back is a field changed, where its name is bound `mut`: the struct is checked when it has
all its fields again, at the guard.

A function of the struct's own impls (of a trait's impl for it too) may break them while it runs, in
the structs it **holds** and no others: a struct that is one of its locals (`let mut s = self;`), and
the one a parameter borrows (`self`, `s: &mut Span`). Any other struct of the type is changed there
as it is anywhere: an element (`v[0].lo = 99`, `v` a `&mut Vec<Span>`), the value in an `Option`, a
tuple or another struct's field, what a view or a local of another name borrows, and everything
in the body of a closure. So a broken struct is one the function can name, and it is seen by other
code only if the function uses it whole. It is checked before each such use: before it is moved or
copied (returned, itself or in another value, failed with, given to a call or a collection, assigned),
before it is borrowed, by `&` or `&mut`, or its parameter's borrow is used as a value (`Some(&*self)`,
a capture, a `dyn` borrow, `let me = &*self;`, an argument of a function of other code, of a closure
or of a trait's default method), and before its parameter is assigned another borrow. What is changed
through a borrow taken of it is checked at each change. One use checks nothing: the borrow given to
a call, by its name, of a function one of the struct's impls defines (`self.grow()`, `Span::set(self,
5)`), which is again a function that holds the struct and knows it may be broken; but the clone of a
struct that is `Copy` copies it, and is checked first. A part of it is used as it is (`self.lo`, `&mut
self.items`).

What a function of its impls was lent, and what a call was lent a field of, is checked however
the function or the call is left, as a refined value is (**refine.base.3**): where it returns,
where it fails (`?`), and where it unwinds, a closure it was given having `escape`d through it
(**expr.escape.1**) or its task having been cancelled inside it (**task.cancel.1**). A trap
there is a trap while unwinding, which ends the program (**task.cancel.2**). An `invariant broken` trap ends the program
in an isolated scope too (**task.isolate.1**): the struct may live outside the scope, and would
be left with its invariant broken.

**contract.invariant.2** Of a struct with invariants that the function does not hold
(**contract.invariant.1**), which outside the functions of its impls is every one, nothing keeps a
`&mut` borrow of a field past the check (E0322), as nothing does of a part of a refined value
(**refine.base.3**):

- a `&mut` borrow of a field, or of a part of one, is an argument of a call and nothing else
  (`let r = &mut p.lo;` is the error);
- a pattern binds no field of it by a `&mut` borrow (`let Span { lo, .. } = &mut p;`, a `match`
  arm's `Span { lo, .. }` through a `&mut` borrow);
- a call lent a field, or a function of the struct's impls lent the struct, gives back nothing
  that may borrow it still (`p.items.iter_mut()`, `p.items.as_mut_slice()`, a method of its own
  that returns `&mut int`), fails with nothing that may, and is given nothing that keeps it, as
  its signature says (`out: &mut Vec<&mut int>`, `f: impl FnMut(&mut int from self)`). The same
  holds of what is given to a call that may run a function of its impls unseen: one given the
  struct for a type parameter with a bound (`run(&mut p, keep)`, `fn run<T: Each>(x: &mut T, …)`),
  and a method called on a `dyn` value of a trait that a struct with invariants has an impl of.

And no function of its impls gives back, or fails with, a `&mut` borrow of a struct of that type
it was lent (`fn lo_mut(&mut self) -> &mut int`, or a view that holds one; E0322, at its result
type, or its name): it
gives a value back, or takes a closure that changes the field. Inside the function such a borrow of
a struct it holds is free (`let lo = &mut self.lo;`, and by a pattern, `let Span { lo, .. } = &mut
self;`): the struct is checked before it is used whole and where the function is left, and no
borrow of a field may be in use there (E0305).

**contract.invariant.3** An invariant gives the same answer for the same struct, whenever and
wherever it is asked, as a refinement's predicate does (**refine.pure.1**): what its calls may
run, in any depth, gives nothing that can differ for the same value (E1102, at the struct's first
invariant, naming the calls), for each instance of a generic struct the program reaches. With
`invariant v.capacity() >= 8` a clone of a struct would break it, and with `invariant
Rc::strong_count(r) == 1` another handle would, with no change made to the struct and nothing
checked. A method of a `dyn` value and a closure count as what the program makes such values of.
What an `unsafe` block in an invariant reads through a raw pointer is its text's to answer for
(**expr.unsafe.2**): that nothing else changes it. A program of more instances than are walked is
as **refine.pure.1** says (E1004).

**contract.invariant.4** An invariant does not read a field that holds a `&mut` borrow (E1105, at
the struct's first invariant): with `view Head { v: &mut Vec<int>, invariant v.len() > 0 }`,
`h.v.clear()` changes what the field borrows and not the view, so nothing would check it. It may
read the view's other fields, and a field that holds a shared borrow, whose value nothing changes
while the view is there. A generic struct is asked for each instance the program reaches.

**contract.trait.1** A trait's method's contracts bind every impl of it: they are checked on
entry to and return from each impl's method, as its own are, and its own after them on entry. They
are written in the trait's file and scope, and name the method's parameters as the trait does,
each the impl's argument as a borrow (operators and methods read through it), with `result` the
value returned and `old(e)` as **contract.old.1** says: a number, `bool` or `char` as it is, and
anything else as a borrow, so an `ensures` cannot name an argument the impl's method has moved
(E0303 at the method): `old(name.len())` keeps what it needs on entry. A broken `requires` is the caller's
fault, reported where it called; a broken `ensures` is reported at its clause, in the trait. A
method of the trait with a body has them as a function has. A parameter that destructures
(`(x, y): (int, int)`) gives its contracts the names its pattern binds, as the trait writes it.
An anonymous impl's method (**expr.anon-impl.1**) is bound as any impl's is where it is called
through `dyn`, as a handler or a `dyn` borrow is; a call that names the anonymous impl's own type
is not checked yet.

**contract.old.1** In an `ensures`, `old(e)` is the value `e` had on entry: `e` is evaluated then,
and kept as a copy if its type is `Copy`, or else as a clone (`e` itself is not moved), so its
type is `Clone` (E1103).

**contract.certain.1** A check that cannot pass is an error when compiling (E1104): one whose
condition what is known where it stands shows to be false, whichever way control came there, so
that it would trap whenever it ran. Those checks are a call that breaks a `requires` of the
function it calls, reported at the call, as its trap would be (`withdraw(account, -5)` against
`requires amount > 0`); an index or a part outside its array or slice (`[1, 2, 3][5]`,
`xs[xs.len()]`, `&xs[3..1]`); `/` or `%` by zero; `+`, `-`, `*` or `/` of `int`s whose result is
no `int` (the least `int` divided by `-1`); and a struct's invariant, a comparison of its fields,
wherever it is checked: where a literal makes the struct, where a method that may write it
returns, and where a field of it is assigned outside its methods (`Span { lo: 5, hi: 1 }` against
`invariant lo <= hi`). What is known is what the
function's own code gives of its `int`s and of its slices' and arrays' lengths: what was assigned,
the side of a branch taken, a check passed before; of a callee, the `requires` that compare its
parameters, up to the first clause that may itself trap as it is evaluated (`requires n + 1 > 0`),
and its trait's are not among them. The message says what is known of the values (`index 5 of an
array of length 3`), those of a `requires` by the names its function gives them, as that
function's (`` `withdraw`'s `amount` is -5 ``). A check written once may run at several places: a
`defer`'s body on each way out of its scope, an `ensures` and a method's invariants at each
`return`. It is an error only if it cannot pass at any of them a path comes to, and then once,
with what is known at each. A check that may pass is no error, whatever is likely: a value from a
parameter, from a call or of another number type, a loop's counter that is in range some of the
times around, a length that is a const parameter, and one way of two into the check that passes
are each left to the check when the program runs. Nothing is reported of code no path reaches:
after a `return` or a call of a function that never returns, on the side a condition never takes,
or after another check that cannot pass.

**contract.certain.2** Some checks that cannot pass are no error. A trap written to trap is what
its code means: a failed `assert`, `unreachable`, `todo`, and an error `?!` says cannot happen
([Traps](traps.md)); a broken `ensures` is its function's, and is not reported either. Nothing is
reported in the body of a `test`, whose trap may be what it is there for (the functions it calls
are checked as any other), nor in a closure's body, which an isolated scope's body is
(**task.isolate.1**); in a branch of an `if const` on the target or the configuration, which is
some builds' code only (**comptime.target.1**), or in what a derive or a template made
(**comptime.template.2**); in a const item's value, whose trap is E1004 (**comptime.static.1**);
or in code that runs only while a trap or a cancellation unwinds.
