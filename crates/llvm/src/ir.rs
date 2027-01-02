//! One LLVM module being built ([`Ir`]): its context, its builder and the types the lowering
//! names, with LLVM's C API behind methods that take and give values. `unsafe` is allowed
//! here, for the calls of that API: each is given values of the one context this owns.

#![allow(unsafe_code)]

use moddil_cast::{Fit, Low};
use moddil_mir::CompileError;
use std::ffi::{CString, c_uint};

use crate::ffi::{self, Api, Attribute, Block, Builder, Context, Module, Type, Value};

/// No name: LLVM numbers the value.
const E: *const std::ffi::c_char = c"".as_ptr();

/// A module being built.
pub(crate) struct Ir {
    pub(crate) api: &'static Api,
    pub(crate) cx: Context,
    pub(crate) module: Module,
    b: Builder,
    pub(crate) ptr: Type,
    pub(crate) void: Type,
    pub(crate) i1: Type,
    pub(crate) i8: Type,
    pub(crate) i16: Type,
    pub(crate) i32: Type,
    pub(crate) i64: Type,
    pub(crate) i128: Type,
    pub(crate) f32: Type,
    pub(crate) f64: Type,
}

impl Drop for Ir {
    fn drop(&mut self) {
        // SAFETY: the builder, the module and the context are this module's own, and nothing
        // made of them is used after it.
        unsafe {
            (self.api.LLVMDisposeBuilder)(self.b);
            (self.api.LLVMDisposeModule)(self.module);
            (self.api.LLVMContextDispose)(self.cx);
        }
    }
}

macro_rules! binary {
    ($($method:ident = $f:ident;)*) => {
        $(pub(crate) fn $method(&self, l: Value, r: Value) -> Value {
            // SAFETY: two values of this context, of one type.
            unsafe { (self.api.$f)(self.b, l, r, E) }
        })*
    };
}

macro_rules! cast {
    ($($method:ident = $f:ident;)*) => {
        $(pub(crate) fn $method(&self, v: Value, to: Type) -> Value {
            // SAFETY: a value and a type of this context.
            unsafe { (self.api.$f)(self.b, v, to, E) }
        })*
    };
}

impl Ir {
    /// A new module, named `name`.
    pub(crate) fn new(api: &'static Api, name: &str) -> Ir {
        let name = CString::new(name).unwrap_or_default();
        // SAFETY: a new context, and a module, a builder and types of it.
        unsafe {
            let cx = (api.LLVMContextCreate)();
            let int = |bits| (api.LLVMIntTypeInContext)(cx, bits);
            Ir {
                api,
                cx,
                module: (api.LLVMModuleCreateWithNameInContext)(name.as_ptr(), cx),
                b: (api.LLVMCreateBuilderInContext)(cx),
                ptr: (api.LLVMPointerTypeInContext)(cx, 0),
                void: (api.LLVMVoidTypeInContext)(cx),
                i1: int(1),
                i8: int(8),
                i16: int(16),
                i32: int(32),
                i64: int(64),
                i128: int(128),
                f32: (api.LLVMFloatTypeInContext)(cx),
                f64: (api.LLVMDoubleTypeInContext)(cx),
            }
        }
    }

    // ----- types -----------------------------------------------------------------------------

    /// `n` bytes.
    pub(crate) fn bytes(&self, n: u64) -> Type {
        // SAFETY: a type of this context.
        unsafe { (self.api.LLVMArrayType2)(self.i8, n) }
    }

    /// The struct of `fields`, laid out as C does.
    pub(crate) fn tuple(&self, fields: &[Type]) -> Type {
        // SAFETY: types of this context.
        unsafe {
            (self.api.LLVMStructTypeInContext)(
                self.cx,
                fields.as_ptr(),
                fields.len().fit::<c_uint>(),
                0,
            )
        }
    }

    /// The struct of `fields`, one after the other with no padding.
    pub(crate) fn packed(&self, fields: &[Type]) -> Type {
        // SAFETY: types of this context.
        unsafe {
            (self.api.LLVMStructTypeInContext)(
                self.cx,
                fields.as_ptr(),
                fields.len().fit::<c_uint>(),
                1,
            )
        }
    }

