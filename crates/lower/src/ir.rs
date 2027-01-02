//! The instructions a backend emits ([`Ir`]), as far as the shared lowering needs them.

use moddil_mir::CompileError;
use std::fmt;

use moddil_layout::{Layout, Scalar};
use moddil_mir::MathFn;
use moddil_rt::RtFn;
use moddil_sema::Ty;

/// How two integers (or addresses) compare.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cmp {
    /// Equal.
    Eq,
    /// Not equal.
    Ne,
    /// Less, signed.
    Slt,
    /// Less or equal, signed.
    Sle,
    /// Greater, signed.
    Sgt,
    /// Greater or equal, signed.
    Sge,
    /// Less, unsigned.
    Ult,
    /// Less or equal, unsigned.
    Ule,
    /// Greater, unsigned.
    Ugt,
    /// Greater or equal, unsigned.
    Uge,
}

/// How two floats compare: false of a NaN, but for [`FloatCmp::Ne`] and
/// [`FloatCmp::Unordered`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FloatCmp {
    /// Equal.
    Eq,
    /// Not equal, or one is a NaN.
    Ne,
    /// Less.
    Lt,
    /// Less or equal.
    Le,
    /// Greater.
    Gt,
    /// Greater or equal.
    Ge,
    /// One is a NaN.
    Unordered,
}

/// A float function the machine has: exact, or correctly rounded, so an instruction gives the
/// bits libm's does (`num.float.fn.1`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FloatFn {
    /// The sign changed.
    Neg,
    /// The sign taken off.
    Abs,
    /// The square root.
    Sqrt,
    /// The integer below.
    Floor,
    /// The integer above.
    Ceil,
    /// The integer towards zero.
    Trunc,
}

impl FloatFn {
    /// The function of a float's that is `op`, if an instruction gives the bits its library's
    /// does (`num.float.fn.1`): it is exact, or correctly rounded.
    pub fn of(op: MathFn) -> Option<FloatFn> {
        Some(match op {
            MathFn::Abs => FloatFn::Abs,
            MathFn::Sqrt => FloatFn::Sqrt,
            MathFn::Floor => FloatFn::Floor,
            MathFn::Ceil => FloatFn::Ceil,
            MathFn::Trunc => FloatFn::Trunc,
            _ => return None,
        })
    }
}

/// The instructions of a backend's own representation, built one after the other at the end of
/// the block the lowering is at.
///
/// An integer is of 8 to 128 bits, and a `bool` is an `i8` of 0 or 1; what a comparison gives
/// and a branch takes is a [`Ir::Cond`], which a backend may have a narrower type for. An
/// address is a value too, which a backend may have a type of its own for: one that came from
/// a scalar of the program's goes through [`Ir::as_ptr`] first.
pub trait Ir: Sized {
    /// A value.
    type V: Copy + PartialEq + fmt::Debug;
    /// What a comparison gives.
    type Cond: Copy;
    /// A block.
    type Block: Copy;
    /// A function with a MIR body, declared.
    type Func: Clone;
    /// Where a whole local that is not in memory is kept.
    type Kept: Copy;

    // ----- constants -------------------------------------------------------------------------

    /// The `s` whose bits are `bits`'s low ones.
    fn bits(&mut self, s: Scalar, bits: u128) -> Self::V;
    /// The integer `bits`, of the type of `v`.
    fn like(&mut self, v: Self::V, bits: u128) -> Self::V;
    /// The null address.
    fn null(&mut self) -> Self::V;
    /// The address of a value without bytes, aligned to `align`: nothing is read there.
    fn dangling(&mut self, align: u32) -> Self::V;

    /// An `int`.
    fn int(&mut self, v: i64) -> Self::V {
        self.bits(Scalar::I64, u128::from(v.cast_unsigned()))
    }

    /// An `i32`.
    fn int32(&mut self, v: u32) -> Self::V {
        self.bits(Scalar::I32, u128::from(v))
    }

    /// An `i8`.
    fn byte(&mut self, v: u8) -> Self::V {
        self.bits(Scalar::I8, u128::from(v))
    }

