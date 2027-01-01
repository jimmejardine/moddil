//! A call that waits for the OS, ended by `CancelSynchronousIo` of its thread and by the event
//! of its calls ([`crate::interrupt`]).

#![allow(unsafe_code)]

use std::cell::Cell;
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::Foundation::{CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
use windows_sys::Win32::System::IO::CancelSynchronousIo;
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentThread, ResetEvent, SetEvent,
};

thread_local! {
    /// The event of this thread's call, while it is in one.
    static CALL: Cell<Option<HANDLE>> = const { Cell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// Where this thread's call says that it waits.
    static WAITED: std::cell::RefCell<Option<Arc<AtomicBool>>> =
        const { std::cell::RefCell::new(None) };
}

/// Whether `e` is what the OS says of a call it ended undone.
pub(crate) fn ended(e: &std::io::Error) -> bool {
    e.raw_os_error() == Some(super::overlapped::ABORTED)
        || e.kind() == std::io::ErrorKind::Interrupted
}

/// The event of this thread's call, which is set when the call is asked to end: for a wait of
/// this crate's own to wait on too.
pub(super) fn event() -> Option<HANDLE> {
    CALL.get()
}

/// This thread's call waits for I/O that is pending, which a test waits to be told
/// ([`Thread::waited`]).
#[cfg(test)]
pub(super) fn waits() {
    WAITED.with_borrow(|w| {
        if let Some(w) = w {
            w.store(true, Ordering::SeqCst);
        }
    });
}

/// A thread, as another interrupts it.
pub(crate) struct Thread {
    own: Arc<Owned>,
    /// Whether it has waited in this call for I/O that was pending.
    #[cfg(test)]
    waited: Arc<AtomicBool>,
}

/// A thread's own handle to itself and its event, closed with the thread and the last call
/// that names them.
struct Owned {
    thread: HANDLE,
    event: HANDLE,
}

// SAFETY: handles are numbers any thread may use.
unsafe impl Send for Owned {}
// SAFETY: as above.
unsafe impl Sync for Owned {}
// SAFETY: as above.
unsafe impl Send for Thread {}
// SAFETY: as above.
unsafe impl Sync for Thread {}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the handles are this value's own.
        unsafe {
            CloseHandle(self.thread);
            CloseHandle(self.event);
        }
    }
}

impl Thread {
    /// This thread.
    pub(crate) fn current() -> Thread {
        thread_local! {
            static OWN: Arc<Owned> = {
                let mut thread = std::ptr::null_mut();
                // SAFETY: a handle of this thread's to itself, which other threads can use,
                // and a manual-reset event with no name.
                unsafe {
                    let me = GetCurrentProcess();
                    DuplicateHandle(
                        me,
                        GetCurrentThread(),
                        me,
                        &raw mut thread,
                        0,
                        0,
                        DUPLICATE_SAME_ACCESS,
                    );
                    let event = CreateEventW(std::ptr::null(), 1, 0, std::ptr::null());
                    Arc::new(Owned { thread, event })
                }
            };
        }
        Thread {
            own: OWN.with(Arc::clone),
            #[cfg(test)]
            waited: Arc::default(),
        }
    }

    /// This thread, which it is, begins a call. Its event is as no call has set it: what an
    /// earlier call of the thread's left set, none of which sets it now, each having ended.
    pub(crate) fn enter(&self) {
        // SAFETY: the thread's own event.
        unsafe {
            ResetEvent(self.own.event);
        }
        CALL.set(Some(self.own.event));
        #[cfg(test)]
        WAITED.set(Some(self.waited.clone()));
    }

    /// And its call has ended.
    pub(crate) fn leave(&self) {
        CALL.set(None);
        #[cfg(test)]
        WAITED.set(None);
    }

    /// Whether it has waited in this call for I/O that was pending.
    #[cfg(test)]
    pub(crate) fn waited(&self) -> bool {
        self.waited.load(Ordering::SeqCst)
    }

    /// Has the OS end what the thread, which is in a call, waits in.
    pub(crate) fn interrupt(&self) {
        // SAFETY: the thread's handle and event live as long as this names them. A thread
        // with no call to the OS under way is told nothing.
        unsafe {
            SetEvent(self.own.event);
            CancelSynchronousIo(self.own.thread);
        }
    }
}
