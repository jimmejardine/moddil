//! The allocator in scope (`alloc.with.1`): each task's stack of the allocators `with Alloc`
//! installs, each a `&dyn Alloc` (its data and vtable words), innermost last. It is the task's
//! own, kept with its other state as it moves between threads ([`crate::run::TaskLocals`]), so
//! it takes no lock; a spawned task starts with its spawner's innermost one (`alloc.task.1`).

use crate::run::{ALLOCS, LOGGERS, SPANS, TRACERS, ctx};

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

/// `__tracer_push`: `with Tracer = t` installs `t`, whose `&dyn Tracer` is `data` and `vtable`
/// (`obs.span.2`).
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_tracer_push")]
pub(crate) extern "C" fn tracer_push(data: u64, vtable: u64) {
    TRACERS.with(|a| a.borrow_mut().push([data, vtable]));
}

/// `__tracer_pop`: the innermost one's block is left.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_tracer_pop")]
pub(crate) extern "C" fn tracer_pop() {
    TRACERS.with(|a| a.borrow_mut().pop());
}

/// `__tracer_top`: the innermost one, as an `Option<&dyn Tracer>` at `out` (two zero words for
/// `None`), each word a pointer's width.
///
/// # Safety
///
/// `out` has room for two words.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_tracer_top")]
pub(crate) unsafe extern "C" fn tracer_top(out: *mut usize) {
    let top = tracer_top_words();
    // SAFETY: as the caller says; the words were addresses, so they fit.
    unsafe {
        *out = top[0] as usize;
        *out.add(1) = top[1] as usize;
    }
}

/// The running task's innermost tracer, or zeros: what a task it starts begins with.
pub(crate) fn tracer_top_words() -> [u64; 2] {
    TRACERS
        .with(|a| a.borrow().last().copied())
        .unwrap_or([0, 0])
}

/// `__span_push`: the running task begins a span named by the `n` bytes of text at `name`
/// (`obs.span.1`): its number, which no other span of the run has.
///
/// # Safety
///
/// `name` points to `n` bytes of UTF-8.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_span_push")]
pub(crate) unsafe extern "C" fn span_push(name: *const u8, n: u64) -> i64 {
    // SAFETY: as the caller says.
    let name =
        unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(name, n as usize)) };
    let id = ctx()
        .spans
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        + 1;
    SPANS.with(|s| s.borrow_mut().push((id, Some(name.into()))));
    id as i64
}

/// `__span_pop`: the innermost span ends.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_span_pop")]
pub(crate) extern "C" fn span_pop() {
    SPANS.with(|s| s.borrow_mut().pop());
}

/// `__span_top`: the number of the span the running task is in, or 0 if it is in none.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_span_top_of_task")]
pub(crate) extern "C" fn span_top_of_task() -> i64 {
    span_top() as i64
}

/// The number of the span the running task is in, or 0: what a task it starts begins in.
pub(crate) fn span_top() -> u64 {
    SPANS.with(|s| s.borrow().last().map_or(0, |(id, _)| *id))
}

/// A task begins, with tracer `top` in scope (zeros for none), in span `span` (0 for none).
pub(crate) fn begin_spans(top: [u64; 2], span: u64) {
    TRACERS.with(|a| {
        let mut a = a.borrow_mut();
        a.clear();
        if top != [0, 0] {
            a.push(top);
        }
    });
    SPANS.with(|s| {
        let mut s = s.borrow_mut();
        s.clear();
        if span != 0 {
            s.push((span, None));
        }
    });
}

/// The spans the running task is in, outermost first, for a trap's report (`obs.span.4`): each
/// by its name, and the one the task was started in by its number; none if it is in none.
pub(crate) fn span_note() -> Option<String> {
    SPANS.with(|s| {
        let s = s.borrow();
        if s.is_empty() {
            return None;
        }
        let path: Vec<String> = s
            .iter()
            .map(|(id, name)| match name {
                Some(name) => format!("`{name}`"),
                None => format!("{id}"),
            })
            .collect();
        Some(format!("in span {}", path.join(" > ")))
    })
}

