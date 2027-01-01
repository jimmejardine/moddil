//! Reads, writes and syncs of an open file that the OS does while the caller goes on: a runtime's
//! task gives up its turn, other tasks run, and the OS's completion wakes it.
//!
//! - On Linux, `io_uring`: one ring a process, whose completions a thread of its own waits for.
//!   Where the kernel has none, or refuses it (a container's seccomp filter), or lacks what is
//!   needed (5.6's reads and writes at the file's position), nothing here is [`able`] to, and a
//!   runtime does the operation on a thread of its blocking executor instead.
//! - On Windows, a completion port of its own, with a thread waiting on it (`mio`'s port is its
//!   own, and not shared): each file is opened for overlapped I/O, so reads and writes go there.
//!   Windows has no overlapped flush, so a sync goes to the blocking executor.
//! - Elsewhere (macOS, FreeBSD), whose kqueue has no file I/O worth having, nothing is: the
//!   blocking executor does each operation.
//!
//! On Linux the ring opens files too, and says what is at a path (`Walk`): a path's steps are
//! `openat2`s, those beneath a root's directory kept there by the kernel (`RESOLVE_BENEATH`).
//!
//! `MODDIL_FILE_IO=threads` in the environment makes nothing able to, everywhere: so the
//! threads' way is tested where the OS's would be taken.
//!
//! The bytes a read gives and a write takes are the operation's own ([`Pending`]): the OS reads
//! and writes them, never the caller's buffer, so a task abandoned while the OS is at work (its
//! run ended by a trap) leaves the OS nothing freed to write to.
//!
//! Each way is a module with the same functions: `by_os` with its engine (`uring`, `iocp`), or
//! `on_threads` where the OS has none; and the walks' are `walk` or `no_walk`.
//!
//! # Cancelling
//!
//! A [`Pending`], or a `Walked`, can be cancelled ([`Pending::cancel`], or through its
//! [`Canceller`], from any thread): the OS is asked to end the operation soon
//! (`IORING_OP_ASYNC_CANCEL`, `CancelIoEx`), and what the caller is woken with is still the
//! operation's own completion, whichever way it went:
//!
//! - The OS had done it, or does it all the same (a file on a disk is seldom interrupted): it
//!   has happened, and its result is the one it would have had. A read's bytes are given and the
//!   position is past them; a write is written.
//! - The OS ended it with nothing done: [`CANCELLED`](crate::files::CANCELLED). No byte left
//!   what was read from (a pipe's are there for the next read), and the position is where it was.
//! - A write the OS took some of, and was then cancelled, is `CANCELLED` too: the first bytes
//!   of it are written, in order, and the position is past them, as a write that failed part of
//!   the way leaves it. A read cancelled after it took bytes gives them.
//! - A walk cancelled between two steps, or in one, ends `CANCELLED`, and what it had opened is
//!   closed; one whose last step the kernel had done has opened its file.
//!
//! Nothing of an operation is freed, and its file is not closed, before its own completion has
//! come: the ring and the port each hold every operation under way (its bytes, its `OVERLAPPED`
//! and its file's [`Handle`]) until then, whatever its caller does meanwhile: cancels it, drops
//! its [`Pending`], closes the file's number, or ends.

#[cfg_attr(target_os = "linux", path = "aio/walk.rs")]
#[cfg_attr(not(target_os = "linux"), path = "aio/no_walk.rs")]
mod walk;
#[cfg_attr(any(target_os = "linux", windows), path = "aio/by_os.rs")]
#[cfg_attr(not(any(target_os = "linux", windows)), path = "aio/on_threads.rs")]
mod way;

#[cfg(all(test, any(target_os = "linux", windows)))]
pub(crate) mod cancel_tests;

pub use walk::{Walk, Walked, able_walk, submit_walk};
pub use way::{Canceller, Pending, able, backend, submit};

/// What a [`Walk`] ends with where the kernel could not say whether a step stays beneath its
/// directory (one above it was renamed meanwhile): the caller resolves the path the other way.
pub const AGAIN: i64 = i64::MIN + 1;

/// What an operation does.
pub enum Op {
    /// Reads up to `len` bytes, at offset `at` or at the file's position (which moves on).
    Read {
        /// Where.
        at: Option<u64>,
        /// How many bytes at most.
        len: usize,
    },
    /// Writes all of `bytes`, at offset `at` or at the file's position (at its end, for a file
    /// open for appending).
    Write {
        /// Where.
        at: Option<u64>,
        /// What.
        bytes: Vec<u8>,
    },
    /// Has the file's data, and its metadata unless `data_only`, reach the device.
    Sync {
        /// Only the data.
        data_only: bool,
    },
}

#[cfg(test)]
mod tests;
