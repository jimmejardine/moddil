//! The prelude's and `core`'s built-in functions (`#[intrinsic]`): which one a function is,
//! found once, here, from its module, the type it is a method of and its name, so that each
//! runner matches on [`Intrinsic`] and none on a name. A runner that does not do one says so
//! in its match.

use moddil_sema::{Container, ItemTree, Lang, Num, Ty};

use crate::runtime_op::{RuntimeOp, ops, runtime_op};

ops! {
    /// A function of the `core` mod's `ffi` module (`ffi.core.1`).
    FfiOp {
        CLen = "c_len",
        FreeRaw = "free_raw",
        FromRaw = "from_raw",
        IntoRaw = "into_raw",
        PtrOf = "ptr_of",
        Slice = "slice",
        SliceMut = "slice_mut",
        Text = "text",
        TextPtr = "text_ptr",
    }
}

ops! {
    /// A function of the `core` mod's `ptr` module (`core.ptr.1`, `core.ptr.2`).
    PtrOp {
        Add = "add",
        AddMut = "add_mut",
        AddrEq = "addr_eq",
        Cast = "cast",
        CastMut = "cast_mut",
        CastMutTo = "cast_mut_to",
        DropInPlace = "drop_in_place",
        IsNull = "is_null",
        Null = "null",
        NullMut = "null_mut",
        Read = "read",
        Write = "write",
    }
}

ops! {
    /// A free function of the prelude on memory, `compile_error` (`comptime.error.1`), or a
    /// type's rebias glue (`rc.task.2`).
    MemOp {
        CompileError = "compile_error",
        Rebias = "__rebias",
        Shared = "__shared",
        Replace = "replace",
        Swap = "swap",
    }
}

ops! {
    /// A method of `Buf` (`text.string.inline.1`'s storage).
    BufOp {
        Free = "__free",
        AsMutSlice = "as_mut_slice",
        AsSlice = "as_slice",
        Capacity = "capacity",
        ExtendFromSlice = "extend_from_slice",
        ExtendRepeat = "extend_repeat",
        FromArray = "from_array",
        Insert = "insert",
        IntoArray = "into_array",
        Len = "len",
        Pop = "pop",
        Push = "push",
        Remove = "remove",
        SetCapacity = "set_capacity",
        Swap = "swap",
        TrySetCapacity = "try_set_capacity",
        Unmade = "__unmade",
        WithCapacity = "with_capacity",
    }
}

ops! {
    /// A method of a slice (`expr.slice.1`).
    SliceOp {
        Len = "len",
        SplitAtMutUnchecked = "split_at_mut_unchecked",
    }
}

ops! {
    /// A method of `str` (`text.string.inline.1`, `text.pos.1`, `text.bytes.1`).
    StrOp {
        FloatBits = "__float_bits",
        HalfBits = "__half_bits",
        AsBytes = "as_bytes",
        ByteAt = "byte_at",
        BytesBetween = "bytes_between",
        CharAtByte = "char_at_byte",
        Cmp = "cmp",
        Eq = "eq",
        Len = "len",
        LowerText = "lower_text",
        QuotedText = "quoted_text",
        SameText = "same_text",
        Trim = "trim",
        UpperText = "upper_text",
        View = "view",
    }
}

ops! {
    /// A method of `char`, but its text.
    CharOp {
        Code = "code",
        FromCode = "from_code",
        IsAlphabetic = "is_alphabetic",
        IsLowercase = "is_lowercase",
        IsNumeric = "is_numeric",
        IsUppercase = "is_uppercase",
        IsWhitespace = "is_whitespace",
        LenUtf8 = "len_utf8",
    }
}

ops! {
    /// A method of `int` that is not a conversion or its text.
    IntOp {
        RotateLeft = "rotate_left",
    }
}

ops! {
    /// A conversion of a number to the type the call names, its last type argument
    /// (`num.convert.1`).
    ConvertOp {
        CheckedTo = "checked_to",
        Truncate = "truncate",
        Wrap = "wrap",
        Saturate = "saturate",
    }
}

ops! {
    /// The text of a number, a `bool` or a `char` (`text.display.1`): as `Display` writes it,
    /// a `char` quoted, or a float with fixed digits or an exponent (`expr.fmt.spec.3`).
    TextOp {
        Text = "text",
        Quoted = "quoted_text",
        Fixed = "fixed_text",
        Exp = "exp_text",
    }
}

