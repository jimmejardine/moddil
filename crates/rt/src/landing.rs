//! Unwinding through code LLVM made (`specs/compiler.md`: Traps in compiled code), beside
//! [`crate::unwind`], which unwinds Cranelift's.
//!
//! LLVM's code differs from Cranelift's in two ways an unwinder sees. A function keeps values
//! in callee-saved registers across a call that may unwind, so a landing pad needs each of
//! them as it was when its frame made the call; and its frame pointer need not point at the
//! caller's saved frame pointer and the return address (under Windows it points into the
//! frame's locals). So each function says where its frame is from its frame pointer:
//!
//! - **Throwing.** Compiled code calls [`raise`] with the exception's status
//!   ([`crate::unwind::UNWIND`] or [`crate::unwind::ABORT`]). `raise` keeps the callee-saved
//!   registers as they are at the call, and the frames are walked from the caller's: a
//!   frame that does not handle the exception gives back the registers its prologue saved,
//!   read from where the table says they are, and the walk goes on at its return address.
//! - **Landing.** At the first frame whose call has a landing pad for the status, execution
//!   resumes at the pad with the callee-saved registers and the stack pointer the frame had
//!   at the call, and what a `landingpad` gives in the two registers it reads: the status, and
//!   1 for a pad that catches, 0 for one that only cleans up. A cleanup ends by calling
//!   `raise` again. [`crate::unwind::ABORT`] lands only at a pad that catches.
//! - **The tables** are made from the object LLVM wrote (`moddil-llvm`'s `eh`), from its
//!   `.eh_frame` or `.pdata` and `.xdata` and its call-site tables, and registered as a
//!   program starts ([`register_frames`]). The runtime reads no DWARF.
//!
//! The table's layout: a count of functions (`u64`), then each function: its start (a `u64`
//! address), its size (`u32`), the offset from its frame pointer to its canonical frame
//! address (`i32`; the caller's stack pointer once the function has returned, the return
//! address a word below it), its count of saved registers and its count of call sites
//! (`u32`s); then each saved register, its number ([`Regs`]'s order) and its slot's offset
//! from the frame pointer (`u32`, `i32`); then each call site with a landing pad: the range of
//! code it covers, as a start and a length, its pad, each an offset from the function's
//! start, and 1 if the pad catches, 0 if it only cleans up (four `u32`s).
//!
//! Built for x86-64 only (System V and Windows): AArch64's entry and landing are not
//! written.

#![allow(unsafe_code)]

use std::sync::RwLock;

use crate::unwind::UNWIND;

/// How many integer registers [`Regs`] holds.
const GPRS: usize = 8;
/// How many vector registers [`Regs`] holds.
const VECTORS: usize = 10;

/// The callee-saved registers of a frame, and where it is: `rbx`, `rbp`, `rdi`, `rsi`, `r12`
/// to `r15` (numbers 0 to 7; `rdi` and `rsi` are callee-saved under Windows only), the stack
/// pointer, the address execution is at, and `xmm6` to `xmm15` (numbers 8 to 17; callee-saved
/// under Windows only). [`raise`] and [`land`] know its layout.
#[repr(C, align(16))]
#[derive(Clone, Debug)]
pub struct Regs {
    gpr: [usize; GPRS],
    sp: usize,
    pc: usize,
    vector: [[u8; 16]; VECTORS],
}

/// The frame pointer's number among [`Regs`]'s.
const FP: usize = 1;

/// A call site with a landing pad: the code it covers, its pad, and whether the pad catches.
#[derive(Clone, Copy, Debug)]
struct Site {
    start: usize,
    end: usize,
    pad: usize,
    catches: bool,
}

/// A function's frame: its code, its canonical frame address from its frame pointer, where
/// its prologue saved each callee-saved register (from its frame pointer), and its sites.
#[derive(Clone, Debug)]
struct Frame {
    start: usize,
    end: usize,
    cfa: isize,
    saved: Vec<(usize, isize)>,
    sites: Vec<Site>,
}

/// One module's functions, by start, and the table they were read from.
struct Module {
    table: usize,
    frames: Vec<Frame>,
}

static MODULES: RwLock<Vec<Module>> = RwLock::new(Vec::new());

