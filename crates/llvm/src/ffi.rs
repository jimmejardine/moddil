//! LLVM's C API, as much of it as the lowering calls: bindings of our own to the one pinned
//! major version ([`MAJOR`]), found and loaded when a build first asks for it ([`api`]), so
//! the compiler builds, and is checked, on a machine with no LLVM.
//!
//! The library is `LLVM-C.dll` under Windows and `libLLVM.so` elsewhere: in the `bin` or
//! `lib` of the directory `MODDIL_LLVM_DIR` names, then of the places an LLVM is installed
//! to, then wherever the system's loader finds one.

#![allow(unsafe_code, non_snake_case, missing_docs, clippy::upper_case_acronyms)]

use std::ffi::{c_char, c_int, c_uint, c_void};
use std::path::PathBuf;
use std::sync::OnceLock;

use libloading::Library;

/// The LLVM major version the lowering is written for.
pub(crate) const MAJOR: u32 = 22;

macro_rules! opaque {
    ($($name:ident),*) => {
        $(
            #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
            #[repr(transparent)]
            pub(crate) struct $name(pub(crate) *mut c_void);

            impl $name {
                /// No such thing.
                #[allow(dead_code)]
                pub(crate) const NULL: $name = $name(std::ptr::null_mut());

                #[allow(dead_code)]
                pub(crate) fn is_null(self) -> bool {
                    self.0.is_null()
                }
            }
        )*
    };
}

opaque!(
    Context,
    Module,
    Type,
    Value,
    Block,
    Builder,
    Attribute,
    Target,
    Machine,
    TargetData,
    Buffer,
    PassOptions,
    Error
);

pub(crate) type Bool = c_int;
type Str = *const c_char;

/// Linkages (`LLVMLinkage`).
pub(crate) const PRIVATE: c_int = 9;
/// Another module's, with its body here to read and not to emit.
pub(crate) const AVAILABLE_EXTERNALLY: c_int = 1;

/// Visibilities (`LLVMVisibility`).
pub(crate) const HIDDEN: c_int = 1;
/// `LLVMIntPredicate`.
pub(crate) mod int {
    pub(crate) const EQ: i32 = 32;
    pub(crate) const NE: i32 = 33;
    pub(crate) const UGT: i32 = 34;
    pub(crate) const UGE: i32 = 35;
    pub(crate) const ULT: i32 = 36;
    pub(crate) const ULE: i32 = 37;
    pub(crate) const SGT: i32 = 38;
    pub(crate) const SGE: i32 = 39;
    pub(crate) const SLT: i32 = 40;
    pub(crate) const SLE: i32 = 41;
}
/// `LLVMRealPredicate`.
pub(crate) mod real {
    pub(crate) const OEQ: i32 = 1;
    pub(crate) const OGT: i32 = 2;
    pub(crate) const OGE: i32 = 3;
    pub(crate) const OLT: i32 = 4;
    pub(crate) const OLE: i32 = 5;
    pub(crate) const UNO: i32 = 8;
    pub(crate) const UNE: i32 = 14;
}
/// `LLVMAtomicOrdering`'s sequentially consistent.
pub(crate) const SEQ_CST: c_int = 7;
/// `LLVMAtomicRMWBinOp`.
pub(crate) mod rmw {
    pub(crate) const XCHG: i32 = 0;
}
/// An attribute's place: the function itself.
pub(crate) const FUNCTION: c_uint = u32::MAX;

macro_rules! api {
    ($($name:ident($($p:ty),*) $(-> $r:ty)?;)*) => {
        /// The functions of the library, loaded.
        pub(crate) struct Api {
            _lib: Library,
            $(pub(crate) $name: unsafe extern "C" fn($($p),*) $(-> $r)?,)*
        }

        impl Api {
            fn of(lib: Library) -> Result<Api, String> {
                $(
                    // SAFETY: the symbol is the C API's function of this name, whose
                    // signature in LLVM's own headers is the one written here.
                    let $name = unsafe {
                        *lib.get::<unsafe extern "C" fn($($p),*) $(-> $r)?>(
                            concat!(stringify!($name), "\0").as_bytes(),
                        )
                        .map_err(|e| format!("{}: {e}", stringify!($name)))?
                    };
                )*
                Ok(Api { _lib: lib, $($name,)* })
            }
        }
    };
}

