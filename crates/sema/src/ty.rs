//! Types.

use std::fmt;
use std::sync::Arc;

use crate::units::{UnitAtom, UnitTy};

/// A type: the built-in scalars, tuples, borrows, structs and enums with their type arguments,
/// type parameters and associated types.
#[derive(Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Ty {
    /// `int`: a signed 64-bit integer.
    Int,
    /// A sized integer or a float (`num.types.1`): `i8`, …, `u128`, `f32`, `f64`. `int` is
    /// [`Ty::Int`], also written `i64`.
    Num(Num),
    /// `bool`.
    Bool,
    /// `char`: a Unicode scalar value.
    Char,
    /// `str`: a run of valid UTF-8, with no size of its own, so only behind a borrow (`&str`).
    Str,
    /// `()`: the empty tuple.
    Unit,
    /// `!`: the type of expressions that never produce a value, such as `return`.
    Never,
    /// A tuple of one or more elements: `(int, bool)`, `(int,)`.
    Tuple(Arc<[Ty]>),
    /// An array, `[T; N]`: its element type and its length, which is a [`Ty::Len`], a const
    /// parameter, or a length being inferred.
    Array(Arc<Ty>, Arc<Ty>),
    /// A slice, `[T]`: a run of elements with no size of its own, so only behind a borrow.
    Slice(Arc<Ty>),
    /// `Buf<T>`: the built-in storage `Vec` is written over, a fixed capacity of which a prefix
    /// holds elements.
    Buf(Arc<Ty>),
    /// A length known at compile time, as the length of an array type or the argument of a const
    /// parameter.
    Len(i64),
    /// A length that is arithmetic on const parameters (`generic.const.3`): `N + 1`, `S + T`,
    /// `2 * N`, in a normal form compared by structure. Make one with [`Ty::len_sum`], which
    /// gives a [`Ty::Len`] once no parameter is left.
    LenSum(LenSum),
    /// A length that is another operation on const parameters (`generic.const.3`): `N * M`,
    /// `N / 2`, `N << 1`. It is kept as it is written, and is the same length as another only
    /// when that is the same operation on the same lengths. Make one with [`Ty::len_op`], which
    /// gives a [`Ty::Len`] once no parameter is left.
    LenOp(Arc<LenOp>),
    /// The argument of a const parameter of a type other than `int` (`generic.const.5`): a
    /// `bool`, a `char`, a string or an enum's variant, compared by value.
    Value(Arc<ConstValue>),
    /// A struct or enum, by its index in the item tree, with its name and type arguments.
    Adt(u32, Arc<str>, Arc<[Ty]>),
    /// A refined type (`refine.1`), by its index among the `type` items, with its name and type
    /// arguments (`refine.generic.1`). Its values are its base's that its predicate holds for.
    Refined(u32, Arc<str>, Arc<[Ty]>),
    /// A borrow: `&T` (shared) or `&mut T` (exclusive).
    Ref(bool, Arc<Ty>),
    /// A raw pointer (`type.ptr.1`): `*const T` or `*mut T`. It carries no borrow, so nothing
    /// checks what it points to; `*p` is allowed only in an `unsafe` block.
    Ptr(bool, Arc<Ty>),
    /// A C function pointer (`type.fnptr.1`): `fn(A, B) -> R`, its parameters' types and its
    /// result's. Its values are C functions' addresses, and those of the C-ABI wrappers of the
    /// Moddil functions named where one is wanted.
    FnPtr(Arc<[Ty]>, Arc<Ty>),
    /// `dyn Trait`: a value of some type that implements the trait, known only through it. It
    /// has no size, so it is only ever behind a borrow (`&dyn Trait`).
    /// `dyn Trait`, and for a closure trait the associated types of `FnOnce` it fixes, by
    /// index (`Output`, `Fails`): `dyn Fn(int) -> int with fail(E)`.
    Dyn(TraitRef, Arc<[(u32, Ty)]>),
    /// A closure's own type: one per closure expression. It cannot be written; it implements the
    /// closure traits (`FnOnce` and, by its kind, `FnMut` and `Fn`).
    Closure(Arc<ClosureTy>),
    /// An anonymous impl's own type (`impl Time { … }` as an expression): it implements the trait,
    /// each method a closure.
    Anon(Arc<AnonTy>),
    /// `impl Trait` as a function's result type (`type.impl.ret.1`): known to the function's
    /// callers only through its bounds; the function's body fixes which type it is (its hidden
    /// type).
    Opaque(Arc<OpaqueTy>),
    /// A type parameter of the item being checked, by its index in the item's generics (for a
    /// trait's items, `Self` is parameter 0), with its name.
    Param(u32, Arc<str>),
    /// An associated type that cannot be resolved yet: `T::Output` for a type parameter `T`.
    Assoc(Arc<AssocTy>),
    /// An error set of two or more error types (structs and enums), in a canonical order: the
    /// error of a `Result` or of a `fail(…)` that can be any of them (`A | B`). Make one with
    /// [`Ty::errors`].
    Errors(Arc<[Ty]>),
    /// A quantity (`unit.type.1`): a number type with a unit, `f64[m/s]`. Its unit is never one
    /// (a dimensionless quantity is its base), and its base is never a quantity. Make one with
    /// [`Ty::quantity`]. Units are erased before MIR: there, it is its base.
    Quantity(Arc<Ty>, UnitTy),
    /// A unit as the argument of a unit parameter (`unit.param.1`): `cm` in `to_unit::<[cm]>`.
    Units(UnitTy),
    /// A type being inferred, by its index in the checker's table (or [`Ty::HOLE`] in HIR: a
    /// type left for inference, such as the arguments of `Pair::new`).
    Infer(u32),
    /// The type of an expression that already has an error; it matches everything, so one error
    /// is reported once.
    Error,
}

