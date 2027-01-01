//! The OS a run of `main` has (`os.1`) in WebAssembly: the host's functions (Node's `net` module,
//! through JSPI), whose events the scheduler puts into channels.

#![allow(unsafe_code)]

use moddil_cast::{Fit, Low, whole};
use moddil_sched::Event;

#[link(wasm_import_module = "host")]
unsafe extern "C" {
    fn moddil_host_os_arg_count() -> u32;
    fn moddil_host_os_arg_len(i: u32) -> u32;
    fn moddil_host_os_arg_copy(i: u32, out: *mut u8);
    fn moddil_host_os_env_len(p: *const u8, n: u32) -> i32;
    fn moddil_host_os_env_copy(p: *const u8, n: u32, out: *mut u8);
    fn moddil_host_os_write_stderr(p: *const u8, n: u32);
    /// Standard output (`os.stdio.1`), which the host holds and writes, and standard
    /// input's connection (`os.stdio.3`; -1 for none).
    fn moddil_host_os_write_stdout(p: *const u8, n: u32);
    fn moddil_host_os_flush_stdout();
    fn moddil_host_os_stdin_open() -> i32;
    fn moddil_host_os_random() -> f64;
    fn moddil_host_os_now() -> f64;
    fn moddil_host_os_wall_clock() -> f64;
    fn moddil_host_os_listen(port: u32) -> i32;
    /// The terminal (`os.term.1`): its connection (-1 for none), its size, and raw mode.
    fn moddil_host_os_term_open() -> i32;
    fn moddil_host_os_term_size() -> f64;
    fn moddil_host_os_term_raw(on: u32) -> i32;
    fn moddil_host_os_connect(p: *const u8, n: u32, port: u32) -> i32;
    fn moddil_host_os_fetch(
        mp: *const u8,
        mn: u32,
        up: *const u8,
        un: u32,
        hp: *const u8,
        hn: u32,
        bp: *const u8,
        bn: u32,
    ) -> i32;
    fn moddil_host_os_take(conn: u32, out: *mut u8, n: u32) -> u32;
    fn moddil_host_os_take_line(conn: u32, out: *mut u8, n: u32) -> u32;
    /// How many bytes written to connection `conn` its socket has not taken yet.
    fn moddil_host_os_unsent(conn: u32) -> u32;
    fn moddil_host_os_write(conn: u32, p: *const u8, n: u32) -> u32;
    fn moddil_host_os_close(id: u32);
    // The file system (`os.file.1`): Node's `fs`, or a browser's origin-private file system,
    // each suspending the run (JSPI) until the host's promise settles where there is JSPI.
    // Each gives a number of 0 or more, or an error code.
    fn moddil_host_fs_open(at: f64, p: *const u8, n: u32, mode: u32) -> f64;
    fn moddil_host_fs_read(id: u32, out: *mut u8, n: u32) -> f64;
    fn moddil_host_fs_write(id: u32, p: *const u8, n: u32) -> f64;
    fn moddil_host_fs_close(id: u32) -> f64;
    fn moddil_host_fs_seek(id: u32, offset: f64, from: u32) -> f64;
    fn moddil_host_fs_sync(id: u32, data_only: u32) -> f64;
    fn moddil_host_fs_read_at(id: u32, offset: f64, out: *mut u8, n: u32) -> f64;
    fn moddil_host_fs_write_at(id: u32, offset: f64, p: *const u8, n: u32) -> f64;
    fn moddil_host_fs_root(at: f64, p: *const u8, n: u32) -> f64;
    fn moddil_host_fs_remove(at: f64, p: *const u8, n: u32) -> f64;
    fn moddil_host_fs_rename(at: f64, p: *const u8, n: u32, q: *const u8, m: u32) -> f64;
    fn moddil_host_fs_mkdir(at: f64, p: *const u8, n: u32) -> f64;
    fn moddil_host_fs_list(at: f64, p: *const u8, n: u32, out: *mut u8, cap: u32) -> f64;
    fn moddil_host_fs_stat(at: f64, p: *const u8, n: u32, follow: u32, out: *mut u8) -> f64;
    fn moddil_host_fs_symlink(at: f64, p: *const u8, n: u32, q: *const u8, m: u32) -> f64;
    fn moddil_host_fs_read_link(at: f64, p: *const u8, n: u32, out: *mut u8, cap: u32) -> f64;
    fn moddil_host_fs_fstat(id: u32, out: *mut u8) -> f64;
    fn moddil_host_fs_link(at: f64, p: *const u8, n: u32, q: *const u8, m: u32) -> f64;
    /// Sets what is at a path's times (`what` 0), whether it is read-only (1) or its mode
    /// (2), from the two numbers at `ab`, each 8 bytes.
    fn moddil_host_fs_set(what: u32, at: f64, p: *const u8, n: u32, ab: *const i64) -> f64;
    /// As `moddil_host_fs_set`, of the open file `id`.
    fn moddil_host_fs_fset(what: u32, id: u32, ab: *const i64) -> f64;
    fn moddil_host_os_watch(id: u32);
    fn moddil_host_os_watch_signals();
    fn moddil_host_os_waiting() -> u32;
    /// Waits up to `ms` milliseconds (forever if negative) for an event, suspending the
    /// run (JSPI): how many events there are.
    fn moddil_host_os_poll(ms: f64) -> u32;
    /// Event `i` of the last poll: its kind (0 accepted, 1 data, 2 ended, 3 signal, 4
    /// room, 5 a kernel launch done) and its two numbers.
    fn moddil_host_os_event(i: u32, out: *mut f64) -> u32;
    /// Starts a kernel (`gpu.launch.1`): WGSL `source`, `params` and the memory they hold
    /// (`gpu.memory.2`: `memory_len` slices at `memory`, each an address and a length, a
    /// word each), over a `width` by `height` image, which `mode` says to show (1) and to
    /// read back (2), with buffers of its own. It does not wait: the launch's number,
    /// whose completion is an event of `moddil_host_os_poll`'s, or 0 where there is no
    /// page.
    fn moddil_host_gpu_start(
        source: *const u8,
        source_len: u32,
        params: *const u8,
        params_len: u32,
        memory: *const crate::gpu_calls::Bytes,
        memory_len: u32,
        width: u32,
        height: u32,
        tile_width: u32,
        tile_height: u32,
        mode: u32,
    ) -> u32;
    /// Copies the pixels launch `launch` read back into `out`, at most `out_len`: how many.
    fn moddil_host_gpu_collect(launch: u32, out: *mut u32, out_len: u32) -> u32;
    /// Gives launch `launch` up: its buffers are free for another.
    fn moddil_host_gpu_release(launch: u32);
    /// Which tile's instance launch `launch` trapped in, counted row by row (`gpu.trap.2`):
    /// -1 if none did.
    fn moddil_host_gpu_trap_tile(launch: u32) -> i32;
    /// Shows `n` pixels at `p`, a `width` by `height` image, in the page (`gpu.1`).
    fn moddil_host_gpu_show(p: *const u32, n: u32, width: u32, height: u32);
    /// Waits for the next animation frame (JSPI), then writes its 8 words to `out`
    /// (`gpu.1`).
    fn moddil_host_gpu_frame(out: *mut i64);
    /// Web Crypto's operation `op` (`os.web.1`), suspending (JSPI) until its promise
    /// settles: the bytes written to `out`, -1 if it refused.
    fn moddil_host_web_crypto(
        op: u32,
        a: *const u8,
        a_len: u32,
        b: *const u8,
        b_len: u32,
        c: *const u8,
        c_len: u32,
        out: *mut u8,
        out_len: u32,
    ) -> i32;
}