    // ----- integers --------------------------------------------------------------------------

    /// How many bits the integer `v` has.
    fn width(&self, v: Self::V) -> u32;
    /// `l + r`, wrapping.
    fn add(&mut self, l: Self::V, r: Self::V) -> Self::V;
    /// `l - r`, wrapping.
    fn sub(&mut self, l: Self::V, r: Self::V) -> Self::V;
    /// `l * r`, wrapping.
    fn mul(&mut self, l: Self::V, r: Self::V) -> Self::V;
    /// `l & r`.
    fn and(&mut self, l: Self::V, r: Self::V) -> Self::V;
    /// `l | r`.
    fn or(&mut self, l: Self::V, r: Self::V) -> Self::V;
    /// `l ^ r`.
    fn xor(&mut self, l: Self::V, r: Self::V) -> Self::V;
    /// `-v`, wrapping.
    fn neg(&mut self, v: Self::V) -> Self::V;
    /// `v << by`, for a `by` less than its width.
    fn shl(&mut self, v: Self::V, by: u32) -> Self::V;
    /// `v >> by`, zeroes shifted in, for a `by` less than its width.
    fn lshr(&mut self, v: Self::V, by: u32) -> Self::V;
    /// `v >> by`, its sign shifted in, for a `by` less than its width.
    fn ashr(&mut self, v: Self::V, by: u32) -> Self::V;
    /// `l / r`, signed or not: the operands are checked before. (Not of 128 bits: that is the
    /// runtime's.)
    fn div(&mut self, l: Self::V, r: Self::V, signed: bool) -> Self::V;
    /// `l % r`, as [`Ir::div`].
    fn rem(&mut self, l: Self::V, r: Self::V, signed: bool) -> Self::V;
    /// `v << by`, for a `by` of any integer type, taken modulo `v`'s width.
    fn shl_by(&mut self, v: Self::V, by: Self::V) -> Self::V;
    /// `v >> by`, its sign shifted in if `signed`, for a `by` as [`Ir::shl_by`]'s.
    fn shr_by(&mut self, v: Self::V, by: Self::V, signed: bool) -> Self::V;
    /// `v` rotated left, by a `by` as [`Ir::shl_by`]'s.
    fn rotl(&mut self, v: Self::V, by: Self::V) -> Self::V;
    /// Whether `l + r` overflows.
    fn add_overflows(&mut self, l: Self::V, r: Self::V, signed: bool) -> Self::Cond;
    /// Whether `l - r` overflows.
    fn sub_overflows(&mut self, l: Self::V, r: Self::V, signed: bool) -> Self::Cond;
    /// Whether `l * r` overflows. (Not of 128 bits: that is the runtime's.)
    fn mul_overflows(&mut self, l: Self::V, r: Self::V, signed: bool) -> Self::Cond;
    /// The low and the high `int` of a 128-bit integer.
    fn split(&mut self, v: Self::V) -> (Self::V, Self::V);
    /// The 128-bit integer of these halves.
    fn join(&mut self, lo: Self::V, hi: Self::V) -> Self::V;
    /// The integer `v` as a `to`: cut, or extended by its sign if `signed`, with zeroes if not.
    fn resize(&mut self, v: Self::V, to: Scalar, signed: bool) -> Self::V;

    /// `l + r`, wrapping.
    fn add_int(&mut self, l: Self::V, r: i64) -> Self::V {
        let r = self.like(l, i128::from(r).cast_unsigned());
        self.add(l, r)
    }

    /// `l * r`, wrapping.
    fn mul_int(&mut self, l: Self::V, r: i64) -> Self::V {
        let r = self.like(l, i128::from(r).cast_unsigned());
        self.mul(l, r)
    }

    /// `!v`.
    fn not(&mut self, v: Self::V) -> Self::V {
        let ones = self.like(v, u128::MAX);
        self.xor(v, ones)
    }

    // ----- floats ----------------------------------------------------------------------------

