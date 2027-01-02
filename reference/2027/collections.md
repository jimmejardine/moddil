# Iteration and collections

The prelude's `Iterator`, `IntoIterator`, `Buf` and `Vec`, and the built-in `core` mod's maps and
sets. They are written in Moddil ([`prelude/collections.moddil`](prelude/collections.moddil),
[`core/collections.moddil`](core/collections.moddil)), but for the methods of `Buf`, which are
built in.

## Iteration

**iter.1** An iterator implements `Iterator`, with `type Item` and
`fn next(&mut self) -> Option<Self::Item> with fail(Self::Fails)`: each call gives the next item,
or `None` when there are no more. `it.count()` uses an iterator up and gives how many items it had.

**iter.fails.1** `Iterator`'s `type Fails` is what `next` can fail with: `!` unless an impl says
otherwise (an associated type's default, as `type Fails = !;` declares, is what an impl that does
not define it takes). `count`, `all`, `any` and `collect` fail as `next` does. In a generic
function, a call whose errors are a type parameter's `Fails` (`I::Fails`, through a `for` loop or
`it.next()`) passes them on without a mark, as a call of a closure parameter does
(**expr.closure.fails.1**), so the function's errors must include them; a `for` loop over an
iterator that can fail with known errors marks them, `for x in it? { … }`
([Loops](expressions/loops.md), **expr.for.3**), or they are taken with `collect()?`. An associated type's value
may be an error set, `type Fails = I::Fails | F::Fails;`.

