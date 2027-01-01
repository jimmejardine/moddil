//! Calls between C and the MIR interpreter, through code Cranelift's JIT makes.
//!
//! - **Trampolines**, one per signature: a call of a C function by address, taking its
//!   arguments as words (a struct's word points to its padded copy) and room for its result.
//! - **Callbacks**, one per function and signature: a C function that, when C calls it, hands
//!   its arguments as words to the handler [`with_callbacks`] installed, and gives C the
//!   handler's result.
//!
//! The code lives while a [`Hold`] does: a run that may call C keeps one, and the last one
//! dropped frees the module's memory, so a process running many programs (the conformance
//! tests, a language server) does not keep every run's code. A callback is C's only during the
//! call it was given to (`ffi.native.2`), so nothing reaches the code after its run.

use moddil_cast::Fit;
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use cranelift_codegen::ir::{
    AbiParam, ArgumentPurpose, InstBuilder, MemFlagsData, Signature, types,
};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{Linkage, Module};

use moddil_layout::Scalar;
use moddil_layout::c_abi::{self as abi, CLayout};

/// Cranelift's type of scalar `s`: where the layouts' and the ABIs' scalars (`moddil-layout`)
/// become Cranelift's, here and in the native backend.
#[must_use]
pub fn clif(s: Scalar) -> types::Type {
    match s {
        Scalar::I8 => types::I8,
        Scalar::I16 => types::I16,
        Scalar::I32 => types::I32,
        Scalar::I64 => types::I64,
        Scalar::I128 => types::I128,
        Scalar::F32 => types::F32,
        Scalar::F64 => types::F64,
    }
}

/// A C type, as a C function takes or gives it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CType {
    /// `int8_t`, `uint8_t` or `bool`.
    I8,
    /// `int16_t` or `uint16_t`.
    I16,
    /// `int32_t` or `uint32_t`.
    I32,
    /// `int64_t` or `uint64_t`.
    I64,
    /// `float`.
    F32,
    /// `double`.
    F64,
    /// A pointer, a function pointer included.
    Ptr,
    /// Nothing: `void`, as a result only.
    Void,
    /// A struct by value (`ffi.types.2`).
    Struct(Arc<CLayout>),
}

impl CType {
    /// The type of a scalar's word in Cranelift's terms; `None` for `void` and structs.
    pub(crate) fn clif(&self) -> Option<types::Type> {
        Some(match self {
            // C's callers widen 8- and 16-bit integers to 32 bits; the word holds them widened.
            CType::I8 | CType::I16 | CType::I32 => types::I32,
            CType::I64 | CType::Ptr => types::I64,
            CType::F32 => types::F32,
            CType::F64 => types::F64,
            CType::Void | CType::Struct(_) => return None,
        })
    }
}

/// `fn(f, args, ret)`: calls `f` with the words at `args`, its result into the words at `ret`.
type Trampoline = unsafe extern "C" fn(*const u8, *const u64, *mut u64);

/// A trampoline's signature: its parameters, its result and, for a call of a variadic function,
/// how many of the parameters are the function's own.
type Shape = (Vec<CType>, CType, Option<usize>);

/// The code made so far, by signature (and for callbacks, by id; for the thunks of variadic
/// functions, by address), and the module that holds it.
struct Made {
    module: JITModule,
    trampolines: HashMap<Shape, usize>,
    thunks: HashMap<usize, usize>,
    callbacks: HashMap<(u64, Vec<CType>, CType), usize>,
}

// SAFETY: the module is only used under the mutex.
unsafe impl Send for Made {}

/// The code made, and how many [`Hold`]s keep it.
struct Code {
    made: Option<Made>,
    holds: usize,
}

static CODE: Mutex<Code> = Mutex::new(Code {
    made: None,
    holds: 0,
});

