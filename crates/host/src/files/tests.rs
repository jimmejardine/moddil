#[cfg(not(unix))]
use super::NO_FS;
use super::{AMBIENT, CURRENT, END, Files, KIND_SYMLINK, NOT_FOUND, OUTSIDE, READ};
use super::{APPEND, DENIED, EXISTS, KIND_FILE, NO_TIME, OTHER, STAT_LEN, WRITE};

/// A directory of the test's own, empty.
fn fresh(name: &str) -> String {
    let dir = std::env::temp_dir()
        .join("moddil-host-files")
        .join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a directory");
    dir.to_string_lossy().replace('\\', "/")
}

/// Makes a symbolic link at `path` to `target`: false if this OS does not let the test make
/// one (Windows without developer mode), and the test is then skipped, with a note.
fn link(f: &Files, target: &str, path: &str) -> bool {
    let r = f.symlink(AMBIENT, target, path);
    if r == DENIED && cfg!(windows) {
        eprintln!("skipped: this Windows makes no symbolic links without developer mode");
        return false;
    }
    assert_eq!(r, 0, "a link at {path}");
    true
}

#[test]
fn a_path_beneath_a_root_reads_and_writes_as_the_os_does() {
    let top = fresh("beneath");
    let mut f = Files::default();
    let at = f.root(AMBIENT, &format!("{top}/box"));
    assert!(at > 0);
    // The directory itself is resolved as it was named, so it can be made.
    assert_eq!(f.create_dir(at, &format!("{top}/box")), 0);
    let file = f.open(at, &format!("{top}/box/a.txt"), WRITE);
    assert!(file >= 0, "{file}");
    assert_eq!(f.write(file, b"hello, world"), 0);
    assert_eq!(f.write_at(file, 7, b"WORLD"), 0);
    assert_eq!(f.seek(file, 0, CURRENT), 12);
    assert_eq!(f.sync(file, false), 0);
    assert_eq!(f.close(file), 0);
    let file = f.open(at, &format!("{top}/box/a.txt"), READ);
    let mut buf = [0u8; 5];
    assert_eq!(f.read_at(file, 7, &mut buf), 5);
    assert_eq!(&buf, b"WORLD");
    assert_eq!(f.seek(file, 0, CURRENT), 0);
    assert_eq!(f.seek(file, -5, END), 7);
    assert_eq!(f.read(file, &mut buf), 5);
    assert_eq!(&buf, b"WORLD");
    assert_eq!(f.close(file), 0);
    assert_eq!(f.size(at, &format!("{top}/box/a.txt")), 12);
    let mut list = [0u8; 64];
    assert_eq!(f.list(at, &format!("{top}/box"), &mut list), 6);
    assert_eq!(f.open(at, &format!("{top}/a.txt"), READ), OUTSIDE);
    assert_eq!(f.open(at, &format!("{top}/box/../x"), READ), OUTSIDE);
    assert_eq!(f.size(at, &format!("{top}/box/missing")), NOT_FOUND);
    // A root beneath this one stays within it.
    assert_eq!(f.root(at, &top), OUTSIDE);
    assert!(f.root(at, &format!("{top}/box/in")) > at);
}

/// An open file's metadata, a second name for a file, and its times and permissions set:
/// beneath a root, and as the OS resolves the path.
#[test]
fn a_file_is_linked_and_its_times_and_permissions_set() {
    let top = fresh("attrs");
    std::fs::create_dir_all(format!("{top}/box")).expect("a directory");
    let mut f = Files::default();
    let root = f.root(AMBIENT, &format!("{top}/box"));
    let field = |b: &[u8], k: usize| {
        i64::from_le_bytes(b[k * 8..k * 8 + 8].try_into().expect("eight bytes"))
    };
    for at in [root, AMBIENT] {
        let name = |n: &str| format!("{top}/box/{at}-{n}");
        let file = f.open(at, &name("a"), WRITE);
        assert_eq!(f.write(file, b"hello"), 0);
        let mut st = [0u8; STAT_LEN];
        assert_eq!(f.stat_open(file, &mut st), 0);
        assert_eq!((field(&st, 0), field(&st, 1)), (KIND_FILE, 5));
        assert_eq!(f.close(file), 0);
        assert_eq!(f.stat_open(file, &mut st), OTHER);
        // Another name for the same file: what one writes the other reads.
        assert_eq!(f.hard_link(at, &name("a"), &name("b")), 0);
        assert_eq!(f.hard_link(at, &name("a"), &name("b")), EXISTS);
        assert_eq!(f.hard_link(at, &name("none"), &name("c")), NOT_FOUND);
        let file = f.open(at, &name("b"), APPEND);
        assert_eq!(f.write(file, b", world"), 0);
        assert_eq!(f.close(file), 0);
        assert_eq!(f.size(at, &name("a")), 12);
        assert_eq!(f.remove(at, &name("a")), 0);
        assert_eq!(f.size(at, &name("b")), 12);
        // One time set, the other left.
        let (t1, t2) = (1_600_000_000_000_000_000, 1_500_000_000_000_000_000);
        assert_eq!(f.set_times(at, &name("b"), t1, t2), 0);
        assert_eq!(f.stat(at, &name("b"), true, &mut st), 0);
        assert_eq!((field(&st, 2), field(&st, 3)), (t1, t2));
        assert_eq!(f.set_times(at, &name("b"), NO_TIME, t1), 0);
        assert_eq!(f.stat(at, &name("b"), true, &mut st), 0);
        assert_eq!((field(&st, 2), field(&st, 3)), (t1, t1));
        assert_eq!(f.set_times(at, &name("none"), t1, t1), NOT_FOUND);
        // Read-only, and back: its times can still be set meanwhile.
        assert_eq!(f.set_read_only(at, &name("b"), true), 0);
        assert_eq!(f.stat(at, &name("b"), true, &mut st), 0);
        assert_eq!(field(&st, 5), 1);
        assert_eq!(f.open(at, &name("b"), APPEND), DENIED);
        assert_eq!(f.set_times(at, &name("b"), t2, NO_TIME), 0);
        assert_eq!(f.set_read_only(at, &name("b"), false), 0);
        assert_eq!(f.stat(at, &name("b"), true, &mut st), 0);
        assert_eq!((field(&st, 2), field(&st, 5)), (t2, 0));
        #[cfg(unix)]
        {
            assert_eq!(f.set_mode(at, &name("b"), 0o640), 0);
            assert_eq!(f.stat(at, &name("b"), true, &mut st), 0);
            assert_eq!(field(&st, 6), 0o640);
        }
        #[cfg(not(unix))]
        assert_eq!(f.set_mode(at, &name("b"), 0o640), NO_FS);
    }
    // A second name outside the root is refused.
    assert_eq!(
        f.hard_link(root, &format!("{top}/box/{root}-b"), &format!("{top}/out")),
        OUTSIDE
    );
}

