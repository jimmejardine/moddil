//! What `moddil test` says of the run's properties (`test.property.5`): numbers the mod `prop`
//! reads, by their places. Any other run has none.

use std::sync::{PoisonError, RwLock};

static SETTINGS: RwLock<Vec<i64>> = RwLock::new(Vec::new());

/// Sets the numbers, in place of those there were.
pub fn set_test_settings(all: &[i64]) {
    *SETTINGS.write().unwrap_or_else(PoisonError::into_inner) = all.to_vec();
}

/// Adds `n` after the numbers there are.
pub fn add_test_setting(n: i64) {
    let mut all = SETTINGS.write().unwrap_or_else(PoisonError::into_inner);
    all.push(n);
}

/// Number `i` (`__test_setting`), or 0 past them.
#[allow(unsafe_code)]
#[unsafe(export_name = "moddil_rt_test_setting")]
pub(crate) extern "C" fn test_setting(i: i64) -> i64 {
    let all = SETTINGS.read().unwrap_or_else(PoisonError::into_inner);
    let at = usize::try_from(i).ok();
    at.and_then(|i| all.get(i).copied()).unwrap_or(0)
}