/// The OS: the host's.
pub(crate) struct Os;

impl Os {
    pub(crate) fn new(_: Vec<String>) -> Os {
        Os
    }

    pub(crate) fn arg_count(&self) -> usize {
        // SAFETY: the host's function takes and gives numbers.
        unsafe { moddil_host_os_arg_count() as usize }
    }

    pub(crate) fn arg(&self, i: usize) -> Vec<u8> {
        // SAFETY: the buffer is as long as the host says the argument is.
        unsafe {
            let n = moddil_host_os_arg_len(i.fit::<u32>()) as usize;
            let mut v = vec![0u8; n];
            moddil_host_os_arg_copy(i.fit::<u32>(), v.as_mut_ptr());
            v
        }
    }

    pub(crate) fn env(&self, name: &str) -> Option<Vec<u8>> {
        // SAFETY: the buffer is as long as the host says the value is.
        unsafe {
            let n = moddil_host_os_env_len(name.as_ptr(), name.len().fit::<u32>());
            if n < 0 {
                return None;
            }
            let mut v = vec![0u8; n.fit::<usize>()];
            moddil_host_os_env_copy(name.as_ptr(), name.len().fit::<u32>(), v.as_mut_ptr());
            Some(v)
        }
    }

    pub(crate) fn listen(&mut self, port: u16) -> i64 {
        // SAFETY: as above.
        i64::from(unsafe { moddil_host_os_listen(u32::from(port)) })
    }

