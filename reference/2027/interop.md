# C interop

Calling C from Moddil and Moddil from C, with the C ABI ([`specs/interop.md`](../../specs/interop.md)).
Importing a C header (`#[c_import]`) is not built yet.

**ffi.extern.1** `extern "C" { fn name(params) -> T; … }` declares C functions: each is a free
function without a body, named by its C symbol, called with the platform's C calling convention.
Only C's ABI is declared (another string is E0222), and a C function has no body (E0222). Only a
mod whose manifest lists the `ffi` capability declares them (E0232, **mod.caps.2**), and a call of
one is allowed only inside an `unsafe` block (E0218): nothing checks what C does.

**ffi.blocking.1** `#[blocking]` before a C function in an `extern "C"` block says its calls may
block the thread they run on (a read of a file, a wait, a lock of C's): under the parallel
runtime (**task.runtime.1**) the task calling it gives up its turn for the call's length and
makes it on a thread of the runtime's for such calls, started as one is needed, so that its
executor's threads run other tasks meanwhile; it then waits for a turn again, on its own
executor. A task on an `affine` executor makes the call where it is, keeping its turn. Where tasks
run one at a time, the call is made as any other. On anything else it is E0222.

**ffi.types.1** A C function's, and an `#[export]` function's, parameters and result have **C's
types** (E0222 otherwise): the sized numbers but the 128-bit ones and `f16` and `bf16` (`i8` as `int8_t`, … `f64` as
`double`), `usize` and `isize` (`size_t` and `ptrdiff_t`), `int` (`int64_t`), `bool` (C's `bool`), and raw pointers (`*const T` as `const T *`,
`*mut T` as `T *`), to anything; a result may also be `()` (`void`). A refinement of a number is one
too, as its base's type (**ffi.refine.1**). A struct crosses behind a pointer, or by value
(**ffi.types.2**). Neither kind of function needs handlers, can fail, or
suspends or spawns (E0222).

**ffi.types.2** A `#[repr(C)]` struct that is not generic and whose fields are C's types (numbers,
`bool`, raw pointers, `fn` types, and such structs) is one of C's types too: C functions and
`#[export]` functions take and give it by value, passed as the platform's C compiler passes it (in
registers, split into parts, or through a hidden pointer, by its size and its fields' types), and
the header declares it so. `*const ()` and `*mut ()` are C's `const void *` and `void *`.

**ffi.refine.1** A refinement (**refine.1**) that C gives by value is asked its predicate where
Moddil takes it, as a conversion asks it, and so are those in the fields of a struct C gives by
value, and then the struct's invariants (**contract.invariant.1**). One that does not hold traps,
`refinement broken` or `invariant broken`: at the call, for the result of a C function and of a
`fn` value (`fn abs(x: i32) -> Pos;` of 0); and for an argument C gives an `#[export]` function or
a callback (**type.fnptr.1**), at the function's name, before any of it runs, as a trap in the
function does.

