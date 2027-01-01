//! The machine's NUMA nodes (P38's stage 7): which cores each has, so that an executor made for
//! node `n` runs on that node's cores, near its memory. Read once a process: Linux's sysfs
//! (`/sys/devices/system/node/node*/cpulist`), Windows' `GetLogicalProcessorInformationEx`; one
//! node of every core elsewhere, or where neither says.

use std::sync::OnceLock;

/// What the OS says of its nodes: `read`.
#[cfg_attr(target_os = "linux", path = "numa/linux.rs")]
#[cfg_attr(windows, path = "numa/windows.rs")]
#[cfg_attr(not(any(target_os = "linux", windows)), path = "numa/unsaid.rs")]
mod os;

/// Each node's cores, by the node's number: the logical processors' numbers, as
/// `core_affinity` numbers them.
pub(crate) fn nodes() -> &'static [Vec<usize>] {
    static NODES: OnceLock<Vec<Vec<usize>>> = OnceLock::new();
    NODES.get_or_init(|| {
        let found = os::read();
        if found.iter().any(|n| !n.is_empty()) {
            found
        } else {
            let n = std::thread::available_parallelism().map_or(1, usize::from);
            vec![(0..n).collect()]
        }
    })
}

/// The cores of node `n`, if it has any.
pub(crate) fn cores_of(n: usize) -> Option<&'static [usize]> {
    nodes().get(n).map(Vec::as_slice).filter(|c| !c.is_empty())
}

/// A sysfs CPU list (`0-7,16-23`): the numbers it names.
#[cfg(any(target_os = "linux", test))]
fn parse_list(text: &str) -> Vec<usize> {
    let mut out = Vec::new();
    for part in text.trim().split(',').filter(|p| !p.is_empty()) {
        match part.split_once('-') {
            Some((a, b)) => {
                if let (Ok(a), Ok(b)) = (a.parse::<usize>(), b.parse::<usize>()) {
                    out.extend(a..=b);
                }
            }
            None => out.extend(part.parse::<usize>()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_core_is_on_a_node() {
        let n = std::thread::available_parallelism().map_or(1, usize::from);
        let nodes = super::nodes();
        let cores: usize = nodes.iter().map(Vec::len).sum();
        assert!(!nodes.is_empty() && cores >= 1, "{nodes:?}");
        assert!(cores <= n.max(64), "{nodes:?}");
        assert_eq!(
            super::parse_list("0-3,8,10-11"),
            vec![0, 1, 2, 3, 8, 10, 11]
        );
    }
}