    pub(crate) fn terminal(&mut self) -> i64 {
        // SAFETY: as above.
        i64::from(unsafe { moddil_host_os_term_open() })
    }

    pub(crate) fn stdin(&mut self) -> i64 {
        // SAFETY: as above.
        i64::from(unsafe { moddil_host_os_stdin_open() })
    }

    pub(crate) fn term_size(&self) -> i64 {
        // SAFETY: as above.
        unsafe { whole(moddil_host_os_term_size()) }
    }

    pub(crate) fn term_raw(&self, on: bool) -> i64 {
        // SAFETY: as above.
        i64::from(unsafe { moddil_host_os_term_raw(u32::from(on)) })
    }

    pub(crate) fn connect(&mut self, host: &str, port: u16) -> i64 {
        // SAFETY: the text lives across the call.
        i64::from(unsafe {
            moddil_host_os_connect(host.as_ptr(), host.len().fit::<u32>(), u32::from(port))
        })
    }

    pub(crate) fn fetch(&mut self, method: &str, url: &str, headers: &str, body: &[u8]) -> i64 {
        // SAFETY: the text and the bytes live across the call, and the host copies them.
        i64::from(unsafe {
            moddil_host_os_fetch(
                method.as_ptr(),
                method.len().fit::<u32>(),
                url.as_ptr(),
                url.len().fit::<u32>(),
                headers.as_ptr(),
                headers.len().fit::<u32>(),
                body.as_ptr(),
                body.len().fit::<u32>(),
            )
        })
    }

    pub(crate) fn take(&mut self, conn: usize, out: &mut [u8]) -> usize {
        // SAFETY: the host writes at most `out.len()` bytes.
        unsafe {
            moddil_host_os_take(conn.fit::<u32>(), out.as_mut_ptr(), out.len().fit::<u32>())
                as usize
        }
    }

    pub(crate) fn take_line(&mut self, conn: usize, out: &mut [u8]) -> usize {
        // SAFETY: the host writes at most `out.len()` bytes.
        unsafe {
            moddil_host_os_take_line(conn.fit::<u32>(), out.as_mut_ptr(), out.len().fit::<u32>())
                as usize
        }
    }

    pub(crate) fn write(&mut self, conn: usize, bytes: &[u8]) -> bool {
        // SAFETY: the bytes live across the call.
        unsafe {
            moddil_host_os_write(conn.fit::<u32>(), bytes.as_ptr(), bytes.len().fit::<u32>()) != 0
        }
    }

    pub(crate) fn unsent(&self, conn: usize) -> usize {
        // SAFETY: the host's function takes and gives numbers.
        unsafe { moddil_host_os_unsent(conn.fit::<u32>()) as usize }
    }

    pub(crate) fn close(&mut self, id: usize) {
        // SAFETY: as above.
        unsafe { moddil_host_os_close(id.fit::<u32>()) }
    }

    // The file system (`os.file.1`). SAFETY, for each: the host reads the bytes given and
    // writes at most `out.len()` bytes (`STAT_LEN` for a stat), within the call. A root
    // and an offset pass as a JavaScript number.

    pub(crate) fn file_open(&mut self, at: i64, path: &str, mode: i64) -> i64 {
        unsafe {
            whole::<i64>(moddil_host_fs_open(
                at as f64,
                path.as_ptr(),
                path.len().fit::<u32>(),
                mode.low::<u32>(),
            ))
        }
    }

