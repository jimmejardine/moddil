# Shared values: `Rc` and `Weak`

A value with more than one owner, by counting them ([`specs/memory.md`: Sharing:
`.to_rc()`](../../specs/memory.md#sharing-to_rc), [`specs/values.md`: `.share()` for reference
counts](../../specs/values.md#share-for-reference-counts)). `Rc` and `Weak` are the prelude's,
written in Moddil over a raw pointer ([source](prelude/pointers.moddil)).

**rc.1** `x.to_rc()`, on a value of any type, moves `x` into a new allocation and gives an
`Rc<T>`, its first owner; `x.try_to_rc()` does the same, and fails with `OutOfMemory` where the
allocator in scope has no room (**alloc.try.1**). `rc.share()` gives another owner of the same value, adding one to the
count, and copies nothing. Borrowing an `Rc` (`&Rc<T>`) touches no count. Dereferencing one, `*rc`,
names the value, and a method of the value is called on the `Rc` as on the value
(**expr.method.deref.1**), and so is a field, `rc.name` (**expr.field.deref.1**). `Rc::strong_count(&rc)`
is how many owners the value has, and `Rc::ptr_eq(&a, &b)` whether two `Rc`s own the same value:
the only test of identity, as `==` compares the values. An `Rc` compares, orders, hashes and shows
as its value (`PartialEq`, `Eq`, `PartialOrd`, `Ord`, `Hash`, `Debug`), where the value does.

**rc.clone.1** `Rc<T>` and `Weak<T>` implement `Clone` as `share`, so generic code bounded by
`Clone` takes them: a `Vec<Rc<T>>` clones, sharing each value, and a derived `Clone` shares its
`Rc` fields. Written as a method call on an `Rc` or a `Weak`, `.clone()` is refused (E0417):
`.share()` says what it costs.

**rc.immutable.1** What an `Rc` owns cannot be changed through it: `Rc` implements `Deref` and
not `DerefMut` (E0205). A value shared and changed is in a sync cell ([Unsafe code](unsafe.md)).

**rc.weak.1** `rc.weak()` gives a `Weak<T>`, which keeps the allocation but not the value.
`w.upgrade()` gives `Some` new owner while the value has one, and `None` after. `w.share()` gives
another `Weak`, and `Rc::weak_count(&rc)` is how many there are. A back-edge (a child's link to
its parent) is a `Weak`, so that the two do not keep each other alive.

**rc.unwrap.1** `Rc::try_unwrap(rc)` gives `Ok` of the value if `rc` is its only owner, and
`Err(rc)` otherwise. Its weak handles then see it gone (`upgrade` gives `None`).

**rc.reuse.1** A function that takes a value out of its `Rc` (`Rc::try_unwrap(rc)`, giving `Ok`)
and then puts a value of the same type in one (`x.to_rc()`) makes the new `Rc` in the allocation
the first had, and allocates nothing: a value no one else holds is updated where it is. It is so
for the two calls written in one function (or test, or closure), where control can go from the
first to the second, with one allocation kept at a time for each type: one taken while another
is kept is freed as it would be, and one kept and not used is freed where the function is left,
however that is. An allocation a `Weak` still holds is not kept, nor one the parallel runtime
leaves to the task its counts are biased to; and in a program that installs an allocator
([The allocator in scope](alloc.md)) one is used only where the allocator it came from is the one
in scope (**alloc.make.1**, **alloc.keep.1**), and is freed otherwise. What the program sees is the same, but for where the
value is (`core::ptr::addr_eq`).

**rc.drop.1** Dropping an `Rc` takes one from the count. The last owner drops the value; the
allocation goes with the last owner or `Weak`, whichever is later. `Rc`s that own each other in a
cycle are never dropped: nothing collects them.

**rc.task.1** An `Rc` may be shared with, moved to and dropped in any task: its value is dropped
when its last owner is, in whichever task that is. The counts are biased to the task that made
the allocation ([`specs/memory.md`: Biased reference
counting](../../specs/memory.md#biased-reference-counting)): that task counts plainly, and the
others atomically. The value is dropped by the task that drops its last owner, before that task
goes on. Under the parallel runtime alone, where that task and another let go of the last two
owners at the same time, it may be dropped by the task the counts are biased to when it next
resumes or ends. Everything the tasks did with the value is done before it is dropped.

**rc.task.2** An `Rc` moved to another task while it is its value's only owner, with no `Weak`
handle (sent on a channel, moved into a child task, given back by a task joined), takes the bias
with it: that task becomes the task the counts are biased to. One task at a time, that happens the
first time the task shares it. Under the parallel runtime, where a task sharing an `Rc` another
task lends it could not tell it from one it owns, it happens as the task is given the value: as it
receives it, starts with it as a capture, or joins the task giving it. That is so for each `Rc`
the value holds, in its fields, its variants' and its arrays', `Vec`s' and `Box`es' elements
and a `dyn` value it owns (a `Box<dyn Trait>`'s), but not those an `Rc` shares, nor behind a
borrow or a raw pointer; and not for one
whose counts another task's owner merged when it was let go of. What the program sees is the
same; only what counting costs changes.

**rc.dyn.1** `Rc<dyn Trait>` shares a value of some type that implements `Trait`, known only
through it, and `Weak<dyn Trait>` is a weak handle to one: an `Rc<T>` can be used where an
`Rc<dyn Trait>` is expected, and a `Weak<T>` where a `Weak<dyn Trait>` is, if `T` implements
`Trait` (E0402), as a `Box` is converted (**type.box.dyn.1**). The owners share the one value,
whichever of the two types they see it as, and the last drops it as its own type. What takes the
value by type, `Rc::try_unwrap`, cannot be given an `Rc<dyn Trait>` (E0605,
**generic.dyn.1**).

An `Rc` that tasks swap is `moddil/sync`'s `AtomicRc`.

## Diagnostics

| Code | Meaning |
|---|---|
| E0417 | `.clone()` written on an `Rc` or a `Weak`: it is `.share()` |
| E0605 | `Rc::try_unwrap` of an `Rc<dyn Trait>`, whose value has no size of its own (**rc.dyn.1**) |
