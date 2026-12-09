//! `moddil-rt`: the runtime that native Moddil code calls into.
//!
//! JIT-compiled code is given the addresses of these functions.
//!
//! - A failed check calls [`trap`] (or, in `#[track_caller]` and the prelude's code,
//!   [`trap_tracked`]) with its site, then returns a "trapped" status that each caller passes on
//!   (the status-return ABI, `specs/compiler.md`).
//! - A test's `// =>` expression calls [`observe`] with its value's address, which hands it to
//!   the observer the host installed ([`set_observer`]) while the value is still there to read.
//! - Each call goes through [`enter`] and [`leave`], which keep the stack of call sites: so
//!   recursion without end traps as the interpreters' does, rather than overflowing the native
//!   stack, and a trap in tracked code can be reported where untracked code called it.
//! - Text and float functions the code needs and Cranelift has no instruction for.
//!
//! - Tasks, scopes and channels ([`run`]): each task is a thread, and one runs at a time.
//!
//! What they record is kept per run, shared by its threads, until the host [`take`]s it.

mod allocs;
mod baton;
#[cfg(not(target_arch = "wasm32"))]
mod executors;
pub mod half;
mod hash;
pub mod host;
pub mod num;
#[cfg(not(target_arch = "wasm32"))]
mod numa;
mod os;
#[cfg(not(target_arch = "wasm32"))]
mod reactor;
mod run;
mod sched;
pub mod sites;
#[cfg(not(target_arch = "wasm32"))]
mod sleepers;
mod turns;

#[cfg(target_arch = "wasm32")]
pub use baton::task;
pub use baton::{DropFn, TaskFn};
pub use hash::set_hash_seed;
pub use run::{
    TaskSpec, begin_run, channel, clone_sender, detach, drop_receiver, drop_sender, end_run, host,
    join, join_now, keep_text, last_trapped, park, recv, recv_now, scope_open, scope_run, select,
    send, send_now, set_host, set_os, set_seed, set_trap_text, set_workers, spawn, stop,
    stop_requested, task_id, timer, unpark, yield_now,
};
pub use run::{
    callback_trapped, export_begin, export_trapped, gpu_dispatch, gpu_frame, gpu_show, os_arg_copy,
    os_arg_count, os_arg_len, os_channel, os_close, os_connect, os_dir_list, os_file_close,
    os_file_open, os_file_path, os_file_read, os_file_rename, os_file_write, os_listen, os_random,
    os_send, os_take, os_wall_clock, os_web_crypto, os_write_stderr, trapped,
};

/// How many calls deep a run may go, the frame it starts in included: as the MIR interpreter's
/// limit (`moddil_interp::MAX_DEPTH`).
pub const MAX_DEPTH: u32 = 10_000;

/// A trap: its site, whether the code it happened in is tracked (so it is reported where
/// untracked code called it), and the call sites on the stack then, innermost last.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trapped {
    /// The site of the check that failed (or of the call too deep).
    pub site: u32,
    /// Whether the code it is in is tracked.
    pub tracked: bool,
    /// The call sites on the stack, innermost last.
    pub stack: Vec<u32>,
}

impl Trapped {
    /// The site to report the trap at, as the interpreters do: its own, or, in tracked code
    /// (`#[track_caller]`, the prelude's or derived code), the innermost call untracked code
    /// made, where `untracked_call` says which sites those are.
    pub fn reported_at(&self, untracked_call: impl Fn(u32) -> bool) -> u32 {
        if !self.tracked {
            return self.site;
        }
        self.stack
            .iter()
            .rev()
            .copied()
            .find(|&s| untracked_call(s))
            .unwrap_or(self.site)
    }
}

/// What a run recorded: the trap, if one happened.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Record {
    /// The trap, if one happened.
    pub trap: Option<Trapped>,
    /// The site of the last error raised (`fail`), which is where one that leaves the run was.
    pub failed: Option<u32>,
    /// The trace of the run's own task's error (`err.trace.1`): the sites where it was raised
    /// and passed on, in order, each with the text of the note after its `?`.
    pub trace: Vec<(u32, Option<String>)>,
    /// The errors suppressed with it (`err.suppressed.1`): each one's type (its id) and where its
    /// value is, kept until [`release`] so the host can show it.
    pub suppressed: Vec<(u32, usize)>,
}