/// A claim on the code this module makes ([`call`]'s trampolines, [`callback`]s): while one is
/// alive the code is, and the last one dropped frees it. A run that may call C keeps one for as
/// long as it may (a clone is another claim).
pub struct Hold(());

impl Hold {
    /// A claim on the code: made on the first call that needs it.
    #[must_use]
    pub fn new() -> Hold {
        let mut code = CODE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        code.holds += 1;
        Hold(())
    }

    /// Whether any code is made and kept: none once every hold is dropped.
    #[must_use]
    pub fn any_code() -> bool {
        CODE.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .made
            .is_some()
    }
}

impl Default for Hold {
    fn default() -> Hold {
        Hold::new()
    }
}

impl Clone for Hold {
    fn clone(&self) -> Hold {
        Hold::new()
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut code = CODE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        code.holds -= 1;
        if code.holds == 0
            && let Some(made) = code.made.take()
        {
            // SAFETY: no hold is left, so no run can still call the code: a trampoline is
            // called only while its caller's hold is alive, and a callback is C's only during
            // the call it was given to.
            unsafe { made.module.free_memory() };
        }
    }
}

fn new_module() -> Result<JITModule, String> {
    let mut flags = settings::builder();
    flags.set("opt_level", "speed").map_err(|e| e.to_string())?;
    let isa = cranelift_native::builder()
        .map_err(|e| e.to_string())?
        .finish(settings::Flags::new(flags))
        .map_err(|e| e.to_string())?;
    Ok(JITModule::new(JITBuilder::with_isa(
        isa,
        cranelift_module::default_libcall_names(),
    )))
}

/// Runs `f` with the code made so far, which `_hold` keeps.
fn with_made<R>(_hold: &Hold, f: impl FnOnce(&mut Made) -> Result<R, String>) -> Result<R, String> {
    let mut code = CODE.lock().map_err(|e| e.to_string())?;
    if code.made.is_none() {
        code.made = Some(Made {
            module: new_module()?,
            trampolines: HashMap::new(),
            thunks: HashMap::new(),
            callbacks: HashMap::new(),
        });
    }
    f(code.made.as_mut().expect("just made"))
}

/// The C calling convention of the machine this runs on, which the trampolines made here (and
/// run here) follow.
fn host_abi() -> abi::Convention {
    moddil_layout::TargetSpec::host()
        .c_abi()
        .expect("a native host has a C ABI")
}

/// The C signature of a function taking `params` and giving `ret`, in convention `cc`, where C
/// passes structs as `target` does. A struct result given through a hidden pointer makes that
/// pointer the first parameter; a struct argument is its parts, a pointer to a copy, or a copy
/// in the stack's argument area ([`abi::arg`]).
pub fn c_signature(
    cc: cranelift_codegen::isa::CallConv,
    target: abi::Convention,
    params: &[CType],
    ret: &CType,
) -> Signature {
    let mut s = Signature::new(cc);
    if let CType::Struct(l) = ret {
        match abi::ret(target, l) {
            abi::Ret::Indirect => s
                .params
                .push(AbiParam::special(types::I64, ArgumentPurpose::StructReturn)),
            abi::Ret::Parts(parts) => {
                s.returns
                    .extend(parts.iter().map(|(_, t)| AbiParam::new(clif(*t))));
            }
        }
    } else if let Some(t) = ret.clif() {
        s.returns.push(AbiParam::new(t));
    }
    for p in params {
        match p {
            CType::Struct(l) => match abi::arg(target, l) {
                abi::Arg::Parts(parts) => {
                    s.params
                        .extend(parts.iter().map(|(_, t)| AbiParam::new(clif(*t))));
                }
                abi::Arg::Pointer => s.params.push(AbiParam::new(types::I64)),
                abi::Arg::Stack => s.params.push(AbiParam::special(
                    types::I64,
                    ArgumentPurpose::StructArgument(l.size),
                )),
            },
            p => s.params.push(AbiParam::new(p.clif().unwrap_or(types::I64))),
        }
    }
    s
}

