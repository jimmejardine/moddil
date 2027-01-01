//! Where there is no `io_uring`: no ring is ever made.

use std::time::Duration;

use super::Lent;

pub(super) enum Ring {}

/// No ring's receive brings anything.
pub(super) const MOST: usize = 0;

pub(super) const fn again(_: i32) -> bool {
    false
}

pub(super) const fn refused(_: i32) -> bool {
    false
}

pub(super) const fn more(_: u32) -> bool {
    false
}

impl Ring {
    pub(super) fn new() -> Option<Ring> {
        None
    }

    #[cfg(test)]
    pub(super) fn dirty(&self) -> bool {
        match *self {}
    }

    pub(super) fn submit(&self) {
        match *self {}
    }

    pub(super) fn wait(&self, _: Option<Duration>, _: &mut Vec<(u64, i32, u32)>) -> bool {
        match *self {}
    }

    pub(super) fn stays(&self) -> bool {
        match *self {}
    }

    pub(super) fn refuse(&self) {
        match *self {}
    }

    pub(super) fn receive_on(&self, _: i32, _: u64, _: u32) {
        match *self {}
    }

    pub(super) fn limits(&self) -> bool {
        match *self {}
    }

    pub(super) fn refuse_limit(&self) {
        match *self {}
    }

    pub(super) fn brought(&self, _: i32, _: u32, _: impl FnOnce(&[u8])) {
        match *self {}
    }

    pub(super) fn wake(&self) {
        match *self {}
    }

    pub(super) fn wake_from(&self, _: &Ring) {
        match *self {}
    }

    pub(super) fn receive(&self, _: i32, _: &mut Lent, _: u64) {
        match *self {}
    }

    pub(super) fn cancel(&self, _: u64) {
        match *self {}
    }

    pub(super) fn send(&self, _: i32, _: &mut Lent, _: usize, _: u64) {
        match *self {}
    }
}

/// The number of a socket, for a ring: none asks for one.
pub(super) fn fd<T>(_: &T) -> i32 {
    -1
}