    pub(crate) fn file_read(&mut self, id: i64, out: &mut [u8]) -> i64 {
        unsafe {
            whole::<i64>(moddil_host_fs_read(
                id.low::<u32>(),
                out.as_mut_ptr(),
                out.len().fit::<u32>(),
            ))
        }
    }

    pub(crate) fn file_write(&mut self, id: i64, bytes: &[u8]) -> i64 {
        unsafe {
            whole::<i64>(moddil_host_fs_write(
                id.low::<u32>(),
                bytes.as_ptr(),
                bytes.len().fit::<u32>(),
            ))
        }
    }

    pub(crate) fn file_close(&mut self, id: i64) -> i64 {
        unsafe { whole::<i64>(moddil_host_fs_close(id.low::<u32>())) }
    }

    pub(crate) fn file_seek(&mut self, id: i64, offset: i64, from: i64) -> i64 {
        unsafe {
            whole::<i64>(moddil_host_fs_seek(
                id.low::<u32>(),
                offset as f64,
                from.low::<u32>(),
            ))
        }
    }

    pub(crate) fn file_sync(&mut self, id: i64, data_only: bool) -> i64 {
        unsafe { whole::<i64>(moddil_host_fs_sync(id.low::<u32>(), u32::from(data_only))) }
    }

    pub(crate) fn file_read_at(&mut self, id: i64, offset: i64, out: &mut [u8]) -> i64 {
        unsafe {
            whole::<i64>(moddil_host_fs_read_at(
                id.low::<u32>(),
                offset as f64,
                out.as_mut_ptr(),
                out.len().fit::<u32>(),
            ))
        }
    }

    pub(crate) fn file_write_at(&mut self, id: i64, offset: i64, bytes: &[u8]) -> i64 {
        unsafe {
            whole::<i64>(moddil_host_fs_write_at(
                id.low::<u32>(),
                offset as f64,
                bytes.as_ptr(),
                bytes.len().fit::<u32>(),
            ))
        }
    }

    pub(crate) fn file_root(&mut self, at: i64, path: &str) -> i64 {
        unsafe {
            whole::<i64>(moddil_host_fs_root(
                at as f64,
                path.as_ptr(),
                path.len().fit::<u32>(),
            ))
        }
    }

    pub(crate) fn remove(&self, at: i64, path: &str) -> i64 {
        unsafe {
            whole::<i64>(moddil_host_fs_remove(
                at as f64,
                path.as_ptr(),
                path.len().fit::<u32>(),
            ))
        }
    }

    pub(crate) fn rename(&self, at: i64, from: &str, to: &str) -> i64 {
        unsafe {
            whole::<i64>(moddil_host_fs_rename(
                at as f64,
                from.as_ptr(),
                from.len().fit::<u32>(),
                to.as_ptr(),
                to.len().fit::<u32>(),
            ))
        }
    }

    pub(crate) fn create_dir(&self, at: i64, path: &str) -> i64 {
        unsafe {
            whole::<i64>(moddil_host_fs_mkdir(
                at as f64,
                path.as_ptr(),
                path.len().fit::<u32>(),
            ))
        }
    }

    pub(crate) fn list(&self, at: i64, path: &str, out: &mut [u8]) -> i64 {
        unsafe {
            whole::<i64>(moddil_host_fs_list(
                at as f64,
                path.as_ptr(),
                path.len().fit::<u32>(),
                out.as_mut_ptr(),
                out.len().fit::<u32>(),
            ))
        }
    }

    pub(crate) fn stat(&self, at: i64, path: &str, follow: bool, out: &mut [u8]) -> i64 {
        if out.len() < 56 {
            return -7;
        }
        unsafe {
            whole::<i64>(moddil_host_fs_stat(
                at as f64,
                path.as_ptr(),
                path.len().fit::<u32>(),
                u32::from(follow),
                out.as_mut_ptr(),
            ))
        }
    }

    pub(crate) fn symlink(&self, at: i64, target: &str, path: &str) -> i64 {
        unsafe {
            whole::<i64>(moddil_host_fs_symlink(
                at as f64,
                target.as_ptr(),
                target.len().fit::<u32>(),
                path.as_ptr(),
                path.len().fit::<u32>(),
            ))
        }
    }

