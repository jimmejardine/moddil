//! Leaving and entering a frame as the System V convention keeps the registers.

use super::{Regs, raise_from};

/// Throws an exception of status `status` ([`crate::unwind::UNWIND`] or [`crate::unwind::ABORT`]) from code
/// LLVM made: execution goes on at the landing pad of the nearest frame that has one for it,
/// never here.
///
/// # Safety
///
/// Called only by code LLVM made, each frame above which, up to one that catches, is such
/// code's, as registered ([`super::register_frames`]).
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

/// Resumes at `regs`, with `payload` and `selector` in the two registers a `landingpad`
/// reads.
///
/// # Safety
///
/// `regs` is the registers of a frame at a call it made, with a landing pad of that call
/// where execution is.
#[unsafe(naked)]
pub(super) unsafe extern "C" fn land(regs: *const Regs, payload: usize, selector: usize) -> ! {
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
