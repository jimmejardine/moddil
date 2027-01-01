//! Calls of variadic C functions (`ffi.variadic.1`).
//!
//! Cranelift has no variadic calls, so a call of one is an indirect call whose signature is the
//! function's parameters and then the arguments given after them, arranged as the target's C
//! wants them ([`VarArgs`]):
//! - **Windows x64**: a float's bits cross as an integer, in its position's integer register or
//!   stack word, where the callee's `va_arg` looks.
//! - **System V x86-64**: `al` holds an upper bound on the vector registers used, which no
//!   Cranelift call sets: the call goes through a thunk that does ([`SYSV_THUNK`],
//!   [`sysv_thunk_to`]).
//! - **AArch64**: as the parameters.
//! - **Apple's AArch64**: on the stack, a word each. Zeros fill the argument registers the
//!   parameters left, so that what follows is put on the stack, and each argument is 64 bits.

use cranelift_codegen::ir::{AbiParam, InstBuilder, MemFlagsData, Signature, Value, types};
use cranelift_codegen::isa::CallConv;
use cranelift_frontend::FunctionBuilder;
use moddil_layout::c_abi::{self as abi, VarArgs};

use crate::call::{CType, c_signature};

/// The argument registers of each kind on AArch64.
const AARCH64_REGS: usize = 8;

/// A call of a variadic C function with some arguments after its parameters.
pub struct Variadic {
    /// The call's signature: the parameters', then [`Self::fill`]'s and [`Self::extras`]'.
    pub sig: Signature,
    /// What fills the registers the parameters left, before the further arguments: zeros of
    /// these types (Apple's AArch64).
    pub fill: Vec<types::Type>,
    /// What each further argument is passed as ([`pass`] makes it so).
    pub extras: Vec<types::Type>,
    /// Whether the call is to go through a thunk that sets `al` (System V x86-64).
    pub al: bool,
}

/// The call of a C function taking `params` and then `extras`, giving `ret`, in convention
/// `cc` on `target`, whose C passes the further arguments as `how` says.
///
/// # Errors
///
/// A further argument that is no scalar, or a struct among the parameters where the further
/// arguments' places depend on the registers the parameters take (Apple's AArch64).
pub fn variadic(
    cc: CallConv,
    target: abi::Convention,
    how: VarArgs,
    params: &[CType],
    ret: &CType,
    extras: &[CType],
) -> Result<Variadic, String> {
    let mut sig = c_signature(cc, target, params, ret);
    let mut fill = Vec::new();
    if how == VarArgs::Apple {
        let (mut ints, mut floats) = (0, 0);
        for p in params {
            match p {
                CType::F32 | CType::F64 => floats += 1,
                CType::Struct(_) => {
                    return Err(
                        "a variadic C function with a struct parameter, on Apple's AArch64"
                            .to_string(),
                    );
                }
                _ => ints += 1,
            }
        }
        fill.extend(std::iter::repeat_n(
            types::I64,
            AARCH64_REGS.saturating_sub(ints),
        ));
        fill.extend(std::iter::repeat_n(
            types::F64,
            AARCH64_REGS.saturating_sub(floats),
        ));
    }
    let mut passed = Vec::new();
    for e in extras {
        // C's promotions: an integer narrower than `int` as an `int`, a `float` as a `double`.
        let natural = match e {
            CType::I8 | CType::I16 | CType::I32 => types::I32,
            CType::I64 | CType::Ptr => types::I64,
            CType::F32 | CType::F64 => types::F64,
            CType::Void | CType::Struct(_) => {
                return Err("an argument after a C function's parameters is a scalar".to_string());
            }
        };
        passed.push(match (how, natural) {
            (VarArgs::Win64, types::F64) | (VarArgs::Apple, types::I32) => types::I64,
            (_, t) => t,
        });
    }
    sig.params
        .extend(fill.iter().chain(&passed).map(|t| AbiParam::new(*t)));
    Ok(Variadic {
        sig,
        fill,
        extras: passed,
        al: how == VarArgs::SysV,
    })
}

/// `v` as a further argument passed as `to` ([`Variadic::extras`]): a `float` as a `double`,
/// an integer widened (an 8- or 16-bit one is 32 bits already, widened by its sign, as a
/// parameter's is), a `double`'s bits as an integer.
pub fn pass(b: &mut FunctionBuilder<'_>, v: Value, to: types::Type) -> Value {
    let from = b.func.dfg.value_type(v);
    if from == to {
        v
    } else if from == types::F32 {
        let d = b.ins().fpromote(types::F64, v);
        pass(b, d, to)
    } else if from == types::F64 {
        b.ins().bitcast(to, MemFlagsData::new(), v)
    } else {
        b.ins().uextend(to, v)
    }
}

/// The zero that fills a register of type `t` ([`Variadic::fill`]).
pub fn zero(b: &mut FunctionBuilder<'_>, t: types::Type) -> Value {
    if t == types::F64 {
        b.ins().f64const(0.0)
    } else {
        b.ins().iconst(t, 0)
    }
}

/// A thunk for a variadic C function on System V x86-64, to call in its place: `mov al, 8`
/// (every vector register may hold an argument), then `jmp [rip + disp]` through the
/// function's entry in the global offset table, the displacement at [`SYSV_THUNK_GOT`] to be
/// relocated so (with an addend of -4).
pub const SYSV_THUNK: [u8; 8] = [0xB0, 0x08, 0xFF, 0x25, 0, 0, 0, 0];

/// Where [`SYSV_THUNK`]'s displacement is.
pub const SYSV_THUNK_GOT: u32 = 4;

/// As [`SYSV_THUNK`], for the function at `addr`: `mov al, 8`, `movabs r11, addr`, `jmp r11`
/// (`r11` is neither an argument's register nor the callee's to keep).
#[must_use]
pub fn sysv_thunk_to(addr: u64) -> [u8; 15] {
    let mut code = [
        0xB0, 0x08, 0x49, 0xBB, 0, 0, 0, 0, 0, 0, 0, 0, 0x41, 0xFF, 0xE3,
    ];
    code[4..12].copy_from_slice(&addr.to_le_bytes());
    code
}