ops! {
    /// A method of a float type: its bits (`num.float.bits.1`), a 16-bit float's value nearest
    /// an `f64`, and the float functions (`num.float.fn.1`).
    FloatOp {
        ToBits = "to_bits",
        FromBits = "from_bits",
        Nearest = "__nearest",
        Abs = "abs",
        Acos = "acos",
        Asin = "asin",
        Atan = "atan",
        Atan2 = "atan2",
        Ceil = "ceil",
        Cos = "cos",
        Exp = "exp",
        Floor = "floor",
        IsFinite = "is_finite",
        IsNan = "is_nan",
        Ln = "ln",
        Log10 = "log10",
        Log2 = "log2",
        Max = "max",
        Min = "min",
        Powf = "powf",
        Sin = "sin",
        Sqrt = "sqrt",
        Tan = "tan",
        Trunc = "trunc",
    }
}

ops! {
    /// A packed struct as the integer its bits are, and back (`num.packed.1`): the `Packed`
    /// trait's own methods.
    PackedOp {
        ToBits = "to_bits",
        FromBits = "from_bits",
    }
}

ops! {
    /// A method of `Simd`, or (`Mask…`, and `Blend`) of `Mask` (`simd.*`).
    SimdOp {
        Abs = "abs" in "Simd",
        Add = "add" in "Simd",
        AndLanes = "and_lanes" in "Simd",
        Ceil = "ceil" in "Simd",
        Deinterleave = "deinterleave" in "Simd",
        Div = "div" in "Simd",
        Eq = "eq" in "Simd",
        Floor = "floor" in "Simd",
        FromSlice = "from_slice" in "Simd",
        Ge = "ge" in "Simd",
        Gt = "gt" in "Simd",
        Interleave = "interleave" in "Simd",
        Le = "le" in "Simd",
        Lt = "lt" in "Simd",
        Max = "max" in "Simd",
        MaxLane = "max_lane" in "Simd",
        Min = "min" in "Simd",
        MinLane = "min_lane" in "Simd",
        Mul = "mul" in "Simd",
        Ne = "ne" in "Simd",
        Neg = "neg" in "Simd",
        OrLanes = "or_lanes" in "Simd",
        Product = "product" in "Simd",
        Rem = "rem" in "Simd",
        Reverse = "reverse" in "Simd",
        RotateLeft = "rotate_left" in "Simd",
        RotateRight = "rotate_right" in "Simd",
        Splat = "splat" in "Simd",
        Sqrt = "sqrt" in "Simd",
        Sub = "sub" in "Simd",
        Sum = "sum" in "Simd",
        Trunc = "trunc" in "Simd",
        WrappingAdd = "wrapping_add" in "Simd",
        WrappingMul = "wrapping_mul" in "Simd",
        WrappingSub = "wrapping_sub" in "Simd",
        WriteTo = "write_to" in "Simd",
        XorLanes = "xor_lanes" in "Simd",
        MaskAll = "all" in "Mask",
        MaskAnd = "and" in "Mask",
        MaskAny = "any" in "Mask",
        Blend = "blend" in "Mask",
        MaskCount = "count" in "Mask",
        MaskNot = "not" in "Mask",
        MaskOr = "or" in "Mask",
        MaskSplat = "splat" in "Mask",
    }
}

impl SimdOp {
    /// Whether it is a method of `Mask`, not of `Simd`.
    pub fn of_mask(self) -> bool {
        matches!(
            self,
            SimdOp::MaskAll
                | SimdOp::MaskAnd
                | SimdOp::MaskAny
                | SimdOp::Blend
                | SimdOp::MaskCount
                | SimdOp::MaskNot
                | SimdOp::MaskOr
                | SimdOp::MaskSplat
        )
    }
}

ops! {
    /// A level of the ambient log (`obs.log.1`): `Log`'s method that writes a message at it.
    LogOp {
        Debug = "stderr_debug",
        Info = "stderr_info",
        Warn = "stderr_warn",
        Error = "stderr_error",
    }
}

impl LogOp {
    /// The level's name.
    pub fn level(self) -> &'static str {
        &self.name()["stderr_".len()..]
    }
}