    /// `l + r`.
    fn fadd(&mut self, l: Self::V, r: Self::V) -> Self::V;
    /// `l - r`.
    fn fsub(&mut self, l: Self::V, r: Self::V) -> Self::V;
    /// `l * r`.
    fn fmul(&mut self, l: Self::V, r: Self::V) -> Self::V;
    /// `l / r`.
    fn fdiv(&mut self, l: Self::V, r: Self::V) -> Self::V;
    /// `f` of `v`.
    fn float_fn(&mut self, f: FloatFn, v: Self::V) -> Self::V;
    /// `l by r`.
    fn fcmp(&mut self, by: FloatCmp, l: Self::V, r: Self::V) -> Self::Cond;
    /// The float `v` as the other float type `to`.
    fn float_to(&mut self, v: Self::V, to: Scalar) -> Self::V;
    /// The float `to` nearest the integer `v`.
    fn float_of(&mut self, v: Self::V, to: Scalar, signed: bool) -> Self::V;
    /// The `to` of `v`'s bits, as many.
    fn bitcast(&mut self, v: Self::V, to: Scalar) -> Self::V;

    // ----- conditions ------------------------------------------------------------------------

    /// `l by r`, of integers or addresses.
    fn cmp(&mut self, by: Cmp, l: Self::V, r: Self::V) -> Self::Cond;
    /// Whether `v`, a `bool`, is true.
    fn truth(&mut self, v: Self::V) -> Self::Cond;
    /// `c` as a `bool`.
    fn boolean(&mut self, c: Self::Cond) -> Self::V;
    /// What holds if `holds`.
    fn always(&mut self, holds: bool) -> Self::Cond;
    /// Whether `c` does not hold.
    fn negated(&mut self, c: Self::Cond) -> Self::Cond;
    /// Whether both hold.
    fn both(&mut self, a: Self::Cond, b: Self::Cond) -> Self::Cond;
    /// Whether either holds.
    fn either(&mut self, a: Self::Cond, b: Self::Cond) -> Self::Cond;
    /// `then` if `c` holds, `else_` if not.
    fn pick(&mut self, c: Self::Cond, then: Self::V, else_: Self::V) -> Self::V;

    /// `l by r`, of integers.
    fn cmp_int(&mut self, by: Cmp, l: Self::V, r: i64) -> Self::Cond {
        let r = self.like(l, i128::from(r).cast_unsigned());
        self.cmp(by, l, r)
    }

    // ----- memory ----------------------------------------------------------------------------

