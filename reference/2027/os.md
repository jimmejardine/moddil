# The operating system

The `core` mod's `os` module ([source](core/os.moddil)): what the operating system gives a run.
The standard runtime mod builds the root capabilities over it
([`specs/lifecycle.md`](../../specs/lifecycle.md)), so an application reaches the OS only through
what `main` is given. Added in M2 slice M2d.

**os.1** `core::os` gives a run its arguments (`arg_count`, `arg_len`, `arg_copy`), its environment's variables (`env_len`, `env_copy`, **os.env.1**), standard output, standard error and standard input
(`write_stdout`, `flush_stdout`, `write_stderr`, `stdin_open`, **os.stdio.1** to **os.stdio.3**), random numbers (`random`, 63 bits from the OS's CSPRNG, or Web Crypto's as WASM; greater than 0), the real time (`wall_clock`,
nanoseconds since 1970-01-01T00:00:00 UTC, **os.clock.1**), TCP connections on the local machine
(`listen`, `incoming`, `connect`, `arrivals`, `take`, `send`, `unsent`, `room`, `close`), signals (`signals`: 1 for
an interrupt, Ctrl-C or a `stop` line on standard input; 2 for a request to end) and the run's
tasks (`task_tree_len`, `task_tree_copy`: `TASK_WORDS` words for each task not ended, saying its
scope, its executor, what it waits for and how long it has). Handles are
numbers, and what the OS brings arrives on channels, so `select` waits on it: a listener's
connections on `incoming`, how many bytes a connection has received on `arrivals`, which `take`
then copies into a buffer, and once it ends, `arrivals` has no sender. `send` never waits for
the connection: what it cannot take yet goes later, in order, before a `close` takes effect and
before the run ends. A run of `main` has the OS,
and its time is the wall clock's (**task.timer.1**): when no task is ready, the run waits for the
OS until the next timer.

**os.net.1** What a connection holds to send is bounded by the task that writes: `unsent` says
how many bytes a connection has not taken, and `room` gives a channel that has one value, then
no sender, once a connection that held more than `WRITE_BOUND` (a megabyte) holds half that or
less, or has failed. `moddil/net`'s `Conn::write`, which may suspend, waits for room when it
leaves more than the bound unsent, so a task writing faster than its peer reads waits for it,
on every runtime.

**os.net.2** What a connection has received and the program has not taken is bounded too: once
it is a megabyte the connection is left unread, so the OS's buffers fill and TCP slows the peer,
and it is read again once the program has taken all but half of that.

Under the parallel runtime on Linux the connections of the default executor's workers are read
and written through `io_uring`, where the kernel has it (5.11 or later, and does not refuse it,
as a container's seccomp filter may): what a worker's tasks write goes to the kernel in one call
when the worker has no task left to run, and after 61 tasks, or 10 ms, at the latest.
`MODDIL_NET_IO=epoll` in the environment has no `io_uring` used for them.

**os.stdio.1** `write_stdout(text)` writes to standard output, which is **held**: one buffer a
process, written when it holds a block (64 KiB) and, if standard output is a terminal, at each
write that has a line break; at `flush_stdout()`; before anything is written to standard error
(**os.stdio.2**) or to the terminal (**os.term.1**); before a task waits for standard input
that has nothing for it to take (**os.stdio.3**); and when the run ends, however it ends: when
`main` returns (before its result is printed), at a trap (before it is reported), and when a
test ends. A write is whole: texts written by tasks running at the same time are in some
order, none inside another. Standard output that takes no more **ends the process**, with exit code 74
(`EX_IOERR`, `ExitCode::IoErr`), as a trap outside an isolated scope ends it (**trap.1**):
nothing after the write runs, no `defer` and no destructor (**stmt.defer.1**), saying nothing
if its reader is gone (a closed pipe, `program | head`), and why on standard error otherwise
(a full disk). (To run them the write would have to unwind its task from a place that is no
suspension point, and cancel the others, as a trap does in an isolated scope: the program
would go on meanwhile, writing to nobody, and what its `defer`s write has nowhere to go.) On Unix the process ignores `SIGPIPE` from its first write on, so the
failed write is what ends it, with the same code everywhere. The root capability `Stdio`'s `out`
handles `moddil::io`'s `Stdout` effect with these (`print`, `println`, each one write, and
`flush`). As WASM the host holds and writes it: Node to the descriptor, before the call returns,
and a page to its console, at each line, or to the `out` function its `run` was given; under
`moddil run --wasm` and `moddil test --wasm` the runner writes it, to its own.

