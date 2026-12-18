//! Unwinding native code (`specs/compiler.md`: Traps in compiled code): a trap outside an
//! isolated scope, and the unwinding of a cancelled task or of one that trapped in an isolated
//! scope, leave compiled frames by an exception, found through tables, rather than by a status
//! each caller checks.
//!
//! - **Throwing.** Compiled code calls [`throw`] with the status the exception carries,
//!   [`UNWIND`] or [`ABORT`] (its tag too), and its own frame pointer. The frames are walked by
//!   their frame pointers from the thrower's caller: each return address is looked up in the
//!   tables, and execution resumes at the first handler for the tag, its frame's stack and
//!   frame pointers restored and the status in the first payload register.
//! - **Handlers.** A call at a point with cleanup code is a `try_call` whose handler for
//!   [`UNWIND`] is that cleanup, which ends by throwing again; [`ABORT`] runs no cleanup, so no
//!   frame of Moddil code handles it. Each place Rust or C calls compiled code (an entry, a
//!   task's code, drop glue for the runtime, an `#[export]`) is a shim whose call catches either,
//!   and returns its status as before: so the walk never reaches a frame of Rust.
//! - **The stack of call sites** ([`crate::run::STACK`]) records the frame pointer of each call
//!   it holds: the calls of the frames left behind are taken off it where the walk lands. On
//!   WASM, whose engine unwinds by its own exceptions, the "frame pointer" is the frame's address
//!   on the shadow stack, and the code says where it lands ([`landed`]).
//! - **The tables** are each function's call sites with handlers, registered as a module's code
//!   is ready: by the JIT when it finishes a module, and by a built program as it starts, from
//!   the table its object holds ([`register_table`]).
//!
//! The table's layout, as the code generator writes it: a count of functions (`u64`), then
//! each function's start (a `u64` address), its size and its count of sites (`u32`s), then its
//! sites, each four `u32`s: its return address and the frame's size below its frame pointer at
//! the call, and its handlers' offsets, for [`UNWIND`] and for any exception ([`NONE`] for
//! none). Offsets are from the function's start.

#![allow(unsafe_code)]

use std::sync::{Mutex, RwLock};

/// An exception's status and tag for unwinding: the frames run their cleanup (a cancelled task,
/// or a trap an isolated scope takes).
pub const UNWIND: u8 = 3;

/// An exception's status and tag for a trap that ends the run: no cleanup runs.
pub const ABORT: u8 = 1;

/// A table's word for a handler a site does not have.
pub const NONE: u32 = u32::MAX;

/// A call site with a handler: where the call returns to, the frame's size below its frame
/// pointer there, and its handlers' addresses (0 for none).
#[derive(Clone, Copy, Debug)]
struct Site {
    ret: usize,
    below_fp: usize,
    unwind: usize,
    any: usize,
}

/// One module's code: its functions' ranges, by start, and its sites, by return address.
struct Code {
    id: u64,
    /// The table it was read from: a built program's or a library's is read once.
    table: usize,
    fns: Vec<(usize, usize)>,
    sites: Vec<Site>,
}

/// What a return address is.
enum Found {
    /// A call site with a handler.
    Site(Site),
    /// A call in compiled code without one: the walk goes on.
    Through,
    /// Not compiled code's.
    Unknown,
}

impl Code {
    fn find(&self, pc: usize) -> Found {
        if let Ok(k) = self.sites.binary_search_by_key(&pc, |s| s.ret) {
            return Found::Site(self.sites[k]);
        }
        let k = self.fns.partition_point(|&(start, _)| start <= pc);
        match k.checked_sub(1).map(|k| self.fns[k]) {
            Some((start, end)) if (start..end).contains(&pc) => Found::Through,
            _ => Found::Unknown,
        }
    }
}

static CODE: RwLock<Vec<Code>> = RwLock::new(Vec::new());

/// The next registration's number.
static NEXT: Mutex<u64> = Mutex::new(1);

/// A module's tables, registered until this is dropped.
#[derive(Debug)]
pub struct Registration(u64);

impl Drop for Registration {
    fn drop(&mut self) {
        let mut code = CODE
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        code.retain(|c| c.id != self.0);
    }
}

