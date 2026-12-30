# Loops

```rust
let mut i = 0;
while i < 10 { i += 1; }

let found = 'search: loop {
    loop {
        if done() { break 'search i; }
        i += 1;
    }
};
```

**expr.loop.1** `loop block` runs its block again and again until a `break` leaves it. The block's
type is `()` (E0201). The loop's value is that of the `break` that leaves it; its type is the type
of its `break` values (`()` for `break` without one), which all agree (E0201), or `!` if nothing
leaves it.

**expr.while.1** `while cond block` evaluates `cond`, a `bool` (E0201), and if it is `true` runs
the block, which has type `()`, and starts again; when `cond` is `false` the loop ends. Its type is
`()`. The condition may contain `let` conditions as `if` can ([`if`](if.md)), so
`while let p = e { … }` runs while `e` matches `p`.

**expr.for.1** `for p in e block` iterates: it evaluates `e` once, makes it an iterator with
`IntoIterator::into_iter` ([Collections](../collections.md)), and runs the block, of type `()`, for
each item `Iterator::next` gives, with `p` matched against it, until `next` gives `None`. Its type
is `()`. `break` and `continue` (and labels) work in it as in the other loops.

**expr.for.2** `e`'s type implements `IntoIterator` (E0402), and `p` matches every item (E0208).

**expr.for.lend.1** If `e`'s type implements `Lender` and not `IntoIterator`
([Collections](../collections.md), **iter.lend.1**), the loop takes `e` itself and calls
`Lender::next` of it: each item borrows the lender and ends with its turn of the block, so `p`'s
names are not kept past it (E0305). **expr.for.3** holds of a lender's `next` too.

**expr.for.lend.2** If `e` is a `&mut` borrow of a lender (and `IntoIterator` makes nothing of
it), the loop calls `Lender::next` of what it points to: the lender is borrowed for the loop,
and is its owner's again after it, with the items the loop did not take
(`for x in &mut lines { … }`, then `lines.next()`).

**expr.for.3** If the iterator's `next` can fail ([Collections](../collections.md), `iter.fails.1`),
the loop marks it with `?` after `e`: `for p in e? block` is the loop, with each call of `next`
marked as `next()?` is ([Errors](../errors.md), `err.question.1`), so an error it fails with goes on to
the innermost enclosing `try` block or out of the function, and leaves the loop. `e` itself is
evaluated once, and if it is a call that can fail the `?` marks it too
(`for x in list()? block`): its error goes on before the loop begins. Without the `?`, the loop's call of `next` is an unmarked call that can
fail (E0501); with it where neither `e` nor the iterator's `next` can fail, the `?` is an error
(E0504). An
iterator whose errors are a type parameter's (`I::Fails`) needs no mark (`iter.fails.1`). A note
after the `?`, `for p in e? "reading the log" block`, is the note of each call's step in an
error's trace (`err.trace.1`).

**expr.range.1** `a..b`, `a..=b` and `a..`, for `int`s `a` and `b`, are the prelude's `Range`,
`RangeInclusive` and `RangeFrom`, iterators of the integers from `a` up to but not including `b`,
up to and including `b`, and on without end.

**expr.break.1** `break` leaves the innermost enclosing loop, and `continue` goes on to its next
iteration (for `while`, evaluating the condition again). Outside a loop both are errors (E0109).
Both have type `!`.

**expr.break.label.1** A loop may be labelled, `'name: loop { … }`; `break 'name` and
`continue 'name` then act on that loop, from anywhere inside it. A label no enclosing loop has is
an error (E0110).

**expr.break.value.1** `break e` leaves a `loop` with the value of `e`. A `while` loop has no value,
so `break e` out of one is an error (E0212).
