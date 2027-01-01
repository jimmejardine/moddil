//! What compiled code asks the OS of a run for (`core::os`): the program's arguments and
//! environment, the standard streams, the terminal, sockets, files, the clock and random
//! numbers. Each takes the OS's own lock, never the scheduler's while it holds it; a task
//! waits for what the OS brings on a channel ([`os_channel`]).

#![allow(unsafe_code)]

use crate::asked::{Channel, FileAt, FileCtl, FilePath, FilePaths, FileSet};
#[cfg(not(target_arch = "wasm32"))]
use crate::run::{Ctx, ctx};
use crate::run::{me, report, with, with_net, with_os};
use moddil_cast::{Fit, Low};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

/// `core::os::arg_count`.
#[unsafe(export_name = "moddil_rt_os_arg_count")]
pub extern "C" fn os_arg_count() -> u64 {
    with_os(|os| os.map_or(0, |os| os.arg_count()) as u64)
}

/// `core::os::task_tree_len`: the length of the run's tasks as words, kept for the running task.
#[unsafe(export_name = "moddil_rt_os_task_tree_len")]
pub(crate) extern "C" fn os_task_tree_len() -> u64 {
    let me = me();
    let tree = with(|s| s.sched.task_words());
    let n = tree.len() as u64;
    report(|r| r.trees.insert(me, tree));
    n
}

/// `core::os::task_tree_copy`: the tasks kept, into the `n` bytes at `out`.
///
/// # Safety
///
/// `out` points to `n` writable bytes.
#[unsafe(export_name = "moddil_rt_os_task_tree_copy")]
pub(crate) unsafe extern "C" fn os_task_tree_copy(out: *mut u8, n: u64) {
    let me = me();
    let tree = report(|r| r.trees.remove(&me)).unwrap_or_default();
    let k = tree.len().min(n.low::<usize>());
    // SAFETY: the caller gives `n` bytes at `out`.
    unsafe { std::ptr::copy_nonoverlapping(tree.as_ptr(), out, k) };
}

/// `core::os::arg_len`.
#[unsafe(export_name = "moddil_rt_os_arg_len")]
pub extern "C" fn os_arg_len(i: u64) -> u64 {
    with_os(|os| os.map_or(0, |os| os.arg(i.low::<usize>()).len()) as u64)
}

/// `core::os::arg_copy`: argument `i` into the `n` bytes at `out`.
///
/// # Safety
///
/// `out` points to `n` writable bytes.
#[unsafe(export_name = "moddil_rt_os_arg_copy")]
pub unsafe extern "C" fn os_arg_copy(i: u64, out: *mut u8, n: u64) {
    let arg = with_os(|os| os.map(|os| os.arg(i.low::<usize>())).unwrap_or_default());
    let k = arg.len().min(n.low::<usize>());
    // SAFETY: the caller gives `n` bytes at `out`.
    unsafe { std::ptr::copy_nonoverlapping(arg.as_ptr(), out, k) };
}

/// `core::os::env_len`: the length of the value of the variable named by the `n` bytes of
/// text at `p`, or -1.
///
/// # Safety
///
/// `p` points to `n` bytes of UTF-8.
#[unsafe(export_name = "moddil_rt_os_env_len")]
pub unsafe extern "C" fn os_env_len(p: *const u8, n: u64) -> i64 {
    // SAFETY: the caller gives `n` bytes of text at `p`.
    let name =
        unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(p, n.low::<usize>())) };
    with_os(|os| os.and_then(|os| os.env(name))).map_or(-1, |v| v.len().fit::<i64>())
}

/// `core::os::env_copy`: that value into the `m` bytes at `out`.
///
/// # Safety
///
/// `p` points to `n` bytes of UTF-8, and `out` to `m` writable bytes.
#[unsafe(export_name = "moddil_rt_os_env_copy")]
pub unsafe extern "C" fn os_env_copy(p: *const u8, n: u64, out: *mut u8, m: u64) {
    // SAFETY: the caller gives `n` bytes of text at `p`.
    let name =
        unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(p, n.low::<usize>())) };
    let value = with_os(|os| os.and_then(|os| os.env(name))).unwrap_or_default();
    let k = value.len().min(m.low::<usize>());
    // SAFETY: the caller gives `m` bytes at `out`.
    unsafe { std::ptr::copy_nonoverlapping(value.as_ptr(), out, k) };
}

