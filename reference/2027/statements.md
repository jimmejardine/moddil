# Statements

```rust
let limit: int = 10;
let mut total = 0;
total += limit;
```

**stmt.let.1** `let p = e;` evaluates `e` and binds its value to `p`: a name, `mut name`, or `_`,
which binds nothing. With a type, `let p: T = e;`, the value must have type `T` (E0201); without
one, the binding has `e`'s type.

**stmt.let.pattern.1** More generally, `let p = e;` binds any pattern that matches every value of
its type ([Patterns](patterns.md)): `let (a, b) = pair;`, `let Point { x, y } = p;`.

**stmt.let.else.1** `let p = e else block;` may use a pattern that can fail. If `e` matches `p`, the
names are bound as for `let`; if not, the block runs. The block must not finish normally: its type
is `!`, as when it ends in `return`, `break` or `continue` (E0210). The block does not see the
pattern's names.

**stmt.let.uninit.1** `let x;` and `let x: T;` declare a name without a value; an assignment
`x = e` gives it one, and its type is the one written or the one its assignments give. Using `x`
where some path to that point has not assigned it is an error (E0303), as is using a moved value. A
name declared without `mut` may be assigned once on each path: assigning it where it may already have
a value is E0301. Only a single name may be declared this way, not a pattern, and not with `else`.

```rust
let size;
if wide { size = 80; } else { size = 40; }
```

**stmt.let.scope.1** A binding is in scope from the statement after its `let` to the end of the
enclosing block, not in its own initialiser. A later `let` of the same name shadows it.

**stmt.defer.1** `defer block` runs `block` once, when the enclosing block is left: at its end, by
`break`, `continue` or `return`, with an error ([Errors](errors.md)), or as its task unwinds
([Concurrency](concurrency.md), **task.cancel.1**); a trap that ends the program runs none. The
`defer` blocks of a block run last first, with its values dropped
among them ([Ownership](ownership.md)). A `return` value is evaluated before them. The block has
type `()` (E0201), cannot fail (E0501), and cannot leave itself with `return`, or with `break` or
`continue` out of it (E0313).

**stmt.errdefer.1** `errdefer block` is as `defer`, but runs only when the enclosing block is left
with an error. Its own errors are suppressed (**err.suppressed.1**): an error raised in it ends it,
and the error that left the block goes on.

**stmt.expr.1** An expression followed by `;` is evaluated and its value discarded. A block-like
expression (such as `if`) may stand as a statement without `;`; then its type must be `()` (E0201).