/// The value of a const argument of a type other than `int` (`generic.const.5`), or of a field
/// of one.
#[derive(Clone, PartialEq, Eq, Hash, Debug, serde::Serialize, serde::Deserialize)]
pub enum ConstValue {
    /// An `int`: a field's (a const argument that is an `int` is a [`Ty::Len`]).
    Int(i64),
    /// A `bool`.
    Bool(bool),
    /// A `char`.
    Char(char),
    /// A string, a `&str`.
    Str(Arc<str>),
    /// A struct's value, or one of an enum's variants, with its fields' values.
    Adt(Arc<AdtValue>),
}

/// A struct's or a variant's value as a const argument (`generic.const.5`).
#[derive(Clone, PartialEq, Eq, Hash, Debug, serde::Serialize, serde::Deserialize)]
pub struct AdtValue {
    /// The struct or enum, by its index in the item tree.
    pub adt: u32,
    /// Its name.
    pub name: Arc<str>,
    /// The variant's index (0 for a struct).
    pub variant: u32,
    /// The variant's name, for an enum.
    pub variant_name: Option<Arc<str>>,
    /// Whether its fields are positional (`Circle(3)`) rather than named.
    pub positional: bool,
    /// The fields' names and values, in their declared order.
    pub fields: Vec<(Arc<str>, ConstValue)>,
}

impl ConstValue {
    /// The type of the value.
    pub fn ty(&self) -> Ty {
        match self {
            ConstValue::Int(_) => Ty::Int,
            ConstValue::Bool(_) => Ty::Bool,
            ConstValue::Char(_) => Ty::Char,
            ConstValue::Str(_) => Ty::Ref(false, Arc::new(Ty::Str)),
            ConstValue::Adt(a) => Ty::Adt(a.adt, a.name.clone(), Arc::new([])),
        }
    }
}

impl fmt::Display for ConstValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConstValue::Int(n) => write!(f, "{n}"),
            ConstValue::Bool(b) => write!(f, "{b}"),
            ConstValue::Char(c) => write!(f, "{c:?}"),
            ConstValue::Str(s) => write!(f, "{s:?}"),
            ConstValue::Adt(a) => {
                write!(f, "{}", a.name)?;
                if let Some(v) = &a.variant_name {
                    write!(f, "::{v}")?;
                }
                if a.fields.is_empty() {
                    return Ok(());
                }
                let (open, close) = if a.positional {
                    ("(", ")")
                } else {
                    (" { ", " }")
                };
                write!(f, "{open}")?;
                for (k, (name, v)) in a.fields.iter().enumerate() {
                    if k > 0 {
                        write!(f, ", ")?;
                    }
                    if a.positional {
                        write!(f, "{v}")?;
                    } else {
                        write!(f, "{name}: {v}")?;
                    }
                }
                write!(f, "{close}")
            }
        }
    }
}

/// Where a `dyn` closure type keeps its control effects, as a `Len` of their bits, among its
/// fixed associated types: past `FnOnce`'s own (`Output`, `Fails`).
pub(crate) const DYN_CONTROL: u32 = 101;

/// Where a `dyn` type written with `+ Owned` says so, among its fixed associated types
/// (`type.box.dyn.owned.1`).
pub(crate) const DYN_OWNED: u32 = 102;

/// A closure's type: where it is written, and what checking it found.
#[derive(Clone, PartialEq, Eq, Hash, Debug, serde::Serialize, serde::Deserialize)]
pub struct ClosureTy {
    /// The function or test whose body it is written in.
    pub owner: crate::Item,
    /// Its expression in that body, by index.
    pub expr: u32,
    /// The type arguments of the owner's type parameters, which its types may name.
    pub args: Arc<[Ty]>,
    /// Its parameters' types.
    pub params: Arc<[Ty]>,
    /// Its result type.
    pub ret: Ty,
    /// The errors it can fail with, as an error set (`!` if none).
    pub fails: Ty,
    /// Which closure traits it implements.
    pub kind: ClosureKind,
    /// The types of what it captures, in order: a borrow of each place it borrows, and each value
    /// it moves in, then the handlers it uses.
    pub captures: Arc<[Ty]>,
}

/// A length that is a sum: a constant and terms, each a const parameter or a length being
/// inferred (a [`Ty::Param`] or [`Ty::Infer`]) times a coefficient that is not zero, in the
/// order of `len_atom_key`, each once.
#[derive(Clone, PartialEq, Eq, Hash, Debug, serde::Serialize, serde::Deserialize)]
pub struct LenSum {
    /// The constant.
    pub k: i64,
    /// The terms.
    pub terms: Arc<[(Ty, i64)]>,
}

/// An operation on lengths that a [`LenSum`] cannot hold: its operands are lengths, one of them
/// at least with a const parameter or a length being inferred in it.
#[derive(Clone, PartialEq, Eq, Hash, Debug, serde::Serialize, serde::Deserialize)]
pub struct LenOp {
    /// The operation.
    pub op: LenOpKind,
    /// Its left side.
    pub a: Ty,
    /// Its right side.
    pub b: Ty,
}

/// What a [`LenOp`] does.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, serde::Serialize, serde::Deserialize)]
pub enum LenOpKind {
    /// `*`
    Mul,
    /// `/`
    Div,
    /// `%`
    Rem,
    /// `<<`
    Shl,
    /// `>>`
    Shr,
    /// `&`
    And,
    /// `|`
    Or,
    /// `^`
    Xor,
}

impl LenOpKind {
    /// The operator as written.
    pub fn text(self) -> &'static str {
        match self {
            LenOpKind::Mul => "*",
            LenOpKind::Div => "/",
            LenOpKind::Rem => "%",
            LenOpKind::Shl => "<<",
            LenOpKind::Shr => ">>",
            LenOpKind::And => "&",
            LenOpKind::Or => "|",
            LenOpKind::Xor => "^",
        }
    }

    /// The operation on two known lengths: `None` if it overflows, divides by zero or shifts
    /// by a count that is not one.
    pub fn apply(self, a: i64, b: i64) -> Option<i64> {
        match self {
            LenOpKind::Mul => a.checked_mul(b),
            LenOpKind::Div => a.checked_div(b),
            LenOpKind::Rem => a.checked_rem(b),
            // A shift that loses bits overflows.
            LenOpKind::Shl => u32::try_from(b)
                .ok()
                .and_then(|b| a.checked_shl(b).filter(|v| v >> b == a)),
            LenOpKind::Shr => u32::try_from(b).ok().and_then(|b| a.checked_shr(b)),
            LenOpKind::And => Some(a & b),
            LenOpKind::Or => Some(a | b),
            LenOpKind::Xor => Some(a ^ b),
        }
    }
}