/// Defines function `name` with signature `sig`, its body built by `body`: its code's address.
fn define(
    m: &mut JITModule,
    name: &str,
    sig: Signature,
    body: impl FnOnce(&mut FunctionBuilder<'_>, &[cranelift_codegen::ir::Value]),
) -> Result<usize, String> {
    let id = m
        .declare_function(name, Linkage::Local, &sig)
        .map_err(|e| e.to_string())?;
    let config = m.target_config();
    let mut ctx = m.make_context();
    ctx.func.signature = sig;
    let mut fctx = FunctionBuilderContext::new();
    {
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut fctx);
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        b.seal_block(entry);
        let params = b.block_params(entry).to_vec();
        body(&mut b, &params);
        b.finalize(config);
    }
    m.define_function(id, &mut ctx).map_err(|e| e.to_string())?;
    m.finalize_definitions().map_err(|e| e.to_string())?;
    Ok(m.get_finalized_function(id) as usize)
}

/// The trampoline for C functions taking `params` and giving `ret`: for a call of a variadic
/// one, the first `fixed` are its parameters, and the rest the arguments after them.
fn trampoline(
    made: &mut Made,
    params: &[CType],
    ret: &CType,
    fixed: Option<usize>,
) -> Result<Trampoline, String> {
    let key = (params.to_vec(), ret.clone(), fixed);
    if let Some(&p) = made.trampolines.get(&key) {
        // SAFETY: made below with this signature.
        return Ok(unsafe { std::mem::transmute::<usize, Trampoline>(p) });
    }
    if params.contains(&CType::Void) {
        return Err("a `void` parameter".to_string());
    }
    let m = &mut made.module;
    let cc = m.isa().default_call_conv();
    let target = host_abi();
    let (own, extras) = params.split_at(fixed.unwrap_or(params.len()));
    let (callee, fill, passed) = match fixed {
        None => (c_signature(cc, target, params, ret), Vec::new(), Vec::new()),
        Some(_) => {
            let how = moddil_layout::TargetSpec::host()
                .c_varargs()
                .expect("a native host has a C ABI");
            let v = crate::variadic::variadic(cc, target, how, own, ret, extras)?;
            (v.sig, v.fill, v.extras)
        }
    };
    let mut sig = Signature::new(cc);
    sig.params.extend([
        AbiParam::new(types::I64),
        AbiParam::new(types::I64),
        AbiParam::new(types::I64),
    ]);
    let name = format!("moddil_ffi_trampoline_{}", made.trampolines.len());
    let code = define(m, &name, sig, |b, ps| {
        let [f, args, out] = ps[..] else {
            unreachable!("three parameters")
        };
        let flags = MemFlagsData::trusted();
        let mut vals = Vec::new();
        let indirect = matches!(ret, CType::Struct(l) if abi::ret(target, l) == abi::Ret::Indirect);
        if indirect {
            vals.push(out);
        }
        // What fills the registers the parameters left, before the arguments after them.
        let filled = |b: &mut FunctionBuilder<'_>, vals: &mut Vec<_>| {
            for t in &fill {
                vals.push(crate::variadic::zero(b, *t));
            }
        };
        if own.is_empty() {
            filled(b, &mut vals);
        }
        for (i, p) in params.iter().enumerate() {
            let word = (i * 8).fit::<i32>();
            match p {
                CType::Struct(l) => {
                    let at = b.ins().load(types::I64, flags, args, word);
                    match abi::arg(target, l) {
                        abi::Arg::Parts(parts) => {
                            for (off, t) in parts {
                                vals.push(b.ins().load(clif(t), flags, at, off.fit::<i32>()));
                            }
                        }
                        abi::Arg::Pointer | abi::Arg::Stack => vals.push(at),
                    }
                }
                p => {
                    let ty = p.clif().expect("checked above");
                    let v = b.ins().load(ty, flags, args, word);
                    // An argument after the parameters, as the target's C passes it.
                    vals.push(match i.checked_sub(own.len()) {
                        Some(k) => crate::variadic::pass(b, v, passed[k]),
                        None => v,
                    });
                }
            }
            if i + 1 == own.len() {
                filled(b, &mut vals);
            }
        }
        let sref = b.import_signature(callee);
        let call = b.ins().call_indirect(sref, f, &vals);
        let results = b.inst_results(call).to_vec();
        match ret {
            CType::Struct(l) => {
                if let abi::Ret::Parts(parts) = abi::ret(target, l) {
                    for ((off, _), r) in parts.iter().zip(results) {
                        b.ins().store(flags, r, out, (*off).fit::<i32>());
                    }
                }
            }
            _ => {
                if let Some(&r) = results.first() {
                    b.ins().store(flags, r, out, 0);
                }
            }
        }
        b.ins().return_(&[]);
    })?;
    made.trampolines.insert(key, code);
    // SAFETY: the code just made has the trampoline's signature.
    Ok(unsafe { std::mem::transmute::<usize, Trampoline>(code) })
}

