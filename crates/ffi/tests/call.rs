//! Calls into the C runtime through the trampolines, by symbol: scalars, structs by value, a
//! variadic function, and a callback C calls back through.

#![allow(unsafe_code)]

use moddil_cast::Low;
use std::sync::{Arc, Mutex, MutexGuard};

use moddil_ffi::{CType, Hold, call, call_variadic, callback, lookup, with_callbacks};
use moddil_layout::Scalar;
use moddil_layout::c_abi::CLayout;

/// One test at a time: the code made to call C is the process's, and one test counts its holds.
fn alone() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    ONE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[test]
fn the_c_runtime_is_called_by_symbol() {
    let _alone = alone();
    let hold = Hold::new();
    let abs = lookup("abs").expect("the C runtime's abs");
    // SAFETY: `int abs(int)`.
    let r = unsafe {
        call(
            &hold,
            abs,
            &[CType::I32],
            &CType::I32,
            &[(-5i32).cast_unsigned() as u64],
        )
    };
    assert_eq!(r.map(|w| w[0].low::<u32>().cast_signed()), Ok(5));

    let strlen = lookup("strlen").expect("the C runtime's strlen");
    let text = b"moddil\0";
    // SAFETY: `size_t strlen(const char *)`, with a NUL-terminated string.
    let r = unsafe {
        call(
            &hold,
            strlen,
            &[CType::Ptr],
            &CType::I64,
            &[text.as_ptr() as u64],
        )
    };
    assert_eq!(r, Ok(vec![6]));

    let fabs = lookup("fabs").expect("the C runtime's fabs");
    // SAFETY: `double fabs(double)`.
    let r = unsafe {
        call(
            &hold,
            fabs,
            &[CType::F64],
            &CType::F64,
            &[(-2.5f64).to_bits()],
        )
    };
    assert_eq!(r.map(|w| f64::from_bits(w[0])), Ok(2.5));
}

/// `sprintf` formats integers, doubles and a string given after its two parameters: more of
/// each than the registers hold, so some are read from the stack.
#[test]
fn a_variadic_function_reads_what_follows_its_parameters() {
    let _alone = alone();
    let hold = Hold::new();
    let sprintf = lookup("sprintf").expect("the C runtime's sprintf");
    let mut out = [0u8; 128];
    let format = b"%d %d %d %d %d %d %d %lld|%.1f %.1f %.1f %.1f %.1f %.1f %.1f %.1f %.1f|%s\0";
    let text = b"end\0";
    let ints = (1..=7).map(|k: i32| (CType::I32, k.cast_unsigned() as u64));
    let long = [(CType::I64, (-(1i64 << 40)).cast_unsigned())];
    let doubles = (1..=8).map(|k| (CType::F64, (f64::from(k) + 0.5).to_bits()));
    // A `float` is given as one, and crosses as a `double`.
    let float = [(CType::F32, u64::from(9.5f32.to_bits()))];
    let string = [(CType::Ptr, text.as_ptr() as u64)];
    let own = [
        (CType::Ptr, out.as_mut_ptr() as u64),
        (CType::Ptr, format.as_ptr() as u64),
    ];
    let (types, words): (Vec<CType>, Vec<u64>) = own
        .into_iter()
        .chain(ints)
        .chain(long)
        .chain(doubles)
        .chain(float)
        .chain(string)
        .unzip();
    // SAFETY: `int sprintf(char *, const char *, ...)`, its format reading the arguments
    // given, into a buffer with room for them.
    let r = unsafe { call_variadic(&hold, sprintf, 2, &types, &CType::I32, &words) };
    let want = "1 2 3 4 5 6 7 -1099511627776|1.5 2.5 3.5 4.5 5.5 6.5 7.5 8.5 9.5|end";
    assert_eq!(r.map(|w| w[0].low::<u32>() as usize), Ok(want.len()));
    assert_eq!(std::str::from_utf8(&out[..want.len()]), Ok(want));
}