/// An operation as written: `N * M`, `(N + 1) / 2`.
fn len_op_text(o: &LenOp) -> String {
    let side = |t: &Ty| match t {
        Ty::LenSum(s) => format!("({})", len_sum_text(s)),
        Ty::LenOp(o) => format!("({})", len_op_text(o)),
        t => format!("{t:?}"),
    };
    format!("{} {} {}", side(&o.a), o.op.text(), side(&o.b))
}

/// A sum as written: `N + 1`, `2 * S - T`.
fn len_sum_text(s: &LenSum) -> String {
    let mut out = String::new();
    for (i, (t, c)) in s.terms.iter().enumerate() {
        if i == 0 {
            if *c < 0 {
                out.push('-');
            }
        } else {
            out.push_str(if *c < 0 { " - " } else { " + " });
        }
        let atom = match t {
            Ty::LenOp(o) if c.unsigned_abs() == 1 && s.terms.len() == 1 && s.k == 0 => {
                len_op_text(o)
            }
            Ty::LenOp(o) => format!("({})", len_op_text(o)),
            t => format!("{t:?}"),
        };
        match c.unsigned_abs() {
            1 => out.push_str(&atom),
            n => out.push_str(&format!("{n} * {atom}")),
        }
    }
    match s.k {
        0 => {}
        k if k < 0 => out.push_str(&format!(" - {}", k.unsigned_abs())),
        k => out.push_str(&format!(" + {k}")),
    }
    out
}

/// Where a term's atom sorts in a [`LenSum`]: parameters by index, then variables by number,
/// then the other operations by how they are written.
fn len_atom_key(t: &Ty) -> (u8, u32, String) {
    match t {
        Ty::Param(i, _) => (0, *i, String::new()),
        Ty::Infer(v) => (1, *v, String::new()),
        t => (2, 0, format!("{t:?}")),
    }
}

/// An anonymous impl's type: where it is written, its trait, and its methods' closures.
#[derive(Clone, PartialEq, Eq, Hash, Debug, serde::Serialize, serde::Deserialize)]
pub struct AnonTy {
    /// The function or test whose body it is written in.
    pub owner: crate::Item,
    /// Its expression in that body, by index.
    pub expr: u32,
    /// The trait it implements.
    pub trait_ref: TraitRef,
    /// Its methods: each the trait's method it defines, and the closure type of its body.
    pub methods: Arc<[(u32, Ty)]>,
}

impl AnonTy {
    /// What it captures, once for all its methods (`expr.anon-impl.2`): its value, and each
    /// method's closure's captures.
    pub fn captures(&self) -> Arc<[Ty]> {
        match self.methods.first() {
            Some((_, Ty::Closure(c))) => c.captures.clone(),
            _ => Arc::from([]),
        }
    }
}

/// The sized integer and float types (`num.types.1`). `int` (`i64`) is [`Ty::Int`].
#[derive(
    Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum Num {
    /// `i8`.
    I8,
    /// `i16`.
    I16,
    /// `i32`.
    I32,
    /// `i128`.
    I128,
    /// `u8`.
    U8,
    /// `u16`.
    U16,
    /// `u32`.
    U32,
    /// `u64`.
    U64,
    /// `u128`.
    U128,
    /// `f32`.
    F32,
    /// `f64`.
    F64,
    /// `isize`: a signed integer as wide as a pointer (`num.types.2`).
    Isize,
    /// `usize`: an unsigned integer as wide as a pointer (`num.types.2`).
    Usize,
    /// `f16`: IEEE 754's binary16.
    F16,
    /// `bf16`: bfloat16, an `f32`'s top half.
    Bf16,
    /// An integer of another width (`num.types.3`): `u3`, `i24`. Its width is from 1 to 127 and
    /// none of 8, 16, 32 and 64; it is stored in the next of those (see [`Num::storage`]).
    Odd {
        /// Whether it is signed.
        signed: bool,
        /// Its width in bits.
        width: u8,
    },
}

/// The names of the integers of odd widths: `u1` to `u127`, then `i1` to `i127`, with the
/// standard widths among them unused.
static ODD_NAMES: std::sync::LazyLock<Vec<String>> = std::sync::LazyLock::new(|| {
    let mut names = Vec::with_capacity(256);
    for signed in [false, true] {
        for w in 0..128 {
            names.push(format!("{}{w}", if signed { 'i' } else { 'u' }));
        }
    }
    names
});

impl Ty {
    /// The type `name` is, if it is a primitive type's name: a number's, `bool`, `char` or
    /// `str`. Every place that reads a type's name asks here.
    pub(crate) fn primitive(name: &str) -> Option<Ty> {
        Some(match name {
            "int" | "i64" => Ty::Int,
            "bool" => Ty::Bool,
            "char" => Ty::Char,
            "str" => Ty::Str,
            _ => Ty::Num(Num::from_name(name)?),
        })
    }
}

impl Num {
    /// Every one, in order.
    pub const ALL: [Num; 15] = [
        Num::I8,
        Num::I16,
        Num::I32,
        Num::I128,
        Num::U8,
        Num::U16,
        Num::U32,
        Num::U64,
        Num::U128,
        Num::F32,
        Num::F64,
        Num::Isize,
        Num::Usize,
        Num::F16,
        Num::Bf16,
    ];