api! {
    LLVMGetVersion(*mut c_uint, *mut c_uint, *mut c_uint);
    LLVMContextCreate() -> Context;
    LLVMContextDispose(Context);
    LLVMModuleCreateWithNameInContext(Str, Context) -> Module;
    LLVMDisposeModule(Module);
    LLVMSetTarget(Module, Str);
    LLVMSetModuleDataLayout(Module, TargetData);
    LLVMPrintModuleToString(Module) -> *mut c_char;
    LLVMDisposeMessage(*mut c_char);
    LLVMVerifyModule(Module, c_int, *mut *mut c_char) -> Bool;

    LLVMIntTypeInContext(Context, c_uint) -> Type;
    LLVMFloatTypeInContext(Context) -> Type;
    LLVMDoubleTypeInContext(Context) -> Type;
    LLVMVoidTypeInContext(Context) -> Type;
    LLVMPointerTypeInContext(Context, c_uint) -> Type;
    LLVMArrayType2(Type, u64) -> Type;
    LLVMStructTypeInContext(Context, *const Type, c_uint, Bool) -> Type;
    LLVMFunctionType(Type, *const Type, c_uint, Bool) -> Type;
    LLVMTypeOf(Value) -> Type;
    LLVMGetIntTypeWidth(Type) -> c_uint;

    LLVMConstInt(Type, u64, Bool) -> Value;
    LLVMConstIntOfArbitraryPrecision(Type, c_uint, *const u64) -> Value;
    LLVMConstNull(Type) -> Value;
    LLVMConstBitCast(Value, Type) -> Value;
    LLVMConstIntToPtr(Value, Type) -> Value;
    LLVMGetUndef(Type) -> Value;
    LLVMConstStringInContext2(Context, Str, usize, Bool) -> Value;
    LLVMConstStructInContext(Context, *const Value, c_uint, Bool) -> Value;

    LLVMAddGlobal(Module, Type, Str) -> Value;
    LLVMSetInitializer(Value, Value);
    LLVMSetGlobalConstant(Value, Bool);
    LLVMSetLinkage(Value, c_int);
    LLVMSetVisibility(Value, c_int);
    LLVMSetAlignment(Value, c_uint);

    LLVMAddFunction(Module, Str, Type) -> Value;
    LLVMGetParam(Value, c_uint) -> Value;
    LLVMSetPersonalityFn(Value, Value);
    LLVMAppendBasicBlockInContext(Context, Value, Str) -> Block;
    LLVMGetEnumAttributeKindForName(Str, usize) -> c_uint;
    LLVMCreateEnumAttribute(Context, c_uint, u64) -> Attribute;
    LLVMCreateTypeAttribute(Context, c_uint, Type) -> Attribute;
    LLVMCreateStringAttribute(Context, Str, c_uint, Str, c_uint) -> Attribute;
    LLVMAddAttributeAtIndex(Value, c_uint, Attribute);
    LLVMAddCallSiteAttribute(Value, c_uint, Attribute);

    LLVMCreateBuilderInContext(Context) -> Builder;
    LLVMDisposeBuilder(Builder);
    LLVMPositionBuilderAtEnd(Builder, Block);
    LLVMGetInsertBlock(Builder) -> Block;
    LLVMBuildRet(Builder, Value) -> Value;
    LLVMBuildRetVoid(Builder) -> Value;
    LLVMBuildBr(Builder, Block) -> Value;
    LLVMBuildCondBr(Builder, Value, Block, Block) -> Value;
    LLVMBuildUnreachable(Builder) -> Value;
    LLVMBuildCall2(Builder, Type, Value, *const Value, c_uint, Str) -> Value;
    LLVMBuildInvoke2(Builder, Type, Value, *const Value, c_uint, Block, Block, Str) -> Value;
    LLVMBuildLandingPad(Builder, Type, Value, c_uint, Str) -> Value;
    LLVMSetCleanup(Value, Bool);
    LLVMAddClause(Value, Value);
    LLVMBuildAlloca(Builder, Type, Str) -> Value;
    LLVMBuildLoad2(Builder, Type, Value, Str) -> Value;
    LLVMBuildStore(Builder, Value, Value) -> Value;
    LLVMBuildGEP2(Builder, Type, Value, *const Value, c_uint, Str) -> Value;
    LLVMBuildInBoundsGEP2(Builder, Type, Value, *const Value, c_uint, Str) -> Value;
    LLVMBuildAdd(Builder, Value, Value, Str) -> Value;
    LLVMBuildSub(Builder, Value, Value, Str) -> Value;
    LLVMBuildMul(Builder, Value, Value, Str) -> Value;
    LLVMBuildSDiv(Builder, Value, Value, Str) -> Value;
    LLVMBuildUDiv(Builder, Value, Value, Str) -> Value;
    LLVMBuildSRem(Builder, Value, Value, Str) -> Value;
    LLVMBuildURem(Builder, Value, Value, Str) -> Value;
    LLVMBuildFAdd(Builder, Value, Value, Str) -> Value;
    LLVMBuildFSub(Builder, Value, Value, Str) -> Value;
    LLVMBuildFMul(Builder, Value, Value, Str) -> Value;
    LLVMBuildFDiv(Builder, Value, Value, Str) -> Value;
    LLVMBuildAnd(Builder, Value, Value, Str) -> Value;
    LLVMBuildOr(Builder, Value, Value, Str) -> Value;
    LLVMBuildXor(Builder, Value, Value, Str) -> Value;
    LLVMBuildShl(Builder, Value, Value, Str) -> Value;
    LLVMBuildLShr(Builder, Value, Value, Str) -> Value;
    LLVMBuildAShr(Builder, Value, Value, Str) -> Value;
    LLVMBuildNeg(Builder, Value, Str) -> Value;
    LLVMBuildNot(Builder, Value, Str) -> Value;
    LLVMBuildFNeg(Builder, Value, Str) -> Value;
    LLVMBuildICmp(Builder, c_int, Value, Value, Str) -> Value;
    LLVMBuildFCmp(Builder, c_int, Value, Value, Str) -> Value;
    LLVMBuildSelect(Builder, Value, Value, Value, Str) -> Value;
    LLVMBuildPhi(Builder, Type, Str) -> Value;
    LLVMAddIncoming(Value, *const Value, *const Block, c_uint);
    LLVMBuildTrunc(Builder, Value, Type, Str) -> Value;
    LLVMBuildZExt(Builder, Value, Type, Str) -> Value;
    LLVMBuildSExt(Builder, Value, Type, Str) -> Value;
    LLVMBuildSIToFP(Builder, Value, Type, Str) -> Value;
    LLVMBuildUIToFP(Builder, Value, Type, Str) -> Value;
    LLVMBuildFPTrunc(Builder, Value, Type, Str) -> Value;
    LLVMBuildFPExt(Builder, Value, Type, Str) -> Value;
    LLVMBuildPtrToInt(Builder, Value, Type, Str) -> Value;
    LLVMBuildIntToPtr(Builder, Value, Type, Str) -> Value;
    LLVMBuildBitCast(Builder, Value, Type, Str) -> Value;
    LLVMBuildExtractValue(Builder, Value, c_uint, Str) -> Value;
    LLVMBuildInsertValue(Builder, Value, Value, c_uint, Str) -> Value;
    LLVMBuildMemCpy(Builder, Value, c_uint, Value, c_uint, Value) -> Value;
    LLVMBuildMemMove(Builder, Value, c_uint, Value, c_uint, Value) -> Value;
    LLVMBuildMemSet(Builder, Value, Value, Value, c_uint) -> Value;
    LLVMBuildAtomicRMW(Builder, c_int, Value, Value, c_int, Bool) -> Value;
    LLVMBuildAtomicCmpXchg(Builder, Value, Value, Value, c_int, c_int, Bool) -> Value;
    LLVMSetOrdering(Value, c_int);
    LLVMLookupIntrinsicID(Str, usize) -> c_uint;
    LLVMGetIntrinsicDeclaration(Module, c_uint, *const Type, usize) -> Value;
    LLVMIntrinsicGetType(Context, c_uint, *const Type, usize) -> Type;

    LLVMInitializeX86TargetInfo();
    LLVMInitializeX86Target();
    LLVMInitializeX86TargetMC();
    LLVMInitializeX86AsmPrinter();
    LLVMInitializeAArch64TargetInfo();
    LLVMInitializeAArch64Target();
    LLVMInitializeAArch64TargetMC();
    LLVMInitializeAArch64AsmPrinter();
    LLVMGetTargetFromTriple(Str, *mut Target, *mut *mut c_char) -> Bool;
    LLVMCreateTargetMachine(Target, Str, Str, Str, c_int, c_int, c_int) -> Machine;
    LLVMDisposeTargetMachine(Machine);
    LLVMCreateTargetDataLayout(Machine) -> TargetData;
    LLVMDisposeTargetData(TargetData);
    LLVMTargetMachineEmitToMemoryBuffer(Machine, Module, c_int, *mut *mut c_char, *mut Buffer) -> Bool;
    LLVMGetBufferStart(Buffer) -> *const c_char;
    LLVMGetBufferSize(Buffer) -> usize;
    LLVMDisposeMemoryBuffer(Buffer);
    LLVMGetHostCPUName() -> *mut c_char;
    LLVMGetHostCPUFeatures() -> *mut c_char;
    LLVMCreatePassBuilderOptions() -> PassOptions;
    LLVMDisposePassBuilderOptions(PassOptions);
    LLVMRunPasses(Module, Str, Machine, PassOptions) -> Error;
    LLVMGetErrorMessage(Error) -> *mut c_char;
    LLVMDisposeErrorMessage(*mut c_char);
}

