//! Running what Cranelift compiled in process: `unsafe` is allowed here, to register its
//! unwinding tables, and where that code's memory is mapped ([`crate::arena`]).

#![allow(unsafe_code)]

use moddil_backend::{Loaded, Native, Observed, Options};

use crate::lower::Compiled;

/// Registers the unwinding table of `module`, finished, whose data is `table`, with the runtime:
/// until the registration is dropped, with the module.
pub(crate) fn register_unwinding(
    module: &cranelift_jit::JITModule,
    table: cranelift_module::DataId,
) -> moddil_rt::unwind::Registration {
    let (at, _) = module.get_finalized_data(table);
    // SAFETY: the lowering wrote the table as the runtime reads it, its functions' addresses
    // relocated; the module, and so its code, lives as long as the registration.
    unsafe { moddil_rt::unwind::register(at) }
}

impl Compiled<'_> {
    /// Runs entry point `k`, on a thread of its own with a large stack: the values it observed,
    /// and its result as Moddil source, or the trap.
    /// With it, if the result is an `ExitCode`, the process's exit code for it (`main.exit.1`).
    /// For a run of `main`, `os` holds the program's arguments: the run has the OS (`os.1`).
    /// `options` say how its tasks run (`task.runtime.1`). Each run begins afresh
    /// (`moddil_rt::begin_run`), so an entry runs any number of times, under many seeds.
    pub(crate) fn run(
        &self,
        k: usize,
        os: Option<Vec<String>>,
        options: Options,
    ) -> (Vec<Observed>, Result<String, Native>, Option<u8>) {
        let entry = &self.entries[k];
        Loaded {
            entry: entry.entry,
            drop_result: entry.drop_result,
            ret: &entry.ret,
            errors: &entry.errors,
            sites: &self.sites,
            items: self.items,
            dyn_types: &self.dyn_types,
            files: &self.files,
        }
        .run(os, options)
    }
}