/// `core::os::write_stderr`: the `n` bytes of text at `p`.
///
/// # Safety
///
/// `p` points to `n` bytes of UTF-8.
#[unsafe(export_name = "moddil_rt_os_write_stderr")]
pub unsafe extern "C" fn os_write_stderr(p: *const u8, n: u64) {
    // SAFETY: the caller gives `n` bytes of text at `p`.
    let text =
        unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(p, n.low::<usize>())) };
    crate::os::write_stderr(text);
}

/// `core::os::write_stdout` (`os.stdio.1`): the `n` bytes of text at `p`.
///
/// # Safety
///
/// `p` points to `n` bytes of UTF-8.
#[unsafe(export_name = "moddil_rt_os_write_stdout")]
pub unsafe extern "C" fn os_write_stdout(p: *const u8, n: u64) {
    // SAFETY: the caller gives `n` bytes of text at `p`.
    let text =
        unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(p, n.low::<usize>())) };
    crate::os::write_stdout(text);
}

/// `core::os::flush_stdout` (`os.stdio.1`).
#[unsafe(export_name = "moddil_rt_os_flush_stdout")]
pub extern "C" fn os_flush_stdout() {
    crate::os::flush_stdout();
}

/// `core::os::stdin_open`: standard input's handle, a connection's, or -1 (`os.stdio.3`).
#[unsafe(export_name = "moddil_rt_os_stdin_open")]
pub extern "C" fn os_stdin_open() -> u64 {
    with_os(|os| os.map_or(-1, |os| os.stdin())).cast_unsigned()
}

/// `core::os::wall_clock`: under a test, the epoch, so a run replays.
#[unsafe(export_name = "moddil_rt_os_wall_clock")]
pub extern "C" fn os_wall_clock() -> u64 {
    let real = with_os(|os| os.is_some());
    if real {
        crate::os::wall_clock().cast_unsigned()
    } else {
        0
    }
}

/// `core::os::random`: under a test, a fixed number, so a run replays.
#[unsafe(export_name = "moddil_rt_os_random")]
pub extern "C" fn os_random() -> u64 {
    let real = with_os(|os| os.is_some());
    if real {
        crate::os::random().max(1).cast_unsigned()
    } else {
        4
    }
}

/// `core::os::term_open`: the terminal's handle, a connection's, or -1 (`os.term.1`).
#[unsafe(export_name = "moddil_rt_os_term_open")]
pub extern "C" fn os_term_open() -> u64 {
    with_os(|os| os.map_or(-1, |os| os.terminal())).cast_unsigned()
}

/// `core::os::term_size`: the terminal's columns times 65536 plus its rows, or 0.
#[unsafe(export_name = "moddil_rt_os_term_size")]
pub extern "C" fn os_term_size() -> u64 {
    with_os(|os| os.map_or(0, |os| os.term_size())).cast_unsigned()
}

/// `core::os::term_raw`: raw mode on (`on` not 0) or off; 0, or -1 with no terminal.
#[unsafe(export_name = "moddil_rt_os_term_raw")]
pub extern "C" fn os_term_raw(on: u64) -> u64 {
    with_os(|os| os.map_or(-1, |os| os.term_raw(on != 0))).cast_unsigned()
}

/// `core::os::listen`: a listener's handle, or -1.
#[unsafe(export_name = "moddil_rt_os_listen")]
pub extern "C" fn os_listen(port: u64) -> u64 {
    let port = u16::try_from(port).unwrap_or(0);
    with_os(|os| os.map_or(-1, |os| os.listen(port))).cast_unsigned()
}

