//! The runtime as the compiled code names it: `moddil-rt`'s functions ([`RtFn`]) and words
//! ([`RtData`]), imported into the module with the signatures the runtime's table gives.

use cranelift_codegen::ir::{AbiParam, types};
use cranelift_module::{DataId, FuncId, Linkage, Module};
use moddil_mir::CompileError;
use moddil_rt::{Abi, RtData, RtFn};

use super::Threads;

/// The runtime's functions and words, imported.
pub(super) struct Rt {
    /// Each function, by its number.
    fns: Vec<FuncId>,
    /// The words, in code that may run on several threads: the running task's number, and the
    /// word set when the running task is to give way.
    words: Option<(DataId, DataId)>,
}

impl Rt {
    /// Imports the runtime into `module`, for code that runs on `threads`.
    pub(super) fn import<M: Module>(module: &mut M, threads: Threads) -> Result<Rt, CompileError> {
        let ptr = module.target_config().pointer_type();
        let ty = |a: Abi| match a {
            Abi::I8 => types::I8,
            Abi::I32 => types::I32,
            Abi::I64 => types::I64,
            Abi::F32 => types::F32,
            Abi::F64 => types::F64,
            Abi::Ptr => ptr,
        };
        let mut fns = Vec::with_capacity(RtFn::ALL.len());
        for f in RtFn::ALL {
            let mut sig = module.make_signature();
            sig.params
                .extend(f.params().iter().map(|&p| AbiParam::new(ty(p))));
            sig.returns.extend(f.result().map(|r| AbiParam::new(ty(r))));
            let id = module
                .declare_function(f.symbol(), Linkage::Import, &sig)
                .map_err(CompileError::internal)?;
            fns.push(id);
        }
        let mut word = |d: RtData| {
            module
                .declare_data(d.symbol(), Linkage::Import, false, false)
                .map_err(CompileError::internal)
        };
        let words = match threads {
            Threads::One => None,
            Threads::Many => Some((word(RtData::Task)?, word(RtData::Limit)?)),
        };
        Ok(Rt { fns, words })
    }

    /// Function `f`, to call.
    pub(super) fn func(&self, f: RtFn) -> FuncId {
        self.fns[f as usize]
    }

    /// The running task's number, which code that may run on several threads reads with one
    /// load (a one-thread build calls [`RtFn::TaskId`] instead).
    pub(super) fn running(&self) -> Option<DataId> {
        self.words.map(|(task, _)| task)
    }

    /// In code that may run on several threads, the word a call compares its depth with
    /// ([`RtFn::AtLimit`]), which is 0 when the running task is to give way (at a loop's
    /// back-edge, by a call of [`RtFn::SafePoint`]).
    pub(super) fn preempt(&self) -> Option<DataId> {
        self.words.map(|(_, limit)| limit)
    }
}
