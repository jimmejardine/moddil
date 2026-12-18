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
`moddil test` and in a browser, where there is no file system), `OTHER` (-7, any other failure,
such as a directory not empty) or `OUTSIDE` (-8, a path that leads out of the directory it is
resolved beneath, **os.file.root.1**). `moddil/fs` reads them as an `FsError`.

**os.file.3** A file open has a position, where `file_read` and `file_write` go on from:
`file_seek(file, offset, whence)` moves it to `offset` from the start (`START`), from where it is
(`CURRENT`) or from the end (`END`), and gives it; one before the start is `OTHER`, one past the
end is allowed, and a write there leaves zeros between. `file_read_at` and `file_write_at` read
and write at an offset and leave the position where it was: with `pread` and `pwrite` on Unix,
and on Windows by moving it and moving it back, so a read or write of the same file at the same
time from another task may see it moved. A file open for appending writes at its end, so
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
`metadata`, `symlink_metadata`, `symlink` and `read_link`; its `MemFs` keeps no times and makes no
links (`Unsupported`).

**os.file.root.1** A path is resolved **at a root**: `AMBIENT` (0), as the OS resolves it (a
relative one from the working directory), or a number `file_root(at, dir)` gives, which names the
directory `dir` resolved at `at`. Nothing is opened when it is named, so the directory need not
exist yet. At a root, a path is the directory's own path (by its parts, as `moddil/fs`'s `parts`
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

**os.test.1** Under `moddil test` there is no OS: there are no arguments, `listen` and `connect` give
-1, `random` gives the same number each time, `wall_clock` gives 0 (the epoch), `incoming` and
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

## Diagnostics

| Code | Meaning |
|---|---|
| E0220 | `core::os` (or `core::gpu`, **gpu.cap.1**) named in a mod without the `os` capability |
