//! Linux's nodes, from its sysfs.

use super::parse_list;

/// Each node's cores, as the OS says; none if it does not.
pub(super) fn read() -> Vec<Vec<usize>> {
    let mut nodes = Vec::new();
    let Ok(dir) = std::fs::read_dir("/sys/devices/system/node") else {
        return nodes;
    };
    for entry in dir.flatten() {
        let name = entry.file_name();
        let Some(n) = name
            .to_str()
            .and_then(|s| s.strip_prefix("node"))
            .and_then(|s| s.parse::<usize>().ok())
        else {
            continue;
        };
        let list = std::fs::read_to_string(entry.path().join("cpulist")).unwrap_or_default();
        if nodes.len() <= n {
            nodes.resize(n + 1, Vec::new());
        }
        nodes[n] = parse_list(&list);
    }
    nodes
}