    /// How it is written.
    pub fn name(self) -> &'static str {
        match self {
            Num::I8 => "i8",
            Num::I16 => "i16",
            Num::I32 => "i32",
            Num::I128 => "i128",
            Num::U8 => "u8",
            Num::U16 => "u16",
            Num::U32 => "u32",
            Num::U64 => "u64",
            Num::U128 => "u128",
            Num::F32 => "f32",
            Num::F64 => "f64",
            Num::Isize => "isize",
            Num::Usize => "usize",
            Num::F16 => "f16",
            Num::Bf16 => "bf16",
            Num::Odd { signed, width } => {
                ODD_NAMES[usize::from(signed) * 128 + usize::from(width)].as_str()
            }
        }
    }

    /// The type a name stands for (`i64` is `int`, so not here): one of [`Num::ALL`], or an
    /// integer of an odd width, `u` or `i` and a width from 1 to 127 written without a leading
    /// zero (`num.types.3`).
    pub fn from_name(name: &str) -> Option<Num> {
        if let Some(n) = Num::ALL.into_iter().find(|n| n.name() == name) {
            return Some(n);
        }
        let (signed, digits) = match name.split_at_checked(1)? {
            ("u", d) => (false, d),
            ("i", d) => (true, d),
            _ => return None,
        };
        if digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let width: u8 = digits.parse().ok()?;
        Num::odd(signed, width)
    }

    /// The integer of odd width `width`, signed or not: `None` for a standard width (8, 16, 32,
    /// 64) or one outside 1 to 127.
    pub fn odd(signed: bool, width: u8) -> Option<Num> {
        ((1..128).contains(&width) && !matches!(width, 8 | 16 | 32 | 64))
            .then_some(Num::Odd { signed, width })
    }

    /// Whether it is an integer of an odd width (`num.types.3`).
    pub fn is_odd(self) -> bool {
        matches!(self, Num::Odd { .. })
    }

    /// The type it is stored as: itself, but for an odd width, the next standard width of its
    /// signedness (`u3` in a `u8`, `i24` in an `i32`); `None` for `int`, the storage of the signed
    /// widths from 33 to 63.
    pub fn storage(self) -> Option<Num> {
        let Num::Odd { signed, width } = self else {
            return Some(self);
        };
        Some(match (signed, width) {
            (false, ..=8) => Num::U8,
            (false, ..=16) => Num::U16,
            (false, ..=32) => Num::U32,
            (false, ..=64) => Num::U64,
            (false, _) => Num::U128,
            (true, ..=8) => Num::I8,
            (true, ..=16) => Num::I16,
            (true, ..=32) => Num::I32,
            (true, ..=64) => return None,
            (true, _) => Num::I128,
        })
    }

    /// Whether it is a float: `f16`, `bf16`, `f32` or `f64`.
    pub fn is_float(self) -> bool {
        matches!(self, Num::F16 | Num::Bf16 | Num::F32 | Num::F64)
    }

    /// Whether it is `f16` or `bf16`, a 16-bit float, whose arithmetic every runner does on
    /// `f64`s, rounded back once.
    pub fn is_half(self) -> bool {
        matches!(self, Num::F16 | Num::Bf16)
    }

    /// For a float, how many bits its significand has, counting the one not stored: the widest
    /// integer it holds every value of (`num.widen.1`).
    pub fn significand(self) -> u32 {
        match self {
            Num::F16 => 11,
            Num::Bf16 => 8,
            Num::F32 => 24,
            _ => 53,
        }
    }

    /// Whether it is a signed integer.
    pub fn is_signed(self) -> bool {
        matches!(
            self,
            Num::I8 | Num::I16 | Num::I32 | Num::I128 | Num::Isize | Num::Odd { signed: true, .. }
        )
    }

    /// Whether it is `usize` or `isize`, as wide as a pointer on the target (`num.types.2`).
    pub fn is_pointer_sized(self) -> bool {
        matches!(self, Num::Isize | Num::Usize)
    }

    /// Its width in bits: a pointer's is 64 here, its width on the native targets and in the
    /// interpreter; the WASM backend makes it 32 (`num.types.2`).
    pub fn bits(self) -> u32 {
        match self {
            Num::I8 | Num::U8 => 8,
            Num::I16 | Num::U16 | Num::F16 | Num::Bf16 => 16,
            Num::I32 | Num::U32 | Num::F32 => 32,
            Num::U64 | Num::F64 | Num::Isize | Num::Usize => 64,
            Num::I128 | Num::U128 => 128,
            Num::Odd { width, .. } => u32::from(width),
        }
    }

    /// The least and greatest values of an integer type, as far as an `i128` reaches.
    pub fn int_range(self) -> (i128, i128) {
        match self {
            Num::I8 => (i8::MIN.into(), i8::MAX.into()),
            Num::I16 => (i16::MIN.into(), i16::MAX.into()),
            Num::I32 => (i32::MIN.into(), i32::MAX.into()),
            Num::I128 => (i128::MIN, i128::MAX),
            Num::U8 => (0, u8::MAX.into()),
            Num::U16 => (0, u16::MAX.into()),
            Num::U32 => (0, u32::MAX.into()),
            Num::U64 | Num::Usize => (0, u64::MAX.into()),
            Num::Isize => (i64::MIN.into(), i64::MAX.into()),
            Num::U128 | Num::F16 | Num::Bf16 | Num::F32 | Num::F64 => (0, i128::MAX),
            Num::Odd {
                signed: false,
                width,
            } => (0, i128::MAX >> (127 - width)),
            Num::Odd {
                signed: true,
                width,
            } => (-(1i128 << (width - 1)), (1i128 << (width - 1)) - 1),
        }
    }

    /// The range a literal of the type is written in: its range, but a pointer-sized type's
    /// at any pointer width, 32 bits (`num.lit.2`), so a program means the same on every target.
    pub fn literal_range(self) -> (i128, i128) {
        match self {
            Num::Usize => Num::U32.int_range(),
            Num::Isize => Num::I32.int_range(),
            n => n.int_range(),
        }
    }
}

/// An opaque result type: the function whose result it is, the type arguments of its call
/// (for its type parameters), and how it is written (`impl Handler`).
#[derive(Clone, PartialEq, Eq, Hash, Debug, serde::Serialize, serde::Deserialize)]
pub struct OpaqueTy {
    /// The function.
    pub func: u32,
    /// The type arguments for the function's type parameters.
    pub args: Arc<[Ty]>,
    /// How it is written.
    pub name: Arc<str>,
}