/// `core::os::connect`: to `port` at the host named by the `n` bytes at `p`; a connection's
/// handle, or -1.
///
/// # Safety
///
/// `p` points to `n` bytes of UTF-8.
#[unsafe(export_name = "moddil_rt_os_connect")]
pub unsafe extern "C" fn os_connect(p: *const u8, n: u64, port: u64) -> u64 {
    // SAFETY: the caller gives `n` bytes of text at `p`.
    let host =
        unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(p, n.low::<usize>())) }
            .to_string();
    let port = u16::try_from(port).unwrap_or(0);
    #[cfg(not(target_arch = "wasm32"))]
    let id = with_net(-1, |n| {
        n.connect(&host, port, crate::executors::reactor_here())
    });
    #[cfg(target_arch = "wasm32")]
    let id = with_net(-1, |n| n.connect(&host, port));
    id.cast_unsigned()
}

/// `core::os::fetch` (`os.web.2`): request `method` (the `mn` bytes at `mp`) of the `bn` bytes
/// at `bp` to the URL in the `un` bytes at `up`, with the header lines in the `hn` bytes at
/// `hp`, through the host's `fetch`; the handle of the
/// connection its answer arrives on, or -1 where there is none (natively).
///
/// # Safety
///
/// `mp`, `up` and `hp` point to `mn`, `un` and `hn` bytes of UTF-8, and `bp` to `bn` bytes.
#[unsafe(export_name = "moddil_rt_os_fetch")]
pub unsafe extern "C" fn os_fetch(
    mp: *const u8,
    mn: u64,
    up: *const u8,
    un: u64,
    hp: *const u8,
    hn: u64,
    bp: *const u8,
    bn: u64,
) -> u64 {
    #[cfg(not(target_arch = "wasm32"))]
    let id: i64 = {
        let _ = (mp, mn, up, un, hp, hn, bp, bn);
        -1
    };
    #[cfg(target_arch = "wasm32")]
    let id = {
        // SAFETY: the caller gives the bytes at each pointer, the first three text.
        let (method, url, headers, body) = unsafe {
            (
                std::str::from_utf8_unchecked(std::slice::from_raw_parts(mp, mn.low::<usize>())),
                std::str::from_utf8_unchecked(std::slice::from_raw_parts(up, un.low::<usize>())),
                std::str::from_utf8_unchecked(std::slice::from_raw_parts(hp, hn.low::<usize>())),
                std::slice::from_raw_parts(bp, bn.low::<usize>()),
            )
        };
        with_net(-1, |n| n.fetch(method, url, headers, body))
    };
    id.cast_unsigned()
}

/// The channel the OS feeds for `id`, of the kind [`Channel`] numbers.
#[unsafe(export_name = "moddil_rt_os_channel")]
pub extern "C" fn os_channel(kind: u64, id: u64) -> u64 {
    use crate::sched::OsSource;
    let kind = match Channel::of(kind) {
        Channel::Incoming => OsSource::Incoming,
        Channel::Arrivals => OsSource::Arrivals,
        Channel::Signals => OsSource::Signals,
        Channel::Room => OsSource::Room,
        Channel::Launch => OsSource::Launch,
    };
    // A connection is served from the reactor of the worker whose task asks for its bytes.
    #[cfg(not(target_arch = "wasm32"))]
    if matches!(kind, OsSource::Arrivals) {
        follow(id.low::<usize>());
    }
    with(|s| s.sched.os_channel(kind, id.low::<usize>()) as u64)
}

/// Has connection `conn` follow the running task to its worker's reactor
/// ([`crate::os::Net::follow`]), without the run's lock.
#[cfg(not(target_arch = "wasm32"))]
fn follow(conn: usize) {
    let c = ctx();
    if let Some(n) = c.net.get() {
        n.follow(conn, |events| brought(&c, events));
    }
}

/// What a turn of a reactor taken by a task's thread brought.
#[cfg(not(target_arch = "wasm32"))]
fn brought(c: &Arc<Ctx>, events: Vec<crate::os::Event>) {
    if !events.is_empty() {
        crate::reactor::deliver(c, events);
    }
}