/// What the host gives to see observed values: a function and the context it is called with,
/// with each observation's site and the address of its value.
pub type Observer = (fn(*mut (), u32, *const u8), *mut ());

/// Installs (or, with `None`, removes) the run's observer.
pub fn set_observer(o: Option<Observer>) {
    run::report(|r| r.observer = o);
}

/// Records that the check at `site` failed: the status the code returns, 1 (the run ends) or 3
/// (an isolated scope takes the trap, and the task unwinds).
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_trap")]
pub extern "C" fn trap(site: u32) -> u8 {
    run::abandon_statics();
    run::record_trap(site, false)
}

/// As [`trap`], in tracked code: `#[track_caller]`, the prelude's or derived code.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_trap_tracked")]
pub extern "C" fn trap_tracked(site: u32) -> u8 {
    run::abandon_statics();
    run::record_trap(site, true)
}

/// Records that the `fail` at `site` raised an error: the code then returns a failed status.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_fail_at")]
pub extern "C" fn fail_at(site: u32) {
    run::report(|r| r.failed = Some(site));
}

/// A step of the error the running task raises, at `site` (`err.trace.1`): `step` 0 passed on
/// by a `?`, 1 raised there (the trace begins again), 2 handled (the trace goes), 3 an
/// `errdefer` block begins (the trace is set aside), 4 it ends (the trace set aside is back).
/// The note after the `?` is the `n` bytes of text at `note`, copied (none if `note` is null).
///
/// # Safety
///
/// `note` is null, or points to `n` bytes of UTF-8.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_trace")]
pub unsafe extern "C" fn trace(site: u32, step: u8, note: *const u8, n: u64) {
    let note: Option<Box<str>> = (!note.is_null()).then(|| {
        // SAFETY: as the caller says.
        unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(note, n as usize)) }
            .into()
    });
    // What goes is dropped once the trace is no longer borrowed: dropping an error runs code.
    let gone = run::TRACE.with(|t| {
        let mut t = t.borrow_mut();
        match step {
            3 => {
                run::TRACES_ASIDE.with(|a| a.borrow_mut().push(std::mem::take(&mut *t)));
                None
            }
            4 => {
                let back = run::TRACES_ASIDE.with(|a| a.borrow_mut().pop())?;
                Some(std::mem::replace(&mut *t, back))
            }
            2 => Some(std::mem::take(&mut *t)),
            1 => {
                let old = std::mem::take(&mut *t);
                t.steps.push((site, note));
                Some(old)
            }
            _ => {
                t.steps.push((site, note));
                None
            }
        }
    });
    drop(gone);
}

/// The tagged error at `data` (`size` bytes aligned to `align`, which the runtime now owns) is
/// suppressed with the one the running task raises (`err.suppressed.1`): an `errdefer` block's
/// own. `glue` drops it; `table` holds its set's members' `Error` vtables.
///
/// # Safety
///
/// `data` is memory [`alloc`] gave, holding the error; `table` is such a table, or null.
#[cfg(not(target_arch = "wasm32"))]
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_suppressed")]
pub unsafe extern "C" fn suppressed(
    data: *mut u8,
    size: u64,
    align: u64,
    glue: Option<DropFn>,
    table: *const usize,
) {
    run::suppress(run::Kept::new(data, size, align, glue, table));
}

/// As native code's, its drop glue a slot of the program's table (0 for none).
///
/// # Safety
///
/// As native code's.
#[cfg(target_arch = "wasm32")]
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_suppressed")]
pub unsafe extern "C" fn suppressed(data: *mut u8, size: u64, align: u64, glue: u32, table: u32) {
    let glue = baton::drop_of(glue);
    run::suppress(run::Kept::new(
        data,
        size,
        align,
        glue,
        table as usize as *const usize,
    ));
}

