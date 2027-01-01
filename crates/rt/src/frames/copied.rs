//! A task's frames in WebAssembly: a module's code holds the address of the one block, so what
//! the block holds is copied out and in, and each call has stored its site there ([`super`]).

use super::BLOCK;

/// What a task keeps of its frames while another task runs on its thread: its depth, then the
/// sites of the calls that counts.
#[derive(Default)]
pub(crate) struct Saved(Vec<u32>);

/// The running task's frames, copied from the block.
pub(crate) fn save() -> Saved {
    BLOCK.with(|b| {
        let b = b.borrow();
        let Some(block) = b.as_deref() else {
            return Saved::default();
        };
        let mut kept = vec![block.depth];
        kept.extend_from_slice(&block.sites[..block.depth as usize]);
        Saved(kept)
    })
}

/// Gives the block the frames of the task about to run.
pub(crate) fn restore(Saved(kept): Saved) {
    BLOCK.with(|b| {
        let mut b = b.borrow_mut();
        let Some(block) = b.as_deref_mut() else {
            return;
        };
        block.clear();
        if let Some((&depth, sites)) = kept.split_first() {
            block.depth = depth;
            block.sites[..sites.len()].copy_from_slice(sites);
        }
    });
}

/// The sites of the calls the running task is in, outermost first.
pub(crate) fn call_sites() -> Vec<u32> {
    BLOCK.with(|b| {
        b.borrow()
            .as_deref()
            .map(|block| block.sites[..block.depth as usize].to_vec())
            .unwrap_or_default()
    })
}

/// What the pinned register is to hold where an exception lands: there is none here.
pub(crate) fn pinned() -> usize {
    0
}