    /// The type of a function of `params` giving a `ret`.
    pub(crate) fn fn_type(&self, ret: Type, params: &[Type]) -> Type {
        // SAFETY: types of this context.
        unsafe {
            (self.api.LLVMFunctionType)(ret, params.as_ptr(), params.len().fit::<c_uint>(), 0)
        }
    }

    /// As [`Ir::fn_type`], of a function that takes more arguments, as C's `...`.
    pub(crate) fn variadic(&self, ret: Type, params: &[Type]) -> Type {
        // SAFETY: types of this context.
        unsafe {
            (self.api.LLVMFunctionType)(ret, params.as_ptr(), params.len().fit::<c_uint>(), 1)
        }
    }

    pub(crate) fn type_of(&self, v: Value) -> Type {
        // SAFETY: a value of this context.
        unsafe { (self.api.LLVMTypeOf)(v) }
    }

    /// How many bits an integer type is.
    pub(crate) fn width(&self, t: Type) -> u32 {
        // SAFETY: an integer type of this context.
        unsafe { (self.api.LLVMGetIntTypeWidth)(t) }
    }

    /// Whether `t` is `float` or `double`.
    pub(crate) fn is_float(&self, t: Type) -> bool {
        t == self.f32 || t == self.f64
    }

    // ----- constants -------------------------------------------------------------------------

    /// The integer `v`, of type `t`.
    pub(crate) fn const_int(&self, t: Type, v: u64) -> Value {
        // SAFETY: an integer type of this context.
        unsafe { (self.api.LLVMConstInt)(t, v, 0) }
    }

    /// The integer of type `t` whose bits are `bits`.
    pub(crate) fn const_bits(&self, t: Type, bits: u128) -> Value {
        if t == self.f32 {
            let i = self.const_int(self.i32, u64::from(bits.low::<u32>()));
            // SAFETY: a constant and a type of the same size.
            return unsafe { (self.api.LLVMConstBitCast)(i, t) };
        }
        if t == self.f64 {
            let i = self.const_int(self.i64, bits.low::<u64>());
            // SAFETY: as above.
            return unsafe { (self.api.LLVMConstBitCast)(i, t) };
        }
        let words = [bits.low::<u64>(), (bits >> 64) as u64];
        // SAFETY: an integer type, and two words for its bits.
        unsafe { (self.api.LLVMConstIntOfArbitraryPrecision)(t, 2, words.as_ptr()) }
    }

    pub(crate) fn i8(&self, v: u8) -> Value {
        self.const_int(self.i8, u64::from(v))
    }

    pub(crate) fn i32(&self, v: u32) -> Value {
        self.const_int(self.i32, u64::from(v))
    }

    pub(crate) fn i64(&self, v: i64) -> Value {
        self.const_int(self.i64, v.cast_unsigned())
    }

    pub(crate) fn bool(&self, v: bool) -> Value {
        self.const_int(self.i1, u64::from(v))
    }

    /// All zero bits, of type `t`.
    pub(crate) fn zero(&self, t: Type) -> Value {
        // SAFETY: a type of this context.
        unsafe { (self.api.LLVMConstNull)(t) }
    }

    pub(crate) fn null(&self) -> Value {
        self.zero(self.ptr)
    }

    /// A value of type `t` that is never read.
    pub(crate) fn undef(&self, t: Type) -> Value {
        // SAFETY: a type of this context.
        unsafe { (self.api.LLVMGetUndef)(t) }
    }

    /// The address `at`, a constant.
    pub(crate) fn address(&self, at: usize) -> Value {
        let i = self.const_int(self.i64, at as u64);
        // SAFETY: a constant integer, as a pointer.
        unsafe { (self.api.LLVMConstIntToPtr)(i, self.ptr) }
    }

    /// The constant of `bytes`.
    pub(crate) fn const_bytes(&self, bytes: &[u8]) -> Value {
        // SAFETY: the bytes are read, `bytes.len()` of them, and not ended with a zero.
        unsafe {
            (self.api.LLVMConstStringInContext2)(self.cx, bytes.as_ptr().cast(), bytes.len(), 1)
        }
    }

