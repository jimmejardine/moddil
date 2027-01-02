use std::cell::Cell;

use super::*;

thread_local! {
    static SEEN: Cell<u32> = const { Cell::new(0) };
}

fn seen(_: *const (), _: usize, site: u32, _: *const u8) {
    SEEN.with(|s| s.set(site));
}

#[test]
fn records_and_takes() {
    set_observer(Some((seen, std::ptr::null())));
    observe(7, std::ptr::null());
    set_observer(None);
    assert_eq!(SEEN.with(Cell::get), 7);
    take();
    trap_tracked(3);
    trap(4);
    let r = take();
    assert_eq!(
        r.trap,
        Some(Trapped {
            site: 3,
            task: 0,
            tracked: true,
            stack: Vec::new(),
            note: None,
        })
    );
    assert_eq!(take(), Record::default());
    // A trap in a kernel instance names its tile (`gpu.trap.2`); the next is in none.
    gpu_instance(8, 16);
    trap(5);
    let r = take();
    let note = "in the kernel instance of the tile at (8, 16)";
    assert_eq!(r.trap.and_then(|t| t.note).as_deref(), Some(note));
    assert_eq!(r.waits.as_deref(), Some(note));
    trap(6);
    let r = take();
    assert_eq!(r.trap.map(|t| (t.site, t.note)), Some((6, None)));
    assert_eq!(r.waits, None);
    // An instance that ended is no longer where a trap is.
    gpu_instance(0, 0);
    gpu_instance_end();
    trap(7);
    assert_eq!(take().waits, None);
    assert_eq!(fmod(7.5, 2.0), 1.5);
    assert_eq!(float_fn(moddil_num::MathFn::Sqrt.number(), 9.0, 0.0), 3.0);
}

#[test]
fn a_call_too_deep_is_a_trap_at_the_call() {
    take();
    assert_eq!(too_deep(9, 0), 1);
    assert_eq!(take().trap.map(|t| (t.site, t.tracked)), Some((9, false)));
}

/// A call whose depth is not below the limit word asks the runtime which it is: below
/// [`MAX_DEPTH`], the word was lowered to ask for a safe point, and the call is made; at
/// it, the call is too deep.
#[test]
#[allow(unsafe_code)]
fn a_call_at_the_limit_gives_way_or_is_too_deep() {
    take();
    let block = frames::frames().cast::<u32>();
    assert_eq!(at_limit(9, 0), 0);
    assert_eq!(take(), Record::default());
    // SAFETY: the thread's block, whose first word is the depth.
    unsafe { block.write(MAX_DEPTH - 1) };
    assert_eq!(at_limit(9, 0), 1);
    // SAFETY: as above.
    unsafe { block.write(0) };
    assert_eq!(take().trap.map(|t| (t.site, t.tracked)), Some((9, false)));
}

#[test]
fn a_run_after_a_parallel_one_is_not_parallel() {
    begin_run();
    set_workers(Some(2));
    assert_eq!(run::parallel(), 1);
    end_run();
    begin_run();
    assert_eq!(run::parallel(), 0);
    end_run();
}

/// The word compiled code reads the running task's number from is the process's: once two runs
/// are under way at once, as `moddil test`'s are, it holds no task's, or a task of one would be
/// given the number of the other's.
#[test]
fn two_runs_at_once_do_not_share_the_word_of_the_running_task() {
    use std::sync::atomic::Ordering::Relaxed;
    begin_run();
    std::thread::spawn(|| {
        begin_run();
        assert_eq!(run::RUNNING.load(Relaxed), NO_TASK);
        end_run();
    })
    .join()
    .expect("the other run");
    // And it stays so, whatever task runs next.
    run::running(5);
    assert_eq!(run::RUNNING.load(Relaxed), NO_TASK);
    end_run();
}

#[test]
fn a_run_may_give_its_cores() {
    begin_run();
    set_cores(3);
    set_workers(None);
    assert_eq!(run::with(|s| s.turns.slots()), 3);
    end_run();
    begin_run();
    set_workers(Some(5));
    assert_eq!(run::with(|s| s.turns.slots()), 5);
    end_run();
}

