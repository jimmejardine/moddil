//! The allocator in scope (`alloc.with.1`): each task's stack of the allocators `with Alloc`
//! installs, each a `&dyn Alloc` (its data and vtable words), innermost last. It is the task's
//! own, kept with its other state as it moves between threads ([`crate::run::TaskLocals`]), so
//! it takes no lock; a spawned task starts with its spawner's innermost one (`alloc.task.1`).

use crate::run::ALLOCS;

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