    /// The constant struct of `parts`, one after the other with no padding.
    pub(crate) fn const_packed(&self, parts: &[Value]) -> Value {
        // SAFETY: constants of this context.
        unsafe {
            (self.api.LLVMConstStructInContext)(
                self.cx,
                parts.as_ptr(),
                parts.len().fit::<c_uint>(),
                1,
            )
        }
    }

    // ----- globals and functions -------------------------------------------------------------

    /// A global of the module holding `init`, aligned to `align`: local to the module, unless
    /// `export`ed under its `name`.
    pub(crate) fn global(
        &self,
        name: &str,
        init: Value,
        align: u32,
        writable: bool,
        export: bool,
    ) -> Value {
        let name = CString::new(name).unwrap_or_default();
        // SAFETY: a global of this module, of its initialiser's type.
        unsafe {
            let g = (self.api.LLVMAddGlobal)(self.module, self.type_of(init), name.as_ptr());
            (self.api.LLVMSetInitializer)(g, init);
            (self.api.LLVMSetGlobalConstant)(g, i32::from(!writable));
            (self.api.LLVMSetAlignment)(g, align.max(1));
            if !export {
                (self.api.LLVMSetLinkage)(g, ffi::PRIVATE);
            }
            g
        }
    }

    /// A global of the module of type `ty`, local to it, whose value is
    /// given later ([`Ir::set_initializer`]).
    pub(crate) fn declare_global(&self, ty: Type, align: u32, writable: bool) -> Value {
        // SAFETY: a global of this module.
        unsafe {
            let g = (self.api.LLVMAddGlobal)(self.module, ty, E);
            (self.api.LLVMSetGlobalConstant)(g, i32::from(!writable));
            (self.api.LLVMSetAlignment)(g, align.max(1));
            (self.api.LLVMSetLinkage)(g, ffi::PRIVATE);
            g
        }
    }

    /// Gives global `g` its value, of the type it was declared with.
    pub(crate) fn set_initializer(&self, g: Value, init: Value) {
        // SAFETY: a global of this module and a constant of its type.
        unsafe { (self.api.LLVMSetInitializer)(g, init) }
    }

    /// A global another object defines, `name`.
    pub(crate) fn extern_global(&self, name: &str) -> Value {
        let name = CString::new(name).unwrap_or_default();
        // SAFETY: a declaration in this module.
        unsafe { (self.api.LLVMAddGlobal)(self.module, self.i8, name.as_ptr()) }
    }

    /// Declares function `name`, of type `ty`.
    pub(crate) fn function(&self, name: &str, ty: Type) -> Value {
        let name = CString::new(name).unwrap_or_default();
        // SAFETY: a function of this module.
        unsafe { (self.api.LLVMAddFunction)(self.module, name.as_ptr(), ty) }
    }

    /// Makes function `v` another module's with its body here
    /// (`ffi::AVAILABLE_EXTERNALLY`).
    pub(crate) fn set_linkage(&self, v: Value, linkage: std::ffi::c_int) {
        // SAFETY: a global of this module.
        unsafe { (self.api.LLVMSetLinkage)(v, linkage) }
    }

    /// Makes function `f` a declaration's: with no personality.
    pub(crate) fn no_personality(&self, f: Value) {
        // SAFETY: a function of this module; no personality is a null one.
        unsafe { (self.api.LLVMSetPersonalityFn)(f, Value(std::ptr::null_mut())) }
    }

    pub(crate) fn set_hidden(&self, v: Value) {
        // SAFETY: a global of this module.
        unsafe { (self.api.LLVMSetVisibility)(v, ffi::HIDDEN) }
    }

    pub(crate) fn set_personality(&self, f: Value, personality: Value) {
        // SAFETY: two functions of this module.
        unsafe { (self.api.LLVMSetPersonalityFn)(f, personality) }
    }

    pub(crate) fn param(&self, f: Value, k: usize) -> Value {
        // SAFETY: a function with that many parameters.
        unsafe { (self.api.LLVMGetParam)(f, k.fit::<c_uint>()) }
    }