/// Windows without developer mode makes no symbolic links, but a junction (a link to a
/// directory) needs no privilege: one beneath a root cannot lead out either.
#[cfg(windows)]
#[test]
fn a_junction_beneath_a_root_cannot_lead_out() {
    let top = fresh("junction");
    std::fs::create_dir_all(format!("{top}/box")).expect("a directory");
    std::fs::create_dir_all(format!("{top}/outer")).expect("a directory");
    std::fs::write(format!("{top}/outer/secret"), "secret").expect("a file");
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(format!("{top}/box/j").replace('/', "\\"))
        .arg(format!("{top}/outer").replace('/', "\\"))
        .output()
        .expect("cmd runs");
    assert!(made.status.success(), "{made:?}");
    let mut f = Files::default();
    let at = f.root(AMBIENT, &format!("{top}/box"));
    assert_eq!(f.size(AMBIENT, &format!("{top}/box/j/secret")), 6);
    assert_eq!(f.open(at, &format!("{top}/box/j/secret"), READ), OUTSIDE);
    assert_eq!(f.size(at, &format!("{top}/box/j/secret")), OUTSIDE);
    let mut list = [0u8; 64];
    assert_eq!(f.list(at, &format!("{top}/box/j"), &mut list), OUTSIDE);
}

#[test]
fn a_symbolic_link_beneath_a_root_cannot_lead_out() {
    let top = fresh("links");
    let mut f = Files::default();
    std::fs::create_dir_all(format!("{top}/box/sub")).expect("a directory");
    std::fs::write(format!("{top}/secret"), "secret").expect("a file");
    std::fs::write(format!("{top}/box/sub/in.txt"), "in").expect("a file");
    if !link(&f, "../secret", &format!("{top}/box/out"))
        || !link(&f, "../sub", &format!("{top}/box/sub/self"))
        || !link(&f, "sub/in.txt", &format!("{top}/box/in"))
    {
        return;
    }
    let at = f.root(AMBIENT, &format!("{top}/box"));
    // Unconfined, the link leads out; beneath the root, it does not.
    assert!(f.open(AMBIENT, &format!("{top}/box/out"), READ) >= 0);
    assert_eq!(f.open(at, &format!("{top}/box/out"), READ), OUTSIDE);
    assert_eq!(f.size(at, &format!("{top}/box/out")), OUTSIDE);
    // One that stays within is followed.
    assert_eq!(f.size(at, &format!("{top}/box/in")), 2);
    assert_eq!(f.size(at, &format!("{top}/box/sub/self/in.txt")), 2);
    let mut st = [0u8; STAT_LEN];
    assert_eq!(f.stat(at, &format!("{top}/box/out"), false, &mut st), 0);
    assert_eq!(
        i64::from_le_bytes(st[..8].try_into().expect("8 bytes")),
        KIND_SYMLINK
    );
    let mut target = [0u8; 32];
    assert_eq!(f.read_link(at, &format!("{top}/box/out"), &mut target), 9);
    assert_eq!(&target[..9], b"../secret");
    // A link beneath the root to an absolute path is not made.
    assert_eq!(f.symlink(at, &top, &format!("{top}/box/abs")), OUTSIDE);
    assert_eq!(f.remove(at, &format!("{top}/box/out")), 0);
    assert!(std::path::Path::new(&format!("{top}/secret")).exists());
}

#[test]
fn a_device_with_no_room_left_has_its_own_code() {
    use std::io::{Error, ErrorKind};
    assert_eq!(
        super::code(&Error::from(ErrorKind::StorageFull)),
        super::FULL
    );
    assert_eq!(
        super::code(&Error::from(ErrorKind::QuotaExceeded)),
        super::FULL
    );
    #[cfg(unix)]
    assert_eq!(super::code(&Error::from_raw_os_error(28)), super::FULL);
}
