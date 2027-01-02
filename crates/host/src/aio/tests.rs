use super::{Op, able, backend, submit};
use crate::files::{AMBIENT, Files, READ, WRITE};
use std::sync::mpsc;

/// Submits `op` and waits for it: its result, and the bytes a read gave.
fn done(f: &crate::files::Handle, op: Op) -> (i64, Vec<u8>) {
    let len = match &op {
        Op::Read { len, .. } => *len,
        _ => 0,
    };
    assert!(
        able(f, matches!(op, Op::Sync { .. })),
        "able, with {}",
        backend()
    );
    let (tx, rx) = mpsc::channel();
    let p = submit(f, op, Box::new(move || tx.send(()).expect("sent")));
    rx.recv().expect("woken");
    let mut out = vec![0; len];
    let r = p.read_into(&mut out);
    out.truncate(usize::try_from(r).unwrap_or(0));
    (r, out)
}

#[test]
fn reads_writes_and_syncs_complete_on_the_os_side() {
    if backend() == "threads" {
        eprintln!("skipped: this OS does file I/O on threads");
        return;
    }
    let dir = std::env::temp_dir().join(format!("moddil-host-aio-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a directory");
    let path = dir.join("a.txt").to_string_lossy().into_owned();
    let mut files = Files::default();
    let w = files.open(AMBIENT, &path, WRITE);
    let h = files.handle(w).expect("open");
    let write = |at, b: &[u8]| Op::Write {
        at,
        bytes: b.to_vec(),
    };
    assert_eq!(done(&h, write(None, b"hello, ")).0, 0);
    assert_eq!(done(&h, write(None, b"world")).0, 0);
    assert_eq!(done(&h, write(Some(0), b"J")).0, 0);
    // Windows has no overlapped sync: its blocking executor's thread does it.
    let sync = Op::Sync { data_only: false };
    if able(&h, true) {
        assert_eq!(done(&h, sync).0, 0);
    }
    assert_eq!(h.seek(0, crate::files::CURRENT), 12);
    files.close(w);
    let r = files.open(AMBIENT, &path, READ);
    let h = files.handle(r).expect("open");
    assert_eq!(
        done(&h, Op::Read { at: None, len: 5 }),
        (5, b"Jello".to_vec())
    );
    assert_eq!(
        done(
            &h,
            Op::Read {
                at: Some(7),
                len: 9
            }
        ),
        (5, b"world".to_vec())
    );
    assert_eq!(h.seek(0, crate::files::CURRENT), 5);
    assert_eq!(
        done(&h, Op::Read { at: None, len: 64 }),
        (7, b", world".to_vec())
    );
    assert_eq!(done(&h, Op::Read { at: None, len: 64 }), (0, Vec::new()));
    // A write to a file open for reading fails, as the OS's does.
    assert!(done(&h, write(None, b"x")).0 < 0);
}
/// Submits `walk` and waits for it: what it ended with.
#[cfg(target_os = "linux")]
fn walked(walk: Result<super::Walk, i64>) -> Result<std::fs::File, i64> {
    let (tx, rx) = mpsc::channel();
    let w = super::submit_walk(walk?, Box::new(move || tx.send(()).expect("sent")));
    rx.recv().expect("woken");
    w.take().expect("ended")
}

/// The ring opens a path and says what is at one, beneath a root as cap-std's walk does: a
/// link that leads out, or to an absolute path, is `OUTSIDE`.
#[cfg(target_os = "linux")]
#[test]
fn the_ring_opens_paths_and_keeps_them_beneath_a_root() {
    use crate::files::{
        APPEND, CREATE_NEW, EXISTS, Handle, IS_DIR, KIND_SYMLINK, NOT_FOUND, OUTSIDE, STAT_LEN,
        stat_file,
    };
    use std::io::{Read, Write};
    if !super::able_walk() {
        eprintln!("skipped: no io_uring with openat2 here ({})", backend());
        return;
    }
    let top = std::env::temp_dir().join(format!("moddil-host-walk-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&top);
    std::fs::create_dir_all(top.join("box/sub/deep")).expect("directories");
    std::fs::write(top.join("secret"), "secret").expect("a file");
    std::fs::write(top.join("box/sub/in.txt"), "in").expect("a file");
    std::os::unix::fs::symlink("../secret", top.join("box/out")).expect("a link");
    std::os::unix::fs::symlink(top.join("secret"), top.join("box/abs")).expect("a link");
    std::os::unix::fs::symlink("sub/in.txt", top.join("box/in")).expect("a link");
    let t = top.to_string_lossy().into_owned();
    let mut files = Files::default();
    let at = files.root(AMBIENT, &format!("{t}/box"));
    let deep = files.root(at, &format!("{t}/box/sub"));
    let paths = files.paths();
    let text = |f: Result<std::fs::File, i64>| {
        let mut s = String::new();
        f.expect("opened").read_to_string(&mut s).expect("read");
        s
    };
    // Unconfined, and beneath a root, and beneath a root named at a root.
    assert_eq!(
        text(walked(paths.walk_open(
            AMBIENT,
            &format!("{t}/box/out"),
            READ
        ))),
        "secret"
    );
    assert_eq!(
        text(walked(paths.walk_open(
            at,
            &format!("{t}/box/sub/in.txt"),
            READ
        ))),
        "in"
    );
    assert_eq!(
        text(walked(paths.walk_open(at, &format!("{t}/box/in"), READ))),
        "in"
    );
    assert_eq!(
        text(walked(paths.walk_open(
            deep,
            &format!("{t}/box/sub/in.txt"),
            READ
        ))),
        "in"
    );
    // No link leads out, and no path does.
    for link in ["out", "abs"] {
        let p = format!("{t}/box/{link}");
        assert_eq!(walked(paths.walk_open(at, &p, READ)).err(), Some(OUTSIDE));
        assert_eq!(walked(paths.walk_stat(at, &p, true)).err(), Some(OUTSIDE));
    }
    assert_eq!(
        paths.walk_open(at, &format!("{t}/secret"), READ).err(),
        Some(OUTSIDE)
    );
    assert_eq!(
        paths.walk_open(deep, &format!("{t}/box/in"), READ).err(),
        Some(OUTSIDE)
    );
    // The link itself, not followed.
    let mut st = [0u8; STAT_LEN];
    let link = walked(paths.walk_stat(at, &format!("{t}/box/out"), false)).expect("the link");
    assert_eq!(stat_file(&link, &mut st), 0);
    assert_eq!(
        i64::from_le_bytes(st[..8].try_into().expect("8 bytes")),
        KIND_SYMLINK
    );
    // The root's directory itself, and what is not there.
    let dir = walked(paths.walk_stat(at, &format!("{t}/box"), true)).expect("the directory");
    assert!(dir.metadata().expect("metadata").is_dir());
    assert_eq!(
        walked(paths.walk_open(at, &format!("{t}/box/none"), READ)).err(),
        Some(NOT_FOUND)
    );
    // Each mode: made, refused where it is there, appended to; and a directory is none.
    let new = format!("{t}/box/sub/deep/new.txt");
    let mut f = walked(paths.walk_open(at, &new, CREATE_NEW)).expect("made");
    f.write_all(b"a").expect("written");
    assert_eq!(
        walked(paths.walk_open(at, &new, CREATE_NEW)).err(),
        Some(EXISTS)
    );
    let mut f = walked(paths.walk_open(deep, &new, APPEND)).expect("opened");
    f.write_all(b"b").expect("written");
    assert_eq!(text(walked(paths.walk_open(at, &new, READ))), "ab");
    let mut f = walked(paths.walk_open(at, &new, WRITE)).expect("opened");
    f.write_all(b"c").expect("written");
    assert_eq!(text(walked(paths.walk_open(at, &new, READ))), "c");
    let d = walked(paths.walk_open(at, &format!("{t}/box/sub"), READ)).expect("opened");
    assert_eq!(Handle::opened(d, READ).err(), Some(IS_DIR));
    assert_eq!(
        walked(paths.walk_open(at, &format!("{t}/box/sub"), WRITE)).err(),
        Some(IS_DIR)
    );
}
