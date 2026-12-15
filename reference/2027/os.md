# The operating system

The `core` mod's `os` module ([source](core/os.moddil)): what the operating system gives a run.
The standard runtime mod builds the root capabilities over it
([`specs/lifecycle.md`](../../specs/lifecycle.md)), so an application reaches the OS only through
what `main` is given. Added in M2 slice M2d.

**os.1** `core::os` gives a run its arguments (`arg_count`, `arg_len`, `arg_copy`), standard error
(`write_stderr`), random numbers (`random`, 63 bits from the OS's CSPRNG, or Web Crypto's as WASM; greater than 0), the real time (`wall_clock`,
nanoseconds since 1970-01-01T00:00:00 UTC, **os.clock.1**), TCP connections on the local machine
(`listen`, `incoming`, `connect`, `arrivals`, `take`, `send`, `close`), signals (`signals`: 1 for
an interrupt, Ctrl-C or a `stop` line on standard input; 2 for a request to end) and the run's
task tree as text (`task_tree_len`, `task_tree_copy`: a line for each task not ended, with what it
waits for). Handles are
numbers, and what the OS brings arrives on channels, so `select` waits on it: a listener's
connections on `incoming`, how many bytes a connection has received on `arrivals`, which `take`
then copies into a buffer, and once it ends, `arrivals` has no sender. `send` never waits for
the connection: what it cannot take yet goes later, in order, before a `close` takes effect and
before the run ends. A run of `main` has the OS,
and its time is the wall clock's (**task.timer.1**): when no task is ready, the run waits for the
OS until the next timer.

**os.clock.1** `wall_clock()` is the system's real time, which the system can set back, so two
readings need not be in order; the root capability `Clock` reads it (`unix_nanos()`, and `now()`
as a `time::Timestamp`). It is not a task's time (**task.timer.1**), which timers measure.

**os.file.1** The file system: `file_open(path, mode)` opens a file for reading (`READ`), for
writing, created or emptied (`WRITE`), at its end, created if missing (`APPEND`), or as a new
file (`CREATE_NEW`), and gives its number; `file_read` copies its next bytes into a buffer and
says how many, 0 at its end; `file_write` writes all of a buffer; `file_close` closes it.
`file_size`, `file_remove` (a file, or an empty directory), `file_rename`, `dir_create` and
`dir_list` (the names in a directory, sorted, each followed by a line break; it says how many
bytes they are in all, so a buffer too short can be made longer) work on paths. Reads and writes
are unbuffered, and closing leaves the data to the OS to write to the device. The root capability
`FsRoot` handles `moddil/fs`'s `Fs` effect with them, narrowed with `only(dir)` and
`read_only(dir)`.

**os.file.2** Each file function gives a number of 0 or more, or an error code less than 0:
`NOT_FOUND` (-1), `DENIED` (-2), `EXISTS` (-3), `IS_DIR` (-4), `NOT_DIR` (-5), `NO_FS` (-6, under
`moddil test` and in a browser, where there is no file system) or `OTHER` (-7, any other failure,
such as a directory not empty). `moddil/fs` reads them as an `FsError`.

**os.cap.1** A mod names `core::os` only if its manifest lists the capability,
`capabilities = ["os"]` under `[mod]` (E0220), and only such a mod (or a stub mod) declares root
capabilities (**main.root.1**).

**os.test.1** Under `moddil test` there is no OS: there are no arguments, `listen` and `connect` give
-1, `random` gives the same number each time, `wall_clock` gives 0 (the epoch), `incoming` and
`arrivals` have no sender, no signal comes, and the file functions give `NO_FS`
(**os.file.2**). A test's time is virtual (**task.timer.1**).

**os.web.1** `web_crypto(op, a, b, c, out)`, which needs `suspend`, is the host's Web Crypto as
WASM: operation `op` (the hashes SHA-256, -384 and -512; HMAC; HKDF-SHA-256; AES-GCM sealing and
opening; Ed25519 public keys, signing and verifying; X25519 public keys and agreement; random
bytes; ECDSA over P-256 and P-384: keys made, their points, signing and verifying in r‖s, and
keys read and written as PKCS #8 and SPKI) on the bytes `a`, `b` and `c`, its result written to `out`, the call waiting for the host's
promise. It gives the bytes written, -1 if Web Crypto refused (a tag that does not authenticate, a
key it does not take), or -2 where there is none: natively and in the MIR interpreter, whose code
uses aws-lc (**comptime.target.1**). It is not the OS's, so it works under `moddil test` too.

## Diagnostics

| Code | Meaning |
|---|---|
| E0220 | `core::os` (or `core::gpu`, **gpu.cap.1**) named in a mod without the `os` capability |
