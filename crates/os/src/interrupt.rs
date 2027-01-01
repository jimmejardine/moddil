//! A call that waits for the OS on its own thread (a file function done where its task is, or
//! on a thread of a runtime's blocking executor), ended from another thread.
//!
//! The thread marks the call ([`begin`]) and what it gets ([`Call::interrupter`]) is given to
//! whoever may end it. [`Interrupter::interrupt`] then has the OS end what the thread waits in,
//! where the OS can:
//!
//! - On Unix, a signal to the thread (`SIGURG`, which nothing else here uses and which does
//!   nothing by default), handled by a function that does nothing and does not restart the
//!   call: a call that waits (a read of a pipe, the opening of a FIFO) fails with `EINTR`.
//! - On Windows, `CancelSynchronousIo` of the thread, which fails what it waits in with
//!   `ERROR_OPERATION_ABORTED`; and the call's event is set, which a read or a write of a file
//!   opened for overlapped I/O waits on beside its own (`crate::sys`), to cancel it
//!   (`CancelIoEx`).
//!
//! Either reaches only a thread that is waiting in the OS at that moment, so the asking is
//! repeated, a few milliseconds apart, until the call has ended ([`Call`] dropped, or
//! [`finish`]): one that had not yet begun to wait is ended once it does. Nothing is sent to
//! a thread whose call has ended: the ending and each sending are under one lock.
//!
//! The functions of this crate ask [`asked`] where the OS says a call was interrupted: if it
//! was, they give [`CANCELLED`](crate::files::CANCELLED) and do not ask again. So what the OS
//! did is what the function says: a call the OS had done gives its result, and one it ended
//! gives `CANCELLED`, with nothing done (or, for a write, the first bytes of it written).
//! A call the OS does not end this way (a file on a disk, mostly) ends when it is done.

use moddil_sched::Held as _;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use crate::sys::interrupt::Thread;

/// A call under way, shared by its thread and whoever may end it.
struct Inner {
    /// Whether it has been asked to end.
    asked: AtomicBool,
    /// Whether it has ended: nothing is sent to its thread from then on.
    ended: Mutex<bool>,
    thread: Thread,
}

impl Inner {
    /// Has the OS end what the thread waits in, if the call has not ended: whether it has not.
    fn send(&self) -> bool {
        let ended = self.ended.lock().held();
        if !*ended {
            self.thread.interrupt();
        }
        !*ended
    }

    fn end(&self) {
        *self.ended.lock().held() = true;
    }
}

thread_local! {
    /// This thread's call, while it is in one.
    static CURRENT: RefCell<Option<Arc<Inner>>> = const { RefCell::new(None) };
}

/// This thread's call that waits for the OS, from [`begin`] until it is dropped.
pub struct Call(Arc<Inner>);

/// Marks a call of this thread's that waits for the OS, until what it gives is dropped. A
/// call begun inside another is the other's: what this gives then ends nothing.
#[must_use]
pub fn begin() -> Call {
    let inner = Arc::new(Inner {
        asked: AtomicBool::new(false),
        ended: Mutex::new(false),
        thread: Thread::current(),
    });
    CURRENT.with(|c| {
        let mut c = c.borrow_mut();
        if c.is_none() {
            inner.thread.enter();
            *c = Some(inner.clone());
        } else {
            inner.end();
        }
    });
    Call(inner)
}

impl Call {
    /// What ends the call, from any thread.
    #[must_use]
    pub fn interrupter(&self) -> Interrupter {
        Interrupter(self.0.clone())
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        self.0.end();
        CURRENT.with(|c| {
            let mut c = c.borrow_mut();
            if c.as_ref().is_some_and(|i| Arc::ptr_eq(i, &self.0)) {
                *c = None;
                self.0.thread.leave();
            }
        });
    }
}

/// Whether this thread's call has been asked to end: what the OS says was interrupted is then
/// [`CANCELLED`](crate::files::CANCELLED), and is not asked for again.
#[must_use]
pub fn asked() -> bool {
    CURRENT.with(|c| {
        c.borrow()
            .as_ref()
            .is_some_and(|i| i.asked.load(Ordering::SeqCst))
    })
}

/// This thread's call has done what cannot be undone (a file is opened, or made): it is not
/// ended from here on, and what it goes on to ask the OS is done.
pub fn finish() {
    CURRENT.with(|c| {
        if let Some(i) = c.borrow().as_ref() {
            i.end();
        }
    });
}

/// What ends a [`Call`].
#[derive(Clone)]
pub struct Interrupter(Arc<Inner>);

impl Interrupter {
    /// Whether the call's thread has waited for I/O that was pending.
    #[cfg(all(test, windows))]
    pub(crate) fn waits(&self) -> bool {
        self.0.thread.waited()
    }

    /// Asks the OS to end what the call's thread waits in, now and until the call has ended.
    /// It waits for nothing: it may be called with a lock held.
    pub fn interrupt(&self) {
        if self.0.asked.swap(true, Ordering::SeqCst) {
            return;
        }
        if self.0.send() {
            again().add(self.0.clone());
        }
    }
}

/// The calls asked to end that have not ended, which a thread asks the OS of again.
struct Again {
    calls: Mutex<Vec<Arc<Inner>>>,
    some: Condvar,
}

/// How long between two askings of the OS to end a call: a thread that was not yet waiting at
/// the first is by the next.
const EVERY: Duration = Duration::from_millis(2);
/// And at most, for a call the OS does not end: each asking doubles the time to the next.
const AT_MOST: Duration = Duration::from_millis(64);

fn again() -> &'static Again {
    static AGAIN: OnceLock<&'static Again> = OnceLock::new();
    AGAIN.get_or_init(|| {
        let again: &'static Again = Box::leak(Box::new(Again {
            calls: Mutex::new(Vec::new()),
            some: Condvar::new(),
        }));
        let started = std::thread::Builder::new()
            .name("moddil-interrupt".to_string())
            .spawn(move || again.run());
        // Without the thread a call is asked to end once: as before there was one.
        drop(started);
        again
    })
}

impl Again {
    fn add(&self, call: Arc<Inner>) {
        self.calls.lock().held().push(call);
        self.some.notify_one();
    }

    fn run(&self) {
        let mut every = EVERY;
        loop {
            let mut calls = self.calls.lock().held();
            while calls.is_empty() {
                every = EVERY;
                calls = self.some.wait(calls).held();
            }
            drop(calls);
            std::thread::sleep(every);
            every = (every * 2).min(AT_MOST);
            let mut calls = self.calls.lock().held();
            calls.retain(|c| c.send());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{asked, begin, finish};

    /// A call asked to end says so to its own thread only, until it ends; one begun inside
    /// it ends nothing.
    #[test]
    fn a_call_asked_to_end_says_so_until_it_ends() {
        assert!(!asked());
        let call = begin();
        let inner = begin();
        inner.interrupter().interrupt();
        assert!(!asked());
        drop(inner);
        let i = call.interrupter();
        let other = i.clone();
        std::thread::spawn(move || {
            other.interrupt();
            assert!(!asked());
        })
        .join()
        .expect("joined");
        assert!(asked());
        finish();
        assert!(asked());
        drop(call);
        assert!(!asked());
        // Nothing is sent once it has ended.
        i.interrupt();
        let _again = begin();
        assert!(!asked());
    }
}
