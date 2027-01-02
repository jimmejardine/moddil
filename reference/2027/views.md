# Views

A **view** is a value that holds borrows. Like a borrow, it is second-class
([Borrows](borrows.md)): it lives in parameters, locals and other views, and is passed down and
returned under the same rules, never stored in owned data.

**view.1** `view Name<…> { f: T, … }` declares a struct whose fields may hold borrows and views;
it is otherwise a struct ([Structs](items/structs.md)), built, read and matched as one.

**view.infect.1** A value is a view if its type is a borrow, a closure, a view, or a tuple, array,
struct or enum whose type holds one, including through its type arguments: `Option<&int>`,
`(&str, int)` and `Wrap<&int>` are views. So a type argument may be a borrow.

**view.hold.1** *What a value may hold.* Every rule here that asks something of a type asks it
of what a value of the type may hold or reach, not of how the type is written: its fields with
its arguments in place, each variant's, a tuple's and an array's elements, a closure's captures,
what a `Box`, an `Rc` or a raw pointer points to, what a borrow borrows (the bytes of a `&str`
among them), and each type argument, whatever the fields show of it (an `Rc<&int>` holds its
`&int` behind a pointer). An associated type is what its impl says, where the type it is of is
known (`struct W<X: Has> { v: X::T }` holds an `X::T`, and a `W<A>` what `A`'s `T` is). A type
that holds itself is asked once. Where it cannot be known (a type parameter, an associated type
of one, an `impl Trait`, a `dyn` value, or a type nested past a depth) the value may hold
anything: a borrow, a `&mut`, a cell, a buffer.

**view.2** A field of a struct or enum that is not a view cannot hold a borrow or a view (E0309).
It may hold a `dyn` value (`struct Scene { shapes: Vec<Box<dyn Shape>> }`, a stored closure's
`dyn Fn…`): the struct is then a type that may hold a borrow where its `dyn` value may
(**view.hold.1**, **view.borrow.4**), as a `Vec<Box<dyn Shape>>` is, and is not `Owned` unless
the trait has `Owned` as a supertrait (**alloc.owned.1**).
A function returning a view follows the rules for returning a borrow
([Functions](items/functions.md)).

**view.borrow.1** A view borrows what its borrows borrow, for as long as it is used: building one
lends it the borrows it is built from, and reading a field of one gives a borrow it holds. The
rules of [Borrows](borrows.md) apply to all of these (E0305 to E0308). A value does not hold a
borrow of itself: a borrow of part of a value is not stored in that value through a borrow of it
(`self.r = &self.v`, `m.r = &m.v` for `m = &mut b`), and a value whose destructor could read a
borrow of a part of the same local when it is dropped is refused where it is dropped (E0308).

**view.borrow.2** A borrow is followed to wherever it can be kept, not only into the place a
statement names: a value written through a borrow (`*g = Some(&v)`, `g.r = &v`, a `Box`'s or a
`Vec`'s element, a `&mut` a pattern binds, an `iter_mut` item) goes into every place the borrow
may point to, which then borrows what the value does; and a call puts what its arguments borrow
wherever the function's signature permits (**view.borrow.3**).

**view.borrow.3** *What a signature permits.* A function's signature says all its callers and
its body know of each other. **At a call, the function is taken to do everything its signature
permits; in a body, only what the signature permits is allowed** (E0308, or E0310 where a `from`
would permit it). Both are read off the signature by the same rules, which follow; nothing else
about the function called, or about its callers, is used.

Of each argument a signature tells two things apart: the *borrow passed*, where the parameter is
declared `&T` or `&mut T` (the borrow of what it points to), and *what it holds*: the borrows in
the value given, or in the value the borrow passed points to. An argument given by value is all
held. A parameter declared a borrow or a view (a type that holds borrows as it is written, type
parameters aside) is *lent*: its callers may have made its borrows for the call alone. The
signature a body's callers see is its own; for an impl's method, the trait's
(**view.borrow.5**); for a closure, the bound it is written for (**view.borrow.6**).

- **The result.** A result declared a borrow or a view holds the borrows passed for, and held
  by, the parameters of its `from` clause; without one, every lent parameter
  (**item.fn.ret-borrow.1**). A parameter of a type parameter's type is among them only if the
  `from` names it, and of a parameter a `from` does not name the result holds no borrow written
  in the parameter's type. A `from` on a result that is declared with no borrow adds the borrow
  passed for the parameters it names (**item.fn.ret-borrow.2**). Besides, a result holds what is held
  by each argument whose declared type can reach the result's (**view.borrow.4**):
  `fn first<T>(xs: &Vec<T>) -> T` gives what an element holds, never the borrow of `xs`. An
  `impl Trait` result may hold what any argument of a type parameter's type holds.
- **What a borrow can be of.** Where a call is made, a borrow it gives or keeps is of an
  argument only if the types there allow it: a `&str` a call gives is no borrow of an `int`
  it was lent, which holds no text. That says nothing of an argument whose type the function
  does not know, as it is declared (a type parameter, an associated type, a `dyn` or `impl
  Trait` value, or a type that holds one): the function is written for every type, and what it
  gives may be of any. `core::gpu::bytes(&x)`, a `&[u8]` of a `&T`, borrows `x` whatever `x`
  is.
- **The error.** What a function fails with (`with fail(E)`) holds what a result of type `E`
  with no `from` would; an `E` declared with no borrow holds, of a parameter declared a borrow,
  only what the value it points to holds. A call's error is followed like its result, and so is
  what a body fails with: not a borrow of its own locals (E0308).
- **Another argument's place.** A place an argument gives `&mut` access to (the argument
  itself, a view's `&mut` field, what a closure captured by `&mut`) may keep the borrow passed
  for, and what is held by, any other argument, if the place's declared type holds a borrow as
  it is written (`slot: &mut Option<&Vec<int>>`, `xs: &mut Vec<&T>`); and what is held by an
  argument whose declared type can reach the place's (`fn put<T>(slot: &mut Option<T>, v: T)`).
  What an argument holds may be moved within what it reaches. A handler the function uses
  (`with Logger`) is an argument too, lent for the call. Nothing else is kept: a lent
  borrow does not outlive the call in a place whose declared type does not say so.
- **What a parameter's `from` names.** `out: &mut Out from x` (or `from (x, y)`) says the place
  `out` gives `&mut` access to may keep the borrow passed for `x`, and what that holds, whatever
  the two types show: `fn add(out: &mut Vec<Box<dyn Get>> from x, x: &Node)`, and `fn visit(&mut
  self from n, n: &Node);` in a trait (**view.borrow.5**). The parameter is a `&mut` borrow of
  what may hold a borrow, or a value that may (a view, a closure); each name is another parameter, a borrow, a
  view or of a type parameter's type (E0310).
- **Nowhere else.** Shared access keeps nothing: a place that can be changed through `&`
  holds no borrow (**core.cell.2**, **alloc.owned.1**).

```rust
fn stash(slot: &mut Option<&Vec<int>>) {
    let v: Vec<int> = [1];
    *slot = Some(&v);              // E0308: a borrow of a local, kept in a place the caller lent
}
fn keep<T>(slot: &mut Option<T>, x: &Vec<int>) { … }   // cannot keep `x`: nothing ties it to `T`
fn id<S: Mk<&Vec<int>>>(x: &Vec<int>) -> S { S::mk(x) } // may: the bound names the borrow's type
```

**view.borrow.4** *Types the signature does not know.* A value of a type parameter, `Self`, an
associated type, an `impl Trait` or a `dyn` type may hold borrows the function cannot see, and may
give `&mut` access to a place it cannot see. **Such a value is taken to keep any borrow the call
is given, and to hold any borrow it could have been made with, unless the signature shows that
it cannot.** A call is checked for every type its caller may give, and an impl for every bound it
may be used through, so only the signature can show it. A bound in scope that says the type is
`Owned` (**alloc.owned.1**), or a `dyn` type whose trait has `Owned` as a supertrait, shows the
value holds no borrow. The rest is which declared type *reaches* which: a value of the first
could be made into, or put in, a value of the second. One type reaches another only by what
follows, each for the reason it gives:

- **A type parameter reaches itself, and each type naming it**: `T` reaches `Option<T>` and
  `&mut Vec<T>`, and `Self::Item` is reached from `Self`.
- **A type parameter with no bound is only moved.** The body is checked knowing nothing of
  `T`: it calls no method of a `T`, makes a `T` of nothing else, and cannot look in one. So
  nothing given for another parameter becomes a `T` (`fn keep<T>(slot: &mut Option<T>, x:
  &Vec<int>)` cannot keep `x`); an argument given by value or behind `&`, whose type holds no
  `&mut` (a view's field is one it holds) and names no other type not known, is a place that
  keeps nothing (the `xs` of
  `fn len<T>(xs: &Vec<T>)`, the `x` of `fn push<T>(xs: &mut Vec<T>, x: T)`); and through a
  `&mut Vec<T>` the function changes the `Vec` alone, never a place one of its `T` values has
  `&mut` access to. A closure bound on the type parameter, or one that gives its closure a
  value of it (`F: FnMut(&mut T)`), lets the function call a `T` or have one changed: none of
  this holds then.
- **A bound ties every type it names** (a bound that is not a closure's: `S: Sink<T>`,
  `I: Iterator<Item = T>`). Its impl knows them all, so each reaches each other; and so do the
  types its supertraits, the bounds of its associated types and the trait's own `where`
  clauses name, read for the bound's types. In a trait, `Self` and the trait's type
  parameters reach each other. The borrows as written (what the lent parameters are, the
  borrow passed included) reach the bound's types, and are reached from them, only where the
  bound names a type that holds borrows as written (`S: Sink<&Vec<int>>`), or the trait's
  declaration lets a method put one in a value of those types or take one out: a method takes
  a value or a place that holds borrows as written (not a borrow that is only lent, `&Node`),
  gives such a place, or makes a result that is no borrow `from` one. Every impl's body is
  checked against the trait's declaration (**view.borrow.5**), so no impl does what the
  declaration does not let it.
- **A closure bound says which borrows it lends** (**view.borrow.6**): `F: Fn(&T) -> U` makes
  a `U` of a borrow of a `T`. Where a signature's only bounds are closures', the borrow of a
  place becomes a type parameter's value only if the place holds a value of a type a closure
  is lent: the function, checked with the types it declares, passes its closures no other
  borrow.
- **A `from` clause names every argument whose borrows the result holds**
  (**item.fn.ret-borrow.1**), and the body is held to it (E0310): of a parameter it does not
  name, the result holds only what the parameter's values of a type parameter's type hold,
  where that type reaches the result's.
- **`dyn` and `impl Trait`.** Any value can be made a `dyn` value, and the trait's
  declaration is all a signature shows of one (**view.borrow.5**). So an `impl Trait` result
  declared with no `from` holds all the call was given, the borrows passed included. A result
  that holds a `dyn` value does of each argument whose type holds one not known here (a type
  parameter's, a `dyn` value, a closure), whose borrows the body cannot see; of an argument
  whose type is known, the body shows every borrow that reaches the result, so it holds only
  what a `from` clause names (E0308 in the body otherwise). A
  place that owns a `dyn` value which may hold a borrow (`&mut Box<dyn Trait>`,
  `&mut Vec<Box<dyn Trait>>`) keeps what every other argument holds, and the borrow passed
  for it: but not a borrow that is only lent, of a type known to the signature that holds no
  borrow (`&str`), which it keeps only where the declaration of the value's trait lets a method
  keep one (the body shows every other such borrow put there: E0308); and a bound whose trait has a
  method that takes or gives such a value, or gives an `impl Trait`, ties it to the types the bound
  names. A struct that holds such a value in a field is asked as the value is (**view.hold.1**), so
  no type hides one. A stored closure was written for no bound of the function that calls it: what
  it is lent may be in its result, and in a place it is lent too, where the type of that is not
  known here (`f: &dyn Fn(&String, &mut T)` may put the first in the second).

Reaching composes. Type parameters no bound relates do not reach each other:
`fn pair<T, U>(a: &mut T, b: U)` cannot put `b` in `*a`.

```rust
trait Get { fn get(&self) -> int; }
fn boxed(v: &Vec<int>) -> Box<dyn Get> from v { … }   // the result may borrow `v`
fn make(kind: &str) -> Box<dyn Get> { … }        // holds no borrow of `kind`: no `from` names it
fn wrap<T: Get>(x: T) -> Box<dyn Get> { … }      // holds what `x` does: a `T` is not known
fn fire(to: &mut Vec<Box<dyn Get>>, v: &Vec<int>) { … }    // `*to` keeps no borrow of `v`
fn fill<T: Get>(out: &mut Vec<Box<dyn Get>>, x: T) { … }   // `*out` may keep what `x` holds
trait Owning: Owned { fn get(&self) -> int; }
fn owned(v: &Vec<int>) -> Box<dyn Owning> { … }  // holds no borrow: the trait says so
fn count<T>(xs: &Vec<T>, x: T) -> int { … }      // keeps nothing: a `T` is only moved
fn run<T, F: FnMut(&mut T)>(x: &mut T, f: F) { … }   // `f` may change what `*x` holds
```

**view.borrow.5** *Traits.* A trait's declaration of a method is the signature of every impl's
method: the impl's body may do only what the trait's declaration permits, read with `Self` and
the trait's type parameters as types not known, whatever the impl's types are; and a call of the
method, through a bound, a `dyn` type or an impl that is known, assumes all the declaration
permits. So an impl for a borrow or a view keeps or returns its `self` only where the trait
says: `trait AsVec { fn as_vec(self) -> &Vec<int> from self; }`, and
`fn next(&mut self) -> Option<Self::Item>` gives only what `*self` holds, not a borrow of
`*self` or of what it owns (`&self.at`, a `String` field's text: E0308), unless the trait says
`from self`. A method's own type parameters reach `Self` only through a bound of the method.

```rust
trait Sink<T> { fn put(&mut self, x: T); }
view Keep { o: &mut Option<&Vec<int>> }
impl Sink<&Vec<int>> for Keep {
    fn put(&mut self, x: &Vec<int>) { *self.o = Some(x); }   // kept: `T` reaches `Self`
}
fn fill<S: Sink<&Vec<int>>>(s: &mut S) {
    let v: Vec<int> = [1];
    s.put(&v);                     // E0308: `s` may keep the borrow of the local `v`
}
trait Visitor { fn visit(&mut self, n: &Node); }
impl Visitor for Collect {
    fn visit(&mut self, n: &Node) { self.out.push(n); }      // E0308: `n` is lent; see below
}
```

A trait whose impls keep an argument says so with a `from` on the parameter that keeps it
(`trait Visitor { fn visit(&mut self from n, n: &Node); }`), of that method alone: its callers then
take `n` to be borrowed as long as the visitor is used, and so do the callers of a function with a
`V: Visitor` or a `dyn Visitor`. Or it takes the argument as a type parameter's value (`trait
Visitor<N> { fn visit(&mut self, n: N); }`, implemented for `Visitor<&Node>`), which reaches
`Self`. An impl's method need not repeat the clause, and one it adds gives it nothing.

A bound on a method's closure is the trait's too: an impl that writes `F: FnMut(&Node)` for the
trait's `F: FnMut(Self::Item)` is given a closure that may keep its argument, and lends it no
borrow of a local (E0308).

**view.borrow.6** *Closures.* A closure bound `F: Fn(A, …) -> R` (also `FnMut`, `FnOnce`, with
`fail(E)`, and an `impl Fn…` or `dyn Fn…` type) is the signature of the closure's call: the
closure itself is its first argument, holding what it captured. It permits:
- into `R` and `E`: what the closure holds, and everything given for `A, …`, a borrow passed
  included (`|n| &n.v` for `F: Fn(&T) -> U`). So where `A, …` holds a borrow as written, the
  lent parameters of the function that has the bound reach `R`, the borrow passed included
  (`fn map_all<T, U, F: Fn(&T) -> U>(xs: &Vec<T>, f: F) -> Vec<U>` may return borrows of
  `*xs`), and a body that lends the closure a borrow of its own local has a result that borrows
  the local (`with_local` below);
- into what the closure captured (not through `Fn`, which has shared access): what is held by
  an argument of a type parameter's type, or by what a borrow of one points to
  (`F: FnMut(T)`, the `T` values of `F: FnMut(&Vec<T>)`): never a borrow passed, nor what a
  type that holds borrows as written holds (`F: FnMut(&Node)`, `F: FnMut(Tok)`), nor a
  lender's item (**iter.lend.1**); these are lent to the closure;
- into a place one of `A, …` gives `&mut` access to: what the closure holds, and what the other
  arguments hold as the rule for another argument's place says (**view.borrow.3**).

**A `from` in a closure bound** says which of the function's parameters an argument borrows from:
`FnMut(Token from text)`, or `from (a, b)`. The closure may then keep the argument, in what it
captured and in its error, as long as it may keep a borrow passed for `text`. The function gives
the closure nothing else there: not a borrow of its own local, nor of a parameter the clause does
not name (E0308). Only a function's own bounds have one (of a type parameter, in a `where` clause,
or of an `impl Fn…` parameter), on an argument declared a borrow or a view, naming a borrow, a
view or a parameter of a type parameter's type (E0310).

```rust
fn each_token(text: &str, mut f: impl FnMut(Token from text)) { … }
let mut found: Vec<Token> = [];
each_token(&source, |t| found.push(t));    // kept: `found` borrows `source`
```

A `dyn Fn…` type that names a borrow only in `A, …` is no view for it: a stored closure holds
nothing of what its type says it is called with (`fn adder(s: &str) -> Box<dyn Fn(&str) -> int>`
gives no borrow of `s`).

The types named in `A, …` reach `F`, `R` and `E` and each other; `F` reaches `R` and `E`. The
bound is read as the function wrote it, so a closure given for `F: FnMut(T)` keeps what it is
given even where `T` is a borrow. A `dyn` type, and an `impl Fn…` result, are called by those who
see only the types given for the signature's type parameters, so a closure made one keeps nothing
it is given of a type that is not known there, unless it is `Owned`. A function given for a
closure bound must permit no more than the bound does (E0308).

A closure is held to the strictest of the bounds it is used through: those of each function it is
given to, of the impls it meets a bound by (`impl<F: FnMut(&Node)> Run for Wrap<F>`), and the
`dyn` and `impl` types it is made. One used through none, called only where it is written, keeps
what its calls give it, and they see that it does. A value of a type parameter is some caller's
closure, held to the parameter's own bounds: it is not used where less may be kept (E0308).

```rust
let mut out: Vec<&Node> = [];
let mut g = |n: &Node| { out.push(n); };   // kept: `g` is given for no bound
g(&a);
fn run<T, F: FnMut(T)>(mut f: F, g: impl FnOnce(&mut dyn FnMut(T))) {
    g(&mut f)                      // error: `f` may keep a `T`, and a `dyn FnMut(T)` may not
}
```

```rust
fn with_local<R, F: Fn(&Vec<int>) -> R>(f: F) -> R {
    let v: Vec<int> = [7];
    f(&v)                          // E0308 unless `R: Owned`: the result may borrow `v`
}
```

A function that lends a closure what ends with the call says so that way: `Mutex::with` gives
what its closure makes of the value only as an `R: Owned`. `scope` lends its handle to its body
for the call alone, which the handle's type says (**task.scope.2**): what the body gives holds
neither the handle nor a task of it, and may borrow what the body captured.

**view.borrow.7** *A `&mut` reached through a borrow.* Nothing is changed through a `&mut` borrow
reached through a shared one (E0302, **borrow.mut.1**): not through a `&` of a view that holds
it or a `&self` method of one, a `&&mut`, an element read through `Index`, a closure called
through `Fn`, a `&dyn` value or a shared handle of an `Rc`; two shared borrows of one `&mut`
would otherwise change the same place. A place that holds the `&mut` is borrowed `&mut` on the
way to it (`slots[0].push(x)` of a `Vec<&mut Vec<int>>` goes through `IndexMut`). What a raw
pointer points to is its user's to see to. A `&mut` borrow that a value holds can be
reborrowed through a `&mut` borrow of that value only for as long as that borrow lasts: the
reborrow is a borrow of the value, as a signature sees it. So `fn next(&mut self) -> Option<&mut T>` of a
view holding `&mut T` gives it only where the trait says `from self`, a closure called through
`FnMut` does not return its captured `&mut`, and `fn dup(&mut self) -> Self` does not give a
`&mut` `*self` is (E0308). A closure that owns a value with a destructor gives no reborrow
through a `&mut` the value holds, as its result or in a place it is given: the destructor runs
when the closure is dropped, by the call itself where the closure is called by value
(**expr.closure.capture.1**), and could change what the borrow points to (E0308). A `&mut`
borrow made again while one made earlier at the same place in the source is still used (in a
loop) conflicts with it (E0305).

**view.borrow.8** *`escape`.* The value of an `escape` in a closure reaches the function the
closure is written in. It holds only what the closure captured: not what the closure was given
or lent, and not a borrow of the closure's own locals (E0308). In that function it is a value
returned from where the closure is made: what a closure's `escape` values may hold of what it
captured, the function's result may hold only as its signature permits (E0308, E0310), a borrow
of the function's own local never; and a local the closure changes may come to hold it too.

**view.borrow.9** *Drops.* Dropping a value uses the borrows it holds only where a destructor
may read them: a `Drop` impl of the value's type or of a type it holds, or a value of a type
not known (a type parameter, an associated type, a `dyn` or `impl Trait` value). Letting a
borrow go reads nothing, and a `Vec`, a `Box`, a tuple, a closure or a struct with no `Drop` impl
only drops its parts. So a collector may be declared before what it collects, and a borrow it
holds ends with its last use, not where it is dropped; one whose type has a `Drop` impl holds
its borrows until it is dropped (E0308).

```rust
let mut keep: Vec<&Vec<int>> = [];
let a: Vec<int> = [1];
keep.push(&a);                     // `a` is dropped before `keep`, which reads no borrow then
```

**view.borrow.10** *A borrow of the value that holds it.* A local may come to hold a borrow of
itself (`p.r = Some(&p.n)`), and is used where it is as any borrowed value is. It is not moved
while it does (E0306): into another local, a call, a field or a `Box`, what is moved takes
its borrows with it, and that one would point to where the value was. A copy is another
value, whose borrow is of the first.

```rust
let mut p = Linked { n: 7, r: None };
p.r = Some(&p.n);
let q = p;                         // error: `p` holds a borrow of itself
```
