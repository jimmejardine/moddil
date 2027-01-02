//! Running compiled code, whichever code generator made it, and reading the values it observes:
//! `unsafe` is allowed here, to call the code and to read its values' bytes while they are alive.

#![allow(unsafe_code)]

use moddil_cast::Fit;
use moddil_mir::{CompileError, Site};
use moddil_sema::Ty;
use std::sync::{Mutex, PoisonError};

use crate::show::{Memory, Show};
use crate::{Asserted, Native, Observed};

/// How much stack a run has: deep enough for the frames `moddil-rt` lets a run have.
const STACK: usize = 512 * 1024 * 1024;

/// What the observer needs while a run goes on: the sites, the layouts, and what it has seen.
/// Under a lock, as the run's tasks observe at once under the parallel runtime.
struct Seen<'a> {
    sites: &'a [Site],
    show: Show<'a>,
    observed: Vec<Observed>,
    asserted: Asserted,
}

/// The process's own memory, read while the values the code shows are alive.
struct RawMemory;

impl Memory for RawMemory {
    fn bits(&self, addr: u64, n: u32) -> u128 {
        let mut bytes = [0u8; 16];
        // SAFETY: the renderer reads only inside live values the code hands it.
        unsafe {
            std::ptr::copy_nonoverlapping(
                addr.fit::<usize>() as *const u8,
                bytes.as_mut_ptr(),
                n as usize,
            );
        }
        u128::from_le_bytes(bytes)
    }

    fn bytes(&self, addr: u64, n: usize) -> Vec<u8> {
        if n == 0 {
            return Vec::new();
        }
        // SAFETY: as above.
        unsafe { std::slice::from_raw_parts(addr.fit::<usize>() as *const u8, n).to_vec() }
    }
}

/// `moddil-rt`'s observer: renders the value at `addr`, which task `task` observes, for `site`.
fn observe(cx: *const (), task: usize, site: u32, addr: *const u8) {
    // SAFETY: `cx` is the `Seen` the run installed, alive until the run's threads have ended and
    // the observer is removed; a shared borrow, as another thread of the run may have one.
    let seen = unsafe { &*cx.cast::<Mutex<Seen<'_>>>() };
    let mut seen = seen.lock().unwrap_or_else(PoisonError::into_inner);
    let seen = &mut *seen;
    match seen.sites.get(site as usize) {
        Some(Site::Observe(file, range, ty)) => {
            let ty = ty.clone();
            // SAFETY: the generated code passes the address of a live value of type `ty`.
            let text = seen.show.render(&RawMemory, &ty, addr as u64);
            seen.observed.push((*file, *range, text));
        }
        Some(Site::Part(of, range, ty, first)) => {
            let text = ty.clone().map(|ty| {
                // SAFETY: as above, for an evaluated part.
                seen.show.render(&RawMemory, &ty, addr as u64)
            });
            seen.asserted.part(task, *of, *first, *range, text);
        }
        _ => {}
    }
}

/// An entry point of compiled code loaded in this process, whichever code generator made
/// it, with what a run of it is reported from.
pub struct Loaded<'a> {
    /// Its trampoline's address, a `fn(out: *mut u8, err: *mut u8) -> i8` in the platform's
    /// C convention.
    pub entry: usize,
    /// The address of what drops its result, a `fn(out: *mut u8) -> i8`.
    pub drop_result: usize,
    /// Its result's type.
    pub ret: &'a Ty,
    /// The types of the errors it can fail with.
    pub errors: &'a [Ty],
    /// The code's sites, by their numbers.
    pub sites: &'a [Site],
    /// The program's items.
    pub items: &'a moddil_sema::ItemTree,
    /// The types its vtables are of, by their numbers.
    pub dyn_types: &'a [Ty],
    /// The program's files: each one's path and text.
    pub files: &'a [(String, String)],
}

