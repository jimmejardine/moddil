# Unsafe code

Raw pointers, `unsafe` blocks, and the `core` mod's cells and atomics, which sync cells such as
`Mutex` are written with ([`specs/unsafe.md`](../../specs/unsafe.md)). Everything here was added in
M2 slice M2b.

**type.ptr.1** `*const T` and `*mut T` are **raw pointers** to a `T`. A raw pointer is a value like
an `int`: it is `Copy`, it carries no borrow, and nothing checks what it points to, whether that is
still there, or who else is changing it. A borrow becomes a raw pointer where one is wanted (`&T` a
`*const T`, and `&mut T` either), and a `*mut T` goes where a `*const T` is wanted. `*p` names the
value `p` points to, only in an `unsafe` block (E0218); through a `*const T` it cannot be changed
(E0302).

**expr.unsafe.1** `unsafe("why") { … }` is a block, run as any other, in which raw pointers may be
dereferenced. The text says why what it does is sound; it is required, and an empty one is an
error (E0219). An `unsafe` block does not make the function it is in unsafe to call.

**mod.caps.1** A mod's manifest may list the capabilities it uses under `[mod]`:
`capabilities = ["unsafe"]`. `unsafe`, `os` (**os.cap.1**), `ffi` (**mod.caps.2**) and
`runtime` (naming the prelude's `__` items, **names.reserved.1**) are checked yet: an `unsafe` block in a mod that does not list `unsafe`, or in a single file, is an error
(E0219). The prelude and `core` may use them all.

**mod.caps.2** A mod that uses **foreign code** lists the `ffi` capability, apart from `unsafe`:
declaring C functions (**ffi.extern.1**), naming `core::ffi` (**ffi.core.1**), or having C code,
`[[c]]` parts (**ffi.c.1**), each without it is an error (E0232). A binding mod lists both, as
calling a C function needs an `unsafe` block: `capabilities = ["ffi", "unsafe"]`. A mod's
capabilities are visible to every consumer: `moddil doc` shows them and its C code on its root
module's page; `moddil lock` writes `moddil.lock` beside the root manifest, recording for each mod
of the program its version, a hash of its tree, its capabilities and each C part's source and
SHA-256; and `moddil audit` lists them and what changed since the lock, failing when a mod now
uses a capability it did not or its C code is new or changed ("`lib` 1.5.0 now uses `ffi`"),
until `moddil lock` records it.

**core.ptr.1** The `core` mod's `ptr` module ([source](core/ptr.moddil)) holds `cast_mut(p)`,
which gives the `*mut T` with the address of the `*const T` `p`; `drop_in_place(p)`, which drops
the value at `p` where it is (a `dyn` one as its own type), after which it is not used or dropped
again; `read(p)`, which moves the value at `p` out, for a type with a size of its own
(**generic.dyn.1**); and `write(p, v)`, which moves `v` to where `p` points without dropping
what was there, for memory that holds no value. The last three are called only in an `unsafe`
block (**attr.unsafe.1**, E0218): a pointer a safe function gives (`UnsafeCell::get`) may
outlive its value, and nothing checks that it has not. The functions that make or compare
pointers and read nothing through them are called anywhere.

**core.ptr.2** It also holds `null()` and `null_mut()` (pointers to nothing, C's `NULL`),
`is_null(p)`, `add(p, n)` and `add_mut(p, n)` (the pointer `n` values of its type on, as C's
`p + n`: reading through it is sound only within one array), and `cast(p)` and `cast_mut_to(p)`
(the same address, as a pointer to another type, as C's casts). Native code and the MIR
interpreter run them (added in M3 slice M3c).

**core.ptr.3** `write_volatile(p, v)` puts `v` where `p` points, for a `Copy` value, as a write
compiled code keeps even if nothing reads the value after it: how a secret is wiped
(**secret.zero.1**). It is called only in an `unsafe` block, as `write` is.

**core.cell.1** The `core` mod's `cell` module ([source](core/cell.moddil)) holds `UnsafeCell<T>`,
the one way to change a value behind a shared borrow: `UnsafeCell::new(v)`, `c.get()`, a `*mut T`
to its value even through `&c`, and `c.into_inner()`.

**core.cell.2** What a cell holds holds no borrow: `UnsafeCell<T>` needs `T` to be the prelude's
`Owned` (**alloc.owned.1**, E0402), and so does each type written over it (`moddil/sync`'s
`Mutex<T>`, `RwLock<T>` and `AtomicRc<T>`, and generic code that makes one of a type parameter).
A borrow put in a cell through a shared borrow of it (`*m.lock() = Some(&v)`) is one nothing
follows: any holder of a shared borrow of the cell, or of an `Rc` that shares it, could take it
out once `v` is gone, or use a `&mut` kept there while its value is used elsewhere. A cell shares
what it owns: an `Rc<Mutex<Vec<String>>>`, not a `Mutex<&mut Vec<String>>`.

**core.atomic.1** The `core` mod's `atomic` module ([source](core/atomic.moddil)) holds the atomic
operations on a value behind a raw pointer, each with an `Ordering` (`Relaxed`, `Acquire`,
`Release`, `AcqRel`, `SeqCst`; it is `Copy`): `load`, `store`, `swap`, `compare_exchange` (`Ok` with
the old value if it was the one expected and was replaced, `Err` with it if not) and `fetch_add`
(overflow traps). On a value of a number type other than a float, `bool`, `char` or a pointer, each is atomic
and sequentially consistent, as strong as any `Ordering` asks; on other values it is as written in
the source, over plain reads and writes. Code that runs on one thread (WASM, the interpreter) needs
nothing more, as one task runs at a time there. Each is called only in an `unsafe` block
(**attr.unsafe.1**, E0218), as it reads or writes through the pointer it is given.

## Diagnostics

| Code | Meaning |
|---|---|
| E0218 | A raw pointer dereferenced, or a C function or one marked `#[unsafe]` called, outside an `unsafe` block; `#[unsafe]` on a method |
| E0219 | An `unsafe` block in a mod without the `unsafe` capability, or with no reason given |
