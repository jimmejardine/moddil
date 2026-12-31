//! The scheduler (`task.sched.1`): `moddil-sched`'s, the MIR interpreter's too, with values as
//! their bytes, traps as [`Trapped`], and drop glue for the values nobody takes.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::Trapped;
use crate::baton::DropFn;

pub(crate) use moddil_sched::{Op, OsSource, Wait};

/// The scheduler of a run.
pub(crate) type Scheduler = moddil_sched::Scheduler<Bytes, Trapped, DropFn, RunOs>;
/// How a task ended.
pub(crate) type Outcome = moddil_sched::Outcome<Bytes>;
/// Why a scope failed.
pub(crate) type Failure = moddil_sched::Failure<Bytes, Trapped>;

/// A value, as its bytes.
pub(crate) type Bytes = Vec<u8>;

/// The OS of a run, under a lock of its own (`crate::run::Ctx::os`).
pub(crate) type SharedOs = Arc<Mutex<crate::os::Os>>;

/// The OS of a run of `main`, natively or the host's in WebAssembly, and when the run began: the
/// scheduler's, to poll, and the run's, for its tasks' calls.
pub(crate) struct RunOs {
    os: SharedOs,
    start: crate::os::Start,
}

impl RunOs {
    pub(crate) fn new(args: Vec<String>) -> RunOs {
        RunOs {
            os: Arc::new(Mutex::new(crate::os::Os::new(args))),
            start: crate::os::Start::now(),
        }
    }

    /// The OS, for the run's tasks' calls.
    pub(crate) fn shared(&self) -> SharedOs {
        self.os.clone()
    }

    /// The run's sockets, for its threads to use without the OS's lock.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn net(&self) -> crate::os::Net {
        self.os().net()
    }

    fn os(&self) -> MutexGuard<'_, crate::os::Os> {
        self.os.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl moddil_sched::Host for RunOs {
    fn watch(&mut self, id: usize) {
        self.os().watch(id);
    }

    fn watch_signals(&mut self) {
        self.os().watch_signals();
    }

    fn waiting(&self) -> bool {
        self.os().waiting()
    }

    // Under the deterministic runtime this may wait, with the OS locked: only when no task can
    // run, so none would call it.
    fn poll(&mut self, wait: Option<std::time::Duration>) -> Vec<moddil_sched::Event> {
        self.os().poll(wait)
    }

    fn elapsed(&self) -> i64 {
        self.start.elapsed()
    }

    fn waits(&mut self, id: usize) {
        self.os().waits(id);
    }

    fn brought(&mut self, id: usize) {
        self.os().brought(id);
    }
}