/// A handle of the scheduler's whose destructor is built in (`task.sched.1`).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Handle {
    /// A `Task`, given up without a `join`.
    Task,
    /// A `Sender`.
    Sender,
    /// A `Receiver`.
    Receiver,
}

/// A type of the language that has built-in methods of its own.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Prim {
    /// `int`.
    Int,
    /// A sized number.
    Num(Num),
    /// `bool`.
    Bool,
    /// `char`.
    Char,
}

impl Prim {
    /// The type.
    pub fn ty(self) -> Ty {
        match self {
            Prim::Int => Ty::Int,
            Prim::Num(n) => Ty::Num(n),
            Prim::Bool => Ty::Bool,
            Prim::Char => Ty::Char,
        }
    }

    fn of(ty: &Ty) -> Option<Prim> {
        Some(match ty {
            Ty::Int => Prim::Int,
            Ty::Num(n) => Prim::Num(*n),
            Ty::Bool => Prim::Bool,
            Ty::Char => Prim::Char,
            _ => return None,
        })
    }
}

/// A built-in function of the prelude or of `core`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Intrinsic {
    /// An operation of the runtime.
    Runtime(RuntimeOp),
    /// Of the `ffi` module.
    Ffi(FfiOp),
    /// Of the `ptr` module.
    Ptr(PtrOp),
    /// A free function of the prelude.
    Mem(MemOp),
    /// Of `Buf`.
    Buf(BufOp),
    /// Of a slice.
    Slice(SliceOp),
    /// Of `str`.
    Str(StrOp),
    /// Of `char`.
    Char(CharOp),
    /// Of `int`.
    Int(IntOp),
    /// A number converted.
    Convert(ConvertOp),
    /// The text of a value of this type.
    Text(Prim, TextOp),
    /// Of this float type.
    Float(Num, FloatOp),
    /// Of a packed struct.
    Packed(PackedOp),
    /// Of `Simd` or `Mask`.
    Simd(SimdOp),
    /// Of the ambient log.
    Log(LogOp),
    /// The destructor of a handle of the scheduler's.
    DropHandle(Handle),
}

impl Intrinsic {
    /// The name of the function that stands for it.
    pub fn name(self) -> &'static str {
        match self {
            Intrinsic::Runtime(op) => op.name(),
            Intrinsic::Ffi(op) => op.name(),
            Intrinsic::Ptr(op) => op.name(),
            Intrinsic::Mem(op) => op.name(),
            Intrinsic::Buf(op) => op.name(),
            Intrinsic::Slice(op) => op.name(),
            Intrinsic::Str(op) => op.name(),
            Intrinsic::Char(op) => op.name(),
            Intrinsic::Int(op) => op.name(),
            Intrinsic::Convert(op) => op.name(),
            Intrinsic::Text(_, op) => op.name(),
            Intrinsic::Float(_, op) => op.name(),
            Intrinsic::Packed(op) => op.name(),
            Intrinsic::Simd(op) => op.name(),
            Intrinsic::Log(op) => op.name(),
            Intrinsic::DropHandle(_) => "drop",
        }
    }
}

