//! How C passes a struct by value (`ffi.types.2`), on the targets Moddil builds for: Windows
//! x64, SysV x86-64 (Linux and the BSDs) and AArch64 (Linux, and Apple's, which agrees for
//! structs). Native code and the MIR interpreter's trampolines both follow it, so that a call
//! passes a struct the way the C compiler on the other side expects.
//!
//! A struct is described by its [`CLayout`]: its size, its alignment, and its scalars by offset
//! (nested structs flattened). Its parts in registers are read from (and written to) a copy of
//! it padded to a multiple of 8 bytes, so a part may cover bytes past its end.

use crate::Scalar;

/// A struct passed by value: its size, its alignment, and its scalars (offset and kind), in
/// order.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CLayout {
    /// Its size in bytes.
    pub size: u32,
    /// Its alignment.
    pub align: u32,
    /// Its scalars, by offset, nested structs flattened.
    pub fields: Vec<(u32, Scalar)>,
}

/// What C makes of a value of a type `T`, as [`CLayout::flatten`] asks of it: a scalar, or a
/// struct's fields at their offsets.
pub enum Part<T> {
    /// One scalar.
    Scalar(Scalar),
    /// A struct: each field's offset and type.
    Fields(Vec<(u32, T)>),
}

impl CLayout {
    /// Its size rounded up to a multiple of 8: the room its padded copy takes.
    pub fn padded(&self) -> u32 {
        self.size.div_ceil(8) * 8
    }

    /// The layout of struct `ty`, of `size` bytes aligned to `align`: its scalars by offset,
    /// nested structs flattened. `part` says what each type is, as the caller lays types out.
    ///
    /// # Errors
    ///
    /// What `part` gives for a type it cannot say.
    pub fn flatten<T>(
        size: u32,
        align: u32,
        ty: &T,
        mut part: impl FnMut(&T) -> Result<Part<T>, String>,
    ) -> Result<CLayout, String> {
        fn walk<T>(
            ty: &T,
            at: u32,
            part: &mut impl FnMut(&T) -> Result<Part<T>, String>,
            out: &mut Vec<(u32, Scalar)>,
        ) -> Result<(), String> {
            match part(ty)? {
                Part::Scalar(s) => out.push((at, s)),
                Part::Fields(fs) => {
                    for (off, t) in &fs {
                        walk(t, at + off, part, out)?;
                    }
                }
            }
            Ok(())
        }
        let mut fields = Vec::new();
        walk(ty, 0, &mut part, &mut fields)?;
        Ok(CLayout {
            size,
            align,
            fields,
        })
    }
}

/// How a struct argument crosses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Arg {
    /// In registers: each part a scalar, read from the struct at an offset.
    Parts(Vec<(u32, Scalar)>),
    /// As a pointer to a copy the caller makes (Windows x64, and AArch64 above 16 bytes).
    Pointer,
    /// In the stack's argument area (SysV x86-64 above 16 bytes): a copy the caller makes there
    /// (LLVM's `byval`, Cranelift's `ArgumentPurpose::StructArgument`).
    Stack,
}

/// How a struct result crosses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ret {
    /// In registers, as [`Arg::Parts`].
    Parts(Vec<(u32, Scalar)>),
    /// Written by the callee where a hidden pointer argument says (LLVM's `sret`, Cranelift's
    /// `ArgumentPurpose::StructReturn`).
    Indirect,
}

/// The C calling conventions there are rules for here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Convention {
    /// Windows on x86-64.
    Win64,
    /// The System V ABI on x86-64: Linux, the BSDs.
    SysV,
    /// AArch64: Linux's, and Apple's.
    AArch64,
}

/// How a target's C passes the arguments after a variadic function's parameters
/// (`ffi.variadic.1`), each a scalar after C's promotions (an integer of 32 or 64 bits, a
/// pointer, or a `double`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VarArgs {
    /// As the parameters, by position, but a float's bits in its position's integer register
    /// (or its stack word), where the callee's `va_arg` looks (Windows on x86-64).
    Win64,
    /// As the parameters, with `al` an upper bound on the vector registers used (System V on
    /// x86-64).
    SysV,
    /// As the parameters (AAPCS64: Linux on AArch64).
    AArch64,
    /// On the stack, a word each, whatever registers are free (Apple's AArch64).
    Apple,
}

/// A homogeneous float aggregate (AArch64): one to four floats of one kind, and nothing else.
fn hfa(l: &CLayout) -> Option<Scalar> {
    let first = l.fields.first()?.1;
    (first.is_float() && l.fields.len() <= 4 && l.fields.iter().all(|(_, s)| *s == first))
        .then_some(first)
}

/// The eightbytes of a struct of up to 16 bytes (SysV x86-64): each in an integer register if
/// any integer is in it, in a vector register if only floats are.
fn eightbytes(l: &CLayout) -> Vec<(u32, Scalar)> {
    (0..l.size.div_ceil(8))
        .map(|k| {
            let int = l.fields.iter().any(|(o, s)| o / 8 == k && !s.is_float());
            (k * 8, if int { Scalar::I64 } else { Scalar::F64 })
        })
        .collect()
}

