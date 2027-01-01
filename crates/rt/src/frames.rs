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

// How a task's frames go with it, and how the sites of its calls are found.
#[cfg_attr(target_arch = "wasm32", path = "frames/copied.rs")]
#[cfg_attr(not(target_arch = "wasm32"), path = "frames/walked.rs")]
mod kept;

pub(crate) use kept::{Saved, call_sites, pinned, restore, save};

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