/// Calls the C function at `f`, taking `params` and giving `ret`, with `args` (one word each: an
/// integer or pointer in its low bits, a float's bits, or for a struct, the address of its copy
/// padded to a multiple of 8 bytes): its result's words (one for a scalar, 0 for `void`; a
/// struct's padded bytes).
///
/// # Errors
///
/// Why no trampoline could be made for the signature.
///
/// # Safety
///
/// `f` is a C function with exactly this signature, and the arguments are what it expects.
pub unsafe fn call(
    hold: &Hold,
    f: *const u8,
    params: &[CType],
    ret: &CType,
    args: &[u64],
) -> Result<Vec<u64>, String> {
    // SAFETY: as the caller promises.
    unsafe { call_shaped(hold, f, params, ret, args, None) }
}

/// As [`call`], of a variadic C function (`ffi.variadic.1`) whose parameters are the first
/// `fixed` of `params`, the rest being the arguments given after them: scalars, each after C's
/// promotions (a `float` as a `double`'s bits).
///
/// # Errors
///
/// As [`call`]'s, or an argument after the parameters that is no scalar.
///
/// # Safety
///
/// As [`call`]'s: `f` takes these parameters, and reads the further arguments as these types.
pub unsafe fn call_variadic(
    hold: &Hold,
    f: *const u8,
    fixed: usize,
    params: &[CType],
    ret: &CType,
    args: &[u64],
) -> Result<Vec<u64>, String> {
    if fixed > params.len() {
        return Err("a variadic C call with too few arguments".to_string());
    }
    // SAFETY: as the caller promises.
    unsafe { call_shaped(hold, f, params, ret, args, Some(fixed)) }
}

/// The thunk through which variadic function `f` is called where a call must set `al` (System
/// V x86-64); `f` itself elsewhere.
fn al_thunk(made: &mut Made, f: *const u8) -> Result<*const u8, String> {
    if moddil_layout::TargetSpec::host().c_varargs() != Some(abi::VarArgs::SysV) {
        return Ok(f);
    }
    if let Some(&p) = made.thunks.get(&(f as usize)) {
        return Ok(p as *const u8);
    }
    let m = &mut made.module;
    let sig = Signature::new(m.isa().default_call_conv());
    let name = format!("moddil_ffi_thunk_{}", made.thunks.len());
    let id = m
        .declare_function(&name, Linkage::Local, &sig)
        .map_err(|e| e.to_string())?;
    let code = crate::variadic::sysv_thunk_to(f as u64);
    m.define_function_bytes(id, 16, &code, &[])
        .map_err(|e| e.to_string())?;
    m.finalize_definitions().map_err(|e| e.to_string())?;
    let p = m.get_finalized_function(id);
    made.thunks.insert(f as usize, p as usize);
    Ok(p)
}