/// Which closure traits a closure implements: every one does `FnOnce`.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum ClosureKind {
    /// `Fn`, `FnMut` and `FnOnce`: it only reads what it captures.
    Fn,
    /// `FnMut` and `FnOnce`: it changes what it captures.
    FnMut,
    /// Only `FnOnce`: it moves out what it captures.
    FnOnce,
}

impl ClosureTy {
    /// The closure type with `f` applied to each type in it.
    #[must_use]
    pub fn map(&self, f: &mut impl FnMut(&Ty) -> Ty) -> ClosureTy {
        ClosureTy {
            owner: self.owner,
            expr: self.expr,
            args: self.args.iter().map(&mut *f).collect(),
            params: self.params.iter().map(&mut *f).collect(),
            ret: f(&self.ret),
            fails: f(&self.fails),
            kind: self.kind,
            captures: self.captures.iter().map(&mut *f).collect(),
        }
    }
}

/// An associated type of a trait, for some type: `<T as Add>::Output`.
#[derive(Clone, PartialEq, Eq, Hash, Debug, serde::Serialize, serde::Deserialize)]
pub struct AssocTy {
    /// The type the trait is implemented for.
    pub self_ty: Ty,
    /// The trait, with its arguments.
    pub trait_ref: TraitRef,
    /// The associated type's index among the trait's.
    pub index: u32,
    /// Its name.
    pub name: Arc<str>,
}

/// A trait with its type arguments: `PartialEq`, `From<int>`.
#[derive(Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct TraitRef {
    /// The trait, by its index in the item tree.
    pub trait_: u32,
    /// Its name.
    pub name: Arc<str>,
    /// Its type arguments (not including `Self`).
    pub args: Arc<[Ty]>,
}

impl TraitRef {
    /// `self` with type parameters replaced by `args`.
    #[must_use]
    pub fn subst(&self, args: &[Ty]) -> TraitRef {
        TraitRef {
            trait_: self.trait_,
            name: self.name.clone(),
            args: self.args.iter().map(|t| t.subst(args)).collect(),
        }
    }

    /// `self` with `f` applied to each argument.
    #[must_use]
    pub fn map(&self, f: &mut impl FnMut(&Ty) -> Ty) -> TraitRef {
        TraitRef {
            trait_: self.trait_,
            name: self.name.clone(),
            args: self.args.iter().map(&mut *f).collect(),
        }
    }
}

impl Ty {
    /// The placeholder for "infer this type" in HIR.
    pub const HOLE: u32 = u32::MAX;

    /// Whether a value of type `self` can be used where `expected` is wanted, for types without
    /// inference variables.
    pub fn fits(&self, expected: &Ty) -> bool {
        match (self, expected) {
            // `&mut T` can be used where `&T` is wanted, and `*mut T` where `*const T` is.
            (Ty::Ref(true, a), Ty::Ref(false, b)) | (Ty::Ptr(true, a), Ty::Ptr(false, b)) => {
                a.fits(b) && b.fits(a)
            }
            _ => {
                self == expected || matches!(self, Ty::Never | Ty::Error) || *expected == Ty::Error
            }
        }
    }

    /// Whether the type is or contains an error, so that errors about it would be noise.
    pub fn has_error(&self) -> bool {
        self.any(&|t| matches!(t, Ty::Error))
    }

    /// Whether the type is or contains an inference variable.
    pub fn has_infer(&self) -> bool {
        self.any(&|t| matches!(t, Ty::Infer(_)))
    }

    /// Whether the type is or contains a type parameter or an unresolved associated type.
    pub fn has_param(&self) -> bool {
        self.any(&|t| matches!(t, Ty::Param(..) | Ty::Assoc(_)))
    }

    /// Whether `f` holds for the type or a type inside it.
    pub fn any(&self, f: &impl Fn(&Ty) -> bool) -> bool {
        if f(self) {
            return true;
        }
        match self {
            Ty::Tuple(ts) | Ty::Adt(_, _, ts) | Ty::Refined(_, _, ts) | Ty::Errors(ts) => {
                ts.iter().any(|t| t.any(f))
            }
            Ty::Ref(_, t) | Ty::Ptr(_, t) | Ty::Slice(t) | Ty::Buf(t) => t.any(f),
            Ty::FnPtr(ps, r) => ps.iter().any(|t| t.any(f)) || r.any(f),
            Ty::Array(t, n) => t.any(f) || n.any(f),
            Ty::Dyn(tr, fixed) => {
                tr.args.iter().any(|t| t.any(f)) || fixed.iter().any(|(_, t)| t.any(f))
            }
            Ty::Anon(a) => {
                a.trait_ref.args.iter().any(|t| t.any(f)) || a.methods.iter().any(|(_, t)| t.any(f))
            }
            Ty::Closure(c) => {
                c.args.iter().any(|t| t.any(f))
                    || c.params.iter().any(|t| t.any(f))
                    || c.ret.any(f)
                    || c.fails.any(f)
                    || c.captures.iter().any(|t| t.any(f))
            }
            Ty::Assoc(a) => a.self_ty.any(f) || a.trait_ref.args.iter().any(|t| t.any(f)),
            Ty::Opaque(o) => o.args.iter().any(|t| t.any(f)),
            Ty::Quantity(b, u) => b.any(f) || unit_any(u, f),
            Ty::Units(u) => unit_any(u, f),
            Ty::LenSum(s) => s.terms.iter().any(|(t, _)| t.any(f)),
            Ty::LenOp(o) => o.a.any(f) || o.b.any(f),
            _ => false,
        }
    }

