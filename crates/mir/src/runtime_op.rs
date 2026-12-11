//! The names of the runtime's operations: which one each built-in function of the prelude
//! stands for, so that the runtimes written in Rust (the MIR interpreter's and `moddil-rt`'s)
//! and the back ends that call them agree.

use moddil_sema::{Src, Ty};

/// The runtime's operation a built-in function of the prelude stands for, as the runtimes
/// written in Rust name it (the MIR interpreter's tasks and `moddil-rt`'s): the `core` mod's `os`
/// module (`os.1`), and the tasks, scopes and channels (`task.sched.1`).
pub fn runtime_op(items: &moddil_sema::ItemTree, f: u32) -> Option<&'static str> {
    let sig = &items.fns[f as usize];
    if sig.src != Src::Prelude || !sig.intrinsic {
        return None;
    }
    if items.modules[sig.module as usize].path == ["os"] {
        return Some(match sig.name.as_str() {
            "arg_count" => "os_arg_count",
            "arg_len" => "os_arg_len",
            "arg_copy" => "os_arg_copy",
            "write_stderr" => "os_write_stderr",
            "task_tree_len" => "os_task_tree_len",
            "task_tree_copy" => "os_task_tree_copy",
            "random" => "os_random",
            "wall_clock" => "os_wall_clock",
            "listen" => "os_listen",
            "incoming" => "os_incoming",
            "connect" => "os_connect",
            "arrivals" => "os_arrivals",
            "take" => "os_take",
            "send" => "os_send",
            "web_crypto" => "os_web_crypto",
            "close" => "os_close",
            "signals" => "os_signals",
            "file_open" => "os_file_open",
            "file_read" => "os_file_read",
            "file_write" => "os_file_write",
            "file_close" => "os_file_close",
            "file_size" => "os_file_size",
            "file_remove" => "os_file_remove",
            "file_rename" => "os_file_rename",
            "dir_create" => "os_dir_create",
            "dir_list" => "os_dir_list",
            _ => return None,
        });
    }
    let owner = match sig.container {
        moddil_sema::Container::Impl(k) => match &items.impls[k as usize].self_ty {
            Ty::Adt(a, ..) => items.adts[*a as usize].name.as_str(),
            _ => return None,
        },
        _ => "",
    };
    Some(match (owner, sig.name.as_str()) {
        ("", "yield_now") => "yield_now",
        ("", "__task_id") => "task_id",
        ("", "__park") => "park",
        ("", "__install_runtime") => "install_runtime",
        ("", "__parallel") => "parallel",
        ("", "__hash_seed") => "hash_seed",
        ("", "__alloc_push") => "alloc_push",
        ("", "__alloc_pop") => "alloc_pop",
        ("", "__alloc_push_none") => "alloc_push_none",
        ("", "__alloc_top") => "alloc_top",
        ("", "__range_add") => "range_add",
        ("", "__range_remove") => "range_remove",
        ("", "__range_owner") => "range_owner",
        ("", "__range_own") => "range_own",
        ("", "__logger_push") => "logger_push",
        ("", "__catch_begin") => "catch_begin",
        ("", "__catch_end") => "catch_end",
        ("", "__suppressed_count") => "suppressed_count",
        ("", "__suppressed_at") => "suppressed_at",
        ("", "__note_count") => "note_count",
        ("", "__note_at") => "note_at",
        ("", "__logger_pop") => "logger_pop",
        ("", "__logger_top") => "logger_top",
        ("", "__raw_alloc") => "raw_alloc",
        ("", "__raw_free") => "raw_free",
        ("", "__raw_move") => "raw_move",
        ("", "__executor_of_task") => "executor_of_task",
        ("", "__executor_new") => "executor_new",
        ("", "__unpark") => "unpark",
        ("", "stop_requested") => "stop_requested",
        ("", "__scope_open") => "__scope_open",
        ("", "__scope_run") => "__scope_run",
        ("", "channel") => "channel",
        ("", "__timer") => "timer",
        ("", "__select") => "__select",
        ("Scope", "spawn") => "spawn",
        ("Scope", "stop") => "stop",
        ("Task", "join") => "join",
        ("Sender", "send") => "send",
        ("Sender", "clone") => "clone",
        ("Receiver", "recv") => "recv",
        _ => return None,
    })
}