/// `__catch_begin`: a `catch` arm begins, taking the suppressed errors of the error it catches
/// (`err.suppressed.1`).
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_catch_begin")]
pub extern "C" fn catch_begin() {
    let (taken, notes) = run::TRACE.with(|t| {
        let mut t = t.borrow_mut();
        let notes: Vec<Box<str>> = t.steps.iter().filter_map(|(_, n)| n.clone()).collect();
        (std::mem::take(&mut t.suppressed), notes)
    });
    run::CAUGHT.with(|c| c.borrow_mut().push(taken));
    run::CAUGHT_NOTES.with(|c| c.borrow_mut().push(notes));
}

/// `__catch_end`: the innermost `catch` arm is left, and its suppressed errors dropped.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_catch_end")]
pub extern "C" fn catch_end() {
    let gone = run::CAUGHT.with(|c| c.borrow_mut().pop());
    run::CAUGHT_NOTES.with(|c| c.borrow_mut().pop());
    drop(gone);
}

/// `__note_count`: how many notes the innermost `catch` arm's error's trace has, asked of the
/// error at `of`: none if it is one of the suppressed errors (`err.trace.1`).
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_note_count")]
pub extern "C" fn note_count(of: *const u8) -> u64 {
    let kept = run::CAUGHT.with(|c| {
        c.borrow()
            .iter()
            .flatten()
            .any(|k| k.value().cast_const() == of)
    });
    if kept {
        return 0;
    }
    run::CAUGHT_NOTES.with(|c| c.borrow().last().map_or(0, Vec::len) as u64)
}

/// `__note_at`: the innermost `catch` arm's error's note `i`, as a `&str` at `out` (its address
/// and length, each a pointer's width).
///
/// # Safety
///
/// `out` has room for two words; `i` is less than [`note_count`].
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_note_at")]
pub unsafe extern "C" fn note_at(i: u64, out: *mut usize) {
    let (p, n) = run::CAUGHT_NOTES.with(|c| {
        let c = c.borrow();
        let s = &c.last().expect("a `catch` arm")[i as usize];
        (s.as_ptr() as usize, s.len())
    });
    // SAFETY: as the caller says.
    unsafe {
        *out = p;
        *out.add(1) = n;
    }
}

/// `__suppressed_count`: how many errors are suppressed with the innermost `catch` arm's, asked
/// of the error at `of`: none if it is one of the suppressed errors itself.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_suppressed_count")]
pub extern "C" fn suppressed_count(of: *const u8) -> u64 {
    run::CAUGHT.with(|c| {
        let c = c.borrow();
        if c.iter().flatten().any(|k| k.value().cast_const() == of) {
            return 0;
        }
        c.last().map_or(0, Vec::len) as u64
    })
}

/// `__suppressed_at`: the innermost `catch` arm's suppressed error `i`, as a `&dyn Error` at
/// `out` (its value's address, and its vtable's), each word a pointer's width.
///
/// # Safety
///
/// `out` has room for two words; `i` is less than [`suppressed_count`].
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_suppressed_at")]
pub unsafe extern "C" fn suppressed_at(i: u64, out: *mut usize) {
    let (p, vt) = run::CAUGHT.with(|c| {
        let c = c.borrow();
        let k = &c.last().expect("a `catch` arm")[i as usize];
        (k.value() as usize, k.vtable())
    });
    // SAFETY: as the caller says.
    unsafe {
        *out = p;
        *out.add(1) = vt;
    }
}

/// Held while an `escape` tests and writes its function's slot, so that of tasks escaping at
/// once only the first writes it (`expr.escape.3`).
static ESCAPE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Takes the escape lock, waiting while another task holds it: it is held only for one test
/// and write.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_escape_lock")]
pub extern "C" fn escape_lock() {
    use std::sync::atomic::Ordering;
    while ESCAPE
        .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        std::hint::spin_loop();
    }
}

/// Gives the escape lock back.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_escape_unlock")]
pub extern "C" fn escape_unlock() {
    ESCAPE.store(false, std::sync::atomic::Ordering::Release);
}

/// Hands the value at `addr` of the observed expression at `site` to the observer, if there is
/// one.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_observe")]
pub extern "C" fn observe(site: u32, addr: *const u8) {
    if let Some((f, cx)) = run::report(|r| r.observer) {
        f(cx, site, addr);
    }
}