    /// The type with `f` applied to each type directly inside it.
    #[must_use]
    pub fn map(&self, f: &mut impl FnMut(&Ty) -> Ty) -> Ty {
        match self {
            Ty::Tuple(ts) => Ty::Tuple(ts.iter().map(&mut *f).collect()),
            Ty::Errors(ts) => Ty::errors(ts.iter().map(&mut *f).collect()),
            Ty::Adt(a, n, ts) => Ty::Adt(*a, n.clone(), ts.iter().map(&mut *f).collect()),
            Ty::Refined(a, n, ts) => Ty::Refined(*a, n.clone(), ts.iter().map(&mut *f).collect()),
            Ty::Ref(m, t) => Ty::Ref(*m, Arc::new(f(t))),
            Ty::Ptr(m, t) => Ty::Ptr(*m, Arc::new(f(t))),
            Ty::FnPtr(ps, r) => Ty::FnPtr(ps.iter().map(&mut *f).collect(), Arc::new(f(r))),
            Ty::Array(t, n) => Ty::Array(Arc::new(f(t)), Arc::new(f(n))),
            Ty::Slice(t) => Ty::Slice(Arc::new(f(t))),
            Ty::Buf(t) => Ty::Buf(Arc::new(f(t))),
            Ty::Dyn(tr, fixed) => {
                Ty::Dyn(tr.map(f), fixed.iter().map(|(i, t)| (*i, f(t))).collect())
            }
            Ty::Closure(c) => Ty::Closure(Arc::new(c.map(f))),
            Ty::Opaque(o) => Ty::Opaque(Arc::new(OpaqueTy {
                func: o.func,
                args: o.args.iter().map(&mut *f).collect(),
                name: o.name.clone(),
            })),
            Ty::Anon(a) => Ty::Anon(Arc::new(AnonTy {
                owner: a.owner,
                expr: a.expr,
                trait_ref: a.trait_ref.map(f),
                methods: a.methods.iter().map(|(m, t)| (*m, f(t))).collect(),
            })),
            Ty::Assoc(a) => Ty::Assoc(Arc::new(AssocTy {
                self_ty: f(&a.self_ty),
                trait_ref: a.trait_ref.map(f),
                index: a.index,
                name: a.name.clone(),
            })),
            Ty::Quantity(b, u) => {
                let b = f(b);
                Ty::quantity(b, unit_map(u, f))
            }
            Ty::Units(u) => Ty::Units(unit_map(u, f)),
            // Normalised again: a parameter given a length folds into the constant.
            Ty::LenSum(s) => {
                let terms: Vec<(Ty, i64)> = s.terms.iter().map(|(t, c)| (f(t), *c)).collect();
                Ty::len_sum(s.k, terms)
            }
            // Worked out once both sides are known.
            Ty::LenOp(o) => Ty::len_op(o.op, f(&o.a), f(&o.b)),
            t => t.clone(),
        }
    }

    /// The length `k` plus each of `terms`, a length (a [`Ty::Len`], a const parameter, a
    /// length being inferred, or a sum) times its coefficient, in normal form
    /// (`generic.const.3`): a [`Ty::Len`] if no parameter or variable is left, the parameter or
    /// variable itself if it is all there is, else a [`Ty::LenSum`]. [`Ty::Error`] if a term is
    /// not a length, or the constant overflows.
    pub fn len_sum(k: i64, terms: impl IntoIterator<Item = (Ty, i64)>) -> Ty {
        let mut k = Some(k);
        let mut out: Vec<(Ty, i64)> = Vec::new();
        let add = |out: &mut Vec<(Ty, i64)>, t: Ty, c: i64| -> bool {
            match out.iter_mut().find(|(a, _)| *a == t) {
                Some((_, d)) => match d.checked_add(c) {
                    Some(n) => {
                        *d = n;
                        true
                    }
                    None => false,
                },
                None => {
                    out.push((t, c));
                    true
                }
            }
        };
        for (t, c) in terms {
            match t {
                Ty::Len(v) => k = k.and_then(|k| v.checked_mul(c).and_then(|x| k.checked_add(x))),
                Ty::LenSum(s) => {
                    k = k.and_then(|k| s.k.checked_mul(c).and_then(|x| k.checked_add(x)));
                    for (a, d) in s.terms.iter() {
                        let Some(e) = d.checked_mul(c) else {
                            return Ty::Error;
                        };
                        if !add(&mut out, a.clone(), e) {
                            return Ty::Error;
                        }
                    }
                }
                t @ (Ty::Param(..) | Ty::Infer(_) | Ty::LenOp(_)) => {
                    if !add(&mut out, t, c) {
                        return Ty::Error;
                    }
                }
                _ => return Ty::Error,
            }
        }
        let Some(k) = k else {
            return Ty::Error;
        };
        out.retain(|(_, c)| *c != 0);
        out.sort_by_cached_key(|(t, _)| len_atom_key(t));
        match out.as_slice() {
            [] => Ty::Len(k),
            [(t, 1)] if k == 0 => t.clone(),
            _ => Ty::LenSum(LenSum {
                k,
                terms: out.into(),
            }),
        }
    }

    /// The length `a op b` (`generic.const.3`): a [`Ty::Len`] if both are known, a sum for a
    /// known length times another, else a [`Ty::LenOp`], with the sides of an operation whose
    /// order does not matter in one order. [`Ty::Error`] if a side is not a length, or the
    /// operation on known lengths has no value.
    pub fn len_op(op: LenOpKind, a: Ty, b: Ty) -> Ty {
        let is_len = |t: &Ty| {
            matches!(
                t,
                Ty::Len(_) | Ty::Param(..) | Ty::Infer(_) | Ty::LenSum(_) | Ty::LenOp(_)
            )
        };
        if !is_len(&a) || !is_len(&b) {
            return Ty::Error;
        }
        match (op, &a, &b) {
            (_, Ty::Len(x), Ty::Len(y)) => op.apply(*x, *y).map_or(Ty::Error, Ty::Len),
            (LenOpKind::Mul, Ty::Len(k), t) | (LenOpKind::Mul, t, Ty::Len(k)) => {
                Ty::len_sum(0, [(t.clone(), *k)])
            }
            (LenOpKind::Div | LenOpKind::Rem, _, Ty::Len(0)) => Ty::Error,
            _ => {
                let commutes = matches!(
                    op,
                    LenOpKind::Mul | LenOpKind::And | LenOpKind::Or | LenOpKind::Xor
                );
                let (a, b) = if commutes && len_atom_key(&b) < len_atom_key(&a) {
                    (b, a)
                } else {
                    (a, b)
                };
                Ty::LenOp(Arc::new(LenOp { op, a, b }))
            }
        }
    }

