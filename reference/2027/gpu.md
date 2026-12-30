# GPU kernels

Kernels, and the `core` mod's `gpu` module ([source](core/gpu.moddil)): what runs a kernel on a GPU,
images, tiles (with `Tile::each`, a pixel per GPU thread), the `Gpu` effect, and `launch` and
`present` over it, which run a kernel on the CPU where there is no GPU
([`specs/accelerators.md`](../../specs/accelerators.md)). The standard `gpu` mod names them, and
has the machine's GPU (`GpuRoot`). Added in M2 slice M2e; showing without read-back, `show` and a
thread per pixel in M2g; launches that do not wait, `launch_in`, the `Vec`s of a kernel's
parameters, closures kept in values, text, conversions checked as on the CPU, and `&mut`
borrows of a kernel's own values, in P21.

**gpu.kernel.1** A function marked `#[kernel]` is a GPU kernel: one instance draws one tile of an
image. It is a free function taking its parameters as a shared borrow, `&P`, then its tile, `&mut
Tile`, and giving nothing. It lists no effects and its body needs none: no handlers, no error, no
suspension or spawning (the kernel effect set). Otherwise it is an error (E0221). A kernel is
ordinary Moddil, so it is called as any function is (the CPU simulator does), and named as a value
it is a closure that calls it. On a GPU a tile is a workgroup of `W` x `H` threads (**gpu.tile.1**):
every thread runs the kernel's body, which is pure, so each computes the same values, and the
closure given to `Tile::each` runs once per thread, for that thread's pixel.