    pub(crate) fn read_link(&self, at: i64, path: &str, out: &mut [u8]) -> i64 {
        unsafe {
            whole::<i64>(moddil_host_fs_read_link(
                at as f64,
                path.as_ptr(),
                path.len().fit::<u32>(),
                out.as_mut_ptr(),
                out.len().fit::<u32>(),
            ))
        }
    }

    pub(crate) fn file_stat_open(&mut self, id: i64, out: &mut [u8]) -> i64 {
        if out.len() < 56 {
            return -7;
        }
        unsafe { whole::<i64>(moddil_host_fs_fstat(id.low::<u32>(), out.as_mut_ptr())) }
    }

    pub(crate) fn hard_link(&self, at: i64, from: &str, to: &str) -> i64 {
        unsafe {
            whole::<i64>(moddil_host_fs_link(
                at as f64,
                from.as_ptr(),
                from.len().fit::<u32>(),
                to.as_ptr(),
                to.len().fit::<u32>(),
            ))
        }
    }

    pub(crate) fn file_set_open(&self, what: u32, id: i64, ab: [i64; 2]) -> i64 {
        // SAFETY: `ab` is two numbers.
        unsafe { whole::<i64>(moddil_host_fs_fset(what, id.low::<u32>(), ab.as_ptr())) }
    }

    fn file_set(&self, what: u32, at: i64, path: &str, ab: [i64; 2]) -> i64 {
        unsafe {
            whole::<i64>(moddil_host_fs_set(
                what,
                at as f64,
                path.as_ptr(),
                path.len().fit::<u32>(),
                ab.as_ptr(),
            ))
        }
    }

    pub(crate) fn set_times(&self, at: i64, path: &str, modified: i64, accessed: i64) -> i64 {
        self.file_set(0, at, path, [modified, accessed])
    }

    pub(crate) fn set_read_only(&self, at: i64, path: &str, read_only: bool) -> i64 {
        self.file_set(1, at, path, [i64::from(read_only), 0])
    }

    pub(crate) fn set_mode(&self, at: i64, path: &str, mode: i64) -> i64 {
        self.file_set(2, at, path, [mode, 0])
    }

    pub(crate) fn watch(&mut self, id: usize) {
        // SAFETY: as above.
        unsafe { moddil_host_os_watch(id.fit::<u32>()) }
    }

    /// The host writes what standard output holds when the run waits for it, itself.
    #[allow(clippy::unused_self)]
    pub(crate) fn waits(&self, _id: usize) {}

    /// The host has one thread: its tokens need no such word.
    #[allow(clippy::unused_self)]
    pub(crate) fn brought(&self, _id: usize) {}

    pub(crate) fn watch_signals(&mut self) {
        // SAFETY: as above.
        unsafe { moddil_host_os_watch_signals() }
    }

    pub(crate) fn waiting(&self) -> bool {
        // SAFETY: as above.
        unsafe { moddil_host_os_waiting() != 0 }
    }

    pub(crate) fn poll(&mut self, wait: Option<std::time::Duration>) -> Vec<Event> {
        let ms = wait.map_or(-1.0, |w| w.as_secs_f64() * 1000.0);
        // SAFETY: the host fills three numbers for each event.
        unsafe {
            let n = moddil_host_os_poll(ms);
            (0..n)
                .map(|i| {
                    let mut out = [0f64; 2];
                    let kind = moddil_host_os_event(i, out.as_mut_ptr());
                    let (a, b) = (whole(out[0]), whole(out[1]));
                    match kind {
                        0 => Event::Accepted(a, b),
                        1 => Event::Data(a, b),
                        2 => Event::Ended(a),
                        4 => Event::Room(a),
                        5 => Event::Launched(a, whole(out[1])),
                        _ => Event::Signal(whole(out[0])),
                    }
                })
                .collect()
        }
    }
}

/// When the run began, for the wall clock: the host's milliseconds then.
pub(crate) struct Start(f64);