    /// The quantity of `base` in `unit` (`unit.type.2`): `base` itself if `unit` is one, and
    /// `base`'s own unit times `unit` if it is a quantity.
    pub fn quantity(base: Ty, unit: UnitTy) -> Ty {
        match base {
            Ty::Quantity(b, u) => Ty::quantity((*b).clone(), u.mul(&unit)),
            b if unit.is_one() => b,
            b => Ty::Quantity(Arc::new(b), unit),
        }
    }

    /// A quantity's base and unit; any other type, with unit one.
    pub fn split_unit(&self) -> (Ty, UnitTy) {
        match self {
            Ty::Quantity(b, u) => ((**b).clone(), u.clone()),
            t => (t.clone(), UnitTy::one()),
        }
    }

    /// Whether the type is or contains a quantity or a unit, which erasure removes.
    pub fn has_units(&self) -> bool {
        self.any(&|t| matches!(t, Ty::Quantity(..) | Ty::Units(_)))
    }

    /// The type with its units erased (`unit.erase.1`): each quantity is its base, and each unit
    /// argument `()`.
    #[must_use]
    pub fn erase_units(&self) -> Ty {
        match self {
            Ty::Quantity(b, _) => b.erase_units(),
            Ty::Units(_) => Ty::Unit,
            t if !t.has_units() => t.clone(),
            t => t.map(&mut |x| x.erase_units()),
        }
    }

    /// The type with each type parameter `i` replaced by `args[i]` (parameters past the end of
    /// `args` stay as they are).
    #[must_use]
    pub fn subst(&self, args: &[Ty]) -> Ty {
        match self {
            Ty::Param(i, _) => args
                .get(*i as usize)
                .cloned()
                .unwrap_or_else(|| self.clone()),
            t => t.map(&mut |x| x.subst(args)),
        }
    }

    /// The tuple type of `elements` (`()` when there are none).
    pub fn tuple(elements: Vec<Ty>) -> Ty {
        if elements.is_empty() {
            Ty::Unit
        } else {
            Ty::Tuple(elements.into())
        }
    }

    /// The control effects a stored closure's call has (`dyn Fn() with suspend`).
    pub fn dyn_control(&self) -> u8 {
        match self {
            Ty::Dyn(_, fixed) => fixed
                .iter()
                .find_map(|(i, t)| match t {
                    Ty::Len(c) if *i == DYN_CONTROL => u8::try_from(*c).ok(),
                    _ => None,
                })
                .unwrap_or(0),
            _ => 0,
        }
    }

    /// Whether it is a `dyn` type that says its values hold no borrow, itself (`dyn Tr +
    /// Owned`), and not by its trait.
    pub fn dyn_says_owned(&self) -> bool {
        matches!(self, Ty::Dyn(_, fixed) if fixed.iter().any(|(i, _)| *i == DYN_OWNED))
    }

    /// The type without its `+ Owned`, for a `dyn` type that says so itself: a value of the
    /// one is a value of the other.
    pub fn dyn_unsaid_owned(&self) -> Option<Ty> {
        match self {
            Ty::Dyn(tr, fixed) if self.dyn_says_owned() => {
                let kept = fixed.iter().filter(|(i, _)| *i != DYN_OWNED).cloned();
                Some(Ty::Dyn(tr.clone(), kept.collect()))
            }
            _ => None,
        }
    }

    /// Whether a value of the type is one of `to` but for a `+ Owned` that `to` does not say
    /// (`type.box.dyn.owned.1`): of the `dyn` type it holds in the same `Box`, `Rc` or `Weak`,
    /// or that it borrows.
    pub fn is_but_for_owned(&self, to: &Ty) -> bool {
        let (held, wanted) = match (self, to) {
            (Ty::Adt(a, _, xs), Ty::Adt(b, _, ys)) if a == b && xs.len() == 1 && ys.len() == 1 => {
                (&xs[0], &ys[0])
            }
            (Ty::Ref(m, x), Ty::Ref(n, y)) if *m || !*n => (&**x, &**y),
            _ => return false,
        };
        held.dyn_unsaid_owned().as_ref() == Some(wanted)
    }

    /// `dyn tr`, fixing no associated types.
    pub fn dyn_of(tr: TraitRef) -> Ty {
        Ty::Dyn(tr, Arc::new([]))
    }

    /// The error set of `members` (error types, or error sets, which are flattened): `!` when
    /// there are none, the type itself when there is one.
    pub fn errors(members: Vec<Ty>) -> Ty {
        let mut flat: Vec<Ty> = Vec::new();
        for m in members {
            for t in m.members() {
                if !flat.contains(&t) {
                    flat.push(t);
                }
            }
        }
        flat.sort_by_key(|t| format!("{t:?}"));
        match flat.len() {
            0 => Ty::Never,
            1 => flat.pop().expect("one"),
            _ => Ty::Errors(flat.into()),
        }
    }

    /// The error types an error set is made of: its members, none for `!`, or the type itself.
    pub fn members(&self) -> Vec<Ty> {
        match self {
            Ty::Errors(ts) => ts.to_vec(),
            Ty::Never => Vec::new(),
            t => vec![t.clone()],
        }
    }

    /// A borrow of `t`.
    pub fn reference(mutable: bool, t: Ty) -> Ty {
        Ty::Ref(mutable, Arc::new(t))
    }

    /// The type a borrow points to, or the type itself.
    pub fn strip_ref(&self) -> &Ty {
        match self {
            Ty::Ref(_, t) => t,
            t => t,
        }
    }

    /// Whether the type is or contains a borrow (a closure counts as one).
    pub fn has_ref(&self) -> bool {
        match self {
            Ty::Ref(..) | Ty::Closure(_) | Ty::Anon(_) => true,
            Ty::Tuple(ts) => ts.iter().any(Ty::has_ref),
            Ty::Array(t, _) => t.has_ref(),
            _ => false,
        }
    }

    /// An array type of `n` elements of type `t`.
    pub fn array(t: Ty, n: Ty) -> Ty {
        Ty::Array(Arc::new(t), Arc::new(n))
    }

