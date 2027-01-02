# The allocator in scope

```rust
struct Counting { n: UnsafeCell<int> }

impl Alloc for Counting {
    fn alloc(&self, size: int, align: int) -> *mut u8 with fail(OutOfMemory) {
        unsafe("the count is this allocator's, alive while it is borrowed") {
            atomic::fetch_add(self.n.get(), 1, Ordering::SeqCst);
        }
        System.alloc(size, align)?
    }
    fn free(&self, p: *mut u8, size: int, align: int) {
        System.free(p, size, align)
    }
}

let c = Counting { n: UnsafeCell::new(0) };
with Alloc = &c {                       // what the block makes comes from `c`
    let mut v: Vec<int> = Vec::new();
    v.push(1);
}
```

Memory comes from an **allocator**. Where none is installed it comes from the default one, which
`System` stands for. `with Alloc = a { … }` installs `a` for the block, as a handler is installed
([Effects](effects.md)), and the storage the block makes comes from it: there are no
`Vec::new_in` constructors.

**alloc.trait.1** An allocator is a value whose type implements the prelude's `Alloc`
([`alloc.moddil`](prelude/alloc.moddil)): `alloc(&self, size, align)` gives `size` bytes aligned
to `align`, or fails with `OutOfMemory`; `free(&self, p, size, align)` takes back what `alloc`
gave, with the same size and alignment. An allocator gives memory the program writes to, so it
is implemented only in a mod with the `unsafe` capability (E0219, [Unsafe code](unsafe.md)).

**alloc.trait.2** Nothing checks that what `free` and `resize_in_place` are given is an allocation
of that allocator's, still live, of that size and alignment, and that nothing uses after it: given
another address, or one freed already, they corrupt the heap. So a call of either is written only in
an `unsafe` block (E0218, **attr.unsafe.1**), however it is made: on an allocator whose type is
known, through a bound (`A: Alloc`) or a `dyn Alloc`, by a path (`Alloc::free(&a, …)`), or by a
function made of one (`Alloc::free` given as a value). `alloc` is called anywhere: an allocation
nothing gives back leaks, which is safe. Implementing them asks for no block of its own.

**alloc.resize.1** `resize_in_place(&self, p, old, new, align)` makes an allocation of `old`
bytes `new` bytes where it is, keeping its first bytes, and says whether it did; `Alloc`'s own
says no. A buffer grown or shrunk (**alloc.keep.1**) asks its allocator to do that first, and only
if it cannot is a new allocation made, the contents moved, and the old one freed. `moddil/alloc`'s
`Arena` resizes its last allocation while its block has room.

**alloc.claim.1** A buffer finds the allocator it came from (**alloc.keep.1**) by its address: an
allocation carries no record of its own. An allocator whose `claims(&self)` says so hands out
memory only from blocks it has claimed, `claim_memory(self, start, len)` when it takes one and
`release_memory(start)` before it gives one back; what is freed in a claimed block goes back to
the allocator that claimed it, as it is installed when it last allocated there. Another
allocator's allocations are recorded one by one as they are made, and forgotten as they are
freed; an address that is in no claimed block and no recorded allocation is the default
allocator's. `Alloc`'s own `claims` says no; `moddil/alloc`'s `Arena` claims its blocks.
Every free trusts what was claimed, so `claim_memory` and `release_memory` are called only in an
`unsafe` block (E0218).

**alloc.system.1** `System` is the default allocator as a value: an allocator of its own may take
its memory from it. Its `alloc` fails with `OutOfMemory` where the host gives no memory.

**alloc.with.1** `with Alloc = a { body }` installs `a` (a borrow of an allocator, or one the
block then owns) for the block: the innermost installed is the one in scope. It is uninstalled
however the block is left: at its end, by `break`, `continue` or `return`, with an error, or
unwinding.

**alloc.make.1** Storage is made from the allocator in scope: a `Buf`'s, and so a `Vec`'s, a
`String`'s, a `Box`'s and an `Rc`'s, made by `Buf::with_capacity` or `Buf::from_array`.

**alloc.make.2** Storage made where an allocator is installed is an allocation of at least one
byte: for a buffer with no room, or one whose elements have no size, the allocator is asked for
one byte, and is given that byte back when the buffer is freed. So every allocation an allocator
has given and not taken back has an address of its own to be found by (**alloc.claim.1**), and a
buffer made empty is its allocator's from the start (**alloc.keep.1**). Where none is installed
such a buffer asks for nothing: the default allocator gives no memory for no bytes.

**alloc.keep.1** A buffer keeps the allocator it was made with. Growing it, shrinking it and
freeing it go back to that allocator, wherever that happens: a `Vec` made outside a `with Alloc`
block and grown inside it stays in the default allocator's memory.

**alloc.task.1** A task starts with the allocator in scope where it is started: a spawned task,
and the body of a `scope`.