    /// The address the scalar `v` of the program's is.
    fn as_ptr(&mut self, v: Self::V) -> Self::V;
    /// The address or integer `v` as an `int`.
    fn as_int(&mut self, v: Self::V) -> Self::V;
    /// Scalar `v` of the program's as what one of type `ty`, an `s`, is held as.
    fn as_scalar(&mut self, v: Self::V, ty: &Ty, s: Scalar) -> Self::V;
    /// The address `off` bytes after `at`, inside the value `at` is in.
    fn offset(&mut self, at: Self::V, off: u32) -> Self::V;
    /// The address `off` bytes (an `int`) after `at`, inside the value `at` is in.
    fn index(&mut self, at: Self::V, off: Self::V) -> Self::V;
    /// The address `off` bytes (an `int`) after `at`, wherever that is.
    fn index_any(&mut self, at: Self::V, off: Self::V) -> Self::V {
        self.index(at, off)
    }
    /// The `s` at `off` from `at`.
    fn load(&mut self, s: Scalar, at: Self::V, off: u32) -> Self::V;
    /// Stores the scalar `v` at `off` from `at`.
    fn store(&mut self, v: Self::V, at: Self::V, off: u32);
    /// The value of type `ty`, an `s`, at `at`, which may be less aligned than its type.
    fn load_value(&mut self, ty: &Ty, s: Scalar, at: Self::V) -> Self::V;
    /// Stores the value `v` at `at`, which may be less aligned than its type.
    fn store_value(&mut self, v: Self::V, at: Self::V);
    /// The address in the word at `off` from `at`.
    fn load_word(&mut self, at: Self::V, off: u32) -> Self::V;
    /// The length in the word at `off` from `at`, as an `int`.
    fn load_len(&mut self, at: Self::V, off: u32) -> Self::V;
    /// Stores `v`, an address or a length (an `int`), as the word at `off` from `at`.
    fn store_word(&mut self, v: Self::V, at: Self::V, off: u32);
    /// The value of type `ty`, an `s` of 64 bits at most, at `at`, in one sequentially
    /// consistent load.
    fn atomic_load(&mut self, ty: &Ty, s: Scalar, at: Self::V) -> Self::V;
    /// Stores `v` at `at`, in one such store.
    fn atomic_store(&mut self, v: Self::V, at: Self::V);
    /// Stores `v`, of 64 bits, at `at`, in one store that releases what came before it.
    fn release_store(&mut self, v: Self::V, at: Self::V);
    /// Stores `v` at `at`, in one such step: what was there.
    fn atomic_swap(&mut self, v: Self::V, at: Self::V) -> Self::V;
    /// Stores `new` at `at` if `current` is there, in one such step: what was there.
    fn atomic_cas(&mut self, current: Self::V, new: Self::V, at: Self::V) -> Self::V;
    /// A slot of the frame for a value laid out as `l`, at least 8-byte aligned.
    fn slot(&mut self, l: &Layout) -> Self::V;
    /// A slot of `size` bytes, 8-byte aligned.
    fn scratch(&mut self, size: u32) -> Self::V;
    /// Copies `size` bytes from `src` to `dest`, which do not overlap or are the same.
    fn copy(&mut self, dest: Self::V, src: Self::V, size: u32);
    /// Copies `size` bytes (an `int`) from `src` to `dest`, which may overlap.
    fn memmove(&mut self, dest: Self::V, src: Self::V, size: Self::V);

    // ----- blocks ----------------------------------------------------------------------------

    /// A new block of the function.
    fn new_block(&mut self) -> Self::Block;
    /// Goes on at the end of `block`.
    fn begin(&mut self, block: Self::Block);
    /// Ends the block by going to `to`.
    fn jump(&mut self, to: Self::Block);
    /// Ends the block by going to `then` if `c` holds, to `else_` if not.
    fn branch(&mut self, c: Self::Cond, then: Self::Block, else_: Self::Block);
    /// Says `block` is seldom reached.
    fn cold(&mut self, _block: Self::Block) {}
    /// Ends the block by going to a new one with the value `init`, begun: the block, and its
    /// value, which each jump to it gives again ([`Ir::repeat`]).
    fn loop_head(&mut self, init: Self::V) -> (Self::Block, Self::V);
    /// Ends the block by going back to the loop `head`, its value now `next`.
    fn repeat(&mut self, head: (Self::Block, Self::V), next: Self::V);

    /// `v` if `c` holds; if not, what `other` gives, whose code runs only then.
    fn otherwise(
        &mut self,
        c: Self::Cond,
        v: Self::V,
        other: impl FnOnce(&mut Self) -> Self::V,
    ) -> Self::V;

    // ----- calls -----------------------------------------------------------------------------

    /// Calls the runtime's function `f` with `args`: its result, if it gives one.
    fn rt_call(&mut self, f: RtFn, args: &[Self::V]) -> Option<Self::V>;
    /// A declared function's parameters' types.
    fn params(f: &Self::Func) -> &[Ty];
    /// A declared function's result's type.
    fn result(f: &Self::Func) -> &Ty;

    /// Does `body` for each `int` from 0 up to `n` (an `int`), which it is given.
    fn each(
        &mut self,
        n: Self::V,
        body: impl FnOnce(&mut Self, Self::V) -> Result<(), CompileError>,
    ) -> Result<(), CompileError> {
        let zero = self.int(0);
        let head = self.loop_head(zero);
        let i = head.1;
        let (inside, done) = (self.new_block(), self.new_block());
        let more = self.cmp(Cmp::Slt, i, n);
        self.branch(more, inside, done);
        self.begin(inside);
        body(self, i)?;
        let next = self.add_int(i, 1);
        self.repeat(head, next);
        self.begin(done);
        Ok(())
    }
}