/// `core::os::take`: connection `conn`'s bytes into the `n` at `out`; how many.
///
/// # Safety
///
/// `out` points to `n` writable bytes.
#[unsafe(export_name = "moddil_rt_os_take")]
pub unsafe extern "C" fn os_take(conn: u64, out: *mut u8, n: u64) -> u64 {
    // SAFETY: the caller gives `n` bytes at `out`.
    let buf = unsafe { std::slice::from_raw_parts_mut(out, n.low::<usize>()) };
    #[cfg(not(target_arch = "wasm32"))]
    let n = {
        let c = ctx();
        c.net.get().map_or(0, |n| {
            n.take(conn.low::<usize>(), buf, |events| brought(&c, events))
        })
    };
    #[cfg(target_arch = "wasm32")]
    let n = with_net(0, |n| n.take(conn.low::<usize>(), buf));
    n as u64
}

/// `core::os::take_line`: what standard input, handle `id`, has, as far as its first line
/// feed, into the `n` at `out`; how many.
///
/// # Safety
///
/// `out` points to `n` writable bytes.
#[unsafe(export_name = "moddil_rt_os_take_line")]
pub unsafe extern "C" fn os_take_line(id: u64, out: *mut u8, n: u64) -> u64 {
    // SAFETY: the caller gives `n` bytes at `out`.
    let buf = unsafe { std::slice::from_raw_parts_mut(out, n.low::<usize>()) };
    #[cfg(not(target_arch = "wasm32"))]
    let n = ctx()
        .net
        .get()
        .map_or(0, |n| n.take_line(id.low::<usize>(), buf));
    #[cfg(target_arch = "wasm32")]
    let n = with_net(0, |n| n.take_line(id.low::<usize>(), buf));
    n as u64
}

/// `core::os::send`: the `n` bytes at `p` on connection `conn`; 1 if they went.
///
/// # Safety
///
/// `p` points to `n` bytes.
#[unsafe(export_name = "moddil_rt_os_send")]
pub unsafe extern "C" fn os_send(conn: u64, p: *const u8, n: u64) -> u8 {
    // SAFETY: the caller gives `n` bytes at `p`.
    let bytes = unsafe { std::slice::from_raw_parts(p, n.low::<usize>()) };
    u8::from(with_net(false, |n| n.write(conn.low::<usize>(), bytes)))
}

/// `core::os::unsent`: how many bytes written to connection `conn` its socket has not taken.
#[unsafe(export_name = "moddil_rt_os_unsent")]
pub extern "C" fn os_unsent(conn: u64) -> u64 {
    with_net(0, |n| n.unsent(conn.low::<usize>())) as u64
}

/// `core::os::web_crypto` (`os.web.1`): Web Crypto's operation `op` on the `an`, `bn` and `cn`
/// bytes at `ap`, `bp` and `cp`, its result written to the `on` bytes at `out`; how many it
/// wrote, -1 if it refused, -2 where there is none. Not only for a run of `main`: a test's runs
/// too, as it computes and keeps no state.
///
/// # Safety
///
/// Each pointer points to as many bytes as its length says.
#[allow(unsafe_code, clippy::too_many_arguments)]
#[unsafe(export_name = "moddil_rt_os_web_crypto")]
pub unsafe extern "C" fn os_web_crypto(
    op: u64,
    ap: *const u8,
    an: u64,
    bp: *const u8,
    bn: u64,
    cp: *const u8,
    cn: u64,
    out: *mut u8,
    on: u64,
) -> u64 {
    // SAFETY: the caller gives the bytes at each pointer.
    let (a, b, c, out) = unsafe {
        (
            std::slice::from_raw_parts(ap, an.low::<usize>()),
            std::slice::from_raw_parts(bp, bn.low::<usize>()),
            std::slice::from_raw_parts(cp, cn.low::<usize>()),
            std::slice::from_raw_parts_mut(out, on.low::<usize>()),
        )
    };
    crate::os::web_crypto(op.cast_signed(), a, b, c, out).cast_unsigned()
}

/// The `n` bytes of text at `p`.
///
/// # Safety
///
/// `p` points to `n` bytes of UTF-8.
unsafe fn text_at(p: *const u8, n: u64) -> String {
    // SAFETY: as the caller says.
    unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(p, n.low::<usize>())) }
        .to_string()
}

