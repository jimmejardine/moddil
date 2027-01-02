# Assignment

**expr.assign.1** `x = e` evaluates `e` and stores its value in the local `x`, whose type `e` must
have (E0201). The assignment has type `()`. Only a local, or a field of one ([Fields](fields.md)), can be
assigned to (E0206), and only if the local is declared `mut` (E0301).

**expr.assign.2** In `x = e`, `e` is evaluated first. Then the value `x` holds is dropped, if it
holds one, and the value of `e` is stored in `x`; last, the invariants and the refinements of what
`x` is part of are asked ([Contracts](../contracts.md), [Refinements](../refinements.md)).
Where the destructor of the old value traps, the value of `e` is stored in `x` all the same, and
they are asked, before the task unwinds further: so what an isolated scope leaves behind is never
a dropped value. This is so of each place that can be assigned to: a local, a field, an element,
and what a borrow or a box points to.

**expr.assign.compound.1** `x op= e`, for `op` one of `+ - * / % & | ^ << >>`, is `x = x op e`, with
the same types and traps.

**expr.assign.compound.2** For a type with an operator trait (`Add`, `Sub`, `Mul`, `Div`,
`Rem`), `x += e` calls it: `x = Add::add(x, e)`, the result stored back in `x`. Its `Output`
must be `x`'s type (E0201).