    /// The attribute `name` (with `value`, for one that takes an integer).
    pub(crate) fn attribute(&self, name: &str, value: u64) -> Attribute {
        // SAFETY: the name's bytes are read; an attribute LLVM does not know has kind 0, which
        // is refused when the module is verified.
        unsafe {
            let kind = (self.api.LLVMGetEnumAttributeKindForName)(name.as_ptr().cast(), name.len());
            (self.api.LLVMCreateEnumAttribute)(self.cx, kind, value)
        }
    }

    /// The attribute `name` of a parameter, which says the type it points to (`sret`,
    /// `byval`).
    pub(crate) fn type_attribute(&self, name: &str, ty: Type) -> Attribute {
        // SAFETY: as [`Ir::attribute`]'s; the type is this context's.
        unsafe {
            let kind = (self.api.LLVMGetEnumAttributeKindForName)(name.as_ptr().cast(), name.len());
            (self.api.LLVMCreateTypeAttribute)(self.cx, kind, ty)
        }
    }

    /// The attribute `key` = `value`, for the code generator.
    pub(crate) fn text_attribute(&self, key: &str, value: &str) -> Attribute {
        // SAFETY: both texts' bytes are read.
        unsafe {
            (self.api.LLVMCreateStringAttribute)(
                self.cx,
                key.as_ptr().cast(),
                key.len().fit::<c_uint>(),
                value.as_ptr().cast(),
                value.len().fit::<c_uint>(),
            )
        }
    }

    /// Gives function `f` attribute `a`: itself ([`ffi::FUNCTION`]), its result (0) or its
    /// parameter `at - 1`.
    pub(crate) fn attribute_fn(&self, f: Value, at: u32, a: Attribute) {
        // SAFETY: a function and an attribute of this context.
        unsafe { (self.api.LLVMAddAttributeAtIndex)(f, at, a) }
    }

    /// As [`Ir::attribute_fn`], for the call `call`.
    pub(crate) fn attribute_call(&self, call: Value, at: u32, a: Attribute) {
        // SAFETY: a call and an attribute of this context.
        unsafe { (self.api.LLVMAddCallSiteAttribute)(call, at, a) }
    }

    /// LLVM's intrinsic `name`, for the types `over` it is overloaded on: the function and
    /// its type.
    pub(crate) fn intrinsic(&self, name: &str, over: &[Type]) -> (Value, Type) {
        // SAFETY: the name's bytes are read, and the types are this context's.
        unsafe {
            let id = (self.api.LLVMLookupIntrinsicID)(name.as_ptr().cast(), name.len());
            assert!(id != 0, "LLVM has no intrinsic `{name}`");
            let f =
                (self.api.LLVMGetIntrinsicDeclaration)(self.module, id, over.as_ptr(), over.len());
            let t = (self.api.LLVMIntrinsicGetType)(self.cx, id, over.as_ptr(), over.len());
            (f, t)
        }
    }

    // ----- blocks ----------------------------------------------------------------------------

    /// A new block of function `f`.
    pub(crate) fn block(&self, f: Value) -> Block {
        // SAFETY: a function of this module.
        unsafe { (self.api.LLVMAppendBasicBlockInContext)(self.cx, f, E) }
    }

    /// Goes on building at the end of `block`.
    pub(crate) fn at(&self, block: Block) {
        // SAFETY: a block of this module.
        unsafe { (self.api.LLVMPositionBuilderAtEnd)(self.b, block) }
    }

    /// The block being built.
    pub(crate) fn current(&self) -> Block {
        // SAFETY: the builder is this module's.
        unsafe { (self.api.LLVMGetInsertBlock)(self.b) }
    }

    /// A slot of `size` bytes aligned to `align` in the frame of the function whose first
    /// block is `entry`, which only makes slots and has no terminator yet.
    pub(crate) fn slot(&self, entry: Block, size: u64, align: u32) -> Value {
        let back = self.current();
        // SAFETY: blocks of this module; the slot is made in the entry block and the builder
        // put back where it was.
        unsafe {
            (self.api.LLVMPositionBuilderAtEnd)(self.b, entry);
            let a = (self.api.LLVMBuildAlloca)(self.b, self.bytes(size.max(1)), E);
            (self.api.LLVMSetAlignment)(a, align.max(1));
            (self.api.LLVMPositionBuilderAtEnd)(self.b, back);
            a
        }
    }

