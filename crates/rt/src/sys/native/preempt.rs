//! The parallel runtime's preemption (`runtime.md`: a long CPU loop never yields): a thread sets
//! the word compiled code looks at ([`crate::run::ask`]) at the end of each slice, and a task that
//! finds it set, at its next loop back-edge or call, asks here whether its own slice is over. No
//! signal is sent.

use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::run::ask;

/// How long a task runs before it gives way to a ready one at a safe point, under the parallel
/// runtime. The preemption word is set for the last [`WINDOW`] of each slice: long enough for a
/// running loop to reach a back-edge, short enough that the checks it then makes cost little.
const SLICE: Duration = Duration::from_millis(10);
const WINDOW: Duration = Duration::from_micros(200);

/// Which window the word is set for: a task that has looked at its slice in this one does not
/// look again.
static WINDOWS: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// On a worker, when the running task was last resumed: its slice's start.
    static RESUMED: Cell<Option<Instant>> = const { Cell::new(None) };
    /// On a worker, the preemption window the running task last looked at its slice in.
    static LOOKED: Cell<usize> = const { Cell::new(usize::MAX) };
}

/// Starts, once a process, the thread that sets the preemption word.
pub(super) fn start() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        std::thread::Builder::new()
            .name("moddil-preempt".to_string())
            .spawn(|| {
                loop {
                    std::thread::sleep(SLICE - WINDOW);
                    WINDOWS.fetch_add(1, Ordering::Relaxed);
                    ask(true);
                    std::thread::sleep(WINDOW);
                    ask(false);
                }
            })
            .expect("the preempting thread");
    });
}

/// This worker resumes a task: its slice begins.
pub(super) fn resumed() {
    RESUMED.with(|r| r.set(Some(Instant::now())));
    LOOKED.with(|l| l.set(usize::MAX));
}

/// Whether the running task, on a worker, has run its slice since it was last resumed. It
/// looks once a preemption window, so its other checks in the window cost no clock.
#[inline(never)]
pub(super) fn slice_over() -> bool {
    let window = WINDOWS.load(Ordering::Relaxed);
    if LOOKED.with(|l| l.replace(window)) == window {
        return false;
    }
    RESUMED
        .with(Cell::get)
        .is_some_and(|at| at.elapsed() >= SLICE)
}