/// `core::os::file_open` (`os.file.1`): the file at the `n` bytes of text at `p`, resolved at
/// root `at`, in `mode`. Each file function gives way while it is done (`crate::files`).
///
/// # Safety
///
/// `p` points to `n` bytes of UTF-8.
#[unsafe(export_name = "moddil_rt_os_file_open")]
pub unsafe extern "C" fn os_file_open(at: u64, p: *const u8, n: u64, mode: u64) -> u64 {
    // SAFETY: as the caller says.
    let path = unsafe { text_at(p, n) };
    crate::files::open(at.cast_signed(), &path, mode.cast_signed()).cast_unsigned()
}

/// `core::os::file_read`: into the `n` bytes at `out`, from file `id`.
///
/// # Safety
///
/// `out` points to `n` bytes.
#[unsafe(export_name = "moddil_rt_os_file_read")]
pub unsafe extern "C" fn os_file_read(id: u64, out: *mut u8, n: u64) -> u64 {
    // SAFETY: as the caller says.
    let buf = unsafe { std::slice::from_raw_parts_mut(out, n.low::<usize>()) };
    crate::files::read(id.cast_signed(), None, buf).cast_unsigned()
}

/// `core::os::file_write`: the `n` bytes at `p`, to file `id`.
///
/// # Safety
///
/// `p` points to `n` bytes.
#[unsafe(export_name = "moddil_rt_os_file_write")]
pub unsafe extern "C" fn os_file_write(id: u64, p: *const u8, n: u64) -> u64 {
    // SAFETY: as the caller says.
    let bytes = unsafe { std::slice::from_raw_parts(p, n.low::<usize>()) };
    crate::files::write(id.cast_signed(), None, bytes).cast_unsigned()
}

/// `core::os::file_close`.
#[unsafe(export_name = "moddil_rt_os_file_close")]
pub extern "C" fn os_file_close(id: u64) -> u64 {
    crate::files::close(id.cast_signed()).cast_unsigned()
}

/// What [`FileCtl`] numbers, of file `id`: a seek to `a` from `b`.
#[unsafe(export_name = "moddil_rt_os_file_ctl")]
pub extern "C" fn os_file_ctl(what: u64, id: u64, a: u64, b: u64) -> u64 {
    let id = id.cast_signed();
    (match FileCtl::of(what) {
        FileCtl::Seek => crate::files::seek(id, a.cast_signed(), b.cast_signed()),
        FileCtl::Sync => crate::files::sync(id, false),
        FileCtl::SyncData => crate::files::sync(id, true),
    })
    .cast_unsigned()
}

/// What [`FileAt`] numbers: file `id` at `offset`, and the `n` bytes at `p`.
///
/// # Safety
///
/// `p` points to `n` bytes.
#[unsafe(export_name = "moddil_rt_os_file_at")]
pub unsafe extern "C" fn os_file_at(what: u64, id: u64, offset: u64, p: *mut u8, n: u64) -> u64 {
    // SAFETY: as the caller says.
    let buf = unsafe { std::slice::from_raw_parts_mut(p, n.low::<usize>()) };
    let (id, offset) = (id.cast_signed(), Some(offset.cast_signed()));
    (match FileAt::of(what) {
        FileAt::Read => crate::files::read(id, offset, buf),
        FileAt::Write => crate::files::write(id, offset, buf),
        FileAt::Stat => crate::files::stat_open(id, buf),
    })
    .cast_unsigned()
}

