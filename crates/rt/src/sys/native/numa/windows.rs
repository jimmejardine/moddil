//! Windows' nodes, from `GetLogicalProcessorInformationEx`.

use windows_sys::Win32::System::SystemInformation::{
    GetLogicalProcessorInformationEx, RelationNumaNode, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
};

/// Each node's cores, as the OS says; none if it does not.
#[allow(unsafe_code)]
pub(super) fn read() -> Vec<Vec<usize>> {
    let mut len = 0u32;
    // SAFETY: a first call with no buffer asks for the length the information needs.
    unsafe { GetLogicalProcessorInformationEx(RelationNumaNode, std::ptr::null_mut(), &mut len) };
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: `buf` has room for `len` bytes, aligned for the records it holds.
    let ok = unsafe {
        GetLogicalProcessorInformationEx(RelationNumaNode, buf.as_mut_ptr().cast(), &mut len)
    };
    let mut nodes: Vec<Vec<usize>> = Vec::new();
    if ok == 0 {
        return nodes;
    }
    let base = buf.as_ptr().cast::<u8>();
    let mut at = 0usize;
    while at < len as usize {
        // SAFETY: the OS wrote `len` bytes of records, each saying its own size.
        let info = unsafe {
            &*base
                .add(at)
                .cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>()
        };
        if info.Relationship == RelationNumaNode {
            // SAFETY: a NUMA node's record holds its relationship's union member.
            let node = unsafe { &info.Anonymous.NumaNode };
            let n = node.NodeNumber as usize;
            // SAFETY: the first group's mask is always there; a node of more groups has more.
            let mask = unsafe { node.Anonymous.GroupMask };
            if nodes.len() <= n {
                nodes.resize(n + 1, Vec::new());
            }
            let group = mask.Group as usize;
            nodes[n].extend(
                (0..64)
                    .filter(|b| mask.Mask >> b & 1 == 1)
                    .map(|b| group * 64 + b),
            );
        }
        if info.Size == 0 {
            break;
        }
        at += info.Size as usize;
    }
    nodes
}
