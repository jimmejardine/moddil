//! The locks, atomics and threads of the runtime's protocols between threads: `std`'s, or, built
//! with `--cfg moddil_loom` or `--cfg moddil_shuttle`, `loom`'s or `shuttle`'s, which check a
//! protocol in every order its threads may run in, or in many random ones (`ci.py loom`). Each
//! protocol's models are its module's `model` tests.

#[cfg(moddil_loom)]
pub(crate) use loom::{
    sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicUsize},
    sync::{Arc, Mutex},
    thread,
};
#[cfg(moddil_shuttle)]
pub(crate) use shuttle::{
    sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicUsize},
    sync::{Arc, Mutex},
    thread,
};
// Some are used only by the models.
#[cfg(not(any(moddil_loom, moddil_shuttle)))]
#[allow(unused_imports)]
pub(crate) use std::{
    sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicUsize},
    sync::{Arc, Mutex},
    thread,
};

/// Runs `f` under the checker the runtime is built with: in every order its threads may run in
/// (`loom`, its preemptions bounded by `bound`), or in many random ones (`shuttle`).
#[cfg(all(test, any(moddil_loom, moddil_shuttle)))]
pub(crate) fn check(bound: usize, f: impl Fn() + Send + Sync + 'static) {
    #[cfg(moddil_loom)]
    {
        let mut model = loom::model::Builder::new();
        model.preemption_bound = Some(bound);
        model.check(f);
    }
    #[cfg(moddil_shuttle)]
    {
        let _ = bound;
        shuttle::check_random(f, 10_000);
    }
}