**os.stdio.2** `write_stderr(text)` writes to standard error **now**, after what standard output
holds, so that the two are in the order they were written wherever they go (one terminal, one
file). What cannot be written is left out. `Stdio`'s `err` handles `Stderr` with it
(`eprintln`, one write).

**os.stdio.3** `stdin_open()` gives the handle of standard input, or -1 if the host has none
(**os.test.1**, a page), while the run has it open already, or while it has its terminal open
(**os.term.1**, which reads standard input itself); `close` gives it up, and it may be opened
again. Its `arrivals` are **exact**: the channel has a value whenever a `take` would give bytes
at once, and none otherwise, and it has no sender once standard input has ended and what was
read of it is taken. `take(id, out)` copies the bytes standard input has, without waiting, and
`take_line(id, out)` those as far as its first line feed. A second `arrivals` is a new
channel, with a value at once if there is something to take; the one before has no sender.
While the handle is open a `stop` line is the program's to read, and no signal (**os.1**).

Standard input is read **as the program takes it**. Nothing is read for a handle that is only
open: the runtime waits until a read would not wait (on Unix, for the descriptor to be
readable, which it is left as it was found; on Windows it asks a pipe what it holds, 16 ms
apart at most while it holds nothing, and a file always has its bytes), says so on `arrivals`, and reads once, at the `take`. So what a program
does not take is left for a process that shares its standard input (one line of three, read
with `take` a byte at a time, leaves two; `lines()` takes what one read gives, and keeps what
follows its line for its next), and a program that gives standard input up reads no more of it.
Three hosts read ahead of the program, one read at most, while the handle is open and the
program has taken all it was given: a Windows console, whose line is echoed and edited only
by a read of it: the runtime waits on the console until a key of a line is typed (what is none,
a window's focus or a modifier alone, is taken off it, as a read would) and then reads the
line, and a handle closed while a line is being typed leaves that read to end with the line,
which the handle opened next has; Node, for a program built as WASM,
whose stream it is; and `moddil run --wasm`, whose runner reads its own standard input for the
program when it first waits for it and each time it has taken what was read. What was read
ahead and not taken is the handle's that the run opens next.

A read is a wait on a channel, never a call into the OS by the task. So a task cancelled while
it waits (a `timeout`, a `race`, a scope that stops, **task.cancel.1**) has taken nothing: on
every OS, for a console, a pipe and a file alike, the bytes that had arrived and those that
arrive after are the next read's, each once, and no key need be pressed for the task to end.
And a `select` may wait for standard input beside other things. What standard output holds
is written before a task waits for standard input (a `recv` on its `arrivals`, or a `select`
with one) while there is nothing for it to take (**os.stdio.1**; as WASM, before the run
waits for its host with standard input open), so a prompt is there to answer; a program that reads what is there already, line after line, writes a block at a
time.

`Stdio`'s `input()` gives what handles `moddil::io`'s `Stdin` with these. The effect's
`arrivals()` and `take(out, line)` are those above; `read()` gives the next bytes, waiting for
some, or `None` at the end; and `lines()` lends each line in turn (`Lender`): the text before a
line feed less a carriage return before that, the text after the last line feed too unless
there is none, failing with `NotText`, which has the line's bytes, at a line that is not UTF-8
(**text.utf8.1**) and going on after it. Its `next` is `#[selectable]` (**task.select.4**):
`select { line = input.next()? => …, _ = stop_requested() => break }` is chosen for its line
once standard input has something, and `next` then puts the line together, waiting for the
rest of it if it came in pieces (a terminal gives a line whole); a stop that comes first ends
the wait, with nothing read. `lines()` takes from standard input a line at a time and keeps
only what it has of a line not yet whole, in its own value: a `next` that is cancelled leaves
that for the next `next` of the same `Lines`, and it is lost with a `Lines` that is dropped.
One reader at a time reads standard input: a `Lines`, or `read`.

A page has no standard input, unless what runs the program there gives it one: the function
`run` of a program built as WASM takes `stdin`, an object whose `read()` resolves with the
next bytes (a `Uint8Array`) or `null` at the end, called each time the program waits and has
taken what it was given, and whose `close()` says the program has given standard input up.
(A page's own input is its elements' events, which a program takes through the page's code;
a console to type into is the page's to make.)
`moddil/sim` gives a test a `SimStdin` whose bytes it types (`SimKeys`), read the same way, and
a `SimOutput` that keeps what is written.

**os.env.1** `env_len(name)` is the length in bytes of the value of the environment's variable
`name`, or -1 if it is not set or its value is not text; `env_copy(name, out)` copies the value
into `out`, which is as long. As WASM the variables are the host's: Node's, and none in a
browser.

**os.clock.1** `wall_clock()` is the system's real time, which the system can set back, so two
readings need not be in order; the root capability `Clock` reads it (`unix_nanos()`, and `now()`
as a `time::Timestamp`). It is not a task's time (**task.timer.1**), which timers measure.

**os.file.1** The file system: `file_open(at, path, mode)` opens a file for reading (`READ`), for
writing, created or emptied (`WRITE`), at its end, created if missing (`APPEND`), or as a new
file (`CREATE_NEW`), and gives its number; `file_read` copies its next bytes into a buffer and
says how many, 0 at its end; `file_write` writes all of a buffer; `file_close` closes it.
`file_size`, `file_remove` (a file, a symbolic link, or an empty directory), `file_rename`,
`dir_create` and `dir_list` (the names in a directory, sorted, each followed by a line break; it
says how many bytes they are in all, so a buffer too short can be made longer) work on paths,
each resolved at a root `at` (**os.file.root.1**). Reads and writes are unbuffered, and closing
leaves the data to the OS to write to the device. The root capability `FsRoot` handles
`moddil/fs`'s `Fs` effect with them, narrowed with `only(dir)` and `read_only(dir)`.

**os.file.2** Each file function gives a number of 0 or more, or an error code less than 0:
`NOT_FOUND` (-1), `DENIED` (-2), `EXISTS` (-3), `IS_DIR` (-4), `NOT_DIR` (-5), `NO_FS` (-6, under
`moddil test`, where there is no file system, and for what a browser's cannot do,
**os.file.web.1**), `OTHER` (-7, any other failure,
such as a directory not empty), `OUTSIDE` (-8, a path that leads out of the directory it is
resolved beneath, **os.file.root.1**), `FULL` (-9, the device has no room left, or the quota
is used up) or `CANCELLED` (-10, the task that asked is cancelled, **os.file.cancel.1**).
`moddil/fs` reads them as an `FsError`, `CANCELLED` excepted, at which its task unwinds.

**os.file.3** A file open has a position, where `file_read` and `file_write` go on from:
`file_seek(file, offset, whence)` moves it to `offset` from the start (`START`), from where it is
(`CURRENT`) or from the end (`END`), and gives it; one before the start is `OTHER`, one past the
end is allowed, and a write there leaves zeros between. `file_read_at` and `file_write_at` read
and write at an offset and leave the position where it was: with `pread` and `pwrite` on Unix,
and on Windows with overlapped I/O, which says where each read and write goes (each file is
opened for it there, and the runtime keeps its position). A file open for appending writes at its end, so
`file_write_at` of one is `OTHER` everywhere. `file_sync` has the file's data and metadata
reach the device (`fsync`, `FlushFileBuffers`), and `file_sync_data` its data, and its metadata
only as reading the data back needs (`fdatasync`): what closing leaves to the OS.

**os.file.4** `file_stat(at, path, out)` writes what is at a path to a buffer of `STAT_LEN` (56)
bytes, seven numbers of 8 bytes, little-endian: its kind (`KIND_FILE`, `KIND_DIR`,
`KIND_SYMLINK`, `KIND_OTHER`), its size, the times it was modified, accessed and created, in
nanoseconds since 1970 or `NO_TIME` where the OS keeps none (the creation time on some Linux file
systems), 1 if it is read-only (no one may write it on Unix; the read-only attribute on Windows),
and its Unix mode bits (`0o7777`), or -1 on Windows. `file_stat` follows a symbolic link at the
path, and `link_stat` does not, so only it gives `KIND_SYMLINK`. `symlink(at, target, path)` makes
a symbolic link at `path` whose target is the text `target`, read relative to the link's
directory; Windows makes one only with developer mode or the privilege (`DENIED` without), and a
link there is to a file or to a directory, to a directory if one is at the target when it is
made. `read_link` gives a link's target, as `dir_list` gives names. `moddil/fs` gives them as
`metadata`, `symlink_metadata`, `symlink` and `read_link`; its `MemFs` keeps no times, and its
symbolic links are text it follows itself, none out of a directory it is narrowed to (`Outside`).

**os.file.6** `file_stat_open(file, out)` writes what a file open is now, as `file_stat` does:
its size and times whatever has happened to its path since. `hard_link(at, path, to)` makes `to`
another name of the file at `path` (a symbolic link there is not followed): the file is there
while either name is, and at a root both are beneath it. `file_set_times(at, path, modified,
accessed)` sets the times what is at `path` was modified and accessed, each in nanoseconds since
1970, or `NO_TIME` for one left as it is. `file_set_read_only(at, path, read_only)` makes it
read-only (1) or not (0): on Unix its write bits, all cleared or its owner's set; on Windows the
read-only attribute, of a file. `file_set_mode(at, path, mode)` sets its Unix mode bits, and is
`NO_FS` where there are none (Windows). Each follows a symbolic link at the path.
`file_set_times_open(file, modified, accessed)`, `file_set_read_only_open(file, read_only)` and
`file_set_mode_open(file, mode)` set the same of a file open, whatever its path is now; on
Windows the times of one opened for reading are not set so (`DENIED`: its handle has no right
to). `moddil/fs` gives them as `File::metadata` and `Writer::metadata` (which first writes what
it has gathered), `hard_link`, `set_times`, `set_read_only` and `set_mode`, the last three of a
`File` and a `Writer` too; a handler that has none of one says `Unsupported`. Its `MemFs` has no
clock: a file's times are those it was given, and none before; a file there has second names
and can be read-only (opening it to write is `Denied`), is there while it has a name or is
open, and keeps no mode, and a directory nothing (`Unsupported`). As WASM under Node a file's
two times are set at once, so one left as it is is set to what it was, to the microsecond; in a
browser (OPFS) there are no second names and nothing of these to set (`NO_FS`).

**os.file.7** A file the OS holds open is closed by `file_close`, and not when the number that
names it is forgotten: `moddil/fs` closes a `File` that is dropped unclosed, and a `Writer` a
trap abandons (**lin.abandon.1**), whose gathered bytes are lost, where its handler says the OS
holds the file (`Fs::os_file`, as `FsRoot`'s does, and a `Narrowed` one of it). A handler that
keeps its open files itself, as `MemFs`, lets them go with it.

**os.file.5** A file function gives way while the OS does it: under the parallel runtime the
task gives up its turn, and other tasks run, until the OS is done. A read, a write (at an offset
too) and a sync go to the OS's own asynchronous I/O where there is some: `io_uring` on Linux (5.6
or later; where the kernel has none or refuses it, as a container's seccomp filter may, it is
found out at the first operation), and on Windows a completion port (a sync excepted, which
Windows has no overlapped form of). On Linux opening a file, and `file_stat`, `link_stat` and
`file_size`'s look at a path, go to `io_uring` too: each directory on the way is opened by
`openat2`, beneath a root with `RESOLVE_BENEATH`, as **os.file.root.1** has it. Each other
function (closing, the other functions on paths, and opening elsewhere), and each where there
is no asynchronous I/O (no `io_uring`; macOS and FreeBSD, whose
`kqueue` has none worth having for files), is done on a thread of the run's blocking executor,
as a `#[blocking]` call is (**ffi.blocking.1**). `MODDIL_FILE_IO=threads` in the environment has
the blocking executor do each. The ring, or the completion port, is one a process, whose own
thread wakes the task that waits. The bytes the OS reads into or writes from are the runtime's own,
copied to or from the program's buffer, so the OS never writes to memory the program may have
freed (**os.file.cancel.3**). A task that is cancelled ends its file function sooner, where the
OS can end the operation (**os.file.cancel.1**, **os.file.cancel.2**); a run a trap ends
cancels the operations under way so too. The run's own task
gives up its turn too, but does the operation on its thread, and a task on an affine executor
keeps its turn. Under the deterministic runtime, and in the MIR interpreter, each is done at once,
the task keeping its turn, so that no completion of the OS's comes between the scheduler's
choices and a run's events are in the seed's order. As WASM, each suspends the run (JSPI) until
the host's promise settles: the page or Node goes on meanwhile, though the run's other tasks wait,
as under the deterministic runtime. An engine without JSPI (a Node before 26) runs no Moddil
program.

**os.file.cancel.1** A file function that asks the OS is where a cancelled task learns that it
is (**task.cancel.1**), under every runtime: called by a task that is cancelled and not
unwinding, it asks the OS nothing, does nothing, and gives `CANCELLED`. These are all but three:
`file_close` closes the file whoever calls it, since nothing else would, and `file_seek` and
`file_root` ask the OS nothing. `moddil/fs`'s `FsRoot` makes each of its functions a suspension
point with it: one given `CANCELLED` unwinds its task there, as at any other, so a cancelled
task writes, reads and opens no more through it. A task that is unwinding is not cancelled
again (**task.cancel.2**): what its `defer`s and drops ask of the file system is done, and
`moddil/fs` closes its files (**os.file.7**). A handler that asks no OS is no such point of
itself, and makes itself one: `MemFs` does each call at once, and a cancelled task unwinds at
each that `FsRoot`'s would at, the call not made (`moddil/sync`'s `checkpoint`,
**task.park.1**).

**os.file.cancel.2** A task cancelled while it waits for a file function has the operation ended
at the OS, where the OS can end one, under the parallel runtime:

- One the OS's own asynchronous I/O does is cancelled there: a read, a write or a sync that
  `io_uring` does (its `IORING_OP_ASYNC_CANCEL`), opening a file and looking at a path there
  too, and a read or a write on Windows's completion port (`CancelIoEx`).
- One a thread waits in (each the blocking executor does, **os.file.5**, and one a task does
  where it is: the run's own task, and a task on an affine executor) has that thread's call
  ended: on Unix by a signal that interrupts it (`SIGURG`, which the runtime handles by doing
  nothing, so the call fails with `EINTR` and is not asked again), on Windows by
  `CancelSynchronousIo`, and a read or a write there by `CancelIoEx`. The OS is asked again,
  a few milliseconds apart, until the call has ended. Closing a file is not ended.

The OS ends what waits for something to come (a read or a write of a pipe, the opening of a
FIFO, a file on a network), and seldom a call on a file on a disk, which ends first, with its
result. The task is woken by the operation's own completion, or goes on when its thread's call
returns, and either says what became of it:

- The OS had done it, or does it all the same (an operation on a file on a disk is seldom one
  it can stop): it has happened, and the function gives the result it would have given. A read's
  bytes are in the program's buffer and the file's position is past them; a write is written;
  a file opened is open, and has its number. The task goes on, cancelled, to its next
  suspension point, the next file function being one (**os.file.cancel.1**).
- The OS ended it with nothing done: the function gives `CANCELLED`. No byte has left what was
  read from (a pipe's are the next read's), nothing is written or opened, and the position is
  where it was. A sync cancelled says nothing of what has reached the device.
- A write the OS had taken the first bytes of, and not the rest, gives `CANCELLED` too: those
  bytes are written, in order, and the position is past them, as a write that failed part of
  the way leaves a file. A read ended after it took bytes gives them, as the first case.

So no result is dropped: whichever of the completion and the cancellation comes first, what
the OS did is what the function says, and only an operation the OS did not do is `CANCELLED`.
A function of several steps (a path resolved beneath a root, a directory at a time) ended
between two of them is `CANCELLED` with its last step, the one that makes or opens, not
made. Where the OS does not end a call, the call ends first, with its result, and the task
unwinds at its next suspension point. A run a trap ends has each operation under way ended
the same way.
Under the deterministic runtime, in the MIR interpreter and as WASM no file function is ever
waited for by a task another could cancel: each is done at once, or with the whole run
suspended, so a task there finds out at its next file function only. `moddil/sim`'s `SimDisk`
has a call that asks the disk wait as the parallel runtime's does: its task gives way first,
the ready tasks run, and, cancelled by then, it unwinds with the call not made; one made is
made in full. Told to (`cut_cancelled_writes`), it has a write cancelled so written in part:
a seeded count of its first bytes, as the third case above.

**os.file.cancel.3** Nothing the OS may still use is freed, reused or closed before the
operation's own completion has come, cancelled or not. The bytes it reads into or writes from,
and what it keeps of the operation, are the runtime's, held for the operation until then,
whatever its task does meanwhile: unwinds, ends, or goes with a run a trap ends. A file whose
number is closed (`file_close`, by any task) while an operation on it is under way stays open at
the OS until the last of them has completed: closing does not end them (the task that waits is
woken by the operation's end, or cancelled), and the number names nothing from the closing on.
A run that ends leaves an operation still under way to complete into bytes nothing reads.

**os.file.web.1** As WASM in a browser the file system is the origin's private one (OPFS,
`navigator.storage.getDirectory()`): a path's parts are directories from its root, which is
both `/` and the working directory, and `.` and `..` are resolved by the text. A file open for
writing is written through a synchronous access handle in a dedicated worker, which OPFS gives
one at a time (a second open is `DENIED`), and in a page through a writable stream, whose bytes
reach the file when it is synced or closed. OPFS has no symbolic links: `symlink` gives `NO_FS`
(which `moddil/fs` reads as `Unsupported`, as its `MemFs`'s), `read_link` of what is there
`OTHER`, and `link_stat` is `file_stat`. It keeps a file's time of modification only (the others
are `NO_TIME`), no Unix mode (-1), and nothing read-only. A rename of a directory is `DENIED`
where the browser cannot move one.

**os.file.root.1** A path is resolved **at a root**: `AMBIENT` (0), as the OS resolves it (a
relative one from the working directory), or a number `file_root(at, dir)` gives, which names the
directory `dir` resolved at `at`. Nothing is opened when it is named, so the directory need not
exist yet; a directory named again has the number it had, and a root stays named until the run
ends, one record a distinct directory. At a root, a path is the directory's own path (by its parts, as `moddil/fs`'s `parts`
makes them) and then parts below it; one that is not, or that has a `..` part, is `OUTSIDE`, and
so is a root named at another one outside that one's directory. The directory itself is resolved
as it was named; each part below it is opened from it so that the OS keeps the path beneath it:
with `openat2`'s `RESOLVE_BENEATH` on Linux 5.6 and later, `O_RESOLVE_BENEATH` on FreeBSD, and
elsewhere (older Linux, macOS, Windows) by a walk that opens a part at a time without following
it, follows a symbolic link itself (a junction too, on Windows), and refuses one that leads out
(`cap-std`'s). A symbolic link beneath the directory is followed while it stays there, and one
that leads out, or to an absolute path, is `OUTSIDE`; at a root, `symlink` makes no link to an
absolute path and `read_link` reads none (`OUTSIDE`). As WASM under Node, which has no `openat`,
the real path of what a path names (of its directory, where the last part is not followed) is
checked before it is used, and a link at the last part that names nothing is refused: another
process changing the directory between the check and the use is not excluded there. A
`moddil/fs` `Narrowed` handler gives its directory to the handler it narrows (`Beneath`): so
`FsRoot`'s `only(dir)` and `read_only(dir)` resolve their paths at a root for `dir`, and each
narrowing of one further at a root named at the one before.

**os.cap.1** A mod names `core::os` only if its manifest lists the capability,
`capabilities = ["os"]` under `[mod]` (E0220), and only such a mod (or a stub mod) declares root
capabilities (**main.root.1**).

**os.term.1** The terminal is a connection. `term_open()` gives its handle, or -1 if the host has
none: what standard input brings arrives on it as a connection's bytes do (`arrivals`, `take`),
and what is sent to it (`send`) is written to standard output, in order, as it comes, after
what standard output holds (**os.stdio.1**). Opened while standard input is open
(**os.stdio.3**), it has standard input from then on, and that connection ends. Its arrivals have no
sender once standard input ends, and `close` gives the terminal up. While it is open, a `stop`
line on standard input is the program's to read, and is no signal. `term_size()` is the
terminal's columns times 65536 plus its rows, or 0 if standard output is not a terminal.
`term_raw(on)` puts the terminal in raw mode (`on` not 0), where each key arrives as it is typed
and is not echoed, and the terminal reads the escape sequences written to it, or puts it back
as it was found; it gives 0, or -1 if standard input is not a terminal. The terminal is put back
when it is closed. As WASM a built program has Node's terminal; a page has none, nor has a
program under `moddil run --wasm`, whose standard input is the runner's.

**os.test.1** Under `moddil test` there is no OS: there are no arguments, no variable of the environment is set, `listen`, `connect`,
`term_open` and `stdin_open` give -1, `term_size` gives 0, `term_raw` gives -1, `random` gives the same number each time, `wall_clock` gives 0 (the epoch), `incoming` and
`arrivals` have no sender, no signal comes, and the file functions, `file_root` among them, give
`NO_FS` (**os.file.2**). A test's time is virtual (**task.timer.1**).

**os.web.1** `web_crypto(op, a, b, c, out)`, which needs `suspend`, is the host's Web Crypto as
WASM: operation `op` (the hashes SHA-256, -384 and -512; HMAC; HKDF-SHA-256; AES-GCM sealing and
opening; Ed25519 public keys, signing and verifying; X25519 public keys and agreement; random
bytes; ECDSA over P-256 and P-384: keys made, their points, signing and verifying in r‖s, and
keys read and written as PKCS #8 and SPKI) on the bytes `a`, `b` and `c`, its result written to `out`, the call waiting for the host's
promise. It gives the bytes written, -1 if Web Crypto refused (a tag that does not authenticate, a
key it does not take), or -2 where there is none: natively and in the MIR interpreter, whose code
uses aws-lc (**comptime.target.1**). It is not the OS's, so it works under `moddil test` too.

**os.web.2** `fetch(method, url, headers, body)` is the host's `fetch` as WASM, where no TLS of the
program's own runs: it sends the request, with the headers `headers` names a line each
(`Name: value`, each ended by `\r\n`), and gives at once the handle of a connection, which
receives the answer as one HTTP/1.1 message (its status line, its headers, a `Content-Length` that
is its body's length as the host decoded it, and the body) and then ends; `arrivals`, `take` and
`close` are a connection's (**os.1**), and closing it gives the request up. A request that fails
(no server, a certificate the host does not trust, a page's cross-origin rule) ends the connection
with nothing. A redirect is not followed: it is the answer (in a browser, which shows a page none
of one, it is a failure). The connections, the TLS sessions and the trusted roots are the host's.
It gives -1 where there is no `fetch`: natively and in the MIR interpreter, whose code makes
connections and runs TLS over them, and under `moddil test` (**os.test.1**).

## Diagnostics

| Code | Meaning |
|---|---|
| E0220 | `core::os` (or `core::gpu`, **gpu.cap.1**) named in a mod without the `os` capability |