**ffi.refine.2** Nothing asks a value C reaches through a pointer, so a C function's, an
`#[export]` function's or a `fn` type's signature is an error (E0222) where C could leave there,
or give, a refined value its predicate does not hold of, or a struct its invariants do not. Such a
signature has `*mut T` in a parameter of a C function or the result of an `#[export]` function, or
a pointer of either kind in what C gives (a C function's result, an `#[export]` function's or a
callback's parameter), where `T` is or has in its fields such a type, as C sees it: through
`#[repr(C)]` structs, arrays and further pointers. A `*const T` given to C, which reads values
that hold already, is allowed, and so is a pointer to a struct that is not `#[repr(C)]`, which C
only holds. So is not a `&mut` borrow of such a value after a variadic function's parameters
(**ffi.variadic.1**). C is given values of the base's type instead, and the refined one is made of
them.

**ffi.variadic.1** A C function whose last parameter is `...` is **variadic**, as C's
`int printf(const char *format, ...)`: `fn printf(format: *const u8, ...) -> i32;`. Only a C
function takes `...`, and only last (E0222). A call gives its parameters their arguments, by
position (fewer is E0202, a named one E0215), and after them any number of further ones, each one
of C's scalars (a sized number, `int`, `bool`, a raw pointer, a `fn` value) or a borrow of a sized
value, which crosses as a pointer to it (E0222 otherwise: a struct is not passed so, nor a
`&mut` of a refined value, **ffi.refine.2**). Nothing says
what types the function reads them as: each crosses as its own type after C's promotions, an
integer narrower than 32 bits as an `int` of its value and an `f32` as a `double`, so an `int`
(64 bits) is read as a `long long` and an `i32` as an `int`. They are passed as the platform's C
compiler passes them: in the parameters' registers and then on the stack, with the count of
vector registers where the callee wants it (System V x86-64), a float's bits where an integer's
would be (Windows x64), or all on the stack (Apple's AArch64).

**type.fnptr.1** `fn(A, B) -> R` is the type of a C function pointer: C's types only (sized
numbers, `int`, `bool`, raw pointers, `fn` types, and structs by value, **ffi.types.2**; E0222
otherwise, for a struct that is not one of C's, or a pointer **ffi.refine.2** refuses, where a
value of the type is made or called), and no result for `void`.
Its values are C functions' addresses, and functions named where one is wanted: a free function,
not generic, with the pointer's parameters and result, which needs no handlers, cannot fail and
does not suspend or spawn (E0222 otherwise). C calls a Moddil function so given through a C-ABI
wrapper, as an `#[export]`'s, but it has no value to give, so a trap in it ends the process with
exit code 70 (on the MIR
interpreter, see **ffi.native.2**). A `fn` value is kept in variables and `#[repr(C)]` fields,
given to C, and called as a function, `f(x)`, but only in an `unsafe` block (E0218), with as many
arguments as its type takes (E0202): nothing checks what it runs. Natively a Moddil function so
called runs through its C-ABI wrapper too, so a trap in it ends the process; on the MIR
interpreter it is a call as any other.

**ffi.repr.1** `#[repr(C)]` on a struct lays it out as C lays out a struct of the same fields:
in the order written, each at the next offset its alignment allows, the size rounded up to the
largest alignment. Other structs' layout is the compiler's to choose.

**ffi.export.1** `#[export]` on a `pub` free function with named parameters makes it callable
from C under its own name, with C's types (**ffi.types.1**). `moddil build --lib` builds the root
mod's exported functions, with the runtime, into a shared library, and writes its header,
`name.h`: the `#[repr(C)]` structs the signatures name, the other structs as incomplete types,
and the prototypes. With `--static` it builds a static library instead (`name.lib` on Windows,
`libname.a` elsewhere) holding the functions, the runtime and the mods' C code, and writes
`name.link`, the system libraries a program linking it needs too. The runtime starts with the
first call. A trap in an exported function does not end the process (**ffi.export.3**). In
Moddil an exported function is called as any other.

**ffi.export.2** `#[export(status)]` is `#[export]` for generated bindings: the function gives
an `i32` status, and a trap in it makes it give 2.

**ffi.export.3** When an `#[export]` function called from C traps, the call gives C its result
type's zero (0, `false`, a null pointer, a struct of zeros, or nothing), or, with
`#[export(on_trap = v)]`, the integer `v`, which is a value of the result's integer type (E0222
otherwise). The library's `moddil_trapped()`, declared in its header, then gives 1 until the next
call into the library on that thread, which sets it to 0 again; the trap's message goes to
standard error. The library goes on working: a value the trap left behind is not dropped, and
what the call was lent through a pointer is as the trap left it, its refined values and its
invariants not asked. So the `unsafe` block of a later call that reads it states that no call it
was lent to trapped (**expr.unsafe.2**).