**iter.adapt.1** `it.map(f)` gives the items passed through closure `f`, in order, and
`it.filter(f)` the items for which `f` (given a borrow of each) holds; `it.chain(other)` gives its items and then those of `other`, an iterator of the same items, and
`it.enumerate()` gives each
item with its place among them, from 0, as `(int, Item)`. All are lazy: `map` and `filter` give a
`Map<I, F>` or a `Filter<I, F>` holding the iterator and the closure, and `f` runs as each item is
asked for, in `next`, so they work on an iterator without end, and `f`'s errors are the adapter's
`Fails` (with the iterator's), not those of the call of `map` or `filter`.

**iter.collect.1** `it.collect()` gathers the items left into a collection of the type the context
names (`let v: Vec<int> = it.collect();`), one that implements `FromIterator<Item>`: `Vec<T>` from
`T`s, and `String` from `char`s.

**iter.into.1** `IntoIterator`, with `type Item`, `type IntoIter` and
`fn into_iter(self) -> Self::IntoIter`, is what `for` iterates over
([Loops](expressions/loops.md)). Every iterator implements it, as itself; so do `&[T]` and
`&[T; N]` (borrowing each element, an `&T`), `&mut [T]`, `&mut [T; N]` and `&mut Vec<T>`
(borrowing each with `&mut`, **iter.slice.2**), `[T; N]` and `Vec<T>` (giving up each element),
`&Vec<T>`, `&HashMap<K, V>` (each entry, a `(&K, &V)`) and `&HashSet<T>`.

**iter.lend.1** A **lender** implements `Lender`, with `type Item`, `type Fails` (as an
iterator's, **iter.fails.1**) and
`fn next(&mut self) -> Option<Self::Item> from self with fail(Self::Fails)`: an iterator whose
items borrow the lender itself (**item.fn.ret-borrow.2**), as the lines of a buffer a reader
refills do, or `&mut` windows of a `Vec` it owns. `Item` is the borrow or view lent (`&str`,
`&mut [T]`). The lender stays borrowed while an item is used, so an item ends before the next is
asked for (E0305), and before the lender is changed, moved or dropped (E0306). `count`,
`for_each`, `fold`, `all` and `any` use one up, an item at a time; there is no `collect`, as the
items cannot be held together. An item is lent to the closure it is given to, as a borrow is
(**view.borrow.2**): the closure keeps it nowhere (`lines.for_each(|l| kept.push(l))` is E0308),
and what `fold` gives holds no borrow (`fold<B: Owned>`, E0402), since the lender ends there.
An iterator's own items are what it holds, not parts of itself (**view.borrow.1**).

**iter.lend.2** `lender.map(f)` and `lender.filter(f)` are lenders too (`LendMap`, `LendFilter`),
lazy as an iterator's adapters are (**iter.adapt.1**): `f` runs in `next`, once for each item
asked for, and what it fails with is the adapter's `Fails`. What `map`'s closure makes of an
item may borrow it, and then borrows the lender as the item did: the adapter stays borrowed
while one of its items is used (E0305).

**iter.lend.3** `xs.windows_mut(n)`, for a slice, an array or a `Vec` and `n` above 0
(**contract.requires.1**), is a lender (`WindowsMut<T>`, a view of `xs`) of each run of `n`
elements next to each other, borrowed with `&mut`, from the first on: none if `xs` has fewer
than `n`. Two windows share elements, which is why they are lent in turn and not held
together. `&mut l`, for a lender `l`, is taken by `for` as `l` is (**expr.for.lend.2**).

**iter.slice.1** `xs.iter()`, for a slice, an array or a `Vec`, is a view of type `Iter<T>` that
gives a borrow of each element in order ([Views](views.md)). `s.chars()`, for a `str` or `String`,
gives its characters in order.

**iter.slice.2** `xs.iter_mut()`, for a slice, an array or a `Vec` borrowed with `&mut`, is a view
of type `IterMut<T>` that gives an `&mut` borrow of each element in order. The borrows are of
different elements, so they can be held together; while any lives, `xs` is borrowed (E0305).

## Sorting

**slice.sort.1** A slice, an array or a `Vec` borrowed with `&mut` has `sort()` (when its elements
are `Ord`), `sort_by(cmp)`, a closure giving an `Ordering`, and `sort_by_key(key)`, a closure
giving an `Ord` key. Each sorts in place, stably (equal elements keep their order), with no
memory of its own and `O(n log n)` comparisons. `is_sorted()` and `is_sorted_by(cmp)` say whether
each element is no greater than the next. Floats are not `Ord`: `xs.sort_by(|a, b| a.total_cmp(b))`
sorts them (**num.float.bits.1**).

**slice.swap.1** `xs.swap(i, j)` swaps the elements at `i` and `j` of a slice or an array; it
traps if either is out of bounds.

## Buffers and vectors

**coll.buf.1** `Buf<T>` is built-in storage with a fixed capacity, of which a prefix holds
elements: `Buf::with_capacity(n)` is empty, `Buf::from_array(a)` holds an array's elements, and
`len`, `capacity`, `set_capacity` (to its length if given less), `try_set_capacity` (the same, or
`false` and the buffer as it was where there is no room, **alloc.try.1**), `push`, `pop`, `insert`, `remove`,
`swap`, `as_slice` and `as_mut_slice` are its methods. For `T: Copy`, `extend_from_slice(items)`
adds copies of a slice's elements at the end and `extend_repeat(x, n)` `n` copies of `x` (none
for an `n` below 1), each as one operation, not one an element. Pushing or inserting into a full
buffer traps (capacity exceeded), as does extending one past its capacity, and `insert`,
`remove` and `swap` at an index out of bounds ([Traps](traps.md)). Its elements are dropped
with it, first to last.

**coll.vec.1** `Vec<T>` is a growable array over a `Buf`: `Vec::new()` and
`Vec::with_capacity(n)` are empty, and `push`, `pop`, `insert`, `remove`, `swap`, `truncate`,
`clear`, `len`, `is_empty`, `capacity`, `reserve`, `get`, `get_mut`, `first`, `last`, `as_slice`,
`as_mut_slice`, `iter` and (for `T: PartialEq`) `contains` are its methods. Pushing into a full
`Vec` gives it more room, at least twice as much. `truncate(len)` requires a `len` of 0 or
more, and a capacity whose bytes cannot be counted is one no allocator has room for. For `T: Copy`, `Vec::from_slice(items)` is a
vector of copies of a slice's elements, `Vec::filled(x, n)` one of `n` copies of `x` (empty for
an `n` below 1), and `v.extend_from_slice(items)` adds copies of a slice's elements at the end,
making room for them: each copies its elements as one operation, on every implementation.
Elements of a type of no size (`()`) take no room, so a vector of them may be of any length; WASM
and the interpreter trap (capacity exceeded) where one is longer than they can hold.
`v.push_within_capacity(x)` adds `x` in the room the `Vec` has, and traps if it has none
(capacity exceeded). `Vec::try_with_capacity`, `try_reserve`, `try_push`, `try_insert` and `try_extend_from_slice` fail where
there is no room (**alloc.try.1**, [The allocator in scope](alloc.md)).