/// Reads the table at `table` (as the module says).
///
/// # Safety
///
/// `table` is a table in the layout the module says, whose functions are where it says.
unsafe fn read(table: *const u8) -> (Vec<(usize, usize)>, Vec<Site>) {
    // SAFETY: as the caller promises, each read is inside the table.
    unsafe {
        let word = |at: usize| table.add(at).cast::<u64>().read_unaligned() as usize;
        let half = |at: usize| table.add(at).cast::<u32>().read_unaligned();
        let count = word(0);
        let mut at = 8;
        let mut fns = Vec::with_capacity(count);
        let mut sites = Vec::new();
        for _ in 0..count {
            let start = word(at);
            let size = half(at + 8) as usize;
            let n = half(at + 12) as usize;
            at += 16;
            fns.push((start, start + size));
            for _ in 0..n {
                let [ret, below, unwind, any] = [0, 4, 8, 12].map(|k| half(at + k));
                let addr = |h: u32| if h == NONE { 0 } else { start + h as usize };
                sites.push(Site {
                    ret: start + ret as usize,
                    below_fp: below as usize,
                    unwind: addr(unwind),
                    any: addr(any),
                });
                at += 16;
            }
        }
        fns.sort_unstable();
        sites.sort_unstable_by_key(|s| s.ret);
        (fns, sites)
    }
}

fn add(table: usize, fns: Vec<(usize, usize)>, sites: Vec<Site>) -> u64 {
    let id = {
        let mut next = NEXT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *next += 1;
        *next - 1
    };
    let mut code = CODE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    code.push(Code {
        id,
        table,
        fns,
        sites,
    });
    id
}

/// Registers the module whose table is at `table` (as the module says), until the
/// registration is dropped. The table is read now; it need not outlive the call.
///
/// # Safety
///
/// As [`read`]'s; and the module's code stays where the table says until the registration is
/// dropped.
pub unsafe fn register(table: *const u8) -> Registration {
    // SAFETY: as the caller promises.
    let (fns, sites) = unsafe { read(table) };
    Registration(add(table as usize, fns, sites))
}

/// Registers, for as long as the process runs, the module whose table is at `table`, unless it
/// is already: a built program's, as it starts, or a library's, as C first calls it.
///
/// # Safety
///
/// `table` is a table in the layout the module says, in code that is never unloaded.
#[unsafe(export_name = "moddil_rt_register_table")]
pub unsafe extern "C" fn register_table(table: *const u8) {
    thread_local! {
        /// The table this thread registered last, so a library's calls register it once.
        static LAST: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }
    let at = table as usize;
    if at == 0 || LAST.with(std::cell::Cell::get) == at {
        return;
    }
    LAST.with(|l| l.set(at));
    let known = CODE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .any(|c| c.table == at);
    if !known {
        // SAFETY: as the caller promises.
        let (fns, sites) = unsafe { read(table) };
        add(at, fns, sites);
    }
}

/// Unwinding has landed in the frame whose frame pointer is `fp`: the calls of the frames it
/// left, and the one that frame made, are over. Where the engine finds the handlers (WASM's
/// exception handling, whose frames' pointers are on its shadow stack), the code says so as it
/// lands; natively, [`throw`] does.
pub fn landed(fp: usize) {
    crate::run::left_frames(fp);
}

/// Where a walk lands: the handler, and the frame it is in.
#[derive(Debug, PartialEq, Eq)]
struct Landing {
    pc: usize,
    sp: usize,
    fp: usize,
}