**gpu.tile.1** A kernel's tile is `core::gpu::Tile<P, W, H>`, known by its struct (a struct only
named `Tile` is not one, E0221): the `W` x `H` pixels at (`x`, `y`) of the image, each a `P`,
which implements `core::gpu::Pixel`: its `word()` is the pixel as the image stores it
(`core::gpu::Rgba8`'s, its four bytes). `set(px, py, c)` and `each(f)` draw it; `width()` and
`height()` are `W` and `H`. At most 256 pixels: a GPU's workgroup holds no more threads (E0221).
The `gpu` mod's `Tile` is `Tile<Rgba8, 8, 8>`.

**gpu.kernel.2** A kernel, and what it calls, holds only what a GPU has: numbers but `f64`, the
64-bit and the 128-bit ones, `bool` and `char`, closures (**gpu.closure.1**), structs, tuples and
enums of them, arrays of them, the `Vec`s of its parameters (**gpu.memory.1**), and text it
reads (**gpu.text.1**). A slice is
of an array the kernel has, its own or one in its parameters (`&p.weights[2..]`), or of such a
`Vec`; its length and its elements are read as on the CPU. A slice kept in a value (a struct's
field) is of a `Vec`. A kernel changes its own values through `&mut` borrows
(**gpu.borrow.1**), so it has `for` loops, whose iterators are changed so. A kernel holds no `dyn`: its code is for the types it names, a GPU calling no
function by a value, so nothing there says which type a `dyn`'s value has, whether the kernel
makes the `dyn` or its parameters hold one (`&dyn Trait`, `Box<dyn Trait>`); values of several
kinds are an enum's. Anything else in a kernel (a `Vec` it makes, a `String`, `dyn`) is an
error (E0221) at the kernel or at the statement it is in, reported when the program is checked.

**gpu.closure.1** A kernel calls the closures it has, whatever keeps them: a local, a field of a
struct or a tuple, what another closure captured, an argument, a function's result (`impl Fn`),
and a function named as a value, which is a closure that calls it. A closure's type says which
closure it is, so the call is of its body, as on the CPU, given what it captured: a function
taking one (`F: Fn(f32) -> f32`) is the kernel's for each closure it is given. A closure may be
written in a closure, and may change what it captured (`FnMut`, **gpu.borrow.1**). A `dyn Fn`
is a `dyn`.

**gpu.borrow.1** A kernel borrows its own values with `&mut`: a local, a field of one, an
element of an array of its own, and it gives such a borrow to a function, which changes the
value through it, as on the CPU; a closure that changes what it captured is called, given to a
function, or borrowed so itself. On a GPU a borrow is a copy of what it borrows, written back
where it was borrowed after each change made through it, so the kernel must know where that is
when it is compiled: a `&mut` borrow a function gives back (`fn first(xs: &mut [int; 3]) ->
&mut int`), one of one place or another chosen as the kernel runs, and one of a slice (itself a
copy of its array) are errors (E0221). What the parameters hold is borrowed shared, and only
read (**gpu.memory.1**).

**gpu.memory.1** A kernel reads the `Vec`s of its parameters: a `Vec` that is a field of them, or
of a struct, a tuple or an array in them, whose elements are what the parameters themselves may
hold but a `Vec` (numbers, `bool`, `char`, and structs, tuples, enums and arrays of them). It reads the
`Vec`'s length, its elements by index, and slices of it (`p.weights.as_slice()`, `&s[1..]`),
which it gives to functions and is given by them, each checked as on the CPU: an index past the
end traps its instance (**gpu.trap.1**), where the kernel indexes. It only reads them, its
parameters being borrowed shared, and each launch reads a `Vec` as it is when the launch starts.
A slice the parameters borrow (a view's `&[T]` field) and what a `Box` of theirs owns are read
the same way, of the same elements, and text they borrow as its bytes (**gpu.text.1**). The
parameters hold as many as they like, but none in a variant of an enum
(`Option<Vec<f32>>`, and so a `String`, whose bytes are in it or on the heap): which variant a
value is is known only as the program runs (E0221).

**gpu.memory.2** On a GPU each of those `Vec`s (and slices, texts and `Box`es: a slice is the
part borrowed, a text its bytes, a `Box` one element) is in one buffer, after the kernel's
four (binding 4), one after another in the order the `Vec`s are in the parameters, each the
`Vec`'s elements in Moddil's own layout from a whole word on; the buffer's first words say
where each starts, and where the last ends.
That memory crosses beside the parameters' bytes, as an argument: `Gpu::run`, `start` and
`dispatch` take `memory: &[&[u8]]`, the bytes of each buffer, in that order, borrowed for the
call from the parameters, which `launch` holds borrowed. `core::gpu` gathers it: `memories(&p)`
is how many `p` holds, `memory(&p, k)` the `k`th of them, counted from 0 (empty for a `k` that is
none), and `parameters(&p)` is `p`'s bytes as they cross: with zeros for each byte a kernel does
not read, which are a memory's address, a `Vec`'s capacity and the bytes between fields. So a
`Gpu` handler sees all that crosses and no address, and the same parameters are the same bytes
on every run; the bytes between the fields of a memory's elements are as they happen to be.
Where values have no bytes (an interpreter), there are none of the three. `start` copies the
parameters and the memory to the launch's own buffers, so launches in flight each have their
own copy. A kernel has a memory's length from the parameters, and no more than the slice given
for it holds: it reads no element it was not given.

**gpu.text.1** A kernel reads text: a `&str` its parameters borrow (a field of a view, or of a
struct, a tuple or an array in them) and string literals. Text is its bytes
([Text](text.md), **text.bytes.1**), and a kernel has its length (`len`), its bytes (`as_bytes`,
indexed and sliced as a `Vec<u8>`'s are, and `byte_at`), whether two texts are equal (`==`,
`!=`) and which is first (`<`, `<=`, `>`, `>=`, `cmp`), byte by byte, parts of it (`&s[a..b]`,
between two of its positions, **text.pos.1**), its characters (`chars`, `char_indices`, and a
`char`'s `code` and `len_utf8`), and what the prelude writes over those (`is_empty`,
`starts_with`, `find`), each checked as on the CPU: a byte past the end, and a part
whose positions are out of order, trap the instance (**gpu.trap.1**). A
kernel only reads text and makes none: a `String` (one it makes, or one in its parameters),
`fmt` and what else allocates are errors (E0221), as is what needs Unicode's tables (`trim`,
the case mappings, what kind a character is). On a GPU a `&str` of the parameters is one
of their memories, its bytes (**gpu.memory.2**); a literal's bytes are constants in the
kernel's WGSL, and are none.

**gpu.1** `core::gpu` runs kernels. `source(&k)` is the WGSL of kernel `k` (named as a value), made
when the program is compiled; `bytes(&v)` is a value's bytes, in Moddil's own layout, which the
WGSL reads its parameters in. `start(source, params, memory, width, height, tile_width,
tile_height, mode)` starts a kernel with its parameters and the memory they hold
(**gpu.memory.2**) over a `width` by `height` image, a workgroup per tile of `tile_width` x
`tile_height`, the kernel's, and does not wait for it: it gives the launch's number, or 0 if none
started. `mode` is the sum of what to do with the image: 1 shows it in the page (on the GPU, with
no copy back), 2 reads its pixels (RGBA8, red lowest, row by row) back. `completion(launch)` is a
channel that gives one value once the GPU has run the launch, then has no sender (for launch 0,
none from the start): 0 if it could not, 1 if it ran, and `k + 2` if one of the kernel's checks,
its site `k`, failed (**gpu.trap.1**); a kernel whose WGSL the browser refuses could not, and
its errors are logged. `collect(launch, out)` copies the pixels a launch read
back into `out`, and `release(launch)` gives the launch up. `dispatch(source, params, memory,
width, height, tile_width, tile_height, out, mode)` is the four together: it starts a launch, waits for
its completion, collects into `out`, releases, and gives what became of it, a `Ran`
(**gpu.trap.2**; `No` if none started). `show(pixels, width, height)` shows an image
the CPU drew. `frame(out)` waits for the next
animation frame and writes its 8 words: the microseconds since the last one, the window's width
and height, the keys held, the mouse's and the wheel's movement since, and 1 if the program is to
stop. A run of `main` in a browser has the GPU (WebGPU) and the window; elsewhere no launch
starts (a dispatch gives `No`), `show` does nothing, and a frame asks to stop.

**gpu.launch.1** A launch does not stop the program: `start` copies the parameters (and the
memory of their `Vec`s, **gpu.memory.2**) and returns,
each launch has buffers of its own on the GPU, so any number are in flight at once, and a
launch's completion is brought by the scheduler as what the OS brings is ([OS](os.md), **os.1**),
to the one task waiting for it. So `dispatch` suspends only the task that called it, and the
other tasks run meanwhile. A task cancelled while it waits unwinds, and its launch is released:
the GPU still runs it, and its completion goes nowhere. `core::gpu` builds launches of this:
`Image::new(width, height)` is a black image of RGBA8 pixels (`pixel(x, y)`, `width()`,
`height()`, `words()`, `summary()`); `Gpu` is the effect that runs kernels (`run`, which is
given a kernel's WGSL, its parameters' bytes and their memory, and gives a `Ran`, and `show`),
which `Simulator` handles by running none; and `launch(k, &params, &mut image)` runs kernel `k` over
`image`, an instance per tile, each given `params` and its tile: on the GPU of the `Gpu`
installed, or, where that runs none, on the CPU, tile by tile, giving the same image on every
machine. It needs `Gpu` and `suspend`, and returns once the image is drawn. `present(k, &params,
&mut image)` shows what the kernel draws instead: on the GPU with no copy back (`image` is left
as it was), else drawn on the CPU into `image` and shown.

**gpu.launch.2** `launch_in(s, k, &params, &mut image)`, `core::gpu`'s, starts a task
of scope `s` ([Concurrency](concurrency.md), **task.spawn.1**) that runs `launch(k, &params, &mut
image)`, and does not wait for it: it gives nothing, and needs `Gpu` and `spawn`. The launch is a
task as any other of the scope: it is queued, runs when the running task suspends, and the scope
ends once it has, so the end of the scope is where the image is drawn. A trap in it is a trap in
that task (**task.isolate.1**). The scope keeps `params` and `image` until it ends, as it keeps
what a spawned closure borrows (**task.borrow.1**): the code around the launch cannot use the
image, or change the parameters, before then (E0305, E0306), and neither is a local of the
scope's body (E0308). The task uses the `Gpu` the call was given, so the scope is opened inside
the `with` that installs it (E0308).

**gpu.int.1** On the GPU a kernel's values are as on the CPU: `int` is 64 bits, though WGSL has
none, held as two words (`core::gpu::WideInt`) and each operation on it done by `core::gpu`'s
function for it, which is ordinary Moddil and gives what the operation gives on the CPU, its
overflow included. The sized numbers a GPU has are its own (`i32`, `u32`, `f32`), their overflow
checked as on the CPU; a narrower one (`i8`, `i16`, `u8`, `u16`) is held in 32 bits and is
always a value of its type. A float's arithmetic is the GPU's own: its functions are the GPU's,
and a number too small for an exponent (below 2^-126) may be 0 to it. A NaN differs from every
float, itself included (`x != x`), as on the CPU; `is_nan`, `is_finite`, `to_bits` and
`from_bits` are of a float's bits, the same on every GPU, and `log10` is the GPU's logarithm.
A kernel reads the program's consts (**comptime.static.1**), each worked out where it is read.

**gpu.convert.1** A kernel converts between its numbers (`int`, `i8`, `i16`, `i32`, `u8`, `u16`,
`u32` and `f32`) as the CPU does ([Numbers](numbers.md), **num.convert.1**, **num.round.1**),
whatever the two types: `to` fails with `RangeError` where the type converted to does not hold
the value exactly, and the failure goes where the call sends it (**gpu.trap.1**), a trap at a
`?!`; `checked_to` gives `None` there; `truncate`, `wrap` and `saturate` give the bits, and the
end of the range, they give on the CPU; and an `f32`'s `round` is `to` of the whole number it
rounds to. An `int` is an `f32` if an `f32`'s 24 bits of significand hold it, whatever its
size. An `f32` is an integer if it is a whole number in the type's range, which is read from
its bits and not by the GPU's arithmetic: a NaN, an infinity, a fraction and a number too small
for an exponent are none, on every GPU. A `char` has its `code`, and `char::from_code(n)` is
the `char` of a code, if it has one ([Text](text.md)). The other number types are not a
kernel's (**gpu.kernel.2**).

**gpu.trap.1** A kernel's checks (an overflow, a division by zero, an index out of bounds, a failed
`?!`, `unreachable`) are made on the GPU as on the CPU. One that fails stops its instance, and
`launch` (or `present`) traps there, on the CPU, in the task that launched, as the check does: of
its kind, at its place in the kernel's source. A check in tracked code the kernel calls (a
`Vec`'s index, `#[track_caller]`) is reported where the kernel's own code called it, as on the
CPU, and so is a broken `requires` of a function it calls. A kernel does not fail
(**gpu.kernel.1**), and a function it calls may, a number's `to` among them
(**gpu.convert.1**): its error goes where the call sends it, as on
the CPU, passed on by `?`, caught, or, at a `?!`, an unexpected error, a trap where the `?!` is.
An error of several types ([Errors](errors.md), **err.set.1**) is caught by its type, as on the
CPU, and passed on as the types a function fails with: on a GPU it says which of its types it
is of, and has a value of each. Only what an error set is matched for and failed with again is
a kernel's: a method called on one (its `Display`) is found by the type it has when the kernel
runs, as a `dyn`'s is (E0221, **gpu.kernel.2**). If several instances trap, it is one of them (**gpu.trap.2** says which). The image is then
as the instances that ran drew it.

