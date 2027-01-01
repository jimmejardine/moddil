#![doc = include_str!("../README.md")]

/// A number converted to a type that must hold it.
pub trait Fit: Copy + std::fmt::Display {
    /// The same number, as a `T`.
    ///
    /// # Panics
    ///
    /// If a `T` cannot hold it: for a count or an index the compiler made, whose being too
    /// large is a fault of its own. A number a program gives is not one of these: see
    /// [`Low::low`], or `T::try_from` with an error to report.
    #[must_use]
    #[track_caller]
    #[inline]
    fn fit<T: TryFrom<Self>>(self) -> T {
        match T::try_from(self) {
            Ok(n) => n,
            Err(_) => does_not_fit(&self, std::any::type_name::<T>()),
        }
    }
}

#[cold]
#[track_caller]
fn does_not_fit(n: &dyn std::fmt::Display, ty: &str) -> ! {
    panic!("{n} does not fit `{ty}`")
}

/// A number whose low bits are wanted.
pub trait Low: Copy {
    /// Its low bits, as many as a `T` has, whatever the rest are.
    #[must_use]
    #[inline]
    fn low<T: FromLow<Self>>(self) -> T {
        T::from_low(self)
    }
}

/// A type that is made of the low bits of an `N` ([`Low::low`]).
pub trait FromLow<N> {
    /// As [`Low::low`].
    fn from_low(n: N) -> Self;
}

macro_rules! from_low {
    ($n:ident: $($t:ident)*) => {
        $(
            impl FromLow<$n> for $t {
                #[inline]
                #[allow(
                    clippy::cast_possible_truncation,
                    clippy::cast_possible_wrap,
                    clippy::cast_sign_loss,
                    reason = "the one place that drops bits: its name says so"
                )]
                fn from_low(n: $n) -> $t {
                    n as $t
                }
            }
        )*
    };
}

macro_rules! numbers {
    ($($n:ident)*) => {
        $(
            impl Fit for $n {}
            impl Low for $n {}
        )*
    };
}

numbers!(u8 u16 u32 u64 u128 usize i8 i16 i32 i64 i128 isize);
from_low!(u16: u8 i8);
from_low!(u32: u8 i8 u16 i16);
from_low!(u64: u8 i8 u16 i16 u32 i32 usize);
from_low!(u128: u8 i8 u16 i16 u32 i32 u64 i64 usize);
from_low!(usize: u8 u16 u32);
from_low!(i16: u8 i8);
from_low!(i32: u8 i8 u16 i16);
from_low!(i64: u8 i8 u16 i16 u32 i32 usize);
from_low!(i128: u8 i8 u16 i16 u32 i32 u64 i64 usize);

/// The `f32` nearest to `x`.
#[must_use]
#[inline]
#[expect(
    clippy::cast_possible_truncation,
    reason = "a float is rounded, not cut"
)]
pub fn nearest_f32(x: f64) -> f32 {
    x as f32
}

/// An integer type a float is cut to ([`whole`]).
pub trait Whole {
    /// As [`whole`].
    fn whole(x: f64) -> Self;
}

macro_rules! whole {
    ($($t:ident)*) => {
        $(
            impl Whole for $t {
                #[inline]
                #[allow(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "what becomes of the rest is what `whole` says"
                )]
                fn whole(x: f64) -> $t {
                    x as $t
                }
            }
        )*
    };
}

whole!(u64 u128 usize i64 i128);

/// `x` without its fraction: the type's least or greatest for one past its ends, and 0 for NaN.
#[must_use]
#[inline]
pub fn whole<T: Whole>(x: f64) -> T {
    T::whole(x)
}

#[cfg(test)]
mod tests {
    use super::{Fit, Low, nearest_f32, whole};

    #[test]
    fn a_number_that_fits_is_the_same() {
        assert_eq!(7usize.fit::<u32>(), 7);
        assert_eq!((-7i64).fit::<i32>(), -7);
        assert_eq!(u32::MAX.fit::<usize>(), u32::MAX as usize);
    }

    #[test]
    #[should_panic(expected = "4294967296 does not fit `u32`")]
    fn a_number_that_does_not_fit_panics() {
        let _ = (1u64 << 32).fit::<u32>();
    }

    #[test]
    #[should_panic(expected = "-1 does not fit `usize`")]
    fn a_sign_is_not_lost() {
        let _ = (-1i64).fit::<usize>();
    }

    #[test]
    fn low_bits_are_those_an_as_keeps() {
        assert_eq!(0x1_2345_6789u64.low::<u32>(), 0x2345_6789);
        assert_eq!((-1i64).low::<u32>(), u32::MAX);
        assert_eq!(0xffu128.low::<i8>(), -1);
        assert_eq!((-1i64).low::<usize>(), usize::MAX);
    }

    #[test]
    fn a_float_is_cut_to_an_integer() {
        assert_eq!(whole::<i128>(-2.9), -2);
        assert_eq!(whole::<u64>(-1.0), 0);
        assert_eq!(whole::<u64>(f64::INFINITY), u64::MAX);
        assert_eq!(whole::<i128>(f64::NAN), 0);
    }

    #[test]
    fn a_float_is_rounded() {
        assert_eq!(nearest_f32(0.1).to_bits(), 0.1f32.to_bits());
    }
}
