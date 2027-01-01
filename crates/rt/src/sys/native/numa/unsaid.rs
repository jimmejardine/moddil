//! An OS that is not asked for its nodes.

/// Each node's cores, as the OS says: none.
pub(super) fn read() -> Vec<Vec<usize>> {
    Vec::new()
}