**gpu.trap.2** A trap in a kernel names the instance it was in, by its tile: the trap's note
([Traps](traps.md), **trap.note.1**) is `in the kernel instance of the tile at (x, y)`, `x` and
`y` the tile's place in the image, as the kernel reads them (`out.x`, `out.y`). On the GPU each
tile has a trap word, so the trap `launch` reports is that of the first tile whose instance
trapped, the tiles counted row by row (of the checks that failed in it on its threads, the one
whose site is greatest); on the CPU the tiles run in that order, and the first that traps ends
the launch. `core::gpu` has what makes it so: `Ran`, what became of a launch (`No`, `Yes`, or
`Trapped { site, x, y }`), which `dispatch` and `Gpu::run` give; `trap_tile(launch)`, which tile
of a launch trapped, counted row by row (-1 if none); `trap(&k, site, x, y)`, which traps as
that check does, in that tile's instance; and `instance(x, y)` and `instance_end()`, between
which a trap is noted as in the instance for the tile at (`x`, `y`).

**gpu.cap.1** A mod names a function of `core::gpu` only if its manifest lists the `os` capability
(E0220), as for `core::os` (**os.cap.1**); its types and traits (`Tile`, `Pixel`, `Rgba8`, `Image`,
`Gpu`, `Simulator`) are named by any mod, their methods called, and so are its functions that need the `Gpu`
effect (`launch`, `present`, `launch_in`): none of them reaches a GPU but through a `Gpu`
handler, which only a mod with the capability makes of the machine's.

**gpu.test.1** Under `moddil test` there is no GPU and no window: no launch starts (`start` and
`dispatch` give 0 and `No`), `show` does nothing and `frame` asks to stop, so a test runs kernels on the
CPU and its images are the same on every machine.

## Diagnostics

| Code | Meaning |
|---|---|
| E0221 | A `#[kernel]` that is not `fn k(params: &P, out: &mut Tile)`, or that needs handlers, can fail, suspends or spawns, or holds what a GPU does not have |
