//! What holds at the start of each block, where the ways to it meet.

/// Joins the state `st` into the one `entry` has for block `to`, each part as `both` makes of
/// two that differ, and puts the block in `work` if that says something new of it.
pub(crate) fn join<T: Copy + PartialEq>(
    entry: &mut [Option<Vec<T>>],
    work: &mut Vec<usize>,
    to: usize,
    st: &[T],
    both: impl Fn(T, T) -> T,
) {
    match entry.get_mut(to) {
        None => {}
        Some(slot @ None) => {
            *slot = Some(st.to_vec());
            work.push(to);
        }
        Some(Some(old)) => {
            let mut changed = false;
            for (o, n) in old.iter_mut().zip(st) {
                let met = both(*o, *n);
                changed |= met != *o;
                *o = met;
            }
            if changed {
                work.push(to);
            }
        }
    }
}
