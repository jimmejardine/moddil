# Views

A **view** is a value that holds borrows. Like a borrow, it is second-class
([Borrows](borrows.md)): it lives in parameters, locals and other views, and is passed down and
returned under the same rules, never stored in owned data.

**view.1** `view Name<…> { f: T, … }` declares a struct whose fields may hold borrows and views;
it is otherwise a struct ([Structs](items/structs.md)), built, read and matched as one.

**view.infect.1** A value is a view if its type is a borrow, a closure, a view, or a tuple, array,
struct or enum whose type holds one, including through its type arguments: `Option<&int>`,
`(&str, int)` and `Wrap<&int>` are views. So a type argument may be a borrow.

**view.2** A field of a struct or enum that is not a view cannot hold a borrow or a view (E0309).
A function returning a view follows the rules for returning a borrow
([Functions](items/functions.md)).

**view.borrow.1** A view borrows what its borrows borrow, for as long as it is used: building one
lends it the borrows it is built from, reading a field of one gives a borrow it holds, and a call
that changes a view through `&mut` (`v.push(&x)`) lends it what the call's other arguments borrow.
A call whose result type, as the function declares it, holds no borrow, gives a result borrowing
what its arguments hold, not the borrows passed for them: `it.next()` gives what the iterator
borrows. The rules of [Borrows](borrows.md) apply to all of these (E0305 to E0308). So a method
of an impl whose trait's result holds no borrow (`fn next(&mut self) -> Option<Self::Item>`)
returns only borrows the value it is called on holds, not a borrow of that value itself or of
what it owns (`&self.at`, a `String` field's text, what a `Box` field points to: E0308), for a
parameter the trait takes as a borrow: its callers may drop the value while they use the result.
A trait says otherwise with `from` ([Functions](items/functions.md), **item.fn.ret-borrow.2**).

**view.borrow.2** A borrow is followed to wherever it can be kept, not only into the place a
statement names. The rules:
- **A write through a borrow.** A value written through a borrow (`*g = Some(&v)`, `g.r = &v`, a
  `Box`'s or a `Vec`'s element, a `&mut` a pattern binds, an `iter_mut` item) goes into every
  place the borrow may point to, which then borrows what the value does.
- **A call.** A call may keep what any of its arguments borrows in any place an argument gives
  it `&mut` access to, the argument itself or what it holds (a view's `&mut` field, a closure's
  captured `&mut`), if that place's type can hold such a borrow. A parameter the function
  declares as a type parameter is given only what its own argument holds, and what the
  function's signature lets reach it: another argument given for the same type parameter, or
  for one a bound ties to it (`fn put<T>(slot: &mut Option<T>, v: T)`, `S: Sink<T>`). A closure
  argument may keep what the bound gives it by value (`F: FnMut(T)`), and not what the bound
  lends it by borrow (`F: Fn(&T)`), nor a lender's item (**iter.lend.1**).
- **What a body may do with what it is lent.** The signature a body's callers see is its own;
  for an impl's method, the trait's; for a closure, the bound it is given for (a closure given
  for no bound, or for a `dyn` type, is held to the strictest reading). A parameter that
  signature declares as a borrow or a view is *lent*: the callers may have made the borrow for
  the call alone. A body does not put a lent borrow where it outlives the call, in what another
  parameter reaches, unless that parameter is declared as what keeps one (a `&mut` of a type
  that holds borrows, a view with a `&mut` field); it never puts there a borrow of its own
  local, nor a borrow of what a parameter points to into what that same value holds. Each is
  E0308.
- **What a result may hold.** Where the signature the callers see declares a result that holds
  no borrow and names no `from`, the result holds only what the values given hold, never a
  borrow passed as one (E0308): `fn first<T>(xs: &Vec<T>) -> T` gives what an element holds,
  and `fn id<S: Mk<&X>>(x: &X) -> S { S::mk(x) }` is refused, since its callers could not tell
  `S` borrows `x`. A closure's result holds what its arguments hold, if given by value, and what
  it captured; not a borrow of what the closure owns.
- **A type not known in the body.** A value of a type parameter, an associated type, an
  `impl Trait` or a `dyn` type may hold borrows the body cannot see: it is treated as a place
  that may keep one (and as a value that may hold one) unless a bound in scope says the type is
  `Owned` (**alloc.owned.1**), or the `dyn` type's trait has `Owned` as a supertrait.

```rust
let mut o: Option<&Vec<int>> = None;
{
    let v: Vec<int> = [1, 2, 3];
    let g = &mut o;
    *g = Some(&v);                 // `o` borrows `v` from here on
}                                  // E0308: `v` is dropped while `o` still borrows it

fn stash(slot: &mut Option<&Vec<int>>) {
    let v: Vec<int> = [1];
    *slot = Some(&v);              // E0308: a borrow of a local, kept in a view the caller lent
}

trait Sink<T> { fn put(&mut self, x: T); }
view Keep { o: &mut Option<&Vec<int>> }
impl Sink<&Vec<int>> for Keep {
    fn put(&mut self, x: &Vec<int>) { *self.o = Some(x); }   // kept: its callers give `T` by value
}
fn fill<S: Sink<&Vec<int>>>(s: &mut S) {
    let v: Vec<int> = [1];
    s.put(&v);                     // E0308: `s` may keep the borrow of the local `v`
}
```