impl Start {
    pub(crate) fn now() -> Start {
        // SAFETY: as above.
        Start(unsafe { moddil_host_os_now() })
    }

    /// Nanoseconds since the run began.
    pub(crate) fn elapsed(&self) -> i64 {
        // SAFETY: as above.
        whole((unsafe { moddil_host_os_now() } - self.0) * 1_000_000.0)
    }
}

pub(crate) fn random() -> i64 {
    // SAFETY: as above.
    let (a, b) = unsafe { (moddil_host_os_random(), moddil_host_os_random()) };
    // The host's are 52 random bits each, as a double holds them: 32 of one and 31 of the
    // other make 63.
    let (a, b) = (whole::<u64>(a), whole::<u64>(b));
    (((a & 0xffff_ffff) << 31) | (b & 0x7fff_ffff)).cast_signed()
}

/// The host's real time, as nanoseconds since the epoch (to its milliseconds).
pub(crate) fn wall_clock() -> i64 {
    // SAFETY: as above.
    unsafe { whole(moddil_host_os_wall_clock()) }
}

pub(crate) fn write_stderr(text: &str) {
    // SAFETY: the text lives across the call.
    unsafe { moddil_host_os_write_stderr(text.as_ptr(), text.len().fit::<u32>()) }
}

pub(crate) fn write_stdout(text: &str) {
    // SAFETY: the text lives across the call.
    unsafe { moddil_host_os_write_stdout(text.as_ptr(), text.len().fit::<u32>()) }
}

pub(crate) fn flush_stdout() {
    // SAFETY: the host's function takes nothing of the program's.
    unsafe { moddil_host_os_flush_stdout() }
}

pub(crate) fn gpu_start(
    source: &str,
    params: &[u8],
    memory: &[crate::gpu_calls::Bytes],
    width: i64,
    height: i64,
    tile: (u32, u32),
    mode: u32,
) -> u32 {
    // SAFETY: each buffer lives across the call, and the host copies what it keeps.
    unsafe {
        moddil_host_gpu_start(
            source.as_ptr(),
            source.len().fit::<u32>(),
            params.as_ptr(),
            params.len().fit::<u32>(),
            memory.as_ptr(),
            memory.len().fit::<u32>(),
            width.low::<u32>(),
            height.low::<u32>(),
            tile.0,
            tile.1,
            mode,
        )
    }
}

pub(crate) fn gpu_collect(launch: u32, out: &mut [u32]) -> u32 {
    // SAFETY: the host writes at most `out.len()` words.
    unsafe { moddil_host_gpu_collect(launch, out.as_mut_ptr(), out.len().fit::<u32>()) }
}

pub(crate) fn gpu_release(launch: u32) {
    // SAFETY: the host's function takes a number.
    unsafe { moddil_host_gpu_release(launch) }
}

pub(crate) fn gpu_trap_tile(launch: u32) -> i32 {
    // SAFETY: the host's function takes and gives numbers.
    unsafe { moddil_host_gpu_trap_tile(launch) }
}

pub(crate) fn gpu_show(pixels: &[u32], width: i64, height: i64) {
    // SAFETY: the pixels live across the call; the host only reads them.
    unsafe {
        moddil_host_gpu_show(
            pixels.as_ptr(),
            pixels.len().fit::<u32>(),
            width.low::<u32>(),
            height.low::<u32>(),
        );
    }
}

pub(crate) fn gpu_frame(out: &mut [i64; 8]) {
    // SAFETY: the host writes 8 words.
    unsafe { moddil_host_gpu_frame(out.as_mut_ptr()) }
}

pub(crate) fn web_crypto(op: i64, a: &[u8], b: &[u8], c: &[u8], out: &mut [u8]) -> i64 {
    // SAFETY: each buffer lives across the call, and the host writes at most `out.len()`
    // bytes.
    let n = unsafe {
        moddil_host_web_crypto(
            op.low::<u32>(),
            a.as_ptr(),
            a.len().fit::<u32>(),
            b.as_ptr(),
            b.len().fit::<u32>(),
            c.as_ptr(),
            c.len().fit::<u32>(),
            out.as_mut_ptr(),
            out.len().fit::<u32>(),
        )
    };
    i64::from(n)
}
