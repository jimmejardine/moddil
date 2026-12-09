//! The allocator in scope (`alloc.with.1`): each task's stack of the allocators `with Alloc`
//! installs, each a `&dyn Alloc` (its data and vtable words), innermost last. It is the task's
//! own, kept with its other state as it moves between threads ([`crate::run::TaskLocals`]), so
//! it takes no lock; a spawned task starts with its spawner's innermost one (`alloc.task.1`).

use crate::run::{ALLOCS, LOGGERS};

/// `__alloc_push`: `with Alloc = a` installs `a`, whose `&dyn Alloc` is `data` and `vtable`.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_alloc_push")]
pub(crate) extern "C" fn alloc_push(data: u64, vtable: u64) {
    ALLOCS.with(|a| a.borrow_mut().push([data, vtable]));
}

/// `__alloc_pop`: the innermost one's block is left.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_alloc_pop")]
pub(crate) extern "C" fn alloc_pop() {
    ALLOCS.with(|a| a.borrow_mut().pop());
}

/// `__alloc_top`: the innermost one, as an `Option<&dyn Alloc>` at `out` (two zero words for
/// `None`), each word a pointer's width.
///
/// # Safety
///
/// `out` has room for two words.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_alloc_top")]
pub(crate) unsafe extern "C" fn alloc_top(out: *mut usize) {
    let top = top();
    // SAFETY: as the caller says; the words were addresses, so they fit.
    unsafe {
        *out = top[0] as usize;
        *out.add(1) = top[1] as usize;
    }
}

/// The running task's innermost allocator, or zeros: what a task it starts begins with.
pub(crate) fn top() -> [u64; 2] {
    ALLOCS
        .with(|a| a.borrow().last().copied())
        .unwrap_or([0, 0])
}

/// A task begins, with `top` in scope (zeros for none).
pub(crate) fn begin(top: [u64; 2]) {
    ALLOCS.with(|a| {
        let mut a = a.borrow_mut();
        a.clear();
        if top != [0, 0] {
            a.push(top);
        }
    });
}

/// `__logger_push`: `with Logger = l` installs `l`, whose `&dyn Logger` is `data` and `vtable`
/// (`obs.log.2`).
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_logger_push")]
pub(crate) extern "C" fn logger_push(data: u64, vtable: u64) {
    LOGGERS.with(|a| a.borrow_mut().push([data, vtable]));
}

/// `__logger_pop`: the innermost one's block is left.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_logger_pop")]
pub(crate) extern "C" fn logger_pop() {
    LOGGERS.with(|a| a.borrow_mut().pop());
}

/// `__logger_top`: the innermost one, as an `Option<&dyn Logger>` at `out` (two zero words for
/// `None`), each word a pointer's width.
///
/// # Safety
///
/// `out` has room for two words.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_logger_top")]
pub(crate) unsafe extern "C" fn logger_top(out: *mut usize) {
    let top = logger_top_words();
    // SAFETY: as the caller says; the words were addresses, so they fit.
    unsafe {
        *out = top[0] as usize;
        *out.add(1) = top[1] as usize;
    }
}

/// The running task's innermost logger, or zeros: what a task it starts begins with.
pub(crate) fn logger_top_words() -> [u64; 2] {
    LOGGERS
        .with(|a| a.borrow().last().copied())
        .unwrap_or([0, 0])
}

/// A task begins, with logger `top` in scope (zeros for none).
pub(crate) fn begin_logger(top: [u64; 2]) {
    LOGGERS.with(|a| {
        let mut a = a.borrow_mut();
        a.clear();
        if top != [0, 0] {
            a.push(top);
        }
    });
}

/// The address ranges allocators own (`alloc.claim.1`): each range's start, with its end and its
/// allocator's `&dyn Alloc` (data and vtable words). An allocator that claims its blocks has a
/// range for each; one that does not has one for each allocation it makes. An address in no
/// range is the default allocator's. Shared by every task, as allocations cross between them.
static RANGES: std::sync::Mutex<std::collections::BTreeMap<u64, (u64, u64, u64)>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

fn ranges() -> std::sync::MutexGuard<'static, std::collections::BTreeMap<u64, (u64, u64, u64)>> {
    RANGES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `__range_add`: the `len` bytes at `start` are owned by the allocator whose `&dyn Alloc` is
/// `data` and `vtable`.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_range_add")]
pub(crate) extern "C" fn range_add(start: u64, len: u64, data: u64, vtable: u64) {
    ranges().insert(start, (start + len.max(1), data, vtable));
}

/// `__range_remove`: the range starting at `start` is no longer owned.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_range_remove")]
pub(crate) extern "C" fn range_remove(start: u64) {
    ranges().remove(&start);
}

/// The range `p` is in: its start, and its entry.
fn range_of(
    r: &std::collections::BTreeMap<u64, (u64, u64, u64)>,
    p: u64,
) -> Option<(u64, (u64, u64, u64))> {
    r.range(..=p)
        .next_back()
        .filter(|(_, (end, ..))| p < *end)
        .map(|(s, e)| (*s, *e))
}

/// `__range_owner`: the allocator that owns address `p`, as an `Option<&dyn Alloc>` at `out`
/// (two zero words for none, the default allocator's), each word a pointer's width.
///
/// # Safety
///
/// `out` has room for two words.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_range_owner")]
pub(crate) unsafe extern "C" fn range_owner(p: u64, out: *mut usize) {
    let owner = range_of(&ranges(), p).map_or([0, 0], |(_, (_, d, v))| [d, v]);
    // SAFETY: as the caller says; the words were addresses, so they fit.
    unsafe {
        *out = owner[0] as usize;
        *out.add(1) = owner[1] as usize;
    }
}

/// `__range_own`: the range `p` is in is owned, from now on, by the allocator whose `&dyn Alloc`
/// is `data` and `vtable`: an allocator that claims its blocks is reached where it is now, not
/// where it was when it claimed them.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_range_own")]
pub(crate) extern "C" fn range_own(p: u64, data: u64, vtable: u64) {
    let mut r = ranges();
    if let Some((start, (end, ..))) = range_of(&r, p) {
        r.insert(start, (end, data, vtable));
    }
}