**coll.vec.2** A `Vec` is `Clone` if `T` is, and `PartialEq` and `Eq` element by element.

**coll.vec.index.1** `v[i]` on a `Vec` is its element `i`, through `Index` and `IndexMut`
([Arrays and indexing](expressions/arrays.md)); an index out of bounds traps.

**coll.vec.borrow.1** A borrow of an element of a `Vec` borrows the `Vec`, so it cannot be changed
while the borrow is used (E0305). A `Vec` of borrows is a view, which keeps what it holds borrowed
(E0308).

## Hashing

**coll.hash.1** `Hash`, with `fn hash<H: Hasher>(&self, state: &mut H)`, says what a value hashes;
a `Hasher`, with `fn write_int(&mut self, x: int)` and `fn finish(&self) -> int`, how. `int`,
`bool`, `char`, `str`, `String`, slices, `Vec`, `Option` and pairs implement `Hash`, and a borrow
`&T` hashes as `T` does, so a map can be keyed by borrows (`HashMap<&str, V>`).

**coll.hash.derive.1** `#[derive(Hash)]` hashes an enum's variant's index, then each field in
order ([Attributes](attributes.md)).

**coll.hash.2** The `core` mod's default hasher, `SipHasher`, is SipHash-1-3 over `int`s, keyed
by the run's **hash seed**, so a map's order is the same under one seed, on every
implementation, and differs between seeds. A run of `main` draws its hash seed from the OS; under
`with Runtime = Runtime::seeded(n)` it is `n` (**task.runtime.1**). `moddil test` picks a fresh
one for each run of the tests and prints it (`hash seed n`), and `--hash-seed n` gives it back,
so a test that depends on map order fails visibly and can be repeated. The conformance tests run
under hash seed 0. `hash_of(&x)` is `x`'s hash under it.

## Maps and sets

**coll.core.1** Every mod depends on the built-in `core` mod, which it names `core` (unless it
names a dependency so): `use core::collections::HashMap;`.

**coll.map.1** `HashMap<K, V>`, for `K: Hash + Eq`, maps keys to values: `new`, `len`, `is_empty`,
`insert` (giving back the value it replaces), `get`, `get_mut`, `contains_key`, `remove` and
`iter` are its methods. It iterates in hash order under its hasher's key. A literal of pairs makes
one, later pairs winning (**expr.array.from.1**). `HashMap::try_new` and `try_insert` fail where
there is no room, as `HashSet`'s do (**alloc.try.1**). It is `Clone` if `K` and `V` are, and its
clone iterates in the same order.

**coll.map.2** The traits `Map<K, V>` and `Set<T>` let code take any map or set; `HashMap` and
`HashSet` implement them. A literal of pairs makes any type that implements `Map<K, V>` and
`Default`, by the one impl of `FromArrayLiteral<(K, V)>` the `core` mod writes for them all: its
default, with each pair inserted in order, so later pairs win; such a type writes no impl of its
own (**item.impl.coherence.1**).

**coll.map.3** What walks a `HashMap` or a `HashSet` (`m.iter()`, a `MapIter` or a `SetIter`) can
be halved: `split` takes it and gives a pair, a walk over the first half of what is left and
`Some` walk over the rest, which together give what it would have given, in its order; or itself
and `None`, if one of the map's buckets is left at most. `about` says about how many entries are
left, from the buckets. They are how a map's entries are taken by tasks that run together
(`moddil/collections`' `Split`).

**coll.set.1** `HashSet<T>` is a set of values: `insert` (saying whether the value was new),
`contains`, `remove`, `len`, `is_empty` and `iter` are its methods. It is `Clone` if `T` is, and its
clone iterates in the same order.