/// Reads the table at `table` (as the module says).
///
/// # Safety
///
/// `table` is a table in the layout the module says.
unsafe fn read(table: *const u8) -> Vec<Frame> {
    // SAFETY: as the caller promises, each read is inside the table.
    unsafe {
        let word = |at: usize| table.add(at).cast::<u64>().read_unaligned() as usize;
        let half = |at: usize| table.add(at).cast::<u32>().read_unaligned();
        let signed = |at: usize| table.add(at).cast::<i32>().read_unaligned() as isize;
        let count = word(0);
        let mut at = 8;
        let mut frames = Vec::with_capacity(count);
        for _ in 0..count {
            let start = word(at);
            let end = start + half(at + 8) as usize;
            let cfa = signed(at + 12);
            let (saves, calls) = (half(at + 16), half(at + 20));
            at += 24;
            let mut saved = Vec::with_capacity(saves as usize);
            for _ in 0..saves {
                saved.push((half(at) as usize, signed(at + 4)));
                at += 8;
            }
            let mut sites = Vec::with_capacity(calls as usize);
            for _ in 0..calls {
                let [from, len, pad, catches] = [0, 4, 8, 12].map(|k| half(at + k) as usize);
                sites.push(Site {
                    start: start + from,
                    end: start + from + len,
                    pad: start + pad,
                    catches: catches != 0,
                });
                at += 16;
            }
            frames.push(Frame {
                start,
                end,
                cfa,
                saved,
                sites,
            });
        }
        frames.sort_unstable_by_key(|f| f.start);
        frames
    }
}

/// Registers the functions whose table is at `table`, unless it is already: for as long
/// as the process runs, or until [`unregister_frames`].
///
/// # Safety
///
/// `table` is a table in the layout the module says, of code that is never unloaded, whose
/// functions keep their frames as it says.
#[unsafe(export_name = "moddil_rt_register_frames")]
pub unsafe extern "C" fn register_frames(table: *const u8) {
    let at = table as usize;
    let mut modules = MODULES
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if at == 0 || modules.iter().any(|m| m.table == at) {
        return;
    }
    // SAFETY: as the caller promises.
    let frames = unsafe { read(table) };
    modules.push(Module { table: at, frames });
}

/// Forgets the functions whose table is at `table`, registered by [`register_frames`]:
/// for code loaded into the process that is about to be unloaded.
///
/// # Safety
///
/// None of those functions is running, on any thread.
pub unsafe fn unregister_frames(table: *const u8) {
    let at = table as usize;
    MODULES
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .retain(|m| m.table != at);
}

/// The function a return address `pc` is in: a call's return address is the instruction
/// after it, which may be the next function's first, so the byte before it is looked up.
fn frame_of(modules: &[Module], pc: usize) -> Option<&Frame> {
    let at = pc.checked_sub(1)?;
    modules.iter().find_map(|m| {
        let k = m.frames.partition_point(|f| f.start <= at);
        let f = &m.frames[k.checked_sub(1)?];
        (at < f.end).then_some(f)
    })
}

/// Walks the frames from the one `regs` is in (the registers, stack pointer and return
/// address of a call it made) to the first whose call has a landing pad for `status`: `regs`
/// is then that frame's at its call, with the pad where execution is, and what is given is
/// whether the pad catches. `frame` finds a return address's function, and `load` reads a
/// word of the stack.
fn walk<'a>(
    status: u8,
    regs: &mut Regs,
    frame: impl Fn(usize) -> Option<&'a Frame>,
    load: impl Fn(usize) -> usize,
    vector: impl Fn(usize) -> [u8; 16],
) -> Result<bool, &'static str> {
    // A frame is at least a return address: so many frames fit any stack.
    for _ in 0..(1 << 24) {
        let Some(f) = frame(regs.pc) else {
            return Err("a frame that is not compiled code's");
        };
        let at = regs.pc - 1;
        let site = f.sites.iter().find(|s| (s.start..s.end).contains(&at));
        if let Some(s) = site
            && (s.catches || status == UNWIND)
        {
            regs.pc = s.pad;
            return Ok(s.catches);
        }
        // Out of the frame: what its prologue saved, its caller's stack pointer and where
        // it returns to.
        let fp = regs.gpr[FP];
        let cfa = fp.wrapping_add_signed(f.cfa);
        if cfa <= regs.sp || !cfa.is_multiple_of(align_of::<usize>()) {
            return Err("frames out of order");
        }
        for &(reg, off) in &f.saved {
            let slot = fp.wrapping_add_signed(off);
            match reg {
                r if r < GPRS => regs.gpr[r] = load(slot),
                r if r < GPRS + VECTORS => regs.vector[r - GPRS] = vector(slot),
                _ => return Err("a saved register the runtime does not know"),
            }
        }
        regs.pc = load(cfa - size_of::<usize>());
        regs.sp = cfa;
    }
    Err("no frame that catches it")
}

