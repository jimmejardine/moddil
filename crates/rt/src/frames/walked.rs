//! A task's frames natively: its block goes with it, and the sites of its calls are found by
//! walking its frames, or in the block for code LLVM made ([`super`]).

use moddil_cast::Low;

use super::{BLOCK, Block, frames};
use crate::unwind::Called;

/// What a task keeps of its frames while another task runs on its thread: its block.
#[derive(Default)]
pub(crate) struct Saved(Option<Box<Block>>);

/// The running task's frames, taken from its thread.
pub(crate) fn save() -> Saved {
    Saved(BLOCK.with(|b| b.borrow_mut().take()))
}

/// Gives the thread the frames of the task about to run on it. A task with none yet (a new
/// one) begins with no calls, in the thread's block if it has one: compiled code on this
/// thread's stack may hold its address (a run begun inside a run).
pub(crate) fn restore(s: Saved) {
    BLOCK.with(|b| {
        let mut b = b.borrow_mut();
        match s.0 {
            Some(block) => *b = Some(block),
            None => {
                if let Some(block) = b.as_deref_mut() {
                    block.clear();
                }
            }
        }
    });
}

/// The sites of the calls the running task is in, outermost first: those of the frames above
/// the compiled frame that called the runtime.
pub(crate) fn call_sites() -> Vec<u32> {
    let kept = BLOCK.with(|b| {
        b.borrow()
            .as_deref()
            .filter(|block| block.kept != 0)
            .map(|block| block.sites[..(block.depth as usize).min(block.sites.len())].to_vec())
    });
    if let Some(sites) = kept {
        return sites;
    }
    let (frame, link) = BLOCK.with(|b| {
        b.borrow().as_deref().map_or((0, 0), |block| {
            (block.frame.low::<usize>(), block.link.low::<usize>())
        })
    });
    // SAFETY: compiled code stored its frame pointer before it called the runtime, and each
    // shim above it linked its words, as the module says.
    unsafe { walk(frame, link, crate::unwind::called) }
}

/// The sites of the counted calls whose frames are above the frame whose frame pointer is `fp`,
/// outermost first, `link` the innermost shim's words and `called` what a return address is.
///
/// # Safety
///
/// `fp` is 0 or the frame pointer of a frame of compiled code; each frame above it, up to a
/// shim's, is compiled code's and keeps its caller's frame pointer and its return address as
/// the platform does; `link` is 0 or the address of the two words of the nearest shim above
/// `fp`, the first the next shim's (or 0), the second 0 or a frame pointer above that shim as
/// `fp` is.
unsafe fn walk(mut fp: usize, mut link: usize, called: impl Fn(usize) -> Called) -> Vec<u32> {
    let mut sites = Vec::new();
    // A frame is at least a frame pointer and a return address: so many frames fit any stack.
    for _ in 0..(1 << 24) {
        if fp == 0 || !fp.is_multiple_of(align_of::<usize>()) {
            break;
        }
        // A shim's words are in its frame, below its frame pointer and above every frame it
        // called: this frame is the shim's, and returns into Rust or C.
        if link != 0 && link < fp {
            // SAFETY: as the caller promises, `link` is the shim's two words.
            let (before, outer) = unsafe {
                let at = link as *const usize;
                (at.read(), at.add(1).read())
            };
            (fp, link) = (outer, before);
            continue;
        }
        // SAFETY: as the caller promises, `fp` is a compiled frame's, which keeps its caller's
        // frame pointer at it and the return address into its caller a word above.
        let (caller, pc) = unsafe {
            let at = fp as *const usize;
            (at.read(), at.add(1).read())
        };
        match called(pc) {
            Called::Site(site) => sites.push(site),
            Called::Uncounted => {}
            Called::Unknown => break,
        }
        // The stack grows down: the caller's frame is above.
        if caller <= fp {
            break;
        }
        fp = caller;
    }
    sites.reverse();
    sites
}

/// For [`crate::unwind`], which goes on in compiled code at a handler: the running task's
/// block, as the pinned register is to hold it there.
pub(crate) fn pinned() -> usize {
    frames() as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Words of a stack that grows down, each frame's caller's frame pointer at its own and its
    /// return address a word above: frames at 0x100 (innermost), 0x200 and 0x300 return to
    /// 0x1000, 0x2000 and 0x3000, and the frame at 0x300 is the last.
    fn stack() -> Vec<usize> {
        let mut words = vec![0usize; 0x800 / 8];
        for (fp, caller, ret) in [
            (0x100, 0x200, 0x1000),
            (0x200, 0x300, 0x2000),
            (0x300, 0, 0x3000),
        ] {
            words[fp / 8] = caller;
            words[fp / 8 + 1] = ret;
        }
        words
    }

    /// Walks `words` from the frame at `fp` with the shim's words at `link`, each an offset in
    /// them (0: none), as [`walk`] does once the offsets are addresses.
    fn walk_in(
        mut words: Vec<usize>,
        fp: usize,
        link: usize,
        at: &[usize],
        called: impl Fn(usize) -> Called,
    ) -> Vec<u32> {
        let base = words.as_ptr() as usize;
        for &k in at {
            if words[k / 8] != 0 {
                words[k / 8] += base;
            }
        }
        let moved = |x: usize| if x == 0 { 0 } else { x + base };
        // SAFETY: the frames and the links are the words', laid out as `walk` reads them.
        unsafe { walk(moved(fp), moved(link), called) }
    }

    fn called(pc: usize) -> Called {
        match pc {
            0x1000 => Called::Site(1),
            0x2000 => Called::Uncounted,
            0x3000 => Called::Site(3),
            0x5000 => Called::Site(5),
            _ => Called::Unknown,
        }
    }

    #[test]
    fn the_counted_calls_are_listed_outermost_first() {
        let sites = walk_in(stack(), 0x100, 0, &[0x100, 0x200], called);
        assert_eq!(sites, [3, 1]);
    }

    #[test]
    fn a_frame_that_is_not_compiled_code_ends_the_walk() {
        let mut words = stack();
        words[0x200 / 8 + 1] = 0x9000;
        assert_eq!(walk_in(words, 0x100, 0, &[0x100, 0x200], called), [1]);
    }

    #[test]
    fn a_shim_s_frame_goes_on_at_the_frame_that_called_out() {
        // The frame at 0x200 is a shim's, its words at 0x1f0: no shim before it, and the frame
        // at 0x500 called out; that one returns to 0x5000 and is the last.
        let mut words = stack();
        words[0x1f0 / 8] = 0;
        words[0x1f0 / 8 + 1] = 0x500;
        words[0x500 / 8 + 1] = 0x5000;
        let sites = walk_in(words, 0x100, 0x1f0, &[0x100, 0x200, 0x1f8], called);
        assert_eq!(sites, [5, 1]);
    }

    #[test]
    fn a_task_with_no_block_is_in_no_calls() {
        std::thread::spawn(|| assert!(call_sites().is_empty()))
            .join()
            .expect("the thread");
    }

    #[test]
    fn a_task_s_block_goes_with_it() {
        std::thread::spawn(|| {
            let mine = frames();
            let kept = save();
            let other = frames();
            assert_ne!(mine, other);
            restore(kept);
            assert_eq!(frames(), mine);
            // A new task's has no calls, where the thread's block is.
            // SAFETY: the block's depth, a `u32` at its start.
            unsafe { mine.cast::<u32>().write(7) };
            restore(Saved::default());
            assert_eq!(frames(), mine);
            // SAFETY: as above.
            assert_eq!(unsafe { mine.cast::<u32>().read() }, 0);
        })
        .join()
        .expect("the thread");
    }
}
