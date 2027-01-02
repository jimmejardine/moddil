# moddil-host

## What it is for

The host's side of the `core` mod's `os` module, for the runtimes written in Rust: sockets, files,
standard input and output, the terminal, arguments, the clock and randomness. What the OS brings
arrives as events that a runtime's scheduler puts into the channels a program waits on.

## What it does not do

- It knows nothing of a program's values: handles are numbers, and bytes are copied in and out of
  the program's buffers.
- It schedules nothing: `moddil-sched` decides who runs; this crate only waits and reports.
- It is not used in the browser: there the host is JavaScript (`crates/wasm/src/js`).

## Where to start reading

- `Os` and `Event` in `src/lib.rs`.
- `src/net.rs`: sockets and their reactors.
- `src/files.rs` and `src/aio.rs`: the table of open files, and the OS's asynchronous I/O
  (`io_uring`, a completion port).
- `src/stdin.rs`, `src/out.rs`, `src/term.rs`: the standard streams and the terminal.
- `src/sys/unix/` and `src/sys/windows/`: what differs by platform, the same functions in each.

## What must stay true

- A write never waits for its socket: what the socket cannot take yet waits in the connection
  (`src/net.rs`).
- A cancelled file operation's bytes and file are kept until the OS's own completion has come
  (`src/aio/cancel_tests.rs`).
- A path is resolved under its root and cannot leave it (`src/files/tests.rs`).
- A platform is chosen once, where its module is named (`src/lib.rs`: `sys`; `src/aio.rs`: how
  the OS does a file's operations, `way`): what is common calls the module's functions and asks
  for no platform, so a function one platform lacks does not compile there.
- Where the kernel refuses `io_uring`, file I/O is the threads', and nothing else changes
  (`tests/seccomp.rs`, on Linux).

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-host` runs
  this crate's own tests.
- `python tools/ci.py --wsl quick` when the change has Linux-specific parts.
- A change reaches `conformance/2027/os` and `conformance/2027/main`.

## In more detail

The host's side of the `core` mod's `os` module (`reference/2027/os.md`), for the runtimes
written in Rust: the MIR interpreter and moddil-rt's native build.

What the OS brings arrives as **events**, which a runtime's scheduler puts into the channels
a program waits on: a connection a listener accepted, bytes a connection received, its end,
or a signal. They come from the run's sockets (`net`), whose reactors each wait in the OS's
own wait for readiness (`mio`: epoll, kqueue, IOCP): a scheduler with no task ready takes a
turn of the one there is, waiting until the next timer at most, and a runtime
with worker threads gives each a reactor of its own (`net::Net::split`), which on Linux
hands the kernel its connections' reads and writes through an `io_uring`. Handles are
numbers, so nothing here knows a program's values; bytes are copied into and out of the
program's buffers.

The **files** (`files`) are a table of open files and the roots paths are resolved at, whose
operations can be done without it (`files::Handle`, `files::Paths`), on another thread or
by the OS's asynchronous I/O (`aio`: `io_uring` on Linux, a completion port on Windows, none
on macOS and FreeBSD), while a runtime's task waits without its turn (`os.file.5`). One the
OS does so can be cancelled (`aio::Canceller`: `IORING_OP_ASYNC_CANCEL`, `CancelIoEx`): its
own completion says whether the OS did it or ended it undone, and its bytes and its file are
kept until that completion has come (`os.file.cancel.2`, `os.file.cancel.3`). One a thread
waits in is ended by interrupting that thread's call (`interrupt`: a signal on Unix,
`CancelSynchronousIo` on Windows), and says the same.

A write never waits for its socket: what the socket cannot take yet waits in the connection,
which is then watched for room, and a turn of its reactor writes on once it has some. A
program that writes faster than its peer reads is told how much waits (`Os::unsent`) and
when there is room again (`Event::Room`), so that it waits past `WRITE_BOUND`. A
connection whose program takes its bytes slower than they arrive is left unread past
`READ_BOUND`, until the program has taken half of that. A connection closed with bytes
still to write is closed once they are, and the OS dropped at the run's end writes what is
left, for `FLUSH_AT_END` at most.

**Standard output** is held, a buffer a process, and written a block at a time, at each line
to a terminal, and before anything goes to standard error (`write_stdout`,
`flush_stdout`, `write_stderr`: `os.stdio.1`, `os.stdio.2`); **standard input** is a
connection (`Os::stdin`, `os.stdio.3`), as the terminal is (`term`).