#[test]
fn structs_come_back_by_value() {
    let _alone = alone();
    let hold = Hold::new();
    // `div_t div(int, int)`: two `int`s, 8 bytes.
    let div = lookup("div").expect("the C runtime's div");
    let div_t = CType::Struct(Arc::new(CLayout {
        size: 8,
        align: 4,
        fields: vec![(0, Scalar::I32), (4, Scalar::I32)],
    }));
    // SAFETY: `div_t div(int numer, int denom)`.
    let r =
        unsafe { call(&hold, div, &[CType::I32, CType::I32], &div_t, &[17, 5]) }.expect("a call");
    assert_eq!((r[0].low::<u32>(), (r[0] >> 32) as u32), (3, 2));

    // `lldiv_t lldiv(long long, long long)`: 16 bytes, in two registers or through a pointer.
    let lldiv = lookup("lldiv").expect("the C runtime's lldiv");
    let lldiv_t = CType::Struct(Arc::new(CLayout {
        size: 16,
        align: 8,
        fields: vec![(0, Scalar::I64), (8, Scalar::I64)],
    }));
    let n = (-17i64).cast_unsigned();
    // SAFETY: `lldiv_t lldiv(long long numer, long long denom)`.
    let r = unsafe { call(&hold, lldiv, &[CType::I64, CType::I64], &lldiv_t, &[n, 5]) }
        .expect("a call");
    assert_eq!((r[0].cast_signed(), r[1].cast_signed()), (-3, -2));
}

#[test]
fn c_calls_back_into_the_handler() {
    let _alone = alone();
    let hold = Hold::new();
    // `qsort` with a comparator made here, whose comparisons the handler answers.
    let qsort = lookup("qsort").expect("the C runtime's qsort");
    let cmp = callback(&hold, 7, &[CType::Ptr, CType::Ptr], &CType::I32).expect("a callback");
    let mut xs: [i32; 5] = [5, 1, 4, 2, 3];
    let mut calls = 0;
    let mut handler = |id: u64, args: &[u64], out: &mut [u64]| {
        assert_eq!(id, 7);
        calls += 1;
        // SAFETY: qsort passes pointers to two of the elements.
        let (a, b) = unsafe { (*(args[0] as *const i32), *(args[1] as *const i32)) };
        out[0] = (a.cmp(&b) as i32).cast_unsigned() as u64;
    };
    let args = [xs.as_mut_ptr() as u64, 5, 4, cmp as u64];
    // SAFETY: `void qsort(void *base, size_t n, size_t size, int (*cmp)(const void *, const void
    // *))`.
    let r = with_callbacks(&mut handler, || unsafe {
        call(
            &hold,
            qsort,
            &[CType::Ptr, CType::I64, CType::I64, CType::Ptr],
            &CType::Void,
            &args,
        )
    });
    assert!(r.is_ok());
    assert_eq!(xs, [1, 2, 3, 4, 5]);
    assert!(calls > 0);
}

/// The code made to call C is freed once no run holds it, and made again for the next.
#[test]
fn the_code_is_freed_with_the_last_hold() {
    let _alone = alone();
    let abs = lookup("abs").expect("the C runtime has `abs`");
    let hold = Hold::new();
    let again = hold.clone();
    let r = unsafe {
        call(
            &hold,
            abs,
            &[CType::I32],
            &CType::I32,
            &[(-5i32).cast_unsigned() as u64],
        )
    };
    assert_eq!(r.expect("a call")[0].low::<u32>().cast_signed(), 5);
    assert!(Hold::any_code());
    drop(hold);
    assert!(Hold::any_code(), "a hold is left");
    drop(again);
    assert!(!Hold::any_code(), "no hold is left");
    let hold = Hold::new();
    let r = unsafe {
        call(
            &hold,
            abs,
            &[CType::I32],
            &CType::I32,
            &[(-7i32).cast_unsigned() as u64],
        )
    };
    assert_eq!(r.expect("a call")[0].low::<u32>().cast_signed(), 7);
}