/// [`call`], or with `fixed` [`call_variadic`].
unsafe fn call_shaped(
    hold: &Hold,
    f: *const u8,
    params: &[CType],
    ret: &CType,
    args: &[u64],
    fixed: Option<usize>,
) -> Result<Vec<u64>, String> {
    if args.len() != params.len() {
        return Err("a C call with the wrong number of arguments".to_string());
    }
    let (tramp, f) = with_made(hold, |made| {
        let t = trampoline(made, params, ret, fixed)?;
        let f = match fixed {
            Some(_) => al_thunk(made, f)?,
            None => f,
        };
        Ok((t, f))
    })?;
    let words = match ret {
        CType::Struct(l) => (l.padded() / 8).max(1) as usize,
        _ => 1,
    };
    let mut out = vec![0u64; words];
    // SAFETY: as the caller promises; the trampoline reads `args.len()` words and writes at
    // most `words`.
    unsafe { tramp(f, args.as_ptr(), out.as_mut_ptr()) };
    Ok(out)
}

/// What a callback hands its arguments to: the callback's id, its arguments' words (a
/// struct's is the address of its padded copy) and room for its result's (a scalar's one word,
/// a struct's padded bytes).
pub type Handler<'a> = dyn FnMut(u64, &[u64], &mut [u64]) + 'a;

thread_local! {
    /// The handler [`with_callbacks`] installed on this thread, while it runs.
    static HANDLER: Cell<Option<*mut Handler<'static>>> = const { Cell::new(None) };
}

/// Runs `f` with `handler` answering the callbacks C makes on this thread meanwhile.
pub fn with_callbacks<R>(handler: &mut Handler<'_>, f: impl FnOnce() -> R) -> R {
    let p: *mut Handler<'_> = handler;
    // SAFETY: the pointer is used only while `f` runs, while `handler` is borrowed.
    let p = unsafe { std::mem::transmute::<*mut Handler<'_>, *mut Handler<'static>>(p) };
    let before = HANDLER.with(|h| h.replace(Some(p)));
    let r = f();
    HANDLER.with(|h| h.set(before));
    r
}

/// Where every callback's code goes: to the handler installed, which fills the `m` words at
/// `out`; they stay zero with none.
extern "C" fn dispatch(id: u64, n: u64, args: *const u64, out: *mut u64, m: u64) {
    // SAFETY: the callback's code passes its `n` argument words and room for its result's `m`.
    let (words, out) = unsafe {
        (
            std::slice::from_raw_parts(args, n.fit::<usize>()),
            std::slice::from_raw_parts_mut(out, m.fit::<usize>()),
        )
    };
    if let Some(h) = HANDLER.with(Cell::get) {
        // SAFETY: installed by `with_callbacks`, which is still running.
        unsafe { (*h)(id, words, out) };
    }
}

/// A stack slot of `words` words, zeroed: its address.
fn zeroed(b: &mut FunctionBuilder<'_>, words: u32) -> cranelift_codegen::ir::Value {
    let slot = b.create_sized_stack_slot(cranelift_codegen::ir::StackSlotData::new(
        cranelift_codegen::ir::StackSlotKind::ExplicitSlot,
        8 * words,
        3,
    ));
    let at = b.ins().stack_addr(types::I64, slot, 0);
    let zero = b.ins().iconst(types::I64, 0);
    for k in 0..words {
        b.ins()
            .store(MemFlagsData::trusted(), zero, at, (k * 8).fit::<i32>());
    }
    at
}

