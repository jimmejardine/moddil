//! From a module to an object file: the target's machine ([`Machine`]), LLVM's optimisation
//! passes and its code generator. `unsafe` is allowed here, for the calls of LLVM's C API.

#![allow(unsafe_code)]

use moddil_mir::CompileError;
use std::ffi::{CStr, CString};

use moddil_layout::TargetSpec;
use moddil_layout::target::Cpu;

use crate::ffi::{self, Api};
use crate::ir::Ir;

/// How much LLVM optimises.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opt {
    /// Not at all: the code as it is lowered.
    None,
    /// What a release build gets (`default<O2>`).
    Speed,
}

/// LLVM's code generator for a target.
pub(crate) struct Machine {
    api: &'static Api,
    machine: ffi::Machine,
    triple: CString,
    opt: Opt,
}

impl Drop for Machine {
    fn drop(&mut self) {
        // SAFETY: the machine is this one's own.
        unsafe { (self.api.LLVMDisposeTargetMachine)(self.machine) }
    }
}

/// LLVM's text at `text`, which is then given back to it.
fn owned(api: &Api, text: *mut std::ffi::c_char) -> CString {
    if text.is_null() {
        return CString::default();
    }
    // SAFETY: LLVM's text is a C string, which `LLVMDisposeMessage` frees.
    unsafe {
        let own = CStr::from_ptr(text).to_owned();
        (api.LLVMDisposeMessage)(text);
        own
    }
}

impl Machine {
    /// The code generator for `spec`: its triple, its processor and its features (the build
    /// machine's own for [`Cpu::Native`]), for position-independent code.
    ///
    /// # Errors
    ///
    /// A target this LLVM has no code generator for.
    pub(crate) fn new(
        api: &'static Api,
        spec: &TargetSpec,
        opt: Opt,
    ) -> Result<Machine, CompileError> {
        let triple = CString::new(spec.triple()).map_err(CompileError::internal)?;
        let mut target = ffi::Target::NULL;
        let mut why = std::ptr::null_mut();
        // SAFETY: the triple is a C string, and the two places take a target and a message.
        let failed = unsafe {
            (api.LLVMGetTargetFromTriple)(triple.as_ptr(), &raw mut target, &raw mut why)
        };
        if failed != 0 {
            return Err(CompileError::host(format!(
                "this LLVM has no code generator for {}: {}",
                spec.name(),
                ffi::message(api, why)
            )));
        }
        let (cpu, features) = match spec.cpu {
            Cpu::Native => {
                if !spec.is_host() {
                    return Err(CompileError::host(format!(
                        "`+native` is the processor of this machine ({}), not one of {}",
                        TargetSpec::host().name(),
                        spec.name()
                    )));
                }
                // SAFETY: both give a message to dispose of.
                unsafe {
                    (
                        owned(api, (api.LLVMGetHostCPUName)()),
                        owned(api, (api.LLVMGetHostCPUFeatures)()),
                    )
                }
            }
            Cpu::Baseline => {
                let features: Vec<String> =
                    spec.features().iter().map(|f| format!("+{f}")).collect();
                (
                    CString::new(spec.cpu_name()).map_err(CompileError::internal)?,
                    CString::new(features.join(",")).map_err(CompileError::internal)?,
                )
            }
        };
        // `LLVMCodeGenOptLevel`: none, or the default; `LLVMRelocPIC`; the default code model.
        let level = match opt {
            Opt::None => 0,
            Opt::Speed => 2,
        };
        // SAFETY: a target LLVM gave, and C strings.
        let machine = unsafe {
            (api.LLVMCreateTargetMachine)(
                target,
                triple.as_ptr(),
                cpu.as_ptr(),
                features.as_ptr(),
                level,
                2,
                0,
            )
        };
        if machine.is_null() {
            return Err(CompileError::host(format!(
                "LLVM made no code generator for {}",
                spec.name()
            )));
        }
        Ok(Machine {
            api,
            machine,
            triple,
            opt,
        })
    }

    /// Makes `ir` a module for this machine: its triple and its data layout.
    pub(crate) fn describe(&self, ir: &Ir) {
        // SAFETY: the module and the machine are alive; the layout is disposed of once the
        // module has copied it.
        unsafe {
            (self.api.LLVMSetTarget)(ir.module, self.triple.as_ptr());
            let layout = (self.api.LLVMCreateTargetDataLayout)(self.machine);
            (self.api.LLVMSetModuleDataLayout)(ir.module, layout);
            (self.api.LLVMDisposeTargetData)(layout);
        }
    }

    /// Optimises `ir` and compiles it: an object file's bytes.
    ///
    /// # Errors
    ///
    /// A module LLVM's verifier refuses, and what its passes or its code generator say.
    pub(crate) fn object(&self, ir: &Ir) -> Result<Vec<u8>, CompileError> {
        if moddil_env::LLVM_IR.is_set() {
            eprintln!("{}", ir.text());
        }
        ir.verify()?;
        let api = self.api;
        if self.opt == Opt::Speed {
            // SAFETY: the module and the machine are alive, and the options are disposed of.
            let failed = unsafe {
                let options = (api.LLVMCreatePassBuilderOptions)();
                let error =
                    (api.LLVMRunPasses)(ir.module, c"default<O2>".as_ptr(), self.machine, options);
                (api.LLVMDisposePassBuilderOptions)(options);
                error
            };
            if !failed.is_null() {
                // SAFETY: the error gives its message, which is then disposed of.
                let why = unsafe {
                    let text = (api.LLVMGetErrorMessage)(failed);
                    let own = CStr::from_ptr(text).to_string_lossy().into_owned();
                    (api.LLVMDisposeErrorMessage)(text);
                    own
                };
                return Err(CompileError::internal(format!("LLVM's passes: {why}")));
            }
        }
        let mut why = std::ptr::null_mut();
        let mut buffer = ffi::Buffer::NULL;
        // SAFETY: the module and the machine are alive; file type 1 is an object.
        let failed = unsafe {
            (api.LLVMTargetMachineEmitToMemoryBuffer)(
                self.machine,
                ir.module,
                1,
                &raw mut why,
                &raw mut buffer,
            )
        };
        if failed != 0 {
            return Err(CompileError::internal(format!(
                "LLVM's code generator: {}",
                ffi::message(api, why)
            )));
        }
        // SAFETY: the buffer holds the object's bytes until it is disposed of.
        unsafe {
            let bytes = std::slice::from_raw_parts(
                (api.LLVMGetBufferStart)(buffer).cast::<u8>(),
                (api.LLVMGetBufferSize)(buffer),
            )
            .to_vec();
            (api.LLVMDisposeMemoryBuffer)(buffer);
            Ok(bytes)
        }
    }
}
