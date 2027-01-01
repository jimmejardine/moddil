//! A task's frames: how deep its calls are, which compiled code counts for itself, and the call
//! sites a trap is reported with.
//!
//! - **The block.** Each task has a block of words, [`frames`], which compiled code reaches in
//!   one instruction: natively its address is in the code generator's pinned register (`r15`
//!   on x86-64, `x21` on AArch64), which no compiled function saves or uses for anything else;
//!   in a WASM module, in a global of the module's. A shim the host, the runtime or C calls
//!   compiled code through asks for the address, and puts back the register it found before it
//!   returns; a coroutine keeps the register with its others while its task waits.
//! - **The depth** ([`DEPTH`]) is the count of calls of Moddil functions the task is in. A call
//!   adds one inline, having compared it with [`crate::MAX_DEPTH`], and takes one off once it
//!   has returned; the runtime is called only for the call too deep ([`crate::too_deep`]). In
//!   code that may run on several threads the limit compared with is a word of the runtime's,
//!   lowered to 0 to ask the running task to give way ([`crate::at_limit`]). A
//!   frame an exception lands in writes back the depth it began with, which it kept: nothing
//!   here counts the frames left.
//! - **The call sites, natively,** are not kept as the program runs. Before compiled code calls
//!   the runtime or C it stores its frame pointer ([`FRAME`]); a trap walks the frames from
//!   there by their frame pointers, and each return address that is a counted call's gives its
//!   site, from the table its module registered ([`crate::unwind`]). A shim's frame returns into
//!   Rust or C, whose frames cannot be walked: the shim keeps, in two words of its own frame,
//!   the frame pointer stored when it was called and the shim before it, and links them at
//!   [`LINK`]; the walk goes on from there, so the sites of the Moddil frames above a callback
//!   from C, or above drop glue the runtime calls, are listed too.
//! - **The call sites on WASM,** where no return address can be read: each call stores its
//!   site at its depth in the block ([`SITES`]) before it counts itself.
//! - **The call sites of code LLVM made** are kept in the block too, natively ([`KEPT`]):
//!   its code generator inlines calls and lays frames out as it likes, so no return address
//!   names a call's site, and a call stores it at its depth as WASM's does. A shim of that
//!   code says so in the block for as long as it runs, and a trap reads the sites from there.
//! - **A task's block goes with it** (`save`, `restore`) as the other things a task keeps
//!   of its thread's do. Natively it is the task's own memory, so the register a suspended
//!   coroutine kept still points at it on whichever worker resumes it; WASM's one block is
//!   copied out and in.

#![allow(unsafe_code)]

use std::cell::RefCell;

#[cfg(not(target_arch = "wasm32"))]
use crate::unwind::Called;

/// Where the block keeps the depth, a `u32`.
pub const DEPTH: i32 = 0;
/// Where it keeps whether the running code stores its calls' sites in it ([`SITES`]), a
/// `u32`: not 0 while a shim of code LLVM made runs.
pub const KEPT: i32 = 4;
/// Where it keeps the frame pointer of the compiled frame that last called out (a word).
pub const FRAME: i32 = 8;
/// Where it keeps the address of the innermost shim's two words (a word; 0 for none): the link
/// before it, then the frame pointer stored when the shim was called.
pub const LINK: i32 = 16;
/// Where the sites of the calls begin, for code that stores them (a WASM module's, and
/// LLVM's): a `u32` each, outermost first.
pub const SITES: i32 = 24;

#[repr(C)]
struct Block {
    depth: u32,
    kept: u32,
    frame: u64,
    link: u64,
    sites: [u32; crate::MAX_DEPTH as usize],
}

impl Block {
    fn new() -> Box<Block> {
        // SAFETY: every field is an integer, for which zero is a value.
        unsafe { Box::<Block>::new_zeroed().assume_init() }
    }

    fn clear(&mut self) {
        self.depth = 0;
        self.kept = 0;
        self.frame = 0;
        self.link = 0;
    }
}

thread_local! {
    /// The block of the task this thread runs, once something asked for it.
    static BLOCK: RefCell<Option<Box<Block>>> = const { RefCell::new(None) };
}

/// How deep the running task's calls are, as its block has it.
pub(crate) fn depth() -> u32 {
    BLOCK.with(|b| b.borrow().as_ref().map_or(0, |b| b.depth))
}

/// The address of the running task's block, for a shim that is about to call compiled code.
#[unsafe(export_name = "moddil_rt_frames")]
pub extern "C" fn frames() -> *mut u8 {
    BLOCK.with(|b| {
        let mut b = b.borrow_mut();
        let block: &mut Block = b.get_or_insert_with(Block::new);
        std::ptr::from_mut(block).cast()
    })
}

/// What a task keeps of its frames while another task runs on its thread.
#[derive(Default)]
pub(crate) struct Saved(Inner);

#[cfg(not(target_arch = "wasm32"))]
type Inner = Option<Box<Block>>;

/// The depth, then the sites of the calls it counts.
#[cfg(target_arch = "wasm32")]
type Inner = Vec<u32>;

/// The running task's frames, taken from its thread.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn save() -> Saved {
    Saved(BLOCK.with(|b| b.borrow_mut().take()))
}

/// Gives the thread the frames of the task about to run on it. A task with none yet (a new
/// one) begins with no calls, in the thread's block if it has one: compiled code on this
/// thread's stack may hold its address (a run begun inside a run).
#[cfg(not(target_arch = "wasm32"))]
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

/// As natively; the module's code holds the one block's address, so what it holds is copied.
#[cfg(target_arch = "wasm32")]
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

/// As natively.
#[cfg(target_arch = "wasm32")]
pub(crate) fn restore(s: Saved) {
    BLOCK.with(|b| {
        let mut b = b.borrow_mut();
        let Some(block) = b.as_deref_mut() else {
            return;
        };
        block.clear();
        if let Some((&depth, sites)) = s.0.split_first() {
            block.depth = depth;
            block.sites[..sites.len()].copy_from_slice(sites);
        }
    });
}

/// The sites of the calls the running task is in, outermost first.
#[cfg(target_arch = "wasm32")]
pub(crate) fn call_sites() -> Vec<u32> {
    BLOCK.with(|b| {
        b.borrow()
            .as_deref()
            .map(|block| block.sites[..block.depth as usize].to_vec())
            .unwrap_or_default()
    })
}

/// The sites of the calls the running task is in, outermost first: those of the frames above
/// the compiled frame that called the runtime.
#[cfg(not(target_arch = "wasm32"))]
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
    use moddil_cast::Low;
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
#[cfg(not(target_arch = "wasm32"))]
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
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn pinned() -> usize {
    frames() as usize
}

#[cfg(all(test, not(target_arch = "wasm32")))]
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