/// Before the call at `site`: 0 if it may go a frame deeper; if it may not, the status of the
/// stack overflow recorded as a trap at `site` (1, or 3 in an isolated scope). `tracked` says
/// whether the calling code is.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_enter")]
pub extern "C" fn enter(site: u32, tracked: u8) -> u8 {
    let full = run::STACK.with(|r| r.borrow().len() as u32 + 1 >= MAX_DEPTH);
    if full {
        return run::record_trap(site, tracked != 0);
    }
    run::STACK.with(|r| r.borrow_mut().push(site));
    // A call is a safe point too.
    if run::PREEMPT.load(std::sync::atomic::Ordering::Relaxed) != 0 {
        run::safe_point();
    }
    0
}

/// After a call returns, however it returns.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_leave")]
pub extern "C" fn leave() {
    run::STACK.with(|r| {
        r.borrow_mut().pop();
    });
}

/// `a % b` on `f64`s, as IEEE 754 and the interpreters compute it.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_fmod")]
pub extern "C" fn fmod(a: f64, b: f64) -> f64 {
    libm::fmod(a, b)
}

/// The low word of an `i128` operation native code leaves to the runtime ([`num::wide`]).
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_i128_lo")]
pub extern "C" fn i128_lo(op: u32, alo: u64, ahi: u64, blo: u64, bhi: u64) -> u64 {
    num::wide(op, alo, ahi, blo, bhi) as u64
}

/// Its high word.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_i128_hi")]
pub extern "C" fn i128_hi(op: u32, alo: u64, ahi: u64, blo: u64, bhi: u64) -> u64 {
    (num::wide(op, alo, ahi, blo, bhi) >> 64) as u64
}

/// `a % b` on `f32`s.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_fmodf")]
pub extern "C" fn fmodf(a: f32, b: f32) -> f32 {
    libm::fmodf(a, b)
}

/// The float functions, by number ([`FLOAT_FNS`]), on `f64`s.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_float_fn")]
pub extern "C" fn float_fn(which: u32, x: f64, y: f64) -> f64 {
    let name = FLOAT_FNS.get(which as usize).copied().unwrap_or("");
    num::float_f64(name, x, y).unwrap_or(f64::NAN)
}

/// The same on `f32`s, by `libm`'s `f32` functions, as the interpreters compute them.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_float_fn_f32")]
pub extern "C" fn float_fn_f32(which: u32, x: f32, y: f32) -> f32 {
    let name = FLOAT_FNS.get(which as usize).copied().unwrap_or("");
    num::float_f32(name, x, y).unwrap_or(f32::NAN)
}

/// The float functions [`float_fn`] computes, by number.
pub const FLOAT_FNS: &[&str] = &[
    "sqrt", "sin", "cos", "tan", "asin", "acos", "atan", "exp", "ln", "log2", "log10", "abs",
    "floor", "ceil", "trunc", "atan2", "powf", "min", "max",
];

/// The text at `ptr` (`len` bytes of UTF-8) as a `&str`.
///
/// The code only passes text it holds a borrow of.
fn text<'a>(ptr: *const u8, len: u64) -> &'a str {
    // The generated code passes the pointer and length of a `&str` it holds: live, UTF-8.
    #[allow(unsafe_code)]
    // SAFETY: as above.
    unsafe {
        std::str::from_utf8_unchecked(std::slice::from_raw_parts(ptr, len as usize))
    }
}

/// The character that starts at byte `at` of the text, or `0x11_0000` if none does.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_char_at_byte")]
pub extern "C" fn char_at_byte(ptr: *const u8, len: u64, at: i64) -> u32 {
    let s = text(ptr, len);
    usize::try_from(at)
        .ok()
        .and_then(|at| s.get(at..))
        .and_then(|rest| rest.chars().next())
        .map_or(0x11_0000, u32::from)
}

/// The bits of the float the text is nearest to, an `f32`'s if `f32` is not 0
/// (`num::float_bits`).
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_float_bits")]
pub extern "C" fn float_bits(ptr: *const u8, len: u64, f32: u8) -> u64 {
    num::float_bits(f32 != 0, text(ptr, len))
}