**ffi.core.1** The `core` mod's `ffi` module ([source](core/ffi.moddil)), named only in a mod
with the `ffi` capability (E0232), makes borrows of what C gives and hands boxes to C:
`slice(p, n)` and `slice_mut(p, n)` (the `n` values at `p`), `text(p, n)` (`n` bytes of UTF-8),
`ptr_of(s)` and `text_ptr(s)` (where a slice's or a text's values are), `into_raw(b)` and
`from_raw(p)` (a box's value kept alive behind a raw pointer, and owned again), and `free_raw(p)`
(that memory freed, its value already dropped or moved out: for a struct whose last field is a
`dyn`, by the vtable's size, **rc.dyn.1**). Nothing checks that a pointer and a length describe
live memory. Native code and the MIR interpreter run them all, the interpreter as
**ffi.native.2** says. Those that read or free through a raw pointer (`slice`, `slice_mut`, `text`, `from_raw`,
`free_raw`, `c_len`, `c_text`) are called only in an `unsafe` block (**attr.unsafe.1**, E0218).

**ffi.core.2** `core::ffi` also has C's strings: `c_len(p)` (the bytes of the NUL-terminated
string at `p` before its NUL), `c_text(p)` (that string as text, which traps if it is not UTF-8)
and `c_string(s)` (the bytes of `s` and a NUL, which traps if `s` holds a NUL).

**ffi.python.1** `#[export(python)]` on a `pub fn` of a mod's root module makes it a function of
the mod's Python module, which `moddil build --wheel` builds (with CPython's stable ABI, 3.11 and
later) with its stubs (`name.pyi`) and a wheel; on a `pub fn` of a module inside the mod, a
function of the Python submodule of that module's path (`name.geo`, also importable as `import
name.geo`). Its arguments are given by position or by keyword (a parameter named `_` by position
only, and so each before it). Its parameters and result cross as Python values: numbers as `int`
and `float` (out of range is `OverflowError`), `bool`, `&str` and `String` as `str`, slices of
numbers as any C-contiguous buffer of that type without a copy (`bytes`, `bytearray`,
`array.array`, `memoryview`, numpy arrays; `&mut` ones changed in place), `Vec<u8>` as `bytes`
and other `Vec`s of numbers as `name.Array`, `Option` (a result) as the value or `None`, and `()`
as `None`. A `name.Array` owns the `Vec`: a read-only sequence (`len`, indexing, iteration,
`tolist()`) and buffer of the element's format, so `memoryview` and numpy read it without a
copy. A `fail` error is raised as an exception of its type's name, a subclass of `name.Error`,
in the Python module of its type's module (`name.geo.E`), carrying its `Debug` text and, as
attributes, a struct's `pub` fields of the types above, or an enum's variant's name as `variant`
and that variant's fields (a tuple variant's as `_0`, `_1`, …); a trap is raised as `name.Trap`. A function that needs handlers or suspends is not yet carried.
Calls release the GIL, and run one at a time.

**ffi.python.2** `#[export(python)]` on a `pub struct` makes it a class of the module (or of the
submodule of its module's path): an instance owns a value of it. Its inherent `pub fn`s are the
class's: `new` (giving the struct) its constructor, the others taking `self` its methods, and
those without `self` its static methods; its `pub` fields of the types above are properties,
which can be set if they are numbers or `bool`, its invariants then asked as of any change. A
method taking `self` by value takes the instance's value, as a move does: the instance has none
after the call, and using it is `ValueError`. So is one that a call could change, as its `&mut
self` or a `&mut` argument, or whose property was being set, when that trapped: its refined values
and invariants may not hold. A `#[repr(C)]` struct that has either is not exported (give Python
one without `#[repr(C)]`). Structs cross to and from functions by `&`, `&mut`, or by value (cloned).