/// What [`FilePath`] numbers, of the path in the `n` bytes of text at `p`, resolved at root `at`.
///
/// # Safety
///
/// `p` points to `n` bytes of UTF-8.
#[unsafe(export_name = "moddil_rt_os_file_path")]
pub unsafe extern "C" fn os_file_path(what: u64, at: u64, p: *const u8, n: u64) -> u64 {
    // SAFETY: as the caller says.
    let path = unsafe { text_at(p, n) };
    let at = at.cast_signed();
    let paths = |io: fn(&crate::files::Fs, i64, &str) -> i64| {
        crate::files::on_paths(|fs| io(fs, at, &path))
    };
    (match FilePath::of(what) {
        FilePath::Size => {
            // What is at the path, as `file_stat` asks: a directory has no size.
            let mut st = [0u8; 56];
            match crate::files::stat(at, &path, true, &mut st) {
                0 => {
                    let field = |k: usize| {
                        i64::from_le_bytes(st[k * 8..k * 8 + 8].try_into().expect("8 bytes"))
                    };
                    // A directory's kind (`KIND_DIR`), and its error (`IS_DIR`).
                    if field(0) == 1 { -4 } else { field(1) }
                }
                c => c,
            }
        }
        FilePath::Remove => paths(|fs, at, p| fs.remove(at, p)),
        FilePath::CreateDir => paths(|fs, at, p| fs.create_dir(at, p)),
        FilePath::Root => crate::files::root(at, &path),
    })
    .cast_unsigned()
}

/// What [`FilePaths`] numbers, at root `at`: of the path in the `n` bytes of text at `p`, and the
/// `m` bytes at `q`, the second path's text (the link's, for `symlink`, whose target is the first)
/// or where the result goes.
///
/// # Safety
///
/// `p` points to `n` bytes of UTF-8, and `q` to `m` bytes, of UTF-8 for a path.
#[unsafe(export_name = "moddil_rt_os_file_paths")]
pub unsafe extern "C" fn os_file_paths(
    what: u64,
    at: u64,
    p: *const u8,
    n: u64,
    q: *mut u8,
    m: u64,
) -> u64 {
    // SAFETY: as the caller says.
    let path = unsafe { text_at(p, n) };
    // SAFETY: as the caller says.
    let out = unsafe { std::slice::from_raw_parts_mut(q, m.low::<usize>()) };
    let second = || String::from_utf8_lossy(out).into_owned();
    let at = at.cast_signed();
    (match FilePaths::of(what) {
        FilePaths::Rename => crate::files::on_paths(|fs| fs.rename(at, &path, &second())),
        FilePaths::List => crate::files::on_paths(|fs| fs.list(at, &path, out)),
        FilePaths::Stat => crate::files::stat(at, &path, true, out),
        FilePaths::LinkStat => crate::files::stat(at, &path, false, out),
        FilePaths::Symlink => crate::files::on_paths(|fs| fs.symlink(at, &path, &second())),
        FilePaths::ReadLink => crate::files::on_paths(|fs| fs.read_link(at, &path, out)),
        FilePaths::HardLink => crate::files::on_paths(|fs| fs.hard_link(at, &path, &second())),
    })
    .cast_unsigned()
}

/// What [`FileSet`] numbers, of the path in the `n` bytes of text at `p`, resolved at root `at`:
/// the times modified and accessed `a` and `b`, whether it is read-only `a`, or the mode `a`. Of
/// an open file `at` is its number, and there is no path.
///
/// # Safety
///
/// `p` points to `n` bytes of UTF-8.
#[unsafe(export_name = "moddil_rt_os_file_set")]
pub unsafe extern "C" fn os_file_set(
    what: u64,
    at: u64,
    p: *const u8,
    n: u64,
    a: u64,
    b: u64,
) -> u64 {
    let (at, a, b) = (at.cast_signed(), a.cast_signed(), b.cast_signed());
    let what = FileSet::of(what);
    if matches!(
        what,
        FileSet::TimesOpen | FileSet::ReadOnlyOpen | FileSet::ModeOpen
    ) {
        return crate::files::set_open(what, at, a, b).cast_unsigned();
    }
    // SAFETY: as the caller says.
    let path = unsafe { text_at(p, n) };
    crate::files::on_paths(|fs| match what {
        FileSet::Times | FileSet::TimesOpen => fs.set_times(at, &path, a, b),
        FileSet::ReadOnly | FileSet::ReadOnlyOpen => fs.set_read_only(at, &path, a != 0),
        FileSet::Mode | FileSet::ModeOpen => fs.set_mode(at, &path, a),
    })
    .cast_unsigned()
}

/// `core::os::close`.
#[unsafe(export_name = "moddil_rt_os_close")]
pub extern "C" fn os_close(id: u64) {
    with_net((), |n| n.close(id.low::<usize>()));
}
