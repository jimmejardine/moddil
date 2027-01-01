//! A call that waits for the OS, ended by a signal to its thread ([`crate::interrupt`]).

#![allow(unsafe_code)]

/// Whether `e` is what the OS says of a call it ended undone.
pub(crate) fn ended(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::Interrupted
}

/// A thread, as another interrupts it.
pub(crate) struct Thread(libc::pthread_t);

// SAFETY: a thread's id is a number any thread may name it by; it names the thread while its
// call has not ended, which is as long as a signal is sent to it.
unsafe impl Send for Thread {}
// SAFETY: as above.
unsafe impl Sync for Thread {}

impl Thread {
    /// This thread.
    pub(crate) fn current() -> Thread {
        handled();
        // SAFETY: this thread's own id.
        Thread(unsafe { libc::pthread_self() })
    }

    /// This thread, which it is, begins a call: nothing is left of its calls before.
    pub(crate) fn enter(&self) {}

    /// And its call has ended.
    pub(crate) fn leave(&self) {}

    /// Has the OS end what the thread, which is in a call, waits in.
    pub(crate) fn interrupt(&self) {
        // SAFETY: the thread is in its call, so it lives; the signal's handler does nothing.
        unsafe {
            libc::pthread_kill(self.0, SIGNAL);
        }
    }
}

/// The signal that interrupts a thread's call.
const SIGNAL: libc::c_int = libc::SIGURG;

/// Has [`SIGNAL`] handled by a function that does nothing, without restarting the call it
/// interrupts: once a process.
fn handled() {
    extern "C" fn nothing(_: libc::c_int) {}
    static HANDLED: std::sync::Once = std::sync::Once::new();
    HANDLED.call_once(|| {
        // SAFETY: a handler that does nothing is safe in a signal; no `SA_RESTART`, so the
        // call it interrupts fails with `EINTR`.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = nothing as extern "C" fn(libc::c_int) as usize;
            libc::sigemptyset(&raw mut action.sa_mask);
            libc::sigaction(SIGNAL, &raw const action, std::ptr::null_mut());
        }
    });
}
