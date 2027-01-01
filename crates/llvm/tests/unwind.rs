//! The runtime's unwinder on code LLVM made (`moddil_rt::landing`), with the table
//! [`moddil_llvm::eh`] makes of its object: the fixtures of `tests/eh/frames.ll`, which
//! `build.rs` compiles where a `clang` is installed.

#![allow(unsafe_code)]

/// The reading of the fixtures' objects, in this test's program since the fixtures are linked
/// into every test of the crate's.
#[path = "eh/frames.rs"]
mod frames;

/// Where there are no fixtures, the tests say so and pass.
#[cfg(not(llvm_fixtures))]
#[test]
fn skipped_without_clang() {
    eprintln!(
        "skipped: no fixtures (a clang in MODDIL_LLVM_DIR, or MODDIL_LLVM_FIXTURES), or not x86-64"
    );
}

#[cfg(llvm_fixtures)]
mod fixtures {
    use std::cell::RefCell;
    use std::sync::Once;

    use moddil_rt::unwind::{ABORT, UNWIND};

    unsafe extern "C" {
        /// The table of the fixtures' frames.
        static fx_frames: u8;
        /// Calls `fx_outer`, which calls `fx_cleans`, which calls `fx_through`, which calls
        /// `fx_throw`: the sum the three compute, or, if `status` is not 0, the exception
        /// caught (its status, and 256 for a pad that catches), negated.
        fn fx_catch(a: i64, d: f64, status: u8) -> i64;
    }

    thread_local! {
        static NOTES: RefCell<Vec<i64>> = const { RefCell::new(Vec::new()) };
    }

    /// What a cleanup saw.
    #[unsafe(no_mangle)]
    extern "C" fn fx_note(n: i64) {
        NOTES.with(|notes| notes.borrow_mut().push(n));
    }

    /// One more than `n`, having used every callee-saved register for something else.
    #[unsafe(no_mangle)]
    #[inline(never)]
    extern "C" fn fx_opaque(n: i64) -> i64 {
        let mut scratch = [0u64; 24];
        for (k, s) in scratch.iter_mut().enumerate() {
            *s = std::hint::black_box(n.cast_unsigned()).wrapping_mul(k as u64 + 3);
        }
        std::hint::black_box(&mut scratch);
        n + 1
    }

    /// Throws, where a fixture has nothing to throw (`status` 0 returns).
    #[unsafe(no_mangle)]
    extern "C" fn moddil_personality() -> i32 {
        unreachable!("the runtime finds the landing pads itself")
    }

    fn registered() {
        static ONCE: Once = Once::new();
        // SAFETY: the table is the fixtures', which are linked into this program.
        ONCE.call_once(|| unsafe { moddil_rt::landing::register_frames(&raw const fx_frames) });
    }

    /// The fixtures called with `status`: what `fx_catch` gave, and what the cleanups saw.
    fn thrown(status: u8) -> (i64, Vec<i64>) {
        registered();
        NOTES.with(|notes| notes.borrow_mut().clear());
        // SAFETY: the fixtures' frames are registered, and `fx_catch` catches.
        let r = unsafe { fx_catch(10, 2.5, status) };
        (r, NOTES.with(|notes| notes.borrow().clone()))
    }

    /// The fixtures' own throw is `moddil_rt_raise` with a status that is not 0; with 0 the
    /// thrower's call is of the runtime's all the same, so this test's program has its own.
    #[test]
    fn unwinding_runs_each_cleanup_with_its_frames_values_and_is_caught() {
        let (r, notes) = thrown(UNWIND);
        // `fx_cleans` kept 11, 12 and 12 (`fx_opaque` of 10, of 11 and of 11), `fx_outer` 11
        // and 2.5: innermost first. The pad that catches is given the status, and that it
        // catches.
        assert_eq!(notes, [11, 12, 12, 1011, 2]);
        assert_eq!(r, -(i64::from(UNWIND) | 1 << 8));
    }

    #[test]
    fn a_trap_that_ends_the_run_runs_no_cleanup_and_is_caught() {
        let (r, notes) = thrown(ABORT);
        assert_eq!(notes, Vec::<i64>::new());
        assert_eq!(r, -(i64::from(ABORT) | 1 << 8));
    }

    /// On a stack of its own, as a task's code runs (the runtime's tasks are `corosensei`'s
    /// coroutines): the walk reads nothing but the frames.
    #[test]
    fn unwinding_on_a_tasks_stack() {
        let mut task =
            corosensei::Coroutine::new(|_: &corosensei::Yielder<u8, ()>, status| thrown(status));
        let corosensei::CoroutineResult::Return((r, notes)) = task.resume(UNWIND) else {
            panic!("the task suspended");
        };
        assert_eq!(notes, [11, 12, 12, 1011, 2]);
        assert_eq!(r, -(i64::from(UNWIND) | 1 << 8));
    }
}
