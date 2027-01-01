//! The baton in WebAssembly (`task.sched.1`), through JSPI: each task is a call the host started
//! as a promising one. Handing over calls the host's suspending `moddil_host_switch`, which
//! resumes the next task's call and returns once this one's turn comes again. The code and the
//! glue are slots in the program's table, called through the shim module the program is linked
//! with.

#![allow(unsafe_code)]

use moddil_cast::{Fit, Low};
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::{Arc, MutexGuard};

use crate::run::{Ctx, Start, State, ctx, enter_task, me, resumed, run_task};

/// A task's code: its slot in the program's table.
pub type TaskFn = u32;

/// A value's drop glue: its slot in the program's table.
pub type DropFn = NonZeroU32;

/// A task to start, as a WASM module writes it: as native code's, but the code and the drop
/// glue slots in the program's table (0 for none), each a 32-bit word as the captures' address
/// is.
#[repr(C)]
pub struct TaskSpec {
    /// Its code's slot.
    pub code: TaskFn,
    /// Its closure's captures, which it owns.
    pub captures: *mut u8,
    /// The captures' size.
    pub size: u64,
    /// The captures' alignment.
    pub align: u64,
    /// Its argument: the scope's borrow, for a scope's body.
    pub arg: u64,
    /// How many bytes its result has.
    pub out: u64,
    /// How many bytes its error may have.
    pub err: u64,
    /// Its result's drop glue's slot, or 0.
    pub drop: u32,
    /// Its error's drop glue's slot, or 0.
    pub err_drop: u32,
    /// Its error set's members' `Error` vtables, as native code's, or 0.
    pub err_vtables: u32,
}

#[link(wasm_import_module = "host")]
unsafe extern "C" {
    /// Resumes task `next` (starting it, if it has not run), and returns once this task's
    /// turn comes again: 0, or 1 if the run is aborted. It suspends this task's call.
    fn moddil_host_switch(next: u32) -> u32;
    /// Resumes task `next` once the running task's call has returned.
    fn moddil_host_resume(next: u32);
    /// Resumes every task waiting, to unwind: the run is aborted.
    fn moddil_host_abort();
}

#[link(wasm_import_module = "shim")]
unsafe extern "C" {
    /// Calls the task code in slot `code`.
    fn moddil_call_task(code: u32, captures: *mut u8, arg: u64, out: *mut u8, err: *mut u8) -> i32;
    /// Calls the drop glue in slot `f`.
    fn moddil_call_drop(f: u32, p: *mut u8) -> i32;
}

/// What the baton keeps for a run: the tasks not yet started, and what those waiting keep
/// of the thread's state.
#[derive(Default)]
pub(crate) struct Baton {
    pending: HashMap<usize, Start>,
    locals: HashMap<usize, crate::run::TaskLocals>,
}

/// Queues task `t`: the host starts its call when it first gets the turn.
pub(crate) fn start(s: &mut State, _: &Arc<Ctx>, t: usize, spec: Start) {
    s.baton.pending.insert(t, spec);
}

/// The task given the one turn since this was last asked, if one was.
fn given(s: &mut State) -> Option<usize> {
    s.turns.take_fresh().last().copied()
}

/// Goes on with the task holding the one turn, and waits for this one's: 0, or 1 if the
/// run is aborted.
pub(crate) fn wait_turn<'a>(
    c: &'a Ctx,
    mut s: MutexGuard<'a, State>,
) -> Result<MutexGuard<'a, State>, u8> {
    let me = me();
    let next = given(&mut s).unwrap_or(me);
    if next == me {
        return if s.aborted { Err(1) } else { Ok(s) };
    }
    s.baton.locals.insert(me, crate::run::save_locals());
    drop(s);
    // SAFETY: the host's function takes a task's number.
    let r = unsafe { moddil_host_switch(next.fit::<u32>()) };
    enter_task(&ctx(), me);
    let locals = c.lock().baton.locals.remove(&me);
    crate::run::restore_locals(locals.unwrap_or_default());
    if r != 0 { Err(1) } else { resumed(c) }
}

/// Task `t` has ended.
pub(crate) fn ended(_: &mut State, _: usize) {}

/// WASM's one thread has one priority.
pub(crate) fn lend(_: &State, _: usize) {}

pub(crate) fn relend() {}

/// How many of executor `e`'s tasks run at once: one, as every task does here.
pub(crate) fn workers_of(_: &State, _: i64) -> usize {
    1
}

/// Asks the host to go on with whoever the state says: the task holding the turn, or, in
/// an aborted run, every one waiting.
pub(crate) fn pass_on(_: &Ctx, s: &mut State) {
    let next = given(s).unwrap_or(0);
    // SAFETY: the host's functions take a task's number, or nothing.
    unsafe {
        if s.aborted {
            moddil_host_abort();
        } else {
            moddil_host_resume(next.fit::<u32>());
        }
    }
}

/// As [`pass_on`], for a task that has ended.
pub(crate) fn pass_on_ended(c: &Ctx, s: &mut State) {
    pass_on(c, s);
}

/// At a safe point of an aborted run (WASM has none: its code checks for none).
pub(crate) fn abandon() {}

/// WASM's one thread has no blocking calls to move: its runtime is never parallel.
pub(crate) fn begin_call(_: &Arc<Ctx>, _: MutexGuard<'_, State>) -> u8 {
    0
}

pub(crate) fn end_call(_: &Arc<Ctx>, _: MutexGuard<'_, State>) -> u8 {
    0
}

/// WASM's one thread runs a task until it suspends.
pub(crate) fn slice_over() -> bool {
    false
}

/// Runs a task's code.
pub(crate) fn call_code(spec: &Start, out: *mut u8, err: *mut u8) -> i8 {
    // SAFETY: the shim calls the program's code in the slot the program gave.
    unsafe { moddil_call_task(spec.code, spec.captures as *mut u8, spec.arg, out, err).low::<i8>() }
}

/// Drops the value at `p` with glue `d`.
pub(crate) fn call_drop(d: DropFn, p: *mut u8) -> i8 {
    // SAFETY: the shim calls the program's glue in the slot the program gave.
    unsafe { moddil_call_drop(d.get(), p).low::<i8>() }
}

/// `drop`, the `TaskSpec` word naming a task's drop glue, as the glue.
pub(crate) fn drop_of(d: u32) -> Option<DropFn> {
    NonZeroU32::new(d)
}

/// Task `t`'s call, which the host starts the first time `t` gets the turn: its code, run
/// to its end.
pub fn task(t: usize) {
    let c = ctx();
    enter_task(&c, t);
    crate::run::restore_locals(crate::run::TaskLocals::default());
    let Some(spec) = c.lock().baton.pending.remove(&t) else {
        return;
    };
    run_task(&c, t, spec);
}