    // ----- instructions ----------------------------------------------------------------------

    binary! {
        add = LLVMBuildAdd;
        sub = LLVMBuildSub;
        mul = LLVMBuildMul;
        sdiv = LLVMBuildSDiv;
        udiv = LLVMBuildUDiv;
        srem = LLVMBuildSRem;
        urem = LLVMBuildURem;
        fadd = LLVMBuildFAdd;
        fsub = LLVMBuildFSub;
        fmul = LLVMBuildFMul;
        fdiv = LLVMBuildFDiv;
        and = LLVMBuildAnd;
        or = LLVMBuildOr;
        xor = LLVMBuildXor;
        shl = LLVMBuildShl;
        lshr = LLVMBuildLShr;
        ashr = LLVMBuildAShr;
    }

    cast! {
        trunc = LLVMBuildTrunc;
        zext = LLVMBuildZExt;
        sext = LLVMBuildSExt;
        sitofp = LLVMBuildSIToFP;
        uitofp = LLVMBuildUIToFP;
        fptrunc = LLVMBuildFPTrunc;
        fpext = LLVMBuildFPExt;
        ptrtoint = LLVMBuildPtrToInt;
        inttoptr = LLVMBuildIntToPtr;
        bitcast = LLVMBuildBitCast;
    }

    pub(crate) fn neg(&self, v: Value) -> Value {
        // SAFETY: an integer of this context.
        unsafe { (self.api.LLVMBuildNeg)(self.b, v, E) }
    }

    pub(crate) fn not(&self, v: Value) -> Value {
        // SAFETY: an integer of this context.
        unsafe { (self.api.LLVMBuildNot)(self.b, v, E) }
    }

    pub(crate) fn fneg(&self, v: Value) -> Value {
        // SAFETY: a float of this context.
        unsafe { (self.api.LLVMBuildFNeg)(self.b, v, E) }
    }

    /// `l pred r`, of integers or pointers: an `i1`.
    pub(crate) fn icmp(&self, pred: i32, l: Value, r: Value) -> Value {
        // SAFETY: two values of one type.
        unsafe { (self.api.LLVMBuildICmp)(self.b, pred, l, r, E) }
    }

    /// `l pred r`, of floats: an `i1`.
    pub(crate) fn fcmp(&self, pred: i32, l: Value, r: Value) -> Value {
        // SAFETY: two values of one type.
        unsafe { (self.api.LLVMBuildFCmp)(self.b, pred, l, r, E) }
    }

    pub(crate) fn select(&self, c: Value, then: Value, else_: Value) -> Value {
        // SAFETY: an `i1` and two values of one type.
        unsafe { (self.api.LLVMBuildSelect)(self.b, c, then, else_, E) }
    }

    /// The integer `v` as type `to`: cut, or extended by its sign if `signed`, with zeroes
    /// if not.
    pub(crate) fn resize(&self, v: Value, to: Type, signed: bool) -> Value {
        let (from, want) = (self.width(self.type_of(v)), self.width(to));
        match from.cmp(&want) {
            std::cmp::Ordering::Equal => v,
            std::cmp::Ordering::Greater => self.trunc(v, to),
            std::cmp::Ordering::Less if signed => self.sext(v, to),
            std::cmp::Ordering::Less => self.zext(v, to),
        }
    }

    pub(crate) fn load(&self, t: Type, at: Value, align: u32) -> Value {
        // SAFETY: a pointer of this context.
        unsafe {
            let v = (self.api.LLVMBuildLoad2)(self.b, t, at, E);
            (self.api.LLVMSetAlignment)(v, align.max(1));
            v
        }
    }

    pub(crate) fn store(&self, v: Value, at: Value, align: u32) -> Value {
        // SAFETY: a value and a pointer of this context.
        unsafe {
            let s = (self.api.LLVMBuildStore)(self.b, v, at);
            (self.api.LLVMSetAlignment)(s, align.max(1));
            s
        }
    }