/// The address ranges allocators own (`alloc.claim.1`): each range's start, with its end and its
/// allocator's `&dyn Alloc` (data and vtable words). An allocator that claims its blocks has a
/// range for each; one that does not has one for each allocation it makes. An address in no
/// range is the default allocator's. A run has its own ([`crate::run::Ctx`]), shared by its
/// tasks, as allocations cross between them, under a lock of its own: the runs of a process know
/// nothing of each other's allocators, whatever addresses they hold.
#[derive(Default)]
pub(crate) struct Ranges(std::sync::Mutex<std::collections::BTreeMap<u64, Range>>);

/// A range's end, and its allocator's data and vtable words.
type Range = (u64, [u64; 2]);

impl Ranges {
    fn lock(&self) -> std::sync::MutexGuard<'_, std::collections::BTreeMap<u64, Range>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The `len` bytes at `start` are `owner`'s.
    fn add(&self, start: u64, len: u64, owner: [u64; 2]) {
        self.lock().insert(start, (start + len.max(1), owner));
    }

    /// The range starting at `start` is no longer owned.
    fn remove(&self, start: u64) {
        self.lock().remove(&start);
    }

    /// The allocator that owns address `p`, if one does.
    fn owner(&self, p: u64) -> Option<[u64; 2]> {
        Self::of(&self.lock(), p).map(|(_, (_, owner))| owner)
    }

    /// The range `p` is in is `owner`'s from now on.
    fn own(&self, p: u64, owner: [u64; 2]) {
        let mut r = self.lock();
        if let Some((start, (end, _))) = Self::of(&r, p) {
            r.insert(start, (end, owner));
        }
    }

    /// The range `p` is in: its start, and its entry.
    fn of(r: &std::collections::BTreeMap<u64, Range>, p: u64) -> Option<(u64, Range)> {
        r.range(..=p)
            .next_back()
            .filter(|(_, (end, _))| p < *end)
            .map(|(s, e)| (*s, *e))
    }
}

/// `__range_add`: the `len` bytes at `start` are owned by the allocator whose `&dyn Alloc` is
/// `data` and `vtable`.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_range_add")]
pub(crate) extern "C" fn range_add(start: u64, len: u64, data: u64, vtable: u64) {
    ctx().ranges.add(start, len, [data, vtable]);
}

/// `__range_remove`: the range starting at `start` is no longer owned.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_range_remove")]
pub(crate) extern "C" fn range_remove(start: u64) {
    ctx().ranges.remove(start);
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
    let owner = ctx().ranges.owner(p).unwrap_or([0, 0]);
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
    ctx().ranges.own(p, [data, vtable]);
}

#[cfg(test)]
mod tests {
    use super::{range_add, range_owner, range_remove};

    fn owner(p: u64) -> [usize; 2] {
        let mut out = [0; 2];
        // SAFETY: `out` has room for two words.
        #[allow(unsafe_code)]
        unsafe {
            range_owner(p, out.as_mut_ptr());
        }
        out
    }

    /// Two runs of one process that hold the same address (the dangling one of an allocation of
    /// no bytes, say) each find their own allocator there, whatever the other does with it.
    #[test]
    fn a_run_s_ranges_are_its_own() {
        crate::begin_run();
        range_add(8, 0, 1, 2);
        std::thread::spawn(|| {
            crate::begin_run();
            assert_eq!(owner(8), [0, 0]);
            range_add(8, 0, 3, 4);
            assert_eq!(owner(8), [3, 4]);
            range_remove(8);
        })
        .join()
        .expect("the other run");
        assert_eq!(owner(8), [1, 2]);
        range_remove(8);
        assert_eq!(owner(8), [0, 0]);
    }
}