/// Which built-in function `f` is, if it is one (`#[intrinsic]`): every one of the prelude's
/// and `core`'s is one of [`Intrinsic`].
pub fn intrinsic(items: &ItemTree, f: u32) -> Option<Intrinsic> {
    let sig = &items.fns[f as usize];
    if !sig.intrinsic {
        return None;
    }
    if let Some(op) = runtime_op(items, f) {
        return Some(Intrinsic::Runtime(op));
    }
    let name = sig.name.as_str();
    match items.core_module(sig.module) {
        Some("ffi") => return FfiOp::declared_as("", name).map(Intrinsic::Ffi),
        Some("ptr") => return PtrOp::declared_as("", name).map(Intrinsic::Ptr),
        _ => {}
    }
    let self_ty = match sig.container {
        Container::Free => return MemOp::declared_as("", name).map(Intrinsic::Mem),
        // A trait's own built-in method: `Packed`'s, for the packed struct it is called for.
        Container::Trait(t) => {
            return (items.lang(Lang::Packed) == Some(t))
                .then(|| PackedOp::declared_as("", name))
                .flatten()
                .map(Intrinsic::Packed);
        }
        Container::Impl(k) => &items.impls[k as usize].self_ty,
    };
    let convert = || ConvertOp::declared_as("", name).map(Intrinsic::Convert);
    let text = |of: &[TextOp]| {
        let prim = Prim::of(self_ty)?;
        let op = TextOp::declared_as("", name).filter(|op| of.contains(op))?;
        Some(Intrinsic::Text(prim, op))
    };
    match self_ty {
        Ty::Buf(_) => BufOp::declared_as("", name).map(Intrinsic::Buf),
        Ty::Slice(_) => SliceOp::declared_as("", name).map(Intrinsic::Slice),
        Ty::Str => StrOp::declared_as("", name).map(Intrinsic::Str),
        Ty::Bool => text(&[TextOp::Text]),
        Ty::Char => text(&[TextOp::Text, TextOp::Quoted])
            .or_else(|| CharOp::declared_as("", name).map(Intrinsic::Char)),
        Ty::Int => convert()
            .or_else(|| text(&[TextOp::Text]))
            .or_else(|| IntOp::declared_as("", name).map(Intrinsic::Int)),
        Ty::Num(n) if n.is_float() => convert()
            .or_else(|| text(&[TextOp::Text, TextOp::Fixed, TextOp::Exp]))
            .or_else(|| FloatOp::declared_as("", name).map(|op| Intrinsic::Float(*n, op))),
        Ty::Num(_) => convert().or_else(|| text(&[TextOp::Text])),
        Ty::Adt(a, ..) => {
            let is = |key: Lang| items.lang(key) == Some(*a);
            if is(Lang::Simd) {
                SimdOp::declared_as("Simd", name).map(Intrinsic::Simd)
            } else if is(Lang::Mask) {
                SimdOp::declared_as("Mask", name).map(Intrinsic::Simd)
            } else if is(Lang::Log) {
                LogOp::declared_as("", name).map(Intrinsic::Log)
            } else if name == "drop" {
                let handle = if is(Lang::Task) {
                    Handle::Task
                } else if is(Lang::Sender) {
                    Handle::Sender
                } else if is(Lang::Receiver) {
                    Handle::Receiver
                } else {
                    return None;
                };
                Some(Intrinsic::DropHandle(handle))
            } else {
                None
            }
        }
        _ => None,
    }
}

ops! {
    /// A function of the `core` mod's `atomic` module that is one atomic instruction where
    /// code runs on several threads (`core.atomic.1`).
    AtomicOp {
        Load = "load",
        Store = "store",
        Swap = "swap",
        Cas = "cas",
    }
}

ops! {
    /// A method of `core::gpu::Tile` that a kernel's code does on the tile's pixels
    /// (`gpu.tile.1`).
    TileOp {
        Set = "set",
        Each = "each",
    }
}

/// A function of the prelude or of `core` that has a body, which a runner may do itself in
/// place of running it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Builtin {
    /// Of the `atomic` module.
    Atomic(AtomicOp),
    /// Of `Tile`.
    Tile(TileOp),
    /// A number's `to`, the conversion that fails if it is not exact (`num.convert.1`).
    NumberTo,
    /// The prelude's `__inherited` of a type that is no refinement (`refine.base.2`): `true`.
    Kept,
}

/// Which function with a body a runner may do itself `f` is, if it is one.
pub fn builtin(items: &ItemTree, f: u32) -> Option<Builtin> {
    let sig = &items.fns[f as usize];
    if sig.intrinsic || !sig.has_body {
        return None;
    }
    let name = sig.name.as_str();
    if name == "__inherited" && items.prelude_fn(name) == Some(f) {
        return Some(Builtin::Kept);
    }
    if items.core_module(sig.module) == Some("atomic") {
        return AtomicOp::declared_as("", name).map(Builtin::Atomic);
    }
    let Container::Impl(k) = sig.container else {
        return None;
    };
    let of = &items.impls[k as usize];
    // The prelude's impls are in its source, or made by its derives: a program's own impl of
    // these types is its own code.
    if of.src.file().is_some() {
        return None;
    }
    match &of.self_ty {
        Ty::Adt(a, ..) if items.core_item("gpu", "Tile") == Some(moddil_sema::Def::Adt(*a)) => {
            TileOp::declared_as("", name).map(Builtin::Tile)
        }
        Ty::Num(_) | Ty::Int if name == "to" => Some(Builtin::NumberTo),
        _ => None,
    }
}