/// The bits of the 16-bit float the text is nearest to, rounded once: a `bf16`'s if `bf16` is
/// not 0, else an `f16`'s (`half::from_decimal`).
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_half_bits")]
pub extern "C" fn half_bits(ptr: *const u8, len: u64, bf16: u8) -> u32 {
    let h = if bf16 != 0 {
        half::Half::Bf16
    } else {
        half::Half::F16
    };
    u32::from(half::from_decimal(h, text(ptr, len)))
}

/// A 16-bit float (`f16` for `kind` 0, `bf16` for 1) with bits `bits` as the `f64` it is,
/// exactly: native code does their arithmetic on `f64`s (`half`).
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_half_to_f64")]
pub extern "C" fn half_to_f64(kind: u32, bits: u32) -> f64 {
    half::to_f64(half::Half::of_code(kind), bits as u16)
}

/// The bits of the 16-bit float (`f16` for `kind` 0, `bf16` for 1) nearest `x`, rounded once.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_half_from_f64")]
pub extern "C" fn half_from_f64(kind: u32, x: f64) -> u32 {
    u32::from(half::from_f64(half::Half::of_code(kind), x))
}

/// Whether bytes `a` to `b` of the text are text: in range, in order, on character boundaries.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_is_between")]
pub extern "C" fn is_between(ptr: *const u8, len: u64, a: i64, b: i64) -> u8 {
    let s = text(ptr, len);
    let ok = usize::try_from(a)
        .ok()
        .zip(usize::try_from(b).ok())
        .is_some_and(|(a, b)| s.get(a..b).is_some());
    u8::from(ok)
}