    /// The address `off` bytes after `at`, inside the value `at` is in.
    pub(crate) fn offset(&self, at: Value, off: u64) -> Value {
        if off == 0 {
            return at;
        }
        self.index(at, self.i64(off.cast_signed()))
    }

    /// The address `off` bytes (an `i64`) after `at`, inside the value `at` is in.
    pub(crate) fn index(&self, at: Value, off: Value) -> Value {
        // SAFETY: a pointer and an offset of this context.
        unsafe { (self.api.LLVMBuildInBoundsGEP2)(self.b, self.i8, at, &raw const off, 1, E) }
    }

    /// The address `off` bytes after `at`, wherever that is.
    pub(crate) fn index_any(&self, at: Value, off: Value) -> Value {
        // SAFETY: a pointer and an offset of this context.
        unsafe { (self.api.LLVMBuildGEP2)(self.b, self.i8, at, &raw const off, 1, E) }
    }

    pub(crate) fn memcpy(&self, dest: Value, src: Value, size: Value) {
        // SAFETY: two pointers and a length of this context.
        unsafe { (self.api.LLVMBuildMemCpy)(self.b, dest, 1, src, 1, size) };
    }

    pub(crate) fn memmove(&self, dest: Value, src: Value, size: Value) {
        // SAFETY: two pointers and a length of this context.
        unsafe { (self.api.LLVMBuildMemMove)(self.b, dest, 1, src, 1, size) };
    }

    /// `size` bytes at `dest`, each made `byte` (an `i8`).
    pub(crate) fn memset(&self, dest: Value, byte: Value, size: Value) {
        // SAFETY: a pointer, a byte and a length of this context.
        unsafe { (self.api.LLVMBuildMemSet)(self.b, dest, byte, size, 1) };
    }

    pub(crate) fn extract(&self, agg: Value, k: u32) -> Value {
        // SAFETY: a struct value with such a field.
        unsafe { (self.api.LLVMBuildExtractValue)(self.b, agg, k, E) }
    }

    pub(crate) fn insert(&self, agg: Value, v: Value, k: u32) -> Value {
        // SAFETY: a struct value with such a field, of `v`'s type.
        unsafe { (self.api.LLVMBuildInsertValue)(self.b, agg, v, k, E) }
    }

    pub(crate) fn phi(&self, t: Type, incoming: &[(Value, Block)]) -> Value {
        let values: Vec<Value> = incoming.iter().map(|i| i.0).collect();
        let blocks: Vec<Block> = incoming.iter().map(|i| i.1).collect();
        // SAFETY: values of type `t`, each with the block it comes from.
        unsafe {
            let phi = (self.api.LLVMBuildPhi)(self.b, t, E);
            (self.api.LLVMAddIncoming)(
                phi,
                values.as_ptr(),
                blocks.as_ptr(),
                incoming.len().fit::<c_uint>(),
            );
            phi
        }
    }

    /// Adds to `phi` the value it has when control comes from `from`.
    pub(crate) fn add_incoming(&self, phi: Value, v: Value, from: Block) {
        // SAFETY: a phi of the function being built, a value of its type and a block.
        unsafe { (self.api.LLVMAddIncoming)(phi, &raw const v, &raw const from, 1) }
    }

    /// Calls `f`, of type `ty`, with `args`: the call, which is its result.
    pub(crate) fn call(&self, ty: Type, f: Value, args: &[Value]) -> Value {
        // SAFETY: a function of that type, and arguments of its parameters' types.
        unsafe {
            (self.api.LLVMBuildCall2)(self.b, ty, f, args.as_ptr(), args.len().fit::<c_uint>(), E)
        }
    }

    /// As [`Ir::call`], going on at `then` when it returns and at `pad` when it unwinds.
    pub(crate) fn invoke(
        &self,
        ty: Type,
        f: Value,
        args: &[Value],
        then: Block,
        pad: Block,
    ) -> Value {
        // SAFETY: as [`Ir::call`], with two blocks of the function being built.
        unsafe {
            (self.api.LLVMBuildInvoke2)(
                self.b,
                ty,
                f,
                args.as_ptr(),
                args.len().fit::<c_uint>(),
                then,
                pad,
                E,
            )
        }
    }

