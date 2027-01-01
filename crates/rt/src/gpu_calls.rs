//! What compiled code asks the GPU for: a launch of a kernel's instances, what it gives, and
//! what it shows.

#![allow(unsafe_code)]

use moddil_cast::Low;
use std::cell::Cell;

use crate::run::with_os;

/// A `&[u8]` as Moddil lays one out, which compiled code gives slices of (`gpu.memory.2`): its
/// address, then its length, a word each.
#[repr(C)]
pub(crate) struct Bytes {
    pub(crate) address: *const u8,
    pub(crate) length: usize,
}

/// `core::gpu::start` (`gpu.launch.1`): starts kernel `source` (`sn` bytes at `sp`) with the
/// `pn` bytes of parameters at `pp` and the memory they hold (`gpu.memory.2`: the `mn` slices
/// at `mp`, each a `&[u8]` as Moddil lays one out), over a `width` by `height` image, as `mode`
/// says (1 show it, 2 read it back), without waiting for it: the launch's number, or 0 if none
/// started. Only a run of `main` has a GPU, and only in a browser: a test's never does, so it
/// replays.
///
/// # Safety
///
/// Each pointer points to as many bytes, or slices, as its length says, and each slice to as
/// many bytes as it says.
#[allow(unsafe_code, clippy::too_many_arguments)]
#[unsafe(export_name = "moddil_rt_gpu_start")]
pub unsafe extern "C" fn gpu_start(
    sp: *const u8,
    sn: u64,
    pp: *const u8,
    pn: u64,
    mp: *const u8,
    mn: u64,
    width: u64,
    height: u64,
    tile_width: u64,
    tile_height: u64,
    mode: u64,
) -> u64 {
    if !with_os(|os| os.is_some()) {
        return 0;
    }
    // SAFETY: as the caller promises.
    let (source, params, memory) = unsafe {
        (
            std::str::from_utf8_unchecked(std::slice::from_raw_parts(sp, sn.low::<usize>())),
            std::slice::from_raw_parts(pp, pn.low::<usize>()),
            std::slice::from_raw_parts(mp.cast::<Bytes>(), mn.low::<usize>()),
        )
    };
    u64::from(crate::sys::os::gpu_start(
        source,
        params,
        memory,
        width.cast_signed(),
        height.cast_signed(),
        (tile_width.low::<u32>(), tile_height.low::<u32>()),
        mode.low::<u32>(),
    ))
}

/// `core::gpu::collect` (`gpu.launch.1`): the pixels launch `launch` read back, into the `on`
/// words at `op`: how many.
///
/// # Safety
///
/// `op` points to `on` writable words.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_gpu_collect")]
pub unsafe extern "C" fn gpu_collect(launch: u64, op: *mut u32, on: u64) -> u64 {
    if !with_os(|os| os.is_some()) {
        return 0;
    }
    // SAFETY: as the caller promises.
    let out = unsafe { std::slice::from_raw_parts_mut(op, on.low::<usize>()) };
    u64::from(crate::sys::os::gpu_collect(launch.low::<u32>(), out))
}

/// `core::gpu::trap_tile` (`gpu.trap.2`): which tile's instance launch `launch` trapped in,
/// counted row by row, or -1.
#[unsafe(export_name = "moddil_rt_gpu_trap_tile")]
pub extern "C" fn gpu_trap_tile(launch: u64) -> u64 {
    if !with_os(|os| os.is_some()) {
        return (-1i64).cast_unsigned();
    }
    i64::from(crate::sys::os::gpu_trap_tile(launch.low::<u32>())).cast_unsigned()
}

/// What a trap in the kernel instance for the tile at (`x`, `y`) says of it (`gpu.trap.2`), as
/// the interpreter says it.
fn instance_note(x: i64, y: i64) -> String {
    format!("in the kernel instance of the tile at ({x}, {y})")
}

thread_local! {
    /// The kernel instance this thread runs, by its tile's place in the image (`gpu.trap.2`):
    /// a kernel does not suspend, so the thread is in it until it ends, or traps.
    static INSTANCE: Cell<Option<(i64, i64)>> = const { Cell::new(None) };
}

/// What a trap notes of the kernel instance this thread is in, if it is in one: no longer, as
/// the trap leaves it.
pub(crate) fn left_instance() -> Option<String> {
    INSTANCE.with(Cell::take).map(|(x, y)| instance_note(x, y))
}

/// `core::gpu::instance` (`gpu.trap.2`): the code that follows, until `instance_end`, is the
/// kernel instance for the tile at (`x`, `y`), which a trap in it names.
#[unsafe(export_name = "moddil_rt_gpu_instance")]
pub extern "C" fn gpu_instance(x: u64, y: u64) {
    INSTANCE.with(|i| i.set(Some((x.cast_signed(), y.cast_signed()))));
}

/// `core::gpu::instance_end` (`gpu.trap.2`): the kernel instance has ended.
#[unsafe(export_name = "moddil_rt_gpu_instance_end")]
pub extern "C" fn gpu_instance_end() {
    INSTANCE.with(|i| i.set(None));
}

/// `core::gpu::release` (`gpu.launch.1`): launch `launch` is given up.
#[unsafe(export_name = "moddil_rt_gpu_release")]
pub extern "C" fn gpu_release(launch: u64) {
    if with_os(|os| os.is_some()) {
        crate::sys::os::gpu_release(launch.low::<u32>());
    }
}

/// `core::gpu::show` (`gpu.1`): shows the `n` pixels at `p`, a `width` by `height` image drawn
/// on the CPU, in the page. Only a run of `main` in a browser has a page.
///
/// # Safety
///
/// `p` points to `n` words.
#[unsafe(export_name = "moddil_rt_gpu_show")]
pub unsafe extern "C" fn gpu_show(p: *const u32, n: u64, width: u64, height: u64) {
    if !with_os(|os| os.is_some()) {
        return;
    }
    // SAFETY: as the caller promises.
    let pixels = unsafe { std::slice::from_raw_parts(p, n.low::<usize>()) };
    crate::sys::os::gpu_show(pixels, width.cast_signed(), height.cast_signed());
}

/// `core::gpu::frame` (`gpu.1`): the next frame's 8 words into `out`. Outside a run of `main`
/// (a test) there is no window, so the frame asks to stop.
///
/// # Safety
///
/// `out` points to 8 writable words.
#[unsafe(export_name = "moddil_rt_gpu_frame")]
pub unsafe extern "C" fn gpu_frame(out: *mut i64) {
    let mut words = [0, 0, 0, 0, 0, 0, 0, 1];
    if with_os(|os| os.is_some()) {
        crate::sys::os::gpu_frame(&mut words);
    }
    // SAFETY: as the caller promises.
    unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), out, 8) };
}