/// How two texts compare, byte by byte: -1, 0 or 1.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_str_cmp")]
pub extern "C" fn str_cmp(p: *const u8, n: u64, q: *const u8, m: u64) -> i8 {
    match text(p, n).cmp(text(q, m)) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

/// A `char`'s class, by number: alphabetic, numeric, white space, upper and lower case.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_char_is")]
pub extern "C" fn char_is(which: u32, c: u32) -> u8 {
    let Some(c) = char::from_u32(c) else {
        return 0;
    };
    u8::from(match which {
        0 => c.is_alphabetic(),
        1 => c.is_numeric(),
        2 => c.is_whitespace(),
        3 => c.is_uppercase(),
        _ => c.is_lowercase(),
    })
}

/// How many allocations made with [`alloc`] are not yet freed, on this thread, not counting
/// those of `const` items' values (which live as long as the program).
pub fn live() -> i64 {
    run::ctx().live.load(std::sync::atomic::Ordering::Relaxed)
}

/// Before a `const` item's value is computed, given its state byte (0 not computed, 1 being
/// computed, 2 computed): 1 if this task is to compute it, or 0 once another task has.
///
/// # Safety
///
/// `state` is the byte the code keeps for the value.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_static_begin")]
pub unsafe extern "C" fn static_begin(state: *mut u8) -> u8 {
    use std::sync::atomic::{AtomicU8, Ordering};
    // SAFETY: as the caller says; the byte is only ever read and written atomically.
    let state = unsafe { AtomicU8::from_ptr(state) };
    loop {
        match state.compare_exchange(0, 1, Ordering::Acquire, Ordering::Acquire) {
            Ok(_) => {
                run::static_begun(state.as_ptr());
                return 1;
            }
            Err(2) => return 0,
            // Another task computes it: it does not suspend, so it ends soon.
            Err(_) => std::thread::yield_now(),
        }
    }
}

/// After it is computed: what it allocated lives as long as the program, so it is not counted.
///
/// # Safety
///
/// As [`static_begin`]'s, which gave 1.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_static_end")]
pub unsafe extern "C" fn static_end(state: *mut u8) {
    use std::sync::atomic::{AtomicU8, Ordering};
    run::static_ended();
    // SAFETY: as the caller says.
    unsafe { AtomicU8::from_ptr(state) }.store(2, Ordering::Release);
}

fn layout(size: u64, align: u64) -> std::alloc::Layout {
    std::alloc::Layout::from_size_align(size as usize, align.max(1) as usize)
        .expect("a layout the backend computed")
}

/// `size` bytes aligned to `align`: a `Buf`'s memory. Nothing (a dangling, aligned address) for
/// no bytes.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_alloc")]
pub extern "C" fn alloc(size: u64, align: u64) -> *mut u8 {
    if size == 0 {
        return std::ptr::without_provenance_mut(align.max(1) as usize);
    }
    run::count_live(1);
    let l = layout(size, align);
    #[allow(unsafe_code)]
    // SAFETY: `l` has a size other than zero.
    let p = unsafe { std::alloc::alloc(l) };
    if p.is_null() {
        std::alloc::handle_alloc_error(l);
    }
    p
}

/// Frees memory [`alloc`] gave, of `size` bytes aligned to `align`.
///
/// # Safety
///
/// `ptr` is what [`alloc`] (or [`realloc`]) gave for that size and alignment, not yet freed.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_free")]
pub unsafe extern "C" fn free(ptr: *mut u8, size: u64, align: u64) {
    if size == 0 {
        return;
    }
    run::count_live(-1);
    // SAFETY: as the caller says.
    unsafe {
        std::alloc::dealloc(ptr, layout(size, align));
    }
}

/// Moves memory [`alloc`] gave (`old` bytes) to memory of `new` bytes, keeping what fits.
///
/// # Safety
///
/// As [`free`]'s, for `ptr` of `old` bytes.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_realloc")]
pub unsafe extern "C" fn realloc(ptr: *mut u8, old: u64, new: u64, align: u64) -> *mut u8 {
    let q = alloc(new, align);
    // SAFETY: `ptr` holds `old` bytes and `q` room for `new`; they do not overlap. Then `ptr`
    // is freed as the caller says it may be.
    unsafe {
        std::ptr::copy_nonoverlapping(ptr, q, old.min(new) as usize);
        free(ptr, old, align);
    }
    q
}

/// Copies `n` bytes from `src` to `dst`, which may overlap.
///
/// # Safety
///
/// `src` has `n` readable bytes and `dst` `n` writable ones.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_memmove")]
pub unsafe extern "C" fn memmove(dst: *mut u8, src: *const u8, n: u64) {
    // SAFETY: as the caller says.
    unsafe {
        std::ptr::copy(src, dst, n as usize);
    }
}

/// Every function native code calls, by the name it is exported as: what a JIT binds, and what
/// a built program links against.
pub fn symbols() -> Vec<(&'static str, *const u8)> {
    vec![
        ("moddil_rt_trap", trap as *const u8),
        // A Moddil function given C as a function pointer starts and traps as an export does
        // (`type.fnptr.1`).
        ("moddil_rt_export_begin", export_begin as *const u8),
        ("moddil_rt_export_trapped", export_trapped as *const u8),
        ("moddil_rt_callback_trapped", callback_trapped as *const u8),
        ("moddil_trapped", trapped as *const u8),
        ("moddil_rt_trap_tracked", trap_tracked as *const u8),
        ("moddil_rt_fail_at", fail_at as *const u8),
        ("moddil_rt_trace", trace as *const u8),
        ("moddil_rt_suppressed", suppressed as *const u8),
        ("moddil_rt_catch_begin", catch_begin as *const u8),
        ("moddil_rt_catch_end", catch_end as *const u8),
        ("moddil_rt_suppressed_count", suppressed_count as *const u8),
        ("moddil_rt_suppressed_at", suppressed_at as *const u8),
        ("moddil_rt_note_count", note_count as *const u8),
        ("moddil_rt_note_at", note_at as *const u8),
        ("moddil_rt_escape_lock", escape_lock as *const u8),
        ("moddil_rt_escape_unlock", escape_unlock as *const u8),
        ("moddil_rt_observe", observe as *const u8),
        ("moddil_rt_enter", enter as *const u8),
        ("moddil_rt_leave", leave as *const u8),
        ("moddil_rt_fmod", fmod as *const u8),
        ("moddil_rt_fmodf", fmodf as *const u8),
        ("moddil_rt_i128_lo", i128_lo as *const u8),
        ("moddil_rt_i128_hi", i128_hi as *const u8),
        ("moddil_rt_float_fn", float_fn as *const u8),
        ("moddil_rt_float_fn_f32", float_fn_f32 as *const u8),
        ("moddil_rt_char_at_byte", char_at_byte as *const u8),
        ("moddil_rt_float_bits", float_bits as *const u8),
        ("moddil_rt_half_bits", half_bits as *const u8),
        ("moddil_rt_half_to_f64", half_to_f64 as *const u8),
        ("moddil_rt_half_from_f64", half_from_f64 as *const u8),
        ("moddil_rt_is_between", is_between as *const u8),
        ("moddil_rt_str_cmp", str_cmp as *const u8),
        ("moddil_rt_char_is", char_is as *const u8),
        ("moddil_rt_alloc", alloc as *const u8),
        ("moddil_rt_free", free as *const u8),
        ("moddil_rt_realloc", realloc as *const u8),
        ("moddil_rt_memmove", memmove as *const u8),
        ("moddil_rt_static_begin", static_begin as *const u8),
        ("moddil_rt_static_end", static_end as *const u8),
        ("moddil_rt_convert", host::convert as *const u8),
        ("moddil_rt_text", host::text as *const u8),
        ("moddil_rt_log", host::log as *const u8),
        ("moddil_rt_trapped", host::trapped as *const u8),
        ("moddil_rt_scope_open", scope_open as *const u8),
        ("moddil_rt_spawn", spawn as *const u8),
        ("moddil_rt_scope_run", scope_run as *const u8),
        ("moddil_rt_stop", stop as *const u8),
        ("moddil_rt_join", join as *const u8),
        ("moddil_rt_detach", detach as *const u8),
        ("moddil_rt_yield_now", yield_now as *const u8),
        ("moddil_rt_task_id", task_id as *const u8),
        (
            "moddil_rt_install_runtime",
            run::install_runtime as *const u8,
        ),
        (
            "moddil_rt_executor_of_task",
            run::executor_of_task as *const u8,
        ),
        ("moddil_rt_executor_new", run::executor_new as *const u8),
        ("moddil_rt_parallel", run::parallel as *const u8),
        ("moddil_rt_hash_seed", hash::hash_seed as *const u8),
        ("moddil_rt_alloc_push", allocs::alloc_push as *const u8),
        ("moddil_rt_alloc_pop", allocs::alloc_pop as *const u8),
        ("moddil_rt_alloc_top", allocs::alloc_top as *const u8),
        ("moddil_rt_range_add", allocs::range_add as *const u8),
        ("moddil_rt_range_remove", allocs::range_remove as *const u8),
        ("moddil_rt_range_owner", allocs::range_owner as *const u8),
        ("moddil_rt_range_own", allocs::range_own as *const u8),
        ("moddil_rt_logger_push", allocs::logger_push as *const u8),
        ("moddil_rt_logger_pop", allocs::logger_pop as *const u8),
        ("moddil_rt_logger_top", allocs::logger_top as *const u8),
        ("moddil_rt_park", park as *const u8),
        ("moddil_rt_safe_point", run::safe_point as *const u8),
        (
            "moddil_rt_preempt",
            std::ptr::addr_of!(run::PREEMPT).cast::<u8>(),
        ),
        ("moddil_rt_unpark", unpark as *const u8),
        (
            "moddil_rt_task",
            std::ptr::addr_of!(run::RUNNING).cast::<u8>(),
        ),
        ("moddil_rt_stop_requested", stop_requested as *const u8),
        ("moddil_rt_channel", channel as *const u8),
        ("moddil_rt_timer", timer as *const u8),
        ("moddil_rt_os_arg_count", os_arg_count as *const u8),
        ("moddil_rt_os_arg_len", os_arg_len as *const u8),
        ("moddil_rt_os_arg_copy", os_arg_copy as *const u8),
        (
            "moddil_rt_os_task_tree_len",
            run::os_task_tree_len as *const u8,
        ),
        (
            "moddil_rt_os_task_tree_copy",
            run::os_task_tree_copy as *const u8,
        ),
        ("moddil_rt_os_write_stderr", os_write_stderr as *const u8),
        ("moddil_rt_os_random", os_random as *const u8),
        ("moddil_rt_os_wall_clock", os_wall_clock as *const u8),
        ("moddil_rt_gpu_dispatch", gpu_dispatch as *const u8),
        ("moddil_rt_gpu_frame", gpu_frame as *const u8),
        ("moddil_rt_gpu_show", gpu_show as *const u8),
        ("moddil_rt_os_listen", os_listen as *const u8),
        ("moddil_rt_os_connect", os_connect as *const u8),
        ("moddil_rt_os_channel", os_channel as *const u8),
        ("moddil_rt_os_take", os_take as *const u8),
        ("moddil_rt_os_send", os_send as *const u8),
        ("moddil_rt_os_web_crypto", os_web_crypto as *const u8),
        ("moddil_rt_os_close", os_close as *const u8),
        ("moddil_rt_os_file_open", os_file_open as *const u8),
        ("moddil_rt_os_file_read", os_file_read as *const u8),
        ("moddil_rt_os_file_write", os_file_write as *const u8),
        ("moddil_rt_os_file_close", os_file_close as *const u8),
        ("moddil_rt_os_file_path", os_file_path as *const u8),
        ("moddil_rt_os_file_rename", os_file_rename as *const u8),
        ("moddil_rt_os_dir_list", os_dir_list as *const u8),
        ("moddil_rt_clone_sender", clone_sender as *const u8),
        ("moddil_rt_drop_sender", drop_sender as *const u8),
        ("moddil_rt_drop_receiver", drop_receiver as *const u8),
        ("moddil_rt_send", send as *const u8),
        ("moddil_rt_recv", recv as *const u8),
        ("moddil_rt_select", select as *const u8),
        ("moddil_rt_recv_now", recv_now as *const u8),
        ("moddil_rt_send_now", send_now as *const u8),
        ("moddil_rt_join_now", join_now as *const u8),
    ]
}

/// Takes what this thread's runs have recorded since the last time, leaving it as a new run's.
pub fn take() -> Record {
    let mut t = run::take_trace();
    let suppressed = t
        .suppressed
        .iter()
        .map(|k| (k.adt(), k.value() as usize))
        .collect();
    let kept = std::mem::take(&mut t.suppressed);
    let old = run::REPORTED.with(|r| std::mem::replace(&mut *r.borrow_mut(), kept));
    drop(old);
    Record {
        trap: run::with(|s| s.trap.take()),
        failed: run::report(|r| r.failed.take()),
        trace: t
            .steps
            .iter()
            .map(|(s, n)| (*s, n.as_deref().map(str::to_string)))
            .collect(),
        suppressed,
    }
}

/// Lets go of the suppressed errors [`take`] gave, once the host has shown them: they are
/// dropped.
pub fn release() {
    let gone = run::REPORTED.with(|r| std::mem::take(&mut *r.borrow_mut()));
    drop(gone);
}

/// This crate's version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    thread_local! {
        static SEEN: Cell<u32> = const { Cell::new(0) };
    }

    fn seen(_: *mut (), site: u32, _: *const u8) {
        SEEN.with(|s| s.set(site));
    }

    #[test]
    fn records_and_takes() {
        set_observer(Some((seen, std::ptr::null_mut())));
        observe(7, std::ptr::null());
        set_observer(None);
        assert_eq!(SEEN.with(Cell::get), 7);
        take();
        assert_eq!(enter(5, 0), 0);
        trap_tracked(3);
        trap(4);
        let r = take();
        assert_eq!(
            r.trap,
            Some(Trapped {
                site: 3,
                tracked: true,
                stack: vec![5]
            })
        );
        assert_eq!(take(), Record::default());
        assert_eq!(fmod(7.5, 2.0), 1.5);
        assert_eq!(float_fn(0, 9.0, 0.0), 3.0);
    }

    #[test]
    fn counts_frames() {
        take();
        for _ in 1..MAX_DEPTH {
            assert_eq!(enter(0, 0), 0);
        }
        assert_eq!(enter(9, 0), 1);
        leave();
        assert_eq!(enter(0, 0), 0);
        assert_eq!(take().trap.map(|t| t.site), Some(9));
    }

    #[allow(unsafe_code)]
    extern "C" fn sender(captures: *mut u8, _: u64, _: *mut u8, _: *mut u8) -> i8 {
        // SAFETY: the captures are the channel's number.
        let c = unsafe { *captures.cast::<u64>() };
        let v = 41u64;
        let status = send(c, (&raw const v).cast(), 8, None, 0, 0);
        drop_sender(c);
        status as i8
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
}