    /// Where an exception lands: a pad that only cleans up, or one that catches whatever is
    /// thrown. What it gives is the exception's two words.
    pub(crate) fn landing_pad(&self, catches: bool) -> Value {
        let ty = self.tuple(&[self.ptr, self.i32]);
        // SAFETY: a landing pad of the function being built, which has a personality.
        unsafe {
            let pad =
                (self.api.LLVMBuildLandingPad)(self.b, ty, Value::NULL, u32::from(catches), E);
            if catches {
                (self.api.LLVMAddClause)(pad, self.null());
            } else {
                (self.api.LLVMSetCleanup)(pad, 1);
            }
            pad
        }
    }

    pub(crate) fn br(&self, to: Block) {
        // SAFETY: a block of the function being built.
        unsafe { (self.api.LLVMBuildBr)(self.b, to) };
    }

    pub(crate) fn cond_br(&self, c: Value, then: Block, else_: Block) {
        // SAFETY: an `i1` and two blocks of the function being built.
        unsafe { (self.api.LLVMBuildCondBr)(self.b, c, then, else_) };
    }

    pub(crate) fn ret(&self, v: Option<Value>) {
        // SAFETY: a value of the function's result type, or none for one without.
        unsafe {
            match v {
                Some(v) => (self.api.LLVMBuildRet)(self.b, v),
                None => (self.api.LLVMBuildRetVoid)(self.b),
            }
        };
    }

    pub(crate) fn unreachable(&self) {
        // SAFETY: ends the block being built.
        unsafe { (self.api.LLVMBuildUnreachable)(self.b) };
    }

    /// `*at = op(*at, v)`, atomically: what was there.
    pub(crate) fn atomic_rmw(&self, op: i32, at: Value, v: Value) -> Value {
        // SAFETY: a pointer and a value of this context.
        unsafe { (self.api.LLVMBuildAtomicRMW)(self.b, op, at, v, ffi::SEQ_CST, 0) }
    }

    /// Stores `new` at `at` if what is there is `expected`, atomically: what was there, and
    /// whether it was stored.
    pub(crate) fn cmpxchg(&self, at: Value, expected: Value, new: Value) -> Value {
        // SAFETY: a pointer and two values of one type.
        unsafe {
            (self.api.LLVMBuildAtomicCmpXchg)(
                self.b,
                at,
                expected,
                new,
                ffi::SEQ_CST,
                ffi::SEQ_CST,
                0,
            )
        }
    }

    /// Makes the load or store `inst` an atomic one.
    pub(crate) fn atomic(&self, inst: Value) {
        // SAFETY: a load or a store of this context.
        unsafe { (self.api.LLVMSetOrdering)(inst, ffi::SEQ_CST) }
    }

    /// Makes the store `inst` an atomic one that releases what came before it.
    pub(crate) fn releasing(&self, inst: Value) {
        // SAFETY: a store of this context.
        unsafe { (self.api.LLVMSetOrdering)(inst, ffi::RELEASE) }
    }

    // ----- the module ------------------------------------------------------------------------

    /// The module as LLVM's text.
    pub(crate) fn text(&self) -> String {
        // SAFETY: the module is this context's.
        let text = unsafe { (self.api.LLVMPrintModuleToString)(self.module) };
        ffi::message(self.api, text)
    }

    /// Checks the module is well formed.
    ///
    /// # Errors
    ///
    /// What LLVM's verifier says of it.
    pub(crate) fn verify(&self) -> Result<(), CompileError> {
        let mut why = std::ptr::null_mut();
        // SAFETY: the verifier reads the module, and gives a message to dispose of.
        let broken = unsafe { (self.api.LLVMVerifyModule)(self.module, 2, &raw mut why) };
        let why = ffi::message(self.api, why);
        if broken == 0 {
            Ok(())
        } else {
            Err(CompileError::internal(format!("LLVM's verifier: {why}")))
        }
    }
}
