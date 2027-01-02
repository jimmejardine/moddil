# Refinements

A refinement is a type of the values of another type, its **base**, for which a predicate holds:
a validated newtype ([`specs/correctness.md`: Validated newtypes](../../specs/correctness.md#validated-newtypes-lightweight-refinements)).

**refine.1** `type X = T where p;` declares the refined type `X`, of the values of `T` for which
`p` holds; in `p`, `self` is the value, a `T`, which `p` reads and does not use up (E0303):
a function that borrows it is given `&self` (`where short(&self)`). `type X = T;`, without
`where`, declares an alias: `X` is `T`. `p` is a `bool` and is compile-time code
([Compile-time evaluation](comptime.md)): pure, calling only `const fn`s and the prelude's
functions (E1001). The base may itself be a refinement (`type Big = Pos where self > 1;`, for
`type Pos = int where self > 0;`): a `Big` is a `Pos` for which `p` holds too, and wherever
this chapter speaks of a refinement's base, a `Big`'s is `Pos` and, as `Pos` is used, `int`.
`p` reads nothing that changes without the value being changed (**refine.shared.1**), and
`p` is a matter of the value alone (**refine.pure.1**).

**refine.pure.1** A predicate gives the same answer for the same value, whenever and wherever
it is asked: it is pure as a contract is (**contract.2**, E1102), and nothing it calls, in any
depth, gives what can differ for the same value (E1102, at each call in the predicate that leads
there, naming the calls after it): the time (`elapsed()`), what the OS, a GPU, a task or a channel gives, how
many owners or weak handles an `Rc`'s value has (`Rc::strong_count`, `Rc::weak_count`), whether
a `Weak`'s value is still there (`upgrade`), what a cell holds (`UnsafeCell::get`, and so a
lock), how much storage a buffer has (`capacity()`, which a clone need not keep; what the prelude
asks of it to know when to grow is not such), whether there is room for storage (a `try_` form), a
hash and the order a `HashMap` or a `HashSet` is in (`hash_of`, `iter()`: the run's hash seed is in
them, and a literal is asked when compiling), where a value is (`core::ptr::addr_eq`), a C function, or a `fn` value, which may be C's. A method of a trait called through a bound (`type AllGood<T: Chk> = Vec<T> where
self[0].good();`) is the impl's of each type the refinement is used with, wherever the program's
code reaches it, generic code included: `AllGood<Clock>` is refused where `Clock`'s `good` reads
the time. A predicate may trap (an overflow, an index out of bounds), as any code may. In a
program that reaches more than 100,000 instances of generic code, which no walk of them ends
soon, a refinement with no type parameters is checked from its own predicate all the same, and
one with type parameters, whose uses only that walk finds, is an error (E1004). One whose
instances have no end is E0211 (**generic.grow.1**).

**type.alias.generic.1** An alias may be generic, `type Pairs<T> = Vec<(T, T)>;`: each use gives
its parameters arguments (E0404 for another number), `Pairs<int>` being `Vec<(int, int)>`, or
leaves them to infer where a type may be inferred. Its parameters have no defaults.

**type.alias.bound.1** An alias's type parameters may have bounds, `type Sorted<T: Ord> = Vec<T>
where self.is_sorted();`: a use's arguments meet them (E0402) where they are types, not the type
parameters of the code using it; a refinement's predicate and own impls may rely on them.

**type.alias.cycle.1** A `type` item whose type names the item itself, alone or through other
`type` items of its module (`type A = Vec<B>; type B = Option<A>;`), names no type (E0211): a
type that holds itself is a struct or an enum.

**refine.generic.1** A refinement may be generic, `type NonEmpty<T> = Vec<T> where self.len() >
0;`: `NonEmpty<int>` is the `Vec<int>`s the predicate holds for, and `NonEmpty::new(v)` infers its
arguments from `v` (or takes them written, `NonEmpty::<int>::new`). The base must be `Debug` for
the arguments `new` is called with (E0402). A literal of one whose arguments are the type
parameters of the code it is in (`fn small<T: HasMax>() -> Lim<T> { 5 }`) is checked when
compiling for each instance of that code: each set of type arguments a call reaches it with from
code that is not generic, through other generic functions, methods, trait defaults, closures and
`dyn` conversions. Each instance's arguments meet the refinement's bounds (E0402), and the
predicate holds for the literal with them (E1101, naming the instance: "in `small::<Large>`").
Generic code no call reaches has no instance, and is not checked.

**refine.base.1** An `X` is used as its base: it converts to `T` where a `T` is expected (and a
`&X` to a `&T`), the base's methods and operators apply to it and give values of the base (`p + 1`
is an `int`; `v[0]` and `v[1..]` are the base's, an array's too, and so is the `*b` of a refined
`Box`; a refined number indexes as its base, `v[p]`, unless the type is indexed by the refinement
itself), and it has every trait its base has but those below, unless it has an impl of its own of
it (**refine.own.1**). A compound assignment to a refined number (`p -= 1`) is an error (E0205):
what the operator gives is the base's, and the new value is made with `X::new`. A `&X` is a borrow
of what a `&T` is converted to (a `&[int]`, for a refined `[int; 3]`; a `&str`, for refined text;
what a refined `Box` holds), and a `for` over a `&X` iterates what one over a `&T` does. Not so a
`&mut X`: it is no `&mut [int]` (E0201; a part lent is, `&mut x[..]`, **refine.base.3**), and a
`for` over one would hold borrows of its elements that outlive the check (E0322). An `X` is not
made from a `T` by conversion (E0201): only as the rules below say. A `&mut X` is a `&T` wherever a
`&mut T` is (**borrow.coerce.1**), and a `&mut T` only where it is lent to a call
(**refine.base.3**), nowhere else (E0201): not in a `let` with the base's type, a field, a tuple or
a function's result. Where two arguments borrow one type parameter (`swap<T>(a: &mut T, b: &mut
T)`), one of them an `X` and the other a `T`, the type parameter is `T`, whichever is written
first, and the `X` is lent as it.

An `X` does not have a trait of its base where a function of the trait, or of one of its
supertraits, makes or changes a value of the refinement that `p` could not be asked of
(**refine.base.2**). Such a trait asked of it is E0402, and a function of one called as the
refinement's (`X::f()`) E0403, each saying which function and why; so generic code is not
called with the refinement for a `T` bounded by the trait, and a `&mut X` is no `&mut dyn Tr`.
An impl of the refinement's own gives it the trait. They are

- a trait with a function that is lent a value that holds `Self` to change (`&mut self`, a
  `&mut Vec<Self>`) and may leave a borrow of it where the caller can write through it, which
  would come after the check. Where the borrow may be is what the function's signature permits,
  as the borrow checker reads it (**view.borrow.3**): in its result (`fn slot(&mut self) -> &mut
  int`, the prelude's `IndexMut` and `DerefMut`), in its error, or in what another argument
  reaches (`out: &mut Vec<&mut int>`, `s: &mut S` for an `S: Sink<&mut int>`, a parameter whose
  `from` names it). It is no such trait if what may hold the borrow can hold no `&mut` borrow, of
  the types it has for the refinement: the item of a `Lender` that is an `int`. So a refined
  iterator is an `Iterator` and a refined map a `Map`: what they give back, they held
  (**view.borrow.5**), and hold no more. A result of a type parameter of the function (`fn
  made<R: Default>(&mut self) -> R`) is the borrow only where a bound can make it of one (`R:
  Mk<&mut int>`). The refinement's elements are still written by index, as its base's (`v[0] = 1`,
  `set(&mut v[0], 1)`), checked as **refine.base.3** says, and read through `Index`;
- a trait with a function declared with a type that is another for the refinement than for the
  base, whose function would take or make the base's: an associated type of a supertrait the
  refinement has an impl of its own of (`trait Sub: Has { fn get(&self) -> Self::Out; }`, where
  `Pos` has its own `Has`), one of a type made of `Self` (`<Vec<Self> as Tr>::Out`), in its
  signature or in a field of a struct there; or with a struct made of `Self` that has invariants
  and a bound on its type parameters, as the invariants may ask what `Self` has;
- a trait with a function that takes a `&mut` borrow of a type that holds `Self` inside a
  parameter given by value (`fn opt(x: Option<&mut Self>)`, `(&mut Self, int)`,
  `Vec<&mut Self>`): the value that held the borrow is the function's by the time it returns;
- a trait with a function whose result, error or `&mut` argument, or a const whose type, holds a
  `Self` where the check of **refine.base.2** does not go: behind a raw pointer (an `Rc<Self>`), in a
  closure's, a `dyn` value's or a function pointer's types (`Box<dyn Fn() -> Self>`), an
  `impl Trait`, a packed struct, or a type that holds itself with the same type arguments
  (`Node<Self>` with a `next`). The prelude's `ToRc` is had all the same: its `Rc` holds the
  value given (`x.to_rc()` is an `Rc<X>`);
- a trait with a function given, by value or behind a borrow of either kind, a `Self` where
  that check could not go, which the function could hand a base's value to or put one in: in
  a `dyn` value's types (`Box<dyn Fn(Self)>`, `&dyn Fn(&Self) -> bool`), a channel's end (a
  `&Sender<Self>`; a `Receiver<Self>` given back too), a cell changed through a shared borrow
  (`&Mutex<Self>`), an `Rc<Self>`, or any type argument no field of the type holds;
- a trait with a function one of whose own bounds names `Self` beside a type parameter of the
  function: one on it (`fn coll<C: FromIterator<Self>>() -> C`, `fn out<S: Sink<Self>>(s: &mut
  S)`), or on an `impl Trait` parameter (`f: impl FnOnce(Self)`, `it: impl Iterator<Item = Self>`).
  The caller gives a type that meets the bound for the refinement, and the base's function would
  run with what that type has for the base, or has not: a closure taking the refinement given the
  base's values among it. A bound that names `Self` alone, in a `where` clause of the function
  (`where Self: Default`, `where Vec<Self>: Sink<Self>`), is none: the base's function runs with
  what the base has, and what it makes is asked. It is one if only the refinement meets it, by an
  impl of its own. `Self::Item`, an associated type of the trait itself, does not name `Self`: it is
  the base's;
- a trait a bound on which says of its types what does not hold of the refinement: a supertrait
  of `Self` (`trait Sub: Make<Self>`, for a base that is `Make` of the base and so a refinement
  that is not `Make` of itself), at any depth, or an associated type's bound that names `Self`
  (`type In: Make<Self>;`) or fixes a type to it (`type In: Source<Out = Self>;`). Where the
  refinement does have what is asked, by an impl of its own or by one for every type, it has the
  trait;
- the prelude's `Number`, so a conversion gives no refinement (**num.convert.1**):
  `x.truncate::<X>()` and `let p: X = x.wrap();` are errors, and the base is converted to and
  the refinement made of it (`X::new(x.wrap::<int>())`).

A method of such a trait called on a refined value (`p.slot()`) is its base's method, lent the
value as **refine.base.3** says.

**refine.base.2** A trait an `X` has from its base has functions written for the base, which do
not know `p`. So what such a function makes of an `X` is checked when it returns: its result, if
the trait declares the result `Self`, and what an argument the trait declares `&mut Self` borrows.
If `p` does not hold of it the call traps, `refinement broken`, at the call: with `type Pos = int
where self > 0;`, `Pos::default()` traps, where `int`'s is `0`. So does the call in generic code
whose `T` is the refinement (`T::default()`), and in a function the trait itself gives a body. A
refinement of a refinement is asked each predicate. `Copy` is not asked, a copy being the value
it is of. Nor is a `clone` where the base's is the value's own shape all the way down: the
base's `Clone` is derived or the prelude's, and so is that of each type it holds (its fields,
elements and type arguments). A `clone` written by hand, for the base or for a type it holds,
gives what it will, and is asked (`g.clone()`, and in generic code `x.clone()` for a `T` that
is the refinement, `Vec<X>`'s `clone` among it). Nor is an impl of the refinement's own asked
(`refine.own.1`), which makes its values as any code does. A call that fails is checked as one
that returns: what it changed is asked before the error goes on, and so is the error, where
the trait declares one that holds `Self` (`with fail(Wrap<Self>)`, or an error set with such a
member). A call left by unwinding is checked as **refine.base.3** says.

A const of the trait whose type holds `Self` (`const ZERO: Self;`) is the base's, and is asked as a
result is, each time it is read: with a base's `ZERO` of `0`, `Pos::ZERO` traps, and is E1004 in
what is computed when compiling (`const P: Pos = Pos::ZERO;`).

A result the trait declares as a type that holds `Self`s is checked too, each `Self` in it
where it is: in a tuple, an array, a struct's fields, the variant an enum holds (`Option<Self>`,
`Result<Self, E>`), a `Vec`, a `Box`, a slice or a `Buf`, behind a borrow, and in any of those
inside another (`Option<Vec<(int, Self)>>`), one of those inside itself among them
(`Option<Option<Self>>`, `Vec<Vec<Self>>`). A refinement that holds `Self`s (`NE<Self>`, for
`type NE<T> = Vec<T> where self.len() > 0;`) is walked as its base, and then asked its own
predicate. So is what an argument declared as a `&mut` borrow of such a type borrows
(`fn fill(out: &mut Vec<Self>)`). A trait that puts a `Self` anywhere else is not one the
refinement has (**refine.base.1**), so every `Self` is asked. An associated type of the trait
is the base's for a refinement, and holds none.

Through `dyn` the same holds: the function a refinement has for a `dyn Tr` of its base's trait
`Tr`, where it takes `&mut self`, calls the base's and then asks `p`, however the base's is
left (it returns, fails or unwinds), and the call traps where the `dyn` value's method was
called (`d.change(0)`, for `d: &mut dyn Change` of a `Pos`, or a `Box<dyn Change>` that holds
one).

**refine.base.3** A refined value lent mutably as its base is checked when the call it was lent
to returns: if `p` does not hold of it then, the call traps, `refinement broken`, at the call.
It is lent so by

- a method of its base that takes `&mut self`, called on it (`v.clear()`, for a `v` of `type
  NonEmpty = Vec<int> where self.len() > 0;`);
- a `&mut` borrow of it given to a function, where the parameter is a `&mut` borrow of its base
  (`fill(&mut v)`, `Vec::push(&mut v, 1)`);
- a `&mut` borrow of a part of it, an element, a slice or what a method of its base reaches,
  given to a function (`set(&mut v[0], 1)`, `v[0].clear()`, `v[1..].sort()`, `fill(&mut
  v[..])`, and a part of a part: `set(&mut v[..][0], 1)`);
- a write to a part of it, which is checked once the write is made (`v[0] = 1`, `v[0] -= 1`).

Wherever the value is: a local, a field, an element, what a `&mut X` borrows, a `Box` holds or
a value of a type with `DerefMut` dereferences to. Whatever the call's other arguments are, and
the indexes of the part. A refinement of a refinement is asked each predicate. A closure's call
lends as a function's does (`let set = |n: &mut int| { *n = 7; };`, then `set(&mut p)` or
`set(&mut v[0])`), and is asked as it is. Not so a closure trait's method called by its name
(`f.call_mut((&mut p,))`), whose arguments are one tuple (E0201).

The value is asked however the call is left. A call that fails is checked as one that returns.
One that unwinds is checked as it unwinds: a closure it was given `escape`d through it
(**expr.escape.1**), or its task was cancelled inside it (**task.cancel.1**: a `timeout` that
ran out, a `race` or a `first_ok` another task won, a scope another task failed or `escape`d
out of). A trap there is a trap while unwinding, which ends the program (**task.cancel.2**),
in an isolated scope too: a task cancelled with a refined value half changed ends the
program. And no isolated scope takes a `refinement broken` trap (**task.isolate.1**): the
value may live outside the scope, which would go on holding it once the scope had failed, so
the trap ends the program wherever it is raised.

A `&mut` borrow of a refined value or a part of one, as its base, that could outlive the call
is an error (E0322), since nothing would check a write through it:

- one that is not an argument itself: kept in a `let` (`let first = &mut v[0];`), or made on a
  path of an `if`, a `match` or a block that is the argument;
- a call whose signature permits it to keep the borrow where a `&mut` borrow can be, as the borrow
  checker reads it (**view.borrow.3**), which holds the function's body to the same:
  - in its result, of a type that can hold one: a `&mut` borrow or a view with one in it
    (`v.iter_mut()`, `v.get_mut(0)`, `v.as_mut_slice()`), a closure, an `impl Trait`, a `dyn`
    value, or a value of a type parameter or an associated type. Not one of a type parameter no
    bound makes of a borrow (`fn made<R: Default>(x: &mut int) -> R`); but `fn thru<T>(x: &mut int,
    g: impl FnOnce(&mut int) -> T) -> T` makes a `T` of the borrow;
  - in its error, of such a type (`with fail(Bad)`, for a `view Bad { r: &mut int }`);
  - in another argument that can hold one: a place it may change that holds borrows as it is
    declared (`v.push(&mut p)`, for a `v` that is a `Vec<&mut int>`; `out: &mut Vec<&mut int>`), one
    a bound can put a borrow in (`s: &mut S`, for an `S: Sink<&mut int>`), and one whose parameter
    says it is kept (`k: &mut K from p`, `f: impl FnMut(&mut int from p)`). Not a closure whose bound
    does not say so, nor a value of a type parameter whose trait does not: the closure, or the impl,
    that keeps the borrow is the error then (E0308);
- a call of a closure lent the value that could give the borrow back, or keep it: one of this
  function that captured a place a `&mut` borrow can be put in (`|n| { v.push(n); }`, for a `v` that
  is a `Vec<&mut int>`), or is given one; and one whose captures are not seen here, where its bound
  or its type says it may (**view.borrow.6**): an `f: impl FnMut(&mut int from p)`, an `f: impl
  FnMut(&mut int, &mut Vec<&mut int>)`. An `f: impl FnMut(&mut int)` and a `Box<dyn Fn(&mut int)>`
  keep nothing they are lent, and are lent a refined value as a function is;
- a `&mut` borrow the value holds (a field `n: &mut int` of a view), taken out of it: in a
  `let`, a field, a closure's result, by a pattern. Taking it lends it again and leaves the
  value as it was, to be used after what it points to had changed. It is written through where
  it is (`*c.n = 1`), and given to a call, as a part is.

The changed value is made from its base with `X::new` instead.

A guard that fails gives the matched value back what its pattern took out of it, which the guard
may have changed where a name is bound `mut` (`Person { name: mut n, .. } if { n.clear(); false }`).
Each refined value that was a part of is asked its predicate then, and the program traps at
the guard, `refinement broken`, if it does not hold.

**refine.field.1** The fields of a refined struct or tuple are its base's (`p.x`, for a `p` of
`type Near = Point where self.x < 100;`), read where the base's may be (**mod.vis.2**). A field
assigned, or lent to a call, is a part of the value changed (**refine.base.3**). A field that is
not `Copy` may be moved out of a refined value as out of its base's. The value is then no value
of the refinement: it is used again (E0303) once it has the field back, and giving the field back
is a write to a part, so it is asked its predicate. All its other fields are there by then, or that
is E0303.

**refine.drop.1** A refined value is dropped as its base's value is: the base's destructor runs,
and then its fields'. A refinement has no destructor of its own (E0411).

**refine.new.1** `X::new(v)` is `v` as an `X` if `p` holds for it, and otherwise fails with the
prelude's `RefinementError { ty, clause, value }`: `X`'s name, `p` as written, and `v` as its
`Debug` shows it, all `String`s. So the base must implement `Debug` (E0402).

**refine.view.1** The base of a refinement may hold a borrow (`type Short = &str where self.len()
<= 4;`): the refinement is then a view as its base is ([Views](views.md)), kept where its base may
be and not in a struct's field (E0309), and `X::new(r)` gives back a borrow from `r`, so it lives
no longer than what `r` borrows (E0308). A refinement of a borrow is dereferenced as its base
(`*s`).

**refine.shared.1** A refinement's predicate reads nothing that can change without a `&mut`
borrow of the value (E1105): no cell changed through a shared borrow (an `UnsafeCell`, and so a
`Mutex` or an atomic), no `Weak` (dead once the last `Rc` is dropped), no end of a channel, no
scope, no raw pointer, and no `dyn` value or closure, whose type could hold any of them; held
by value, behind a borrow, or in an `Rc`. Where `p` uses `self` only to read fields of it, by name
through structs and tuples held by value, it reads those: a `Link` that holds a `Weak<int>` is the
base of `type Linked = Link where self.n > 0;`. Any other `self` is the whole base, which then
holds none of them: one a method or a function is given, matched, or named in a string's hole. So
`type Jobs = Vec<Box<dyn Job>> where self.len() > 0;` is an error, as what a method reads is not
followed. `p` held when the value was made, and nothing would
ask it again when such a part changed: `type Live = Weak<int> where self.upgrade().is_some();`
is an error. An `Rc` of what holds none of them is allowed, its value being changed only
through a `&mut` borrow of the one `Rc` there is of it. A generic refinement is asked where
its arguments are types, for each parameter with a bound (`type AllAlive<T: Alive> = Vec<T>
where …;` with a `Weak<int>` is E1105 where it is used); a parameter with no bound is one whose
values `p` cannot read. Generic code that makes a generic refinement of its own type parameter
is not asked this again for the types it is called with: what its predicate can then read of
such a part, it reads through a bound's method, which **refine.pure.1** refuses for each type
the program's code reaches it with.

**refine.trait.1** Every refinement implements the prelude's trait `Refined`, built in: its
`Base` is the refinement's base, and `refine(v)` is its `new(v)`. So generic code makes a value of
a refined type: `fn make<T: Refined>(v: T::Base) -> T with fail(RefinementError) { T::refine(v)? }`.
Nothing else implements it, and an impl of it is an error (E0406). An impl of another trait for
every refinement (`impl<T: Refined> Named for T`) is each refinement's own (`refine.own.1`): it
comes before its base's. Where a refinement with type parameters has an impl of its own for some
of them only (`impl Tr for Full<int>`, where the base's is `impl<T> Tr for Vec<T>`), generic code
does not know which an associated type of a `Full<T>` is of: it is no type but itself
(`<Full<T> as Tr>::Out`) until `T` is known.

**refine.trait.2** A refinement may implement a trait its base does not (`impl Named for
Weekday`): its values then have that impl's methods, as well as the base's.

**refine.trait.3** Generic code uses a value of a `T: Refined` as its base where that is expected,
as code that names the refinement does (**refine.1**): a `T` as a `T::Base`, and a `&T`, or a
`&mut T`, as a `&T::Base`. Where a bound says what the base is, as that: a `T: Refined<Base = int>` as
an `int`, and a `T: Refined<Base = B>` as a `B`.

**refine.own.1** A refinement may have methods and functions of its own (`impl Port { fn
is_dynamic(self) -> bool { … } }`, called `p.is_dynamic()` and `Port::f()`), and its own impl of
a trait its base implements (`impl Display for Port`). They are written in the file that declares
it (E0414). Its own come first: a method or trait its own impls have is theirs for a value of the
refinement, `fmt"{p}"` and generic code with `T` the refinement included, and its base's for the
same value as the base (`let n: int = p`). An own function may not be called `new`, which is the
refinement's (`refine.new.1`; E0414).

**refine.lit.1** A literal where an `X` is expected (a `let`'s type, a parameter, a function's
result) is an `X`, and compiling checks that `p` holds for it (E1101), in a debug build and in a
release one and on each target where they may differ (**comptime.config.check.1**,
**num.limits.2**). So is one inside a value
built where a type that holds an `X` is expected: an element of an array or a `Vec` (`let a: [Pos;
2] = [1, 2];`), a part of a tuple, a field of a struct or a variant (`Some(3)` where an
`Option<Pos>` is), and an argument of a call whose result is a struct or an enum and takes its
type argument from it (`Box::new(3)` where a `Box<Pos>` is). Any other value there is an `X`
already, or an error (E0201).

**refine.inline.1** A refinement may be written in a type, in parentheses: `(u32 where self >= 1)`,
in a parameter, a field, a result or a `let`'s type. It is a refinement of its own, without a
name, shown as written: its values come from literals (**refine.lit.1**) and from values of it,
so a value that must be checked when it runs is given a named refinement and its `X::new`. Two
written separately are two types, the same text or not. It names neither `Self` nor a parameter of
an item it is in, in its base or its predicate (E0102): that is a generic refinement, declared with
a name (`type Full<T> = Vec<T> where self.len() > 0;`, used as `Full<Self>` or `Full<T>`). `type`
items may name each other in any order.

**refine.pat.1** At the top of a `match` arm, `q: X` matches a value of `X`'s base for which `p`
holds, and then matches it as an `X` with `q`. A base that is not `Copy` is given to the
predicate and back, so the value is the same for the next arm. Exhaustiveness treats the arm as
one with a guard: it covers nothing.

**refine.pat.2** Matched through a borrow (a `&T` where `X` refines a `T` that is not a borrow),
`q: X` tests what the borrow points to, where it is: a copy of it if `T` is `Copy`, or else `p`
of it through the borrow, so nothing is moved or cloned; `q` then binds as a borrow of an `X`
(`match s { w: Word => w.len(), _ => 0 }` for `s: &String`).

**refine.pat.3** Any other pattern that tests a value (**pat.mode.1**) matches a refined value
as its base: `let Point { x, y } = p;`, a tuple's `(a, b)`, an array's `[a, .., z]`, an enum's
variants, `true`. What it binds are values of the base's parts, moved or copied out, or, of a
value matched through a `&`, shared borrows of them. One it would bind as a `&mut` borrow of a
part, of a value matched through a `&mut`, is an error (E0322): nothing would ask the predicate
after a write through it. A `match` covers a refined value's type when it covers its base.
