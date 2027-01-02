//! What a module's code calls and reads outside it: the runtime's functions and words, and LLVM's
//! intrinsics, each declared in the module the first time it is asked for.

use std::collections::HashMap;

use moddil_cast::Fit;
use moddil_rt::{Abi, RtData, RtFn};

use super::Link;
use crate::ffi::{self, Type, Value};
use crate::ir::Ir;

/// What a module has declared of what is outside it.
#[derive(Default)]
pub(crate) struct Outside {
    functions: HashMap<RtFn, (Value, Type)>,
    words: HashMap<RtData, Value>,
    raise: Option<(Value, Type)>,
    intrinsics: HashMap<String, (Value, Type)>,
}

/// The LLVM type of a value that crosses a call of the runtime as `a`.
pub(super) fn abi_type(ir: &Ir, a: Abi) -> Type {
    match a {
        Abi::I8 => ir.i8,
        Abi::I32 => ir.i32,
        Abi::I64 => ir.i64,
        Abi::F32 => ir.f32,
        Abi::F64 => ir.f64,
        Abi::Ptr => ir.ptr,
    }
}

impl Outside {
    /// The runtime's function `f`, to call: its address and its type.
    pub(super) fn function(&mut self, ir: &Ir, f: RtFn) -> (Value, Type) {
        if let Some(&known) = self.functions.get(&f) {
            return known;
        }
        let params: Vec<Type> = f.params().iter().map(|a| abi_type(ir, *a)).collect();
        let result = f.result().map_or(ir.void, |a| abi_type(ir, a));
        let fty = ir.fn_type(result, &params);
        let value = ir.function(f.symbol(), fty);
        // A byte crosses a C call extended, as the platform's compilers pass one.
        for (k, p) in f.params().iter().enumerate() {
            if *p == Abi::I8 {
                ir.attribute_fn(value, k.fit::<u32>() + 1, ir.attribute("zeroext", 0));
            }
        }
        if f.result() == Some(Abi::I8) {
            ir.attribute_fn(value, 0, ir.attribute("zeroext", 0));
        }
        self.functions.insert(f, (value, fty));
        (value, fty)
    }

    /// The runtime's `raise` (`moddil_rt::landing`), which throws from code LLVM made.
    pub(super) fn raise(&mut self, ir: &Ir) -> (Value, Type) {
        if let Some(known) = self.raise {
            return known;
        }
        let fty = ir.fn_type(ir.void, &[ir.i8]);
        let f = ir.function("moddil_rt_raise", fty);
        ir.attribute_fn(f, ffi::FUNCTION, ir.attribute("noreturn", 0));
        ir.attribute_fn(f, ffi::FUNCTION, ir.attribute("cold", 0));
        ir.attribute_fn(f, 1, ir.attribute("zeroext", 0));
        self.raise = Some((f, fty));
        (f, fty)
    }

    /// The address of the runtime's word `d`.
    pub(super) fn word(&mut self, ir: &Ir, link: Link, d: RtData) -> Value {
        if let Some(&known) = self.words.get(&d) {
            return known;
        }
        let at = match link {
            Link::Process => ir.address(d.address() as usize),
            Link::Object => ir.extern_global(d.symbol()),
        };
        self.words.insert(d, at);
        at
    }

    /// LLVM's intrinsic `name`, for the types `over`.
    pub(super) fn intrinsic(&mut self, ir: &Ir, name: &str, over: &[Type]) -> (Value, Type) {
        let key = format!("{name}{over:?}");
        if let Some(&known) = self.intrinsics.get(&key) {
            return known;
        }
        let made = ir.intrinsic(name, over);
        self.intrinsics.insert(key, made);
        made
    }
}