// SAFETY: the functions are plain addresses in a library that stays loaded, and LLVM's C API
// may be called from any thread (each context from one thread at a time, as its users here
// keep it).
unsafe impl Send for Api {}
// SAFETY: as above.
unsafe impl Sync for Api {}

/// Where the library may be: each directory an LLVM is installed to, the one
/// `MODDIL_LLVM_DIR` names first.
fn candidates() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("MODDIL_LLVM_DIR")
        .into_iter()
        .map(PathBuf::from)
        .collect();
    dirs.extend(
        [
            "C:/Program Files/LLVM",
            "/usr/lib/llvm-22",
            "/usr/local/opt/llvm",
            "/opt/homebrew/opt/llvm",
        ]
        .map(PathBuf::from),
    );
    let names: &[&str] = if cfg!(windows) {
        &["bin/LLVM-C.dll"]
    } else if cfg!(target_vendor = "apple") {
        &["lib/libLLVM.dylib", "lib/libLLVM-C.dylib"]
    } else {
        &["lib/libLLVM.so.22.1", "lib/libLLVM-22.so", "lib/libLLVM.so"]
    };
    let mut found: Vec<PathBuf> = dirs
        .iter()
        .flat_map(|d| names.iter().map(move |n| d.join(n)))
        .filter(|p| p.is_file())
        .collect();
    // Then by name alone, wherever the system's loader looks.
    found.extend(
        names
            .iter()
            .filter_map(|n| n.rsplit('/').next().map(PathBuf::from)),
    );
    found
}