/// Up to 16 bytes in one or two integer registers.
fn words(l: &CLayout) -> Vec<(u32, Scalar)> {
    (0..l.size.div_ceil(8))
        .map(|k| (k * 8, Scalar::I64))
        .collect()
}

/// How a struct of layout `l` is passed as an argument on target `t`.
pub fn arg(t: Convention, l: &CLayout) -> Arg {
    match t {
        Convention::Win64 => match l.size {
            1 | 2 | 4 | 8 => Arg::Parts(vec![(0, Scalar::int(l.size))]),
            _ => Arg::Pointer,
        },
        Convention::SysV if l.size > 16 => Arg::Stack,
        Convention::SysV => Arg::Parts(eightbytes(l)),
        Convention::AArch64 => match hfa(l) {
            Some(f) => Arg::Parts(l.fields.iter().map(|(o, _)| (*o, f)).collect()),
            None if l.size > 16 => Arg::Pointer,
            None => Arg::Parts(words(l)),
        },
    }
}

/// How a struct of layout `l` is given as a result on target `t`.
pub fn ret(t: Convention, l: &CLayout) -> Ret {
    match t {
        Convention::Win64 => match l.size {
            1 | 2 | 4 | 8 => Ret::Parts(vec![(0, Scalar::int(l.size))]),
            _ => Ret::Indirect,
        },
        Convention::SysV if l.size > 16 => Ret::Indirect,
        Convention::SysV => Ret::Parts(eightbytes(l)),
        Convention::AArch64 => match hfa(l) {
            Some(f) => Ret::Parts(l.fields.iter().map(|(o, _)| (*o, f)).collect()),
            None if l.size > 16 => Ret::Indirect,
            None => Ret::Parts(words(l)),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(size: u32, fields: &[(u32, Scalar)]) -> CLayout {
        CLayout {
            size,
            align: 8,
            fields: fields.to_vec(),
        }
    }

    #[test]
    fn nested_structs_flatten_to_their_scalars() {
        // `struct In { a: u8, b: f32 }` at 4 of `struct Out { n: i32, i: In, d: f64 }`.
        enum T {
            Out,
            In,
            I32,
            U8,
            F32,
            F64,
        }
        let l = CLayout::flatten(24, 8, &T::Out, |t| {
            Ok(match t {
                T::Out => Part::Fields(vec![(0, T::I32), (4, T::In), (16, T::F64)]),
                T::In => Part::Fields(vec![(0, T::U8), (4, T::F32)]),
                T::I32 => Part::Scalar(Scalar::I32),
                T::U8 => Part::Scalar(Scalar::I8),
                T::F32 => Part::Scalar(Scalar::F32),
                T::F64 => Part::Scalar(Scalar::F64),
            })
        })
        .expect("a layout");
        assert_eq!(
            l.fields,
            vec![
                (0, Scalar::I32),
                (4, Scalar::I8),
                (8, Scalar::F32),
                (16, Scalar::F64)
            ]
        );
        assert_eq!((l.size, l.align), (24, 8));
    }

    #[test]
    fn each_target_classifies_as_its_c_compiler_does() {
        let pair = layout(8, &[(0, Scalar::I32), (4, Scalar::I32)]);
        let floats = layout(8, &[(0, Scalar::F32), (4, Scalar::F32)]);
        let mixed = layout(16, &[(0, Scalar::F64), (8, Scalar::I32)]);
        let big = layout(24, &[(0, Scalar::I64), (8, Scalar::I64), (16, Scalar::I64)]);
        assert_eq!(
            arg(Convention::Win64, &pair),
            Arg::Parts(vec![(0, Scalar::I64)])
        );
        assert_eq!(arg(Convention::Win64, &mixed), Arg::Pointer);
        assert_eq!(ret(Convention::Win64, &mixed), Ret::Indirect);
        assert_eq!(
            arg(Convention::SysV, &floats),
            Arg::Parts(vec![(0, Scalar::F64)])
        );
        assert_eq!(
            arg(Convention::SysV, &mixed),
            Arg::Parts(vec![(0, Scalar::F64), (8, Scalar::I64)])
        );
        assert_eq!(arg(Convention::SysV, &big), Arg::Stack);
        assert_eq!(ret(Convention::SysV, &big), Ret::Indirect);
        assert_eq!(
            arg(Convention::AArch64, &floats),
            Arg::Parts(vec![(0, Scalar::F32), (4, Scalar::F32)])
        );
        assert_eq!(
            arg(Convention::AArch64, &mixed),
            Arg::Parts(vec![(0, Scalar::I64), (8, Scalar::I64)])
        );
        assert_eq!(arg(Convention::AArch64, &big), Arg::Pointer);
        assert_eq!(ret(Convention::AArch64, &big), Ret::Indirect);
    }
}
