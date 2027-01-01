//! A run's sockets in WebAssembly: the host's.

use super::os::Os;
use crate::run::with_os;

/// The run's OS, if it has one: `f` is given it, or the result is `none`.
fn with_net<R>(none: R, f: impl FnOnce(&mut Os) -> R) -> R {
    with_os(|os| os.map_or(none, f))
}

/// A connection to `port` at `host`: its handle, or -1.
pub(crate) fn connect(host: &str, port: u16) -> i64 {
    with_net(-1, |n| n.connect(host, port))
}

/// The host's `fetch` (`os.web.2`): the handle of the connection its answer arrives on, or -1.
pub(crate) fn fetch(method: &str, url: &str, headers: &str, body: &[u8]) -> i64 {
    with_net(-1, |n| n.fetch(method, url, headers, body))
}

/// A connection is the host's, wherever its task runs.
pub(crate) fn follow(_: usize) {}

/// Takes connection `conn`'s bytes into `out`: how many.
pub(crate) fn take(conn: usize, out: &mut [u8]) -> usize {
    with_net(0, |n| n.take(conn, out))
}

/// Takes what standard input has, no further than its first line feed: how many bytes.
pub(crate) fn take_line(id: usize, out: &mut [u8]) -> usize {
    with_net(0, |n| n.take_line(id, out))
}

/// Writes `bytes` on connection `conn`: whether they went.
pub(crate) fn write(conn: usize, bytes: &[u8]) -> bool {
    with_net(false, |n| n.write(conn, bytes))
}

/// How many bytes written to connection `conn` its socket has not taken.
pub(crate) fn unsent(conn: usize) -> usize {
    with_net(0, |n| n.unsent(conn))
}

/// Closes connection or listener `id`.
pub(crate) fn close(id: usize) {
    with_net((), |n| n.close(id));
}
