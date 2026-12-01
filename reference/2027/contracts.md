# Contracts

Contracts are clauses after a function's signature: what must hold when it is called, and what
holds when it returns ([`specs/correctness.md`: Contracts as syntax](../../specs/correctness.md#contracts-as-syntax)).

**contract.1** `requires e` and `ensures e` follow the signature, any number of each, in the
order they are checked. Each `e` is a `bool` (E0201). A trait's method may have them too
(**contract.trait.1**).
`requires always e` is a precondition no checking policy may switch off; as no policy switches
any off yet, it is checked as `requires` is.

**contract.2** A contract is pure: it assigns nothing and calls no function with an effect or an
error (E1102).

**contract.requires.1** On entry, after the parameters are bound, each `requires` is evaluated;
one that is `false` traps (a broken precondition), and the trap is reported where the function
was called: a broken precondition is the caller's fault ([Traps](traps.md)).

**contract.ensures.1** When the function returns (at the end of its body, at `return`, or by `?`
on `None`), each `ensures` is evaluated with `result` naming the value returned; one that is
`false` traps at the clause (a broken postcondition). Leaving with an error checks none.

**contract.invariant.1** A struct's body may hold `invariant e`, any number of them, among its
fields: each a `bool` in which the fields are named as they are, borrowed (`invariant lo <= hi`),
and pure as a contract is (**contract.2**; E1102).
They are checked, in order, after a struct literal makes one (wherever it is written), and when a
method of its impls taking `&mut self` returns, of what `self` points to; one that is `false`
traps, `invariant broken`, at the literal or at the method's name. Outside the methods of the
struct's impls, a field changed in place checks them too, at the change: assigned (`p.lo = 5`,
`p.lo += 1`), or lent by `&mut` to a call (`grow(&mut p.items)`, `p.items.push(x)`), checked when
the call returns. Each struct the field is reached through by the fields written is checked,
innermost first (`r.span.lo = 10` checks `r.span`, then `r`); one reached through a borrow
(`r.lo`, `r` a `&mut Span`) checks what the borrow points to, and the struct that was lent it is
checked when the call it was lent to returns. A method of the struct's own impls may break them
while it runs: they are checked when it returns.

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

**contract.old.1** In an `ensures`, `old(e)` is the value `e` had on entry: `e` is evaluated then,
and kept as a copy if its type is `Copy`, or else as a clone (`e` itself is not moved), so its
type is `Clone` (E1103).
