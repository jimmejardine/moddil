//! The OS a run of `main` has (`os.1`), natively: `moddil-host`'s, whose events the scheduler puts
//! into channels. Its sockets are [`super::net`]'s.

use moddil_cast::Fit;
use moddil_sched::Event;

use super::net::Net;

/// The OS: `moddil-host`'s.
pub(crate) struct Os(moddil_host::Os);

impl Os {
    pub(crate) fn new(args: Vec<String>) -> Os {
        Os(moddil_host::Os::new(args))
    }

    pub(crate) fn arg_count(&self) -> usize {
        self.0.args().len()
    }

    pub(crate) fn arg(&self, i: usize) -> Vec<u8> {
        self.0
            .args()
            .get(i)
            .map(|a| a.as_bytes().to_vec())
            .unwrap_or_default()
    }

    pub(crate) fn env(&self, name: &str) -> Option<Vec<u8>> {
        self.0.env(name).map(String::into_bytes)
    }

    pub(crate) fn listen(&mut self, port: u16) -> i64 {
        self.0.listen(port).map_or(-1, |h| h.fit::<i64>())
    }

    /// The terminal (`os.term.1`): its connection, its size, and raw mode.
    pub(crate) fn terminal(&mut self) -> i64 {
        self.0.terminal().map_or(-1, |h| h.fit::<i64>())
    }

    /// Standard input (`os.stdio.3`): its connection.
    pub(crate) fn stdin(&mut self) -> i64 {
        self.0.stdin().map_or(-1, |h| h.fit::<i64>())
    }

    #[allow(clippy::unused_self)]
    pub(crate) fn term_size(&self) -> i64 {
        moddil_host::term::size()
    }

    #[allow(clippy::unused_self)]
    pub(crate) fn term_raw(&self, on: bool) -> i64 {
        if moddil_host::term::raw(on) { 0 } else { -1 }
    }

    /// The file system (`os.file.1`): `moddil-host`'s table of the files open and the roots
    /// named, which [`crate::files`] takes what it needs from, to do each operation without
    /// the OS's lock.
    pub(crate) fn files(&mut self) -> &mut moddil_host::files::Files {
        self.0.files()
    }

    pub(crate) fn watch(&mut self, id: usize) {
        self.0.watch(id);
    }

    pub(crate) fn waits(&self, id: usize) {
        self.0.waits(id);
    }

    pub(crate) fn brought(&self, id: usize) {
        self.0.brought(id);
    }

    pub(crate) fn watch_signals(&mut self) {
        self.0.watch_signals();
    }

    pub(crate) fn waiting(&self) -> bool {
        self.0.waiting()
    }

    /// The run's sockets, for its threads to use without the OS's lock.
    pub(crate) fn net(&self) -> Net {
        Net(self.0.net().clone())
    }

    pub(crate) fn poll(&mut self, wait: Option<std::time::Duration>) -> Vec<Event> {
        events(self.0.poll(wait))
    }
}

/// `moddil-host`'s events, as the scheduler's.
pub(super) fn events(events: Vec<moddil_host::Event>) -> Vec<Event> {
    events
        .into_iter()
        .map(|e| match e {
            moddil_host::Event::Accepted(l, c) => Event::Accepted(l, c),
            moddil_host::Event::Data(c, n) => Event::Data(c, n),
            moddil_host::Event::Ended(c) => Event::Ended(c),
            moddil_host::Event::Signal(s) => Event::Signal(s),
            moddil_host::Event::Room(c) => Event::Room(c),
        })
        .collect()
}

/// When the run began, for the wall clock.
pub(crate) struct Start(std::time::Instant);

impl Start {
    pub(crate) fn now() -> Start {
        Start(std::time::Instant::now())
    }

    /// Nanoseconds since the run began.
    pub(crate) fn elapsed(&self) -> i64 {
        i64::try_from(self.0.elapsed().as_nanos()).unwrap_or(i64::MAX)
    }
}

pub(crate) fn random() -> i64 {
    moddil_host::random()
}

pub(crate) fn wall_clock() -> i64 {
    moddil_host::wall_clock()
}

/// No GPU natively yet (`gpu.1`): no launch starts.
pub(crate) fn gpu_start(
    _: &str,
    _: &[u8],
    _: &[crate::gpu_calls::Bytes],
    _: i64,
    _: i64,
    _: (u32, u32),
    _: u32,
) -> u32 {
    0
}

/// No launch started, so none read pixels back.
pub(crate) fn gpu_collect(_: u32, _: &mut [u32]) -> u32 {
    0
}

/// No launch started, so none is given up.
pub(crate) fn gpu_release(_: u32) {}

/// No launch started, so none trapped in a tile.
pub(crate) fn gpu_trap_tile(_: u32) -> i32 {
    -1
}

/// No page natively: nothing is shown (`gpu.1`).
pub(crate) fn gpu_show(_: &[u32], _: i64, _: i64) {}

/// No Web Crypto natively (`os.web.1`): native code uses aws-lc.
pub(crate) fn web_crypto(_: i64, _: &[u8], _: &[u8], _: &[u8], _: &mut [u8]) -> i64 {
    -2
}

/// No window natively: a frame asks to stop (`gpu.1`).
pub(crate) fn gpu_frame(out: &mut [i64; 8]) {
    *out = [0, 0, 0, 0, 0, 0, 0, 1];
}

pub(crate) fn write_stderr(text: &str) {
    moddil_host::write_stderr(text);
}

pub(crate) fn write_stdout(text: &str) {
    moddil_host::write_stdout(text);
}

pub(crate) fn flush_stdout() {
    moddil_host::flush_stdout();
}
