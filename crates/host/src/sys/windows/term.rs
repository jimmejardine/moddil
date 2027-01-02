//! The terminal ([`crate::term`]).

#![allow(unsafe_code)]

use std::sync::Mutex;

use moddil_sched::Held as _;

use windows_sys::Win32::System::Console::{
    CONSOLE_SCREEN_BUFFER_INFO, ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT,
    ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode,
    GetConsoleScreenBufferInfo, GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleMode,
};

/// The modes of standard input and output as they were found, while raw mode is on.
static FOUND: Mutex<Option<(u32, u32)>> = Mutex::new(None);

pub(crate) fn size() -> Option<(u16, u16)> {
    // SAFETY: the handle is the process's own, and `info` is written whole or not read.
    unsafe {
        let mut info: CONSOLE_SCREEN_BUFFER_INFO = std::mem::zeroed();
        if GetConsoleScreenBufferInfo(GetStdHandle(STD_OUTPUT_HANDLE), &raw mut info) == 0 {
            return None;
        }
        let w = info.srWindow;
        let columns = u16::try_from(w.Right - w.Left + 1).ok()?;
        let rows = u16::try_from(w.Bottom - w.Top + 1).ok()?;
        Some((columns, rows))
    }
}

pub(crate) fn raw(on: bool) -> bool {
    let mut found = FOUND.lock().held();
    // SAFETY: the handles are the process's own; a mode is read into a `u32` of ours.
    unsafe {
        let (input, output) = (
            GetStdHandle(STD_INPUT_HANDLE),
            GetStdHandle(STD_OUTPUT_HANDLE),
        );
        if !on {
            if let Some((i, o)) = found.take() {
                SetConsoleMode(input, i);
                SetConsoleMode(output, o);
            }
            return true;
        }
        if found.is_some() {
            return true;
        }
        let (mut i, mut o) = (0u32, 0u32);
        if GetConsoleMode(input, &raw mut i) == 0 {
            return false;
        }
        // Standard output may be a file: then only the keys are raw.
        let screen = GetConsoleMode(output, &raw mut o) != 0;
        let cooked = ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT;
        if SetConsoleMode(input, (i & !cooked) | ENABLE_VIRTUAL_TERMINAL_INPUT) == 0 {
            return false;
        }
        if screen {
            SetConsoleMode(output, o | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
        }
        *found = Some((i, if screen { o } else { 0 }));
        true
    }
}