/// The handler for an exception of status `status`, from the frame whose frame pointer is `fp`
/// out, its return addresses looked up with `find`; or why there is none.
///
/// # Safety
///
/// `fp` is a frame pointer of a frame of compiled code, each frame up to one `find` gives a
/// handler for is compiled code's, and each keeps its caller's frame pointer and its return
/// address as the platform does.
unsafe fn walk(
    mut fp: usize,
    status: u8,
    find: impl Fn(usize) -> Found,
) -> Result<Landing, &'static str> {
    // A frame is at least a frame pointer and a return address: so many frames fit any stack.
    for _ in 0..(1 << 24) {
        if fp == 0 || !fp.is_multiple_of(align_of::<usize>()) {
            return Err("a frame without a frame pointer");
        }
        // SAFETY: as the caller promises, `fp` is a compiled frame's, which keeps its caller's
        // frame pointer at it and the return address into its caller a word above.
        let (caller, pc) = unsafe {
            let at = fp as *const usize;
            (at.read(), at.add(1).read())
        };
        match find(pc) {
            Found::Site(s) => {
                let h = if status == UNWIND && s.unwind != 0 {
                    s.unwind
                } else {
                    s.any
                };
                if h != 0 {
                    return Ok(Landing {
                        pc: h,
                        sp: caller - s.below_fp,
                        fp: caller,
                    });
                }
            }
            Found::Through => {}
            Found::Unknown => return Err("a frame that is not compiled code's"),
        }
        // The stack grows down: the caller's frame is above.
        if caller <= fp {
            return Err("frames out of order");
        }
        fp = caller;
    }
    Err("no frame that catches it")
}

/// Throws an exception of status `status` ([`UNWIND`] or [`ABORT`]) from the frame of
/// compiled code whose frame pointer is `fp`: execution goes on at the handler of the nearest
/// frame above that has one for it, never here.
///
/// # Safety
///
/// Called only by compiled code, with its own frame pointer; each frame above it, up to a shim
/// that catches any exception, is compiled code's, as registered.
#[unsafe(export_name = "moddil_rt_throw")]
pub unsafe extern "C" fn throw(status: u8, fp: *const u8) {
    let landing = {
        let code = CODE
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let find = |pc: usize| {
            for c in code.iter() {
                match c.find(pc) {
                    Found::Unknown => {}
                    found => return found,
                }
            }
            Found::Unknown
        };
        // SAFETY: as the caller promises.
        unsafe { walk(fp as usize, status, find) }
    };
    let landing = match landing {
        Ok(l) => l,
        Err(why) => {
            eprintln!("moddil: an exception could not be thrown: {why}");
            std::process::abort();
        }
    };
    // The calls of the frames left, and the one the landing frame made, are over.
    crate::run::left_frames(landing.fp);
    // SAFETY: the landing is a handler of a frame above, of code Cranelift made for it, and
    // nothing of this frame needs dropping.
    unsafe { resume(&landing, usize::from(status)) }
}

/// Goes on at `landing`, `payload` in the first payload register.
///
/// # Safety
///
/// `landing` is a `try_call`'s handler, in a frame above this one, of a callee of Cranelift's
/// `tail` convention.
#[cfg(target_arch = "x86_64")]
unsafe fn resume(landing: &Landing, payload: usize) -> ! {
    // SAFETY: as the caller promises; the payload registers are the tail convention's.
    unsafe {
        std::arch::asm!(
            "mov rsp, rcx",
            "mov rbp, rsi",
            "jmp rdi",
            in("rax") payload,
            in("rdx") 0usize,
            in("rcx") landing.sp,
            in("rsi") landing.fp,
            in("rdi") landing.pc,
            options(nostack, noreturn),
        );
    }
}

/// As on x86-64.
///
/// # Safety
///
/// As on x86-64.
#[cfg(target_arch = "aarch64")]
unsafe fn resume(landing: &Landing, payload: usize) -> ! {
    // SAFETY: as the caller promises; the payload registers are the tail convention's.
    unsafe {
        std::arch::asm!(
            "mov sp, x2",
            "mov fp, x3",
            "br x4",
            in("x0") payload as u64,
            in("x1") 0u64,
            in("x2") landing.sp as u64,
            in("x3") landing.fp as u64,
            in("x4") landing.pc as u64,
            options(nostack, noreturn),
        );
    }
}