fn load() -> Result<Api, String> {
    // `none` for a directory: no LLVM is used, though one is installed.
    if std::env::var_os("MODDIL_LLVM_DIR").is_some_and(|d| d == "none") {
        return Err("`MODDIL_LLVM_DIR` is `none`".to_string());
    }
    let mut why = Vec::new();
    for path in candidates() {
        // SAFETY: LLVM's own library, whose initialisers register its options.
        let lib = match unsafe { Library::new(&path) } {
            Ok(lib) => lib,
            Err(e) => {
                if path.is_absolute() {
                    why.push(format!("{}: {e}", path.display()));
                }
                continue;
            }
        };
        let api = Api::of(lib).map_err(|e| format!("{}: {e}", path.display()))?;
        let (mut major, mut minor, mut patch) = (0, 0, 0);
        // SAFETY: three places for the three numbers.
        unsafe { (api.LLVMGetVersion)(&raw mut major, &raw mut minor, &raw mut patch) };
        if major != MAJOR {
            return Err(format!(
                "{} is LLVM {major}.{minor}.{patch}, and this moddil is written for LLVM {MAJOR}",
                path.display()
            ));
        }
        // SAFETY: the targets' own initialisers, which take nothing.
        unsafe {
            (api.LLVMInitializeX86TargetInfo)();
            (api.LLVMInitializeX86Target)();
            (api.LLVMInitializeX86TargetMC)();
            (api.LLVMInitializeX86AsmPrinter)();
            (api.LLVMInitializeAArch64TargetInfo)();
            (api.LLVMInitializeAArch64Target)();
            (api.LLVMInitializeAArch64TargetMC)();
            (api.LLVMInitializeAArch64AsmPrinter)();
        }
        return Ok(api);
    }
    let mut text = format!(
        "no LLVM {MAJOR} was found (its directory is what `MODDIL_LLVM_DIR` names, or where it installs itself)"
    );
    for w in why {
        text.push_str("; ");
        text.push_str(&w);
    }
    Err(text)
}

/// LLVM, loaded the first time it is asked for.
///
/// # Errors
///
/// Why there is none: no library found, or one of another major version.
/// The library's version: `22.1.7`.
pub(crate) fn version(api: &Api) -> String {
    let (mut major, mut minor, mut patch) = (0, 0, 0);
    // SAFETY: three places for the three numbers.
    unsafe { (api.LLVMGetVersion)(&raw mut major, &raw mut minor, &raw mut patch) };
    format!("{major}.{minor}.{patch}")
}

pub(crate) fn api() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(load).as_ref().map_err(Clone::clone)
}

/// The text LLVM gave at `message`, which is then given back to it.
pub(crate) fn message(api: &Api, message: *mut c_char) -> String {
    if message.is_null() {
        return String::new();
    }
    // SAFETY: LLVM's message is a C string, which `LLVMDisposeMessage` frees.
    unsafe {
        let text = std::ffi::CStr::from_ptr(message)
            .to_string_lossy()
            .into_owned();
        (api.LLVMDisposeMessage)(message);
        text
    }
}