/// Where [`raise`] goes once the registers are kept: the walk, and the landing.
///
/// # Safety
///
/// `regs` is the registers of a frame of code LLVM made, at a call of it, each frame above
/// which, up to one that catches, is such code's, as registered.
#[cfg(target_arch = "x86_64")]
unsafe extern "C" fn raise_from(status: u8, regs: *mut Regs) -> ! {
    let found = {
        let modules = MODULES
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // SAFETY: as the caller promises, the frames are compiled code's, whose slots the
        // table gives; `regs` is `raise`'s own.
        unsafe {
            walk(
                status,
                &mut *regs,
                |pc| frame_of(&modules, pc),
                |at| (at as *const usize).read(),
                |at| (at as *const [u8; 16]).read_unaligned(),
            )
        }
    };
    match found {
        // SAFETY: the registers are a frame's at its call, and the pad that frame's.
        Ok(catches) => unsafe { land(regs, usize::from(status), usize::from(catches)) },
        Err(why) => {
            eprintln!("moddil: an exception could not be thrown: {why}");
            std::process::abort();
        }
    }
}

/// Throws an exception of status `status` ([`UNWIND`] or [`crate::unwind::ABORT`]) from code
/// LLVM made: execution goes on at the landing pad of the nearest frame that has one for it,
/// never here.
///
/// # Safety
///
/// Called only by code LLVM made, each frame above which, up to one that catches, is such
/// code's, as registered ([`register_frames`]).
#[cfg(all(target_arch = "x86_64", not(windows)))]
#[unsafe(naked)]
#[unsafe(export_name = "moddil_rt_raise")]
pub unsafe extern "C" fn raise(status: u8) -> ! {
    // The registers as the caller has them, in a `Regs` at `rsp + 32`: its stack pointer once
    // this has returned is past the return address, which is where it is.
    core::arch::naked_asm!(
        "sub rsp, 280",
        "mov [rsp + 32], rbx",
        "mov [rsp + 40], rbp",
        "mov [rsp + 48], rdi",
        "mov [rsp + 56], rsi",
        "mov [rsp + 64], r12",
        "mov [rsp + 72], r13",
        "mov [rsp + 80], r14",
        "mov [rsp + 88], r15",
        "lea rax, [rsp + 288]",
        "mov [rsp + 96], rax",
        "mov rax, [rsp + 280]",
        "mov [rsp + 104], rax",
        "lea rsi, [rsp + 32]",
        "call {walk}",
        "ud2",
        walk = sym raise_from,
    )
}

/// As above, under Windows, where `rdi`, `rsi` and `xmm6` to `xmm15` are callee-saved too.
///
/// # Safety
///
/// Called only by code LLVM made, each frame above which, up to one that catches, is such
/// code's, as registered ([`register_frames`]).
#[cfg(all(target_arch = "x86_64", windows))]
#[unsafe(naked)]
#[unsafe(export_name = "moddil_rt_raise")]
pub unsafe extern "C" fn raise(status: u8) -> ! {
    core::arch::naked_asm!(
        "sub rsp, 280",
        "mov [rsp + 32], rbx",
        "mov [rsp + 40], rbp",
        "mov [rsp + 48], rdi",
        "mov [rsp + 56], rsi",
        "mov [rsp + 64], r12",
        "mov [rsp + 72], r13",
        "mov [rsp + 80], r14",
        "mov [rsp + 88], r15",
        "lea rax, [rsp + 288]",
        "mov [rsp + 96], rax",
        "mov rax, [rsp + 280]",
        "mov [rsp + 104], rax",
        "movaps [rsp + 112], xmm6",
        "movaps [rsp + 128], xmm7",
        "movaps [rsp + 144], xmm8",
        "movaps [rsp + 160], xmm9",
        "movaps [rsp + 176], xmm10",
        "movaps [rsp + 192], xmm11",
        "movaps [rsp + 208], xmm12",
        "movaps [rsp + 224], xmm13",
        "movaps [rsp + 240], xmm14",
        "movaps [rsp + 256], xmm15",
        "lea rdx, [rsp + 32]",
        "call {walk}",
        "ud2",
        walk = sym raise_from,
    )
}

/// Resumes at `regs`, with `payload` and `selector` in the two registers a `landingpad`
/// reads.
///
/// # Safety
///
/// `regs` is the registers of a frame at a call it made, with a landing pad of that call
/// where execution is.
#[cfg(all(target_arch = "x86_64", not(windows)))]
#[unsafe(naked)]
unsafe extern "C" fn land(regs: *const Regs, payload: usize, selector: usize) -> ! {
    // The pad's address is read before the stack pointer moves: what is below it then is
    // not kept.
    core::arch::naked_asm!(
        "mov r11, rdi",
        "mov rax, rsi",
        "mov rbx, [r11]",
        "mov rbp, [r11 + 8]",
        "mov rdi, [r11 + 16]",
        "mov rsi, [r11 + 24]",
        "mov r12, [r11 + 32]",
        "mov r13, [r11 + 40]",
        "mov r14, [r11 + 48]",
        "mov r15, [r11 + 56]",
        "mov r10, [r11 + 72]",
        "mov rsp, [r11 + 64]",
        "jmp r10",
    )
}