/// Elsewhere (WASM's code passes statuses on) nothing throws.
///
/// # Safety
///
/// None needed.
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
unsafe fn resume(_: &Landing, _: usize) -> ! {
    std::process::abort()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three frames: the thrower's at 0x100, its caller's at 0x200, and that one's at 0x300;
    /// each returns into the next, at 0x1000, 0x2000 and 0x3000.
    fn stack() -> Vec<usize> {
        let mut words = vec![0usize; 0x400 / 8];
        for (fp, caller, ret) in [(0x100, 0x200, 0x1000), (0x200, 0x300, 0x2000)] {
            words[fp / 8] = caller;
            words[fp / 8 + 1] = ret;
        }
        words[0x300 / 8] = 0x380;
        words[0x300 / 8 + 1] = 0x3000;
        words
    }

    fn site(ret: usize, unwind: usize, any: usize) -> Site {
        Site {
            ret,
            below_fp: 0x10,
            unwind,
            any,
        }
    }

    /// Walks `words` (laid out as [`stack`]) from the thrower's frame, `sites` the call sites
    /// with handlers in code from 0x1000 to 0x4000.
    fn walk_in(words: &[usize], status: u8, sites: &[Site]) -> Result<Landing, &'static str> {
        // The frames' pointers moved to where the words are.
        let mut moved = words.to_vec();
        let base = moved.as_ptr() as usize;
        for fp in [0x100, 0x200, 0x300] {
            moved[fp / 8] += base;
        }
        let find = |pc: usize| match sites.iter().find(|s| s.ret == pc) {
            Some(s) => Found::Site(*s),
            None if (0x1000..0x4000).contains(&pc) => Found::Through,
            None => Found::Unknown,
        };
        // SAFETY: the frames are the words', each keeping its caller's and its return address.
        unsafe { walk(base + 0x100, status, find) }.map(|l| Landing {
            pc: l.pc,
            sp: l.sp - base,
            fp: l.fp - base,
        })
    }

    #[test]
    fn unwinding_lands_at_the_nearest_cleanup() {
        let sites = [site(0x2000, 0x2100, 0), site(0x3000, 0, 0x3100)];
        let l = walk_in(&stack(), UNWIND, &sites).expect("a landing");
        assert_eq!(
            l,
            Landing {
                pc: 0x2100,
                sp: 0x300 - 0x10,
                fp: 0x300
            }
        );
    }

    #[test]
    fn a_frame_without_a_handler_is_passed_through() {
        let sites = [site(0x3000, 0x3080, 0)];
        let l = walk_in(&stack(), UNWIND, &sites).expect("a landing");
        assert_eq!((l.pc, l.fp), (0x3080, 0x380));
    }

    #[test]
    fn an_abort_passes_cleanup_and_lands_where_anything_is_caught() {
        let sites = [site(0x2000, 0x2100, 0), site(0x3000, 0, 0x3100)];
        let l = walk_in(&stack(), ABORT, &sites).expect("a landing");
        assert_eq!((l.pc, l.fp), (0x3100, 0x380));
    }

    #[test]
    fn a_frame_that_is_not_compiled_code_stops_the_walk() {
        let mut words = stack();
        words[0x200 / 8 + 1] = 0x9000;
        assert!(walk_in(&words, UNWIND, &[]).is_err());
    }

    #[test]
    fn a_table_is_read_as_the_code_generator_writes_it() {
        let mut t = Vec::new();
        t.extend_from_slice(&1u64.to_le_bytes());
        t.extend_from_slice(&0x5000u64.to_le_bytes());
        t.extend_from_slice(&0x80u32.to_le_bytes());
        t.extend_from_slice(&1u32.to_le_bytes());
        for w in [0x20u32, 0x30, 0x60, NONE] {
            t.extend_from_slice(&w.to_le_bytes());
        }
        // SAFETY: the table is in the layout `read` reads.
        let (fns, sites) = unsafe { read(t.as_ptr()) };
        assert_eq!(fns, [(0x5000, 0x5080)]);
        assert_eq!(
            (
                sites[0].ret,
                sites[0].below_fp,
                sites[0].unwind,
                sites[0].any
            ),
            (0x5020, 0x30, 0x5060, 0)
        );
        let code = Code {
            id: 0,
            table: 0,
            fns,
            sites,
        };
        assert!(matches!(code.find(0x5020), Found::Site(_)));
        assert!(matches!(code.find(0x5040), Found::Through));
        assert!(matches!(code.find(0x5080), Found::Unknown));
    }
}
