//! How a value crosses a call between Moddil functions.

use crate::{Layout, Scalar, Shape};

/// How a value crosses a call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pass {
    /// It has no bytes.
    Nothing,
    /// A scalar.
    Scalar(Scalar),
    /// Its bytes, as these pieces (each at the offset the ones before it end at).
    Words(Vec<Scalar>),
    /// A pointer to it.
    Indirect,
}

/// How a value of layout `l` crosses a call: a scalar as itself, up to 16 bytes as one or two
/// integers, anything else by pointer.
#[must_use]
pub fn pass_of(l: &Layout) -> Pass {
    match &l.shape {
        Shape::Empty => Pass::Nothing,
        Shape::Scalar(t) => Pass::Scalar(*t),
        _ if l.size == 0 => Pass::Nothing,
        _ if l.size <= 16 => {
            let mut pieces = Vec::new();
            let mut left = l.size;
            for t in [Scalar::I64, Scalar::I32, Scalar::I16, Scalar::I8] {
                while left >= t.bytes() {
                    pieces.push(t);
                    left -= t.bytes();
                }
            }
            if pieces.len() <= 2 {
                Pass::Words(pieces)
            } else {
                Pass::Indirect
            }
        }
        _ => Pass::Indirect,
    }
}
