//! Standard input ([`crate::stdin`]).

#![allow(unsafe_code)]

use std::io::Read;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::time::Duration;

use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_CHAR, FILE_TYPE_PIPE, GetFileType};
use windows_sys::Win32::System::Console::{
    ENABLE_VIRTUAL_TERMINAL_INPUT, GetConsoleMode, GetStdHandle, INPUT_RECORD, KEY_EVENT,
    PeekConsoleInputW, ReadConsoleInputW, STD_INPUT_HANDLE,
};
use windows_sys::Win32::System::Pipes::PeekNamedPipe;
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects};

/// The event that ends a wait for the console ([`stop`]): made when first asked for, and
/// kept for the process's life. Null if the OS gave none.
fn cancel() -> HANDLE {
    static EVENT: AtomicPtr<core::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());
    let e = EVENT.load(Ordering::Acquire);
    if !e.is_null() {
        return e;
    }
    // SAFETY: an event of no name, which resets itself when a wait takes it.
    let new = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    match EVENT.compare_exchange(
        std::ptr::null_mut(),
        new,
        Ordering::AcqRel,
        Ordering::Acquire,
    ) {
        Ok(_) => new,
        Err(first) => {
            if !new.is_null() {
                // SAFETY: the event just made, which nobody else has.
                unsafe {
                    windows_sys::Win32::Foundation::CloseHandle(new);
                }
            }
            first
        }
    }
}

/// Ends the thread's wait for the console: nobody wants it. A read of a line that has
/// begun is left to end with the line, which is then the next reader's: ended from
/// here (`CancelSynchronousIo`), a line typed whole that the read was just taking would
/// be lost with it.
pub(crate) fn stop() {
    let e = cancel();
    if !e.is_null() {
        // SAFETY: the event is the process's own.
        unsafe {
            SetEvent(e);
        }
    }
}

/// How long a wait for the console goes without asking whether it is still wanted: for
/// who has no [`stop`] called for it (a runner that reads for its program).
const ASK: u32 = 100;

/// Whether `record` is a key that begins or adds to a line: a key down that is no
/// modifier alone, or a character a key's release brings (one typed by its number, with
/// Alt held). A window's focus, its size, the mouse and the rest are nothing to read.
fn keyed(record: &INPUT_RECORD) -> bool {
    if u32::from(record.EventType) != KEY_EVENT {
        return false;
    }
    // SAFETY: a key event's record is a key's.
    let key = unsafe { record.Event.KeyEvent };
    // SAFETY: both readings of the character are 16 bits of it.
    let character = unsafe { key.uChar.UnicodeChar };
    // Shift, Ctrl, Alt (either side), Caps Lock, the Windows keys, Num Lock, Scroll Lock.
    let modifier = matches!(
        key.wVirtualKeyCode,
        0x10..=0x12 | 0x14 | 0x5B | 0x5C | 0x90 | 0x91 | 0xA0..=0xA5
    );
    character != 0 || (key.bKeyDown != 0 && !modifier)
}

/// Waits until the console `handle` has a key typed, while `wanted`: whether it has (or
/// cannot be asked, which the read then says). What it has before a key that is none is
/// taken off it, as a read of a line would. With the terminal's own input sequences on
/// (`ENABLE_VIRTUAL_TERMINAL_INPUT`) every event may be bytes of one, so any is read.
fn typed(handle: HANDLE, wanted: &impl Fn() -> bool) -> bool {
    let handles = [handle, cancel()];
    let count = if handles[1].is_null() { 1 } else { 2 };
    loop {
        // SAFETY: the handle is the process's own, and each call is given one record and
        // one count of ours to write.
        unsafe {
            let mut record: INPUT_RECORD = std::mem::zeroed();
            let (mut n, mut mode) = (0u32, 0u32);
            if PeekConsoleInputW(handle, &raw mut record, 1, &raw mut n) == 0
                || GetConsoleMode(handle, &raw mut mode) == 0
            {
                return true;
            }
            if n > 0 {
                if mode & ENABLE_VIRTUAL_TERMINAL_INPUT != 0 || keyed(&record) {
                    return true;
                }
                if ReadConsoleInputW(handle, &raw mut record, 1, &raw mut n) == 0 {
                    return true;
                }
                continue;
            }
            match WaitForMultipleObjects(count, handles.as_ptr(), 0, ASK) {
                WAIT_OBJECT_0 => {}
                // Asked to stop, or time to ask: it goes on if it is wanted after all.
                w if w == WAIT_OBJECT_0 + 1 || w == WAIT_TIMEOUT => {
                    if !wanted() {
                        return false;
                    }
                }
                _ => return true,
            }
        }
    }
}

/// Waits until a read of standard input would not wait, if that can be seen without
/// reading it: a pipe is asked what it holds, a little later each time, while `wanted`;
/// a file always has its bytes or its end. A console is waited for, its handle and the
/// event that ends the wait, until a key is typed, and then read: a line of it is echoed
/// and edited only by a read of it, so the read lasts from the line's first key to its
/// last. How many bytes were read into `buf`, `Some(None)` where a read now would not wait, and
/// `None` if it is not wanted any more.
pub(crate) fn wait(buf: &mut [u8], wanted: impl Fn() -> bool) -> Option<Option<usize>> {
    // SAFETY: the handle is the process's own, and what is written is a `u32` of ours.
    let (handle, kind, console) = unsafe {
        let h = GetStdHandle(STD_INPUT_HANDLE);
        let mut mode = 0u32;
        (h, GetFileType(h), GetConsoleMode(h, &raw mut mode) != 0)
    };
    if kind == FILE_TYPE_CHAR && console {
        if !typed(handle, &wanted) {
            return None;
        }
        return Some(Some(std::io::stdin().lock().read(buf).unwrap_or(0)));
    }
    if kind != FILE_TYPE_PIPE {
        return Some(None);
    }
    let mut pause = Duration::from_micros(500);
    loop {
        let mut there = 0u32;
        // SAFETY: nothing is copied, and how much the pipe holds is a `u32` of ours.
        let asked = unsafe {
            PeekNamedPipe(
                handle,
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                &raw mut there,
                std::ptr::null_mut(),
            )
        };
        // A pipe that cannot be asked has ended: the read says so.
        if asked == 0 || there > 0 {
            return Some(None);
        }
        if !wanted() {
            return None;
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(16));
    }
}

/// Reads standard input once: how many bytes, none at its end (or if it cannot be read).
pub(crate) fn read(buf: &mut [u8]) -> Option<usize> {
    Some(std::io::stdin().lock().read(buf).unwrap_or(0))
}