**alloc.task.2** A task started in a `with Alloc` block is spawned into a scope opened inside the
block (E0610): it allocates from the block's allocator, so it may not outlive it.

**alloc.self.1** While an allocator's own `alloc` or `free` runs, the default allocator is in
scope: what the allocator itself makes, a list of its blocks say, does not come from it.

**alloc.oom.1** Storage an allocator has no room for traps, where it is asked for, unless it is
asked for with a `try_` form (**alloc.try.1**).

**alloc.try.1** The prelude's `try_` forms ask for storage and fail with `OutOfMemory` where
the allocator has no room: `Vec::try_with_capacity(n)`, `v.try_reserve(extra)`, `v.try_push(x)`,
`v.try_insert(i, x)` and, for `T: Copy`, `v.try_extend_from_slice(items)`;
`String::try_from_str(s)`, `s.try_reserve(extra)`, `s.try_push_str(text)`, `s.try_push(c)` and
`s.try_write(&x)`, which writes a `Display` value at the end as `fmt"{x}"` would; `Box::try_new(x)`
and `x.try_to_rc()`; and the `core` mod's `HashMap::try_new()` and `m.try_insert(k, v)`, and
`HashSet`'s `try_new` and `try_insert`. Each asks the
allocator its other form does: the one in scope for new storage (**alloc.make.1**), and the one
a buffer was made with to grow it (**alloc.keep.1**). One that fails leaves what it was asked
to grow as it was, with its elements and its storage, and drops a value it was given
(`try_push`'s `x`, `try_new`'s); text `try_write` fails on holds none of what was being
written, and a map holds the entries it held, though it may have more buckets. A `try_insert`
of a key a map holds replaces its value and asks for nothing. `try_reserve` asks for twice the room, as `reserve` does, and
then for only what is needed if there is no room for that; after it, `extra` more elements, or
bytes, are added without storage being asked for: `v.push_within_capacity(x)` adds one so,
and traps if the `Vec` is full (capacity exceeded). With the default allocator they fail where
the host gives no memory; the interpreter's default allocator always has room.

**alloc.ambient.1** The allocator in scope is ambient: `Alloc` is not named after `with` in a
signature (E0612), and no function's signature says it allocates. Whether code may ask for
storage is worked out from what it calls, where a rule needs it (**alloc.none.1**,
**alloc.checked.1**): it *asks for storage* where it calls a `Buf`'s function that makes or
grows storage (`with_capacity`, `from_array`, `set_capacity`, `try_set_capacity`), which every
`Vec`, `String`, `Box` and `Rc` is made by, or calls what may. A call counts for each function
it may run, for the types it is compiled for: a method called through a `dyn` value for that
method of each type the program makes a `dyn` value of the trait from; a `fn` value called, for
each function the program takes the address of; and storage asked for, for the functions of
each allocator the program installs. C is not counted, nor is what the runtime keeps for
itself (a task, a channel).

**alloc.none.1** `#[no_alloc]` before a function promises that it asks for no storage. Each call
in it that may, and each closure's in it, is an error (E0614), for each instance of it the
program makes: generic code is refused for the type arguments whose code allocates, and not
for the others. A `try_` form asks for storage too. A call of another `#[no_alloc]` function is
that function's to answer for. The attribute takes no arguments. In a program that reaches more
than 100,000 instances of generic code, a `#[no_alloc]` function with no type parameters that
calls no `dyn` value's method and no `fn` value is checked from itself all the same, and any other
is an error (E1004), as `alloc = "checked"` in such a program's manifest is
(**alloc.checked.1**).

**alloc.checked.1** `alloc = "checked"` under `[mod]` in a program's manifest forbids, in the
code of the program's own mod, storage asked for with a form that traps where there is no room
(**alloc.oom.1**): a call there that may reach one is an error (E0615), a call of the mod's own
code apart, which is checked where it is written. What is left is the `try_` forms
(**alloc.try.1**), which fail; `Vec::new()` asks for storage, and `Vec::try_with_capacity(0)` is
its `try_` form. A `try_` form asks the allocator in scope, so one is an error too in a program
that installs an allocator whose own functions may trap for storage. The mods a program
depends on are checked through the calls it makes of them, not where they are written.

**alloc.view.1** Memory an allocator gave borrows the allocator, as a view of it would
([Views](views.md)), whatever the type of the value that owns it and wherever it goes. Any call
or drop in a `with Alloc = a` block may allocate, so each lends `a` to what it could put memory
in:

- its result and its error, where their type may hold storage (a buffer, a borrow or a raw
  pointer, anywhere in it; or a type not known there);