impl Loaded<'_> {
    /// Runs the entry point, on a thread of its own with a large stack: the values it observed, and
    /// its result as Moddil source, or the trap. With it, if the result is an `ExitCode`, the
    /// process's exit code for it (`main.exit.1`). For a run of `main`, `os` holds the program's
    /// arguments: the run has the OS (`os.1`). `options` say how its tasks run (`task.runtime.1`).
    /// Each run begins afresh (`moddil_rt::begin_run`), so an entry runs any number of times, under
    /// many seeds.
    ///
    /// # Panics
    ///
    /// If the thread it runs on cannot be made, or the code panics.
    pub fn run(
        &self,
        os: Option<Vec<String>>,
        options: crate::Options,
    ) -> (Vec<Observed>, Result<String, Native>, Option<u8>) {
        let (ptr, drop_ptr) = (self.entry, self.drop_result);
        let (sites, items, ret) = (self.sites, self.items, self.ret);
        let dyn_types = self.dyn_types;
        let errors = self.errors;
        let host = crate::host::HostData {
            sites: self.sites,
            files: self.files,
        };
        let host = &host;
        // What the run writes is kept where this thread's writes are, if they are.
        let kept = moddil_host::kept();
        let (status, text, observed, (record, shown_suppressed), leaked, mut asserted, exit) =
            std::thread::scope(|s| {
                std::thread::Builder::new()
                    .stack_size(STACK)
                    .spawn_scoped(s, move || {
                        moddil_host::keep(kept);
                        // A new run, its tasks' threads joining this one's.
                        moddil_rt::begin_run();
                        // A run of `main` draws its hash seed from the OS unless given one; a
                        // test's is 0 unless given one (`coll.hash.2`).
                        let hash_seed = match options.hash_seed {
                            None if os.is_none() => Some(0),
                            given => given,
                        };
                        if let Some(args) = os {
                            moddil_rt::set_os(args);
                        }
                        moddil_rt::set_seed(options.seed);
                        moddil_rt::set_hash_seed(hash_seed);
                        moddil_rt::set_test_settings(options.settings);
                        if let Some(n) = options.workers {
                            moddil_rt::set_cores(n);
                        }
                        if options.parallel {
                            moddil_rt::set_workers(options.workers);
                        }
                        moddil_rt::set_host(std::ptr::from_ref(host) as usize);
                        moddil_rt::set_trap_text(crate::host::trap_text);
                        let live = moddil_rt::live();
                        let seen = Mutex::new(Seen {
                            sites,
                            show: Show::new(items, dyn_types, moddil_layout::NATIVE_WORD),
                            observed: Vec::new(),
                            asserted: Asserted::default(),
                        });
                        moddil_rt::set_observer(Some((observe, (&raw const seen).cast())));
                        let mut layouts =
                            moddil_layout::Layouts::new(items, moddil_layout::NATIVE_WORD);
                        // Room for any result, aligned for any field.
                        let size = layouts.of(ret).map_or(16, |l| l.size.max(16)) as usize;
                        let mut out = vec![0u128; size.div_ceil(16)];
                        // And for any error, after its id.
                        let room = errors
                            .iter()
                            .map(|t| layouts.of(t).map_or(0, |l| l.size))
                            .max()
                            .unwrap_or(0) as usize;
                        let mut err = vec![0u128; (8 + room).div_ceil(16).max(1)];
                        // SAFETY: `ptr` is the finished entry trampoline, whose signature is
                        // `fn(*mut u8, *mut u8) -> i8` in the platform's C calling convention; the
                        // module that owns its memory lives until this scope ends; `out` has room
                        // for the result and `err` for an error.
                        let entry: extern "C" fn(*mut u8, *mut u8) -> i8 =
                            unsafe { std::mem::transmute::<usize, _>(ptr) };
                        let status = entry(out.as_mut_ptr().cast(), err.as_mut_ptr().cast());
                        // Every task has ended, or (after a trap) is ending, running no more code.
                        moddil_rt::end_run();
                        moddil_rt::set_observer(None);
                        let mut seen = seen.into_inner().unwrap_or_else(PoisonError::into_inner);
                        let text = match status {
                            // SAFETY: the run returned, so `out` holds a value of type `ret`.
                            0 => Some(seen.show.render(&RawMemory, ret, out.as_ptr() as u64)),
                            // SAFETY: the run failed, so `err` holds an error of those types.
                            2 => Some(seen.show.error(&RawMemory, errors, err.as_ptr() as u64)),
                            _ => None,
                        };
                        // SAFETY: as for the text, when the run returned.
                        let exit = (status == 0)
                            .then(|| seen.show.exit_code(&RawMemory, ret, out.as_ptr() as u64))
                            .flatten();
                        // Once shown, the result is dropped; then a run that returned has freed
                        // everything it allocated.
                        let mut leaked = 0;
                        let mut status = status;
                        if status == 0 {
                            // SAFETY: `drop_ptr` is the finished `drop_result`, of the same
                            // signature as the entry, and `out` holds the result it drops.
                            let drop: extern "C" fn(*mut u8) -> i8 =
                                unsafe { std::mem::transmute::<usize, _>(drop_ptr) };
                            status = drop(out.as_mut_ptr().cast());
                            if status == 0 {
                                leaked = moddil_rt::live() - live;
                            }
                        }
                        // The errors suppressed with an error that left the run, shown while they
                        // are still there, then let go (`err.suppressed.1`).
                        let record = moddil_rt::take();
                        let suppressed: Vec<String> = record
                            .suppressed
                            .iter()
                            .map(|&(id, at)| {
                                crate::report::show_error(
                                    items,
                                    self.sites,
                                    &mut seen.show,
                                    &RawMemory,
                                    id,
                                    at,
                                )
                            })
                            .collect();
                        moddil_rt::release();
                        (
                            status,
                            text,
                            seen.observed,
                            (record, suppressed),
                            leaked,
                            seen.asserted,
                            exit,
                        )
                    })
                    .expect("a thread to run on")
                    .join()
                    .expect("native code does not panic")
            });
        let result = match text {
            Some(_) if status == 0 && leaked != 0 => Err(Native::Leak(leaked)),
            Some(t) if status == 0 => Ok(t),
            // The error left the run: where the last `fail` was.
            Some(t) if status == 2 => match record.failed.map(|s| &self.sites[s as usize]) {
                Some(Site::Fail(file, range)) => Err(Native::Failed(
                    *file,
                    *range,
                    t,
                    crate::report::trace_steps(self.sites, &record.trace),
                    shown_suppressed,
                )),
                _ => Err(Native::Unsupported(CompileError::internal(
                    "an error without a site",
                ))),
            },
            _ => match record.trap {
                Some(t) => Err(match crate::report::reported(self.sites, &t) {
                    Native::Trap(class, file, range, _, _, reason) => {
                        let parts = asserted.take(self.sites, &t);
                        Native::Trap(class, file, range, parts, record.waits, reason)
                    }
                    other => other,
                }),
                None => Err(Native::Unsupported(CompileError::internal(
                    "a trap without a site",
                ))),
            },
        };
        (observed, result, exit)
    }
}