**ffi.c.1** A mod's C code is a list of **parts**, each a `[[c]]` table in its manifest, built in
order and linked in together: a run of the mod's code (native, or on the MIR interpreter) has it
loaded, and `moddil build` links it in. A part has a `name`, unique in the mod, and a root, where
its files are:
- a pinned archive: `url` (`https://`, `http://`, `file://`, or a path beside the manifest), its
  `sha256`, which must match, and `strip`, the archive's top directory. It is fetched and unpacked
  into the per-user cache (`MODDIL_CACHE`, else the system's cache directory); `moddil fetch`
  fetches every mod's ahead;
- `path`, a directory beside the manifest (a library kept in the repository);
- or neither: the mod's own directory (C its authors wrote, such as a shim).

It is made into static libraries one way:
- `build = "cmake"`: by its own `CMakeLists.txt` (in its root, or `dir` under it), with
  `options` (each `NAME=value`), `targets` (those to build; all if none) and `link` (the static
  libraries it makes that are linked in, by name). It is built once into the cache as a release,
  position-independent, and on Windows with the DLL C runtime, as the rest of the program is;
- `sources` (files, or `dir/*.c` for every `.c` file in `dir`), with `include` (header
  directories) and `defines` (`NAME` or `NAME=value`): compiled by the system's C compiler;
- `static_libs`, found by name in `lib_dirs`: built already.

A part written `[[when."<pred>".c]]` is built only for the targets `<pred>` holds for, a
`comptime.target.1` condition (`[[when."target.os == Os::Windows".c]]`). Any part may give `libs`, the
system libraries it needs. A part's paths are its root's; `{name}`
at the start of one names an earlier part's root, so a shim includes the headers of the library
it wraps (`include = ["{zlib}"]`). A manifest with the old `[c]`, `[c.fetch]` or `[c.cmake]`
tables is an error (E0704). A mod's C code is fetched and built only when the program may call one
of its C functions from its `main`, its tests or its exports: a program that uses only a mod's
Moddil code needs none of its C.

**ffi.native.1** C functions run in native code and on the MIR interpreter. On the interpreter the
value a pointer argument points to (and the array, `Vec` or `Box` it is in) is kept from then on as
its bytes in C's layout, which C reads and writes where they are, during the call and after it: the
address is the value's until it is moved or its place ends, when the bytes are zeroed
(**secret.zero.1**); a `Vec`'s or a `Box`'s values keep theirs when it is moved, as in native code.
A const item's value, which nothing changes, is given as a copy kept until the run ends, the same
one each time. A pointer C gives is kept as its address
(**ffi.native.2**). WASM does
not run C yet: building or testing a program as WASM is an error when its `main`, its tests or
its exports may reach a call of a C function, as compiled for WASM (one its mods only declare, or
one in an `if const` branch for another target, **comptime.target.1**, does not stop it).

**ffi.native.2** On the MIR interpreter, a pointer C gives is read and written through as in
native code, in C's layout: what it points to, its fields, and the values after it. A Moddil
pointer given C as `void *` is given as **ffi.native.1** gives other pointers if C can
read its value (a number, a `bool`, a `#[repr(C)]` struct, or an array of those), and otherwise
crosses as a handle, which C does not read through and which is the pointer again when C gives it
back. A Moddil function given as a `fn` value crosses as a C function the interpreter makes, which
runs it when C calls it, during that C call or a later one of the run's (a hook C keeps); a trap in
it ends the process there, as in native code (**type.fnptr.1**), with the exit code 70 (`moddil test` says which test it was in: natively that test fails and the
others run, and on the interpreter the run ends there; in
compile-time evaluation, which has no process of its own to end, C gets zeros from it and the trap
is raised when the C call returns). There `core::ffi`'s
`slice` and `slice_mut` of C's memory borrow it where it is, as in native code, and a pointer into
it (a part of such a borrow, or `ptr_of` one) is given C as its address; `text` and `c_text` of C's
memory borrow a copy of it, `ptr_of` of a Moddil slice gives the address of its values, kept as
**ffi.native.1** says, and `text_ptr` the address of a copy of the text kept until the run ends.

## Diagnostics

| Code | Meaning |
|---|---|
| E0218 | A raw pointer dereferenced, or a C function or one marked `#[unsafe]` called, outside an `unsafe` block; `#[unsafe]` on a method |
| E0219 | A C function declared, or `core::ffi` named, in a mod without the `unsafe` capability |
| E0222 | A C or `#[export]` function with a type C does not have, or with effects, errors or suspension; an `extern` block that is not `extern "C"`; a C function with a body; an `#[export]` that is not a free function with named parameters |