/// A C function taking `params` and giving `ret` that hands its arguments to the handler
/// installed with `id` when C calls it (a struct by value as the address of a padded copy,
/// `ffi.types.2`), and gives C what the handler put in the result's room: its address, which
/// lives as long as `hold`.
///
/// # Errors
///
/// A `void` parameter, or why the code could not be made.
pub fn callback(hold: &Hold, id: u64, params: &[CType], ret: &CType) -> Result<*const u8, String> {
    if params.contains(&CType::Void) {
        return Err("a callback's `void` parameter".to_string());
    }
    let key = (id, params.to_vec(), ret.clone());
    let code = with_made(hold, |made| {
        if let Some(&p) = made.callbacks.get(&key) {
            return Ok(p);
        }
        let m = &mut made.module;
        let cc = m.isa().default_call_conv();
        let target = host_abi();
        let sig = c_signature(cc, target, params, ret);
        let name = format!("moddil_ffi_callback_{}", made.callbacks.len());
        let code = define(m, &name, sig, |b, ps| {
            let flags = MemFlagsData::trusted();
            let mut given = ps.iter().copied();
            // A struct result given through a hidden pointer: the first parameter.
            let sret = match ret {
                CType::Struct(l) if abi::ret(target, l) == abi::Ret::Indirect => given.next(),
                _ => None,
            };
            let n = params.len().fit::<u32>();
            let args = zeroed(b, n.max(1));
            for (k, p) in params.iter().enumerate() {
                let word = (k * 8).fit::<i32>();
                let v = match p {
                    // The struct, assembled in a slot of its own, or where C put it.
                    CType::Struct(l) => match abi::arg(target, l) {
                        abi::Arg::Parts(parts) => {
                            let at = zeroed(b, (l.padded() / 8).max(1));
                            for (off, _) in parts {
                                let v = given.next().expect("a struct's part");
                                b.ins().store(flags, v, at, off.fit::<i32>());
                            }
                            at
                        }
                        abi::Arg::Pointer | abi::Arg::Stack => {
                            given.next().expect("a struct's address")
                        }
                    },
                    _ => given.next().expect("a parameter"),
                };
                b.ins().store(flags, v, args, word);
            }
            let words = match ret {
                CType::Struct(l) => (l.padded() / 8).max(1),
                _ => 1,
            };
            let out = zeroed(b, words);
            let mut dsig = Signature::new(cc);
            dsig.params.extend([AbiParam::new(types::I64); 5]);
            let dref = b.import_signature(dsig);
            let to = b
                .ins()
                .iconst(types::I64, (dispatch as *const () as usize).fit::<i64>());
            let idv = b.ins().iconst(types::I64, id.cast_signed());
            let count = b.ins().iconst(types::I64, i64::from(n));
            let room = b.ins().iconst(types::I64, i64::from(words));
            b.ins()
                .call_indirect(dref, to, &[idv, count, args, out, room]);
            match ret {
                CType::Struct(l) => match abi::ret(target, l) {
                    abi::Ret::Parts(parts) => {
                        let rs: Vec<_> = parts
                            .iter()
                            .map(|(off, t)| b.ins().load(clif(*t), flags, out, (*off).fit::<i32>()))
                            .collect();
                        b.ins().return_(&rs);
                    }
                    abi::Ret::Indirect => {
                        // Its bytes, and no more: the caller's room is the struct's size.
                        let to = sret.expect("the hidden result pointer");
                        let mut off = 0;
                        for t in [types::I64, types::I32, types::I16, types::I8] {
                            while off + t.bytes() <= l.size {
                                let v = b.ins().load(t, flags, out, off.fit::<i32>());
                                b.ins().store(flags, v, to, off.fit::<i32>());
                                off += t.bytes();
                            }
                        }
                        b.ins().return_(&[]);
                    }
                },
                _ => match ret.clif() {
                    Some(t) => {
                        let r = b.ins().load(t, flags, out, 0);
                        b.ins().return_(&[r]);
                    }
                    None => {
                        b.ins().return_(&[]);
                    }
                },
            }
        })?;
        made.callbacks.insert(key, code);
        Ok(code)
    })?;
    Ok(code as *const u8)
}
