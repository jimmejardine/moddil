//! Which compilers' databases are still used, and the removal of the others.
//!
//! A compiler built again starts another database, so a directory gains one for each build of
//! the compiler. When a file was last read is not known everywhere (Windows records it or not
//! as it is set to, Linux about once a day, and for whatever reads it), and reading a database
//! does not modify it. So a command that opens its compiler's database writes the hour in
//! it ([`mark`]): when its files were last modified is when it was last used.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How long a database no command opened is kept.
const KEPT_FOR: Duration = Duration::from_secs(3 * 24 * 60 * 60);

/// What SQLite writes beside a database, after its name.
const BESIDE: [&str; 2] = ["-wal", "-shm"];

/// Records that `db` is used now, if it is not recorded for this hour.
pub(super) fn mark(db: &rusqlite::Connection) {
    let hour = super::now() / 3600;
    let last = db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0));
    if last != Ok(hour) {
        let _ = db.pragma_update(None, "user_version", hour);
    }
}

/// Removes from `dir` the databases not used for [`KEPT_FOR`], but `own`, and what else was
/// left there for as long. One that is open on Windows stays, with what is beside it.
pub(super) fn expire(dir: &Path, own: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for path in entries.flatten().map(|e| e.path()) {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let of = BESIDE.iter().find_map(|b| name.strip_suffix(b));
        let with_its_database = of.is_some_and(|of| dir.join(of).exists());
        if name == super::PRUNED || path == own || with_its_database {
            continue;
        }
        let beside = BESIDE.map(|b| PathBuf::from(format!("{}{b}", path.display())));
        // What was written last may be in the log beside it only.
        let used = modified(&path).max(modified(&beside[0]));
        let old = used.is_some_and(|t| t.elapsed().is_ok_and(|age| age > KEPT_FOR));
        if old && std::fs::remove_file(&path).is_ok() {
            for b in beside {
                let _ = std::fs::remove_file(b);
            }
        }
    }
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

#[cfg(test)]
mod tests {
    use super::super::Store;
    use super::*;

    const DAY: u64 = 24 * 60 * 60;

    fn dir(name: &str) -> PathBuf {
        let name = format!("moddil-expiry-{name}-{}", std::process::id());
        moddil_test_support::fresh_dir(std::env::temp_dir().join(name))
    }

    /// Has `path` be last modified `days` ago, made if it is not there.
    fn aged(path: &Path, days: u64) {
        let mut options = std::fs::File::options();
        let file = options.append(true).create(true).open(path);
        let at = SystemTime::now() - Duration::from_secs(days * DAY);
        file.and_then(|f| f.set_modified(at)).expect("its time");
    }

    /// A compiler's first command removes what the compilers before it left.
    #[test]
    fn a_new_database_removes_those_not_used_for_three_days() {
        let dir = dir("new");
        for (name, days) in [
            ("gone.db", 4),
            ("gone.db-wal", 4),
            ("gone.db-shm", 1),
            ("used.db", 2),
            ("logged.db", 4),
            ("logged.db-wal", 1),
            ("left.lock", 4),
            ("new.lock", 1),
            ("alone.db-wal", 4),
            (super::super::PRUNED, 4),
        ] {
            aged(&dir.join(name), days);
        }
        drop(Store::open(&dir).expect("a database"));
        let own = Store::path(&dir);
        let names = std::fs::read_dir(&dir).expect("the directory").flatten();
        let mut left: Vec<String> = names
            .filter(|e| !e.path().starts_with(&own))
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        left.sort();
        let kept = [
            "logged.db",
            "logged.db-wal",
            "new.lock",
            "pruned",
            "used.db",
        ];
        assert_eq!(left, kept);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A command that only reads its database has used it.
    #[test]
    fn a_database_that_is_only_read_is_used() {
        let dir = dir("read");
        let store = Store::open(&dir).expect("a database");
        let hours_ago = super::super::now() / 3600 - 90;
        let earlier = store.0.pragma_update(None, "user_version", hours_ago);
        earlier.expect("the hour");
        drop(store);
        let own = Store::path(&dir);
        aged(&own, 4);
        let store = Store::open(&dir).expect("a database");
        assert!(store.entry("none").is_none());
        drop(store);
        expire(&dir, Path::new("another"));
        assert!(own.exists());
        // One that nothing opens goes.
        aged(&own, 4);
        expire(&dir, Path::new("another"));
        assert!(!own.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