- each place an argument gives a way to change: one borrowed `&mut` with no shared borrow on the
  way, or one borrowed shared that is changed without a `&mut` (an `UnsafeCell`, as a `Mutex`
  has; a channel's end; a scope; a type not known there). A view, a closure or an iterator made
  outside the block and used in it gives its own places so. A place an argument can only read
  (a lent `&str`, a `&Vec<int>`) is given nothing;
- what an argument could take memory out of: a buffer given by value or behind a `&mut`, a second
  handle of an `Rc`.

A place that takes `a`'s loan holds it as it would a borrow: by assignment, a move of a part, a
pattern, a `for` item, a value written through a borrow (`*r = make()`) or one failed with. A
value that owns memory uses the loan until it is dropped, whatever its destructor reads, so none
of it outlives `a`, is alive where `a` is changed or moved, or leaves the function (E0308, E0305,
E0306, E0310).

The loan goes with the memory in every function, not only in one that has a block. A loan is an
allocator's where what it borrows may be an allocator, or give a way to one, by its type: the
type is, holds or reaches one that implements `Alloc`, a `dyn` value of a trait that has it, or
a type a bound in scope says has it (`A: Alloc`). A value that may hold storage keeps such a
loan when it is taken out of a value that holds it, though its own type holds no borrow: a
`String` moved or borrowed out of a view that `make(&arena)` returned, by a field, a pattern or
a function given the view. And a call gives its result, its error and the places its arguments
give a way to change the loans of the memory its arguments hold: those of each argument that
could give memory or an allocator, but the loan of a borrow the callee declares as one (`a:
&Arena`, `&self`), which the callee answers for (below); the loans of what that borrow points to
(a view of the arena, a closure that captured it) are given.

What an allocator a function or closure is given as a borrow allocates may leave it, as its
result or its error, only in a type that holds a borrow, so that its caller keeps it no longer
than the allocator: in another (a `Vec<int>`), it is E0310. A raw pointer, alone or in an
`Option`, a `Result` or a tuple, owns nothing, and is what an allocator's own functions return.
Memory of what a parameter's value holds (a view given by value, what a borrowed view holds,
what a closure captured) may leave in any type: the caller, which gave the value, gives the
loans to what the call returns.

Where the memory could go cannot be followed in two cases, which are errors (E0317): a place
reached through a borrow the caller lent, given memory of an allocator the caller does not
follow for it (the block's, or one the function was given as a borrow); and state shared with a
value no borrow ties to it, made outside the block (an `Rc` of a `Mutex`, a channel's end, a
`Box<dyn FnMut()>`). The same state made in the block is the block's own. A handler of a trait
that has `KeepsNothing` (**alloc.handler.2**) and an allocator itself are given none. The
allocator's own parts (`with Alloc = &self.arena`) take no loan of it; another part of the value
it is a field of does (`Pool { a: Arena, items: Vec<String> }`, `with Alloc = &p.a {
p.items.push(…) }`), so `p` then holds a borrow of itself: `p.a` is not reset while `p.items`
lives, and `p` is not moved (**view.borrow.10**). In a method, where `p` is the caller's, it is
E0317.

**alloc.owned.1** The prelude's `Owned` is implemented by every type that holds no borrow
anywhere: no `&` or `&mut`, no view, and no closure, `dyn` value or type argument that may hold
one. A struct's or an enum's type arguments are asked as its fields are, whatever the fields
show: an `Rc<&int>` holds its `&int` behind a raw pointer and a `Sender<&int>` in the runtime,
so neither is `Owned`. A closure is `Owned` only if it borrows nothing: each local it uses is
moved in (a closure kept in a `Box<dyn …>`, **expr.closure.stored.1**, or one that moves the
local out), and what is moved in is `Owned` itself; `|| n + 1`, which borrows `n`, is not. A
`dyn Trait` is `Owned` only if it says so (`dyn Trait + Owned`, **type.box.dyn.owned.1**) or
`Owned` is among its trait's supertraits, and then every type made a `dyn` of it is asked (an anonymous impl that captures a borrow is refused, E0402); an
`impl Trait + Owned` result is asked of what the function returns. A raw pointer holds none
(nothing checks what it points to). A type that holds itself is asked once for each set of
arguments, and one nested past a depth is not `Owned`. No impl of it is written (E0406); a type
parameter bounded by it is `Owned`. `moddil/alloc`'s
`Scratch::scope` gives back what its closure gives, which must be `Owned` (E0402): a count, or a
`Vec<String>` made outside the arena, but not the arena, and not what it allocated (E0310, by
**alloc.view.1**).

**alloc.handler.1** In a `with Alloc` block, a need is not met by a trait's handler installed
outside the block (E0613): the handler could keep what the block allocates past it.

**alloc.handler.2** A trait with the prelude's `KeepsNothing` as a supertrait (`trait Log:
KeepsNothing`) promises its handlers keep nothing past a call, neither what they are given nor
what they allocate in it, so a handler of it installed outside a `with Alloc` block meets needs
in it. The promise is not checked: `KeepsNothing` is implemented, by each handler's type, only in
a mod with the `unsafe` capability (E0219), and so is an anonymous impl of a trait that has it as a
supertrait (`impl Log { … }`) written.