/// As above, under Windows.
///
/// # Safety
///
/// `regs` is the registers of a frame at a call it made, with a landing pad of that call
/// where execution is.
#[cfg(all(target_arch = "x86_64", windows))]
#[unsafe(naked)]
unsafe extern "C" fn land(regs: *const Regs, payload: usize, selector: usize) -> ! {
    core::arch::naked_asm!(
        "mov r11, rcx",
        "mov rax, rdx",
        "mov rdx, r8",
        "movaps xmm6, [r11 + 80]",
        "movaps xmm7, [r11 + 96]",
        "movaps xmm8, [r11 + 112]",
        "movaps xmm9, [r11 + 128]",
        "movaps xmm10, [r11 + 144]",
        "movaps xmm11, [r11 + 160]",
        "movaps xmm12, [r11 + 176]",
        "movaps xmm13, [r11 + 192]",
        "movaps xmm14, [r11 + 208]",
        "movaps xmm15, [r11 + 224]",
        "mov rbx, [r11]",
        "mov rbp, [r11 + 8]",
        "mov rdi, [r11 + 16]",
        "mov rsi, [r11 + 24]",
        "mov r12, [r11 + 32]",
        "mov r13, [r11 + 40]",
        "mov r14, [r11 + 48]",
        "mov r15, [r11 + 56]",
        "mov r10, [r11 + 72]",
        "mov rsp, [r11 + 64]",
        "jmp r10",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unwind::ABORT;

    /// A table of one function at `start`, as `moddil-llvm` writes it.
    fn table(start: u64, cfa: i32, saved: &[(u32, i32)], sites: &[[u32; 4]]) -> Vec<u8> {
        let mut t = Vec::new();
        t.extend(1u64.to_le_bytes());
        t.extend(start.to_le_bytes());
        t.extend(0x100u32.to_le_bytes());
        t.extend(cfa.to_le_bytes());
        t.extend((saved.len() as u32).to_le_bytes());
        t.extend((sites.len() as u32).to_le_bytes());
        for (reg, off) in saved {
            t.extend(reg.to_le_bytes());
            t.extend(off.to_le_bytes());
        }
        for site in sites {
            for word in site {
                t.extend(word.to_le_bytes());
            }
        }
        t
    }

    fn regs(pc: usize, sp: usize, fp: usize) -> Regs {
        let mut r = Regs {
            gpr: [0; GPRS],
            sp,
            pc,
            vector: [[0; 16]; VECTORS],
        };
        r.gpr[FP] = fp;
        r
    }

    /// A stack of two frames of one function: the inner one's call has no pad and the outer
    /// one's a cleanup, so unwinding lands there with what the inner frame saved, and a trap
    /// that ends the run finds no frame.
    #[test]
    fn a_walk_gives_back_what_each_frame_saved_and_lands_at_a_pad() {
        // The function saves `rbx` (0) below its frame pointer, which is 16 below its
        // canonical frame address, where the caller's frame pointer is.
        let t = table(0x1000, 16, &[(0, -8), (1, 0)], &[[0x40, 5, 0x80, 0]]);
        // SAFETY: the table is in the layout the module says.
        let frames = unsafe { read(t.as_ptr()) };
        // Words of the stack, by address: the inner frame's (its frame pointer at 0x100),
        // which returns to the outer frame's call at 0x1045.
        let stack = [
            (0xf8, 7),       // the caller's `rbx`
            (0x100, 0x200),  // the caller's frame pointer
            (0x108, 0x1045), // the return address, in the site's range
        ];
        let load = |at: usize| stack.iter().find(|w| w.0 == at).expect("a word").1;
        let frame = |pc: usize| frames.iter().find(|f| (f.start..f.end).contains(&(pc - 1)));
        let mut r = regs(0x1010, 0xe0, 0x100);
        assert_eq!(walk(UNWIND, &mut r, frame, load, |_| [0; 16]), Ok(false));
        assert_eq!((r.pc, r.sp, r.gpr[FP], r.gpr[0]), (0x1080, 0x110, 0x200, 7));
        let outer = |pc: usize| (pc == 0x1010).then(|| &frames[0]);
        let mut r = regs(0x1010, 0xe0, 0x100);
        assert_eq!(
            walk(ABORT, &mut r, outer, load, |_| [0; 16]),
            Err("a frame that is not compiled code's")
        );
    }
}