#[allow(unsafe_code)]
extern "C" fn sender(captures: *mut u8, _: u64, _: *mut u8, _: *mut u8) -> i8 {
    // SAFETY: the captures are the channel's number.
    let c = unsafe { *captures.cast::<u64>() };
    let v = 41u64;
    let status = send(c, (&raw const v).cast(), 8, None, 0, 0);
    drop_sender(c);
    status.cast_signed()
}

#[test]
#[allow(unsafe_code)]
fn tasks_take_turns() {
    begin_run();
    let s = scope_open(0, -1);
    let c = channel(0);
    let captures = alloc(8, 8);
    // SAFETY: room for the channel's number.
    unsafe { *captures.cast::<u64>() = c };
    let spec = TaskSpec {
        code: sender,
        captures,
        size: 8,
        align: 8,
        arg: 0,
        out: 0,
        err: 0,
        drop: None,
        err_drop: None,
        err_vtables: std::ptr::null(),
    };
    // SAFETY: `spec` is a task to start.
    let t = unsafe { spawn(s, &raw const spec, -1) };
    let mut got = 0u64;
    // The sender runs once this task waits; a rendezvous, so it waits for the value to go.
    assert_eq!(recv(c, (&raw mut got).cast(), 0, 0), 0);
    assert_eq!(got, 41);
    assert_eq!(join(t, std::ptr::null_mut(), std::ptr::null_mut(), 0, 0), 0);
    // Its sender is gone: `None`.
    assert_eq!(recv(c, (&raw mut got).cast(), 0, 0), 5);
    end_run();
    assert_eq!(live(), 0);
}

#[test]
fn allocations_are_counted() {
    let before = live();
    let p = alloc(16, 8);
    #[allow(unsafe_code)]
    // SAFETY: each pointer is freed once, with the size it was given for.
    unsafe {
        let q = realloc(p, 16, 32, 8);
        assert_eq!(live(), before + 1);
        free(q, 32, 8);
        let z = alloc(0, 8);
        free(z, 0, 8);
    }
    assert_eq!(live(), before);
}

#[test]
fn text_helpers() {
    let s = "naïve";
    assert_eq!(char_at_byte(s.as_ptr(), s.len() as u64, 2), u32::from('ï'));
    assert_eq!(char_at_byte(s.as_ptr(), s.len() as u64, 3), 0x11_0000);
    assert_eq!(is_between(s.as_ptr(), s.len() as u64, 0, 3), 0);
    assert_eq!(str_cmp("a".as_ptr(), 1, "b".as_ptr(), 1), -1);
}

#[test]
#[allow(unsafe_code)]
fn a_const_whose_computing_traps_is_left_for_the_next_reader() {
    let mut state = 0u8;
    // SAFETY: `state` lives through the test and is used only through these calls.
    unsafe {
        assert_eq!(static_begin(&mut state), 1, "this task computes it");
        // It traps: the value is not computed, and nothing waits for it.
        run::abandon_statics();
        assert_eq!(state, 0);
        assert_eq!(static_begin(&mut state), 1, "the next reader computes it");
        static_end(&mut state);
        assert_eq!(state, 2);
        assert_eq!(static_begin(&mut state), 0, "computed: read as it is");
    }
}

/// A float function's number and its name each give it back, and its two widths agree where the
/// result is exact.
#[test]
fn a_float_functions_number_and_name_give_it_back() {
    use moddil_num::MathFn;
    for (k, &f) in MathFn::ALL.iter().enumerate() {
        assert_eq!(f.number() as usize, k);
        assert_eq!(MathFn::of(f.number()), f);
        assert_eq!(MathFn::named(f.name()), Some(f));
    }
    assert_eq!(MathFn::named("to_bits"), None);
    assert_eq!(MathFn::Powf.of_f64(2.0, 10.0), 1024.0);
    assert_eq!(MathFn::Powf.of_f32(2.0, 10.0), 1024.0);
}