    /// The slice type of elements of type `t`.
    pub fn slice(t: Ty) -> Ty {
        Ty::Slice(Arc::new(t))
    }

    /// The struct or enum's index in the item tree, if it is one.
    pub fn adt(&self) -> Option<u32> {
        match self {
            Ty::Adt(i, ..) => Some(*i),
            _ => None,
        }
    }

    /// The type arguments of a struct or enum (none for other types).
    pub fn args(&self) -> &[Ty] {
        match self {
            Ty::Adt(_, _, args) => args,
            _ => &[],
        }
    }
}

/// Whether `f` holds for a unit parameter or variable in `u`, as a type.
fn unit_any(u: &UnitTy, f: &impl Fn(&Ty) -> bool) -> bool {
    u.parts().iter().any(|(a, _)| match a {
        UnitAtom::Param(i, n) => f(&Ty::Param(*i, n.clone())),
        UnitAtom::Infer(v) => f(&Ty::Infer(*v)),
        UnitAtom::Named(..) => false,
    })
}

/// `u` with `f` applied to each unit parameter and variable in it, as a type: what `f` gives for
/// one is the unit (a [`Ty::Units`]), parameter or variable it stands for; anything else (an
/// error, or a variable nothing bound) drops it.
fn unit_map(u: &UnitTy, f: &mut impl FnMut(&Ty) -> Ty) -> UnitTy {
    u.replace(&mut |a| {
        let t = match a {
            UnitAtom::Param(i, n) => Ty::Param(*i, n.clone()),
            UnitAtom::Infer(v) => Ty::Infer(*v),
            UnitAtom::Named(..) => return None,
        };
        match f(&t) {
            Ty::Units(w) => Some(w),
            Ty::Param(i, n) => Some(UnitTy::atom(UnitAtom::Param(i, n))),
            Ty::Infer(v) => Some(UnitTy::atom(UnitAtom::Infer(v))),
            Ty::Error | Ty::Unit => Some(UnitTy::one()),
            _ => None,
        }
    })
}

fn list(f: &mut fmt::Formatter<'_>, ts: &[Ty]) -> fmt::Result {
    for (i, t) in ts.iter().enumerate() {
        if i > 0 {
            f.write_str(", ")?;
        }
        write!(f, "{t:?}")?;
    }
    Ok(())
}

impl fmt::Debug for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Ty::Int => f.write_str("int"),
            Ty::Num(n) => f.write_str(n.name()),
            Ty::Bool => f.write_str("bool"),
            Ty::Char => f.write_str("char"),
            Ty::Str => f.write_str("str"),
            Ty::Unit => f.write_str("()"),
            Ty::Never => f.write_str("!"),
            Ty::Error => f.write_str("{error}"),
            Ty::Infer(_) => f.write_str("_"),
            Ty::Param(_, name) => f.write_str(name),
            Ty::Adt(_, name, args) | Ty::Refined(_, name, args) => {
                f.write_str(name)?;
                if !args.is_empty() {
                    f.write_str("<")?;
                    list(f, args)?;
                    f.write_str(">")?;
                }
                Ok(())
            }
            Ty::Assoc(a) => match &a.self_ty {
                Ty::Param(..) => write!(f, "{:?}::{}", a.self_ty, a.name),
                t => write!(f, "<{t:?} as {:?}>::{}", a.trait_ref, a.name),
            },
            Ty::Errors(ts) => {
                for (i, t) in ts.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" | ")?;
                    }
                    write!(f, "{t:?}")?;
                }
                Ok(())
            }
            Ty::Dyn(tr, _) if self.dyn_says_owned() => write!(f, "dyn {tr:?} + Owned"),
            Ty::Dyn(tr, _) => write!(f, "dyn {tr:?}"),
            Ty::Anon(a) => write!(f, "{{impl {:?}}}", a.trait_ref),
            Ty::Opaque(o) => f.write_str(&o.name),
            Ty::Closure(c) => {
                f.write_str("{closure(")?;
                list(f, &c.params)?;
                write!(f, ") -> {:?}}}", c.ret)
            }
            // An array's length is written without braces: `[int; N + 1]`.
            Ty::Array(t, n) => match &**n {
                Ty::LenSum(s) => write!(f, "[{t:?}; {}]", len_sum_text(s)),
                Ty::LenOp(o) => write!(f, "[{t:?}; {}]", len_op_text(o)),
                n => write!(f, "[{t:?}; {n:?}]"),
            },
            Ty::Slice(t) => write!(f, "[{t:?}]"),
            Ty::Buf(t) => write!(f, "Buf<{t:?}>"),
            Ty::Len(n) => write!(f, "{n}"),
            Ty::Value(v) => write!(f, "{v}"),
            Ty::LenSum(s) => write!(f, "{{{}}}", len_sum_text(s)),
            Ty::LenOp(o) => write!(f, "{{{}}}", len_op_text(o)),
            Ty::Ref(true, t) => write!(f, "&mut {t:?}"),
            Ty::Ref(false, t) => write!(f, "&{t:?}"),
            Ty::Ptr(true, t) => write!(f, "*mut {t:?}"),
            Ty::Ptr(false, t) => write!(f, "*const {t:?}"),
            Ty::FnPtr(ps, r) => {
                f.write_str("fn(")?;
                list(f, ps)?;
                f.write_str(")")?;
                if **r != Ty::Unit {
                    write!(f, " -> {r:?}")?;
                }
                Ok(())
            }
            Ty::Tuple(ts) => {
                f.write_str("(")?;
                list(f, ts)?;
                if ts.len() == 1 {
                    f.write_str(",")?;
                }
                f.write_str(")")
            }
            Ty::Quantity(b, u) => write!(f, "{b:?}[{u:?}]"),
            Ty::Units(u) => write!(f, "{u:?}"),
        }
    }
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl fmt::Debug for TraitRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)?;
        if !self.args.is_empty() {
            f.write_str("<")?;
            list(f, &self.args)?;
            f.write_str(">")?;
        }
        Ok(())
    }
}

impl fmt::Display for TraitRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}
