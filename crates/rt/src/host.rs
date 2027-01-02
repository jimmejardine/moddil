//! What native code needs that is easier written in Rust and shared with the interpreter: the
//! number conversions ([`moddil_num`]), the text of a value, the log, and the text of a
//! `Trapped`.
//!
//! A number crosses as a type code ([`moddil_num`]) and its bits, in two words.

#![allow(unsafe_code)]

use crate::Trapped;
use moddil_cast::Low;

/// Conversion `how` (by its number in [`moddil_num::CONVERSIONS`]) of the number of type `from`
/// with bits `lo`, `hi` to type `to`: 1 and its bits at `out` (two words), or 0 if there is
/// none.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_convert")]
pub extern "C" fn convert(how: u32, from: u32, lo: u64, hi: u64, to: u32, out: *mut u64) -> u8 {
    let bits = u128::from(lo) | (u128::from(hi) << 64);
    let how = moddil_num::CONVERSIONS[how as usize];
    match moddil_num::convert(how, from, bits, to) {
        Some(v) => {
            put_words(out, v);
            1
        }
        None => 0,
    }
}

/// Writes `v` as two words at `out`, where the generated code gives room for them.
fn put_words(out: *mut u64, v: u128) {
    // SAFETY: the generated code passes two words of room.
    unsafe {
        *out = v.low::<u64>();
        *out.add(1) = (v >> 64) as u64;
    }
}

/// Keeps `s` until the run ends: its address, and its length at `len`.
fn keep(s: String, len: *mut u64) -> *const u8 {
    // SAFETY: the generated code passes a word to write the length to.
    unsafe { *len = s.len() as u64 };
    crate::keep_text(s.into())
}

/// The text the code at `p` has, `n` bytes of UTF-8.
fn text_at<'a>(p: *const u8, n: u64) -> &'a str {
    if n == 0 {
        return "";
    }
    // SAFETY: the generated code passes a `&str`'s address and length.
    unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(p, n.low::<usize>())) }
}

/// What a text function gives: `text` of a number (by its code), of a `bool` (code 100) or of a
/// `char` (code 101), in `lo`; `quoted_text` of a `char` (code 102); or, of the text at `p` (`n`
/// bytes), `quoted_text` (103), `upper_text` (104), `lower_text` (105) or `trim` (106); or
/// `fixed_text` of an `f32` (107) or an `f64` (108) in `lo`, with `hi` digits. Its address, and
/// its length at `len`.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_text")]
pub extern "C" fn text(
    code: u32,
    lo: u64,
    hi: u64,
    p: *const u8,
    n: u64,
    len: *mut u64,
) -> *const u8 {
    let bits = u128::from(lo) | (u128::from(hi) << 64);
    let s = match code {
        100 => (lo & 1 == 1).to_string(),
        101 => char::from_u32(lo.low::<u32>()).map_or_else(String::new, String::from),
        102 => char::from_u32(lo.low::<u32>()).map_or_else(String::new, |c| format!("{c:?}")),
        103 => format!("{:?}", text_at(p, n)),
        104 => text_at(p, n).to_uppercase(),
        105 => text_at(p, n).to_lowercase(),
        106 => text_at(p, n).trim().to_string(),
        107 | 108 => moddil_num::fixed_text(code == 107, lo, hi.low::<usize>()),
        // The digits and the case travel in the high word: `(digits + 1) * 2 + upper`.
        109 | 110 => {
            let digits = (hi >> 1).checked_sub(1).map(|d| d.low::<usize>());
            moddil_num::exp_text(code == 109, lo, digits, hi & 1 == 1)
        }
        // A 16-bit float's fixed digits (111 `f16`, 112 `bf16`) and exponent form (113, 114),
        // as 107 to 110 carry them.
        111..=114 => {
            let name = if code % 2 == 1 { "f16" } else { "bf16" };
            let c = moddil_num::code(name).unwrap_or(0);
            if code <= 112 {
                moddil_num::float_text_of(c, u128::from(lo), Some(hi.low::<usize>()), None)
            } else {
                let digits = (hi >> 1).checked_sub(1).map(|d| d.low::<usize>());
                moddil_num::float_text_of(c, u128::from(lo), digits, Some(hi & 1 == 1))
            }
        }
        k => moddil_num::text(k, bits),
    };
    keep(s, len)
}

/// The log's levels, by number.
pub const LEVELS: [&str; 4] = ["debug", "info", "warn", "error"];

/// Writes an event of the ambient log (`obs.log.1`) to standard error, as the interpreter does:
/// its level and the text at `p` (`n` bytes).
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_log")]
pub extern "C" fn log(level: u32, p: *const u8, n: u64) {
    // After what standard output holds (`os.stdio.2`).
    crate::sys::os::write_stderr(&format!("[{}] {}\n", LEVELS[level as usize], text_at(p, n)));
}

/// What gives the text of a `Trapped`, for the trap: its class (`which` 0) or where it was, as
/// `file:line:column` (1). The embedder installs it: the compiler, or a built program's `main`.
pub type TrapText = fn(&Trapped, u32) -> String;

/// The text of the `Trapped` the running task's last isolated scope to trap failed with: its class
/// (`which` 0) or where it was (1), by the resolver the run has, or what was noted of it when it
/// happened (2).
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_trapped")]
pub extern "C" fn trapped(which: u32, len: *mut u64) -> *const u8 {
    let text = match (crate::run::report(|r| r.trap_text), crate::run::contained()) {
        (_, Some(t)) if which == 2 => t.note.map(String::from).unwrap_or_default(),
        (Some(f), Some(t)) => f(&t, which),
        _ => String::new(),
    };
    keep(text, len)
}
