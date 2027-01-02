//! Whose turn it is to check a set of mods: one process makes their entries, while the others
//! that want them wait, and read them.
//!
//! A turn is a row of the compiler's database (`checking`), which every process of the same
//! compiler opens. Its holder renews it while it checks; one that was not renewed for
//! [`LEASE`] is of a process that was killed, and the next that waits takes it. A process that
//! loses its turn while it still checks does no harm: the same entries are made twice.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

use super::{KEPT_FOR, Store};

/// How long a turn is its holder's after it was last renewed.
const LEASE: Duration = Duration::from_secs(5);
/// How often its holder renews it.
const RENEWED_EVERY: Duration = Duration::from_secs(1);
/// How often a process that waits looks again.
const LOOKED_EVERY: Duration = Duration::from_millis(20);

/// What waiting for a turn came to.
pub(super) enum Turn<T> {
    /// What was wanted is there.
    Made(T),
    /// Whoever had the turn found that there is nothing to keep ([`Held::refuse`]).
    Refused,
    /// It is this process's to make, until the value is dropped.
    Ours(Held),
}

/// A turn this process has. Without a database that can be written it is one no other process
/// knows of, and each makes its own.
pub(super) struct Held {
    path: PathBuf,
    key: String,
    holder: String,
    /// What renews it, until the sender is dropped.
    renews: Option<(Sender<()>, JoinHandle<()>)>,
}

/// Waits until `made` gives what the turn `key` is for, or it is this process's to make.
pub(super) fn wait<T>(
    dir: &Path,
    store: &Store,
    key: &str,
    made: impl Fn() -> Option<T>,
) -> Turn<T> {
    loop {
        if let Some(made) = made() {
            return Turn::Made(made);
        }
        match claim(store, key) {
            Claim::Refused => return Turn::Refused,
            Claim::Another => std::thread::sleep(LOOKED_EVERY),
            Claim::Ours(holder) => {
                let held = Held::new(dir, key, holder);
                // Whoever had it may have made it since this process looked.
                return match made() {
                    Some(made) => Turn::Made(made),
                    None => Turn::Ours(held),
                };
            }
        }
    }
}

/// Removes the turns long over: those of mods that got no entries.
pub(super) fn prune(store: &Store) {
    let _ = store.0.execute(
        "DELETE FROM checking WHERE until < ?1",
        [now() - millis(KEPT_FOR)],
    );
}

/// Who has a turn.
enum Claim {
    Refused,
    Another,
    /// This process, by the name it holds it under.
    Ours(String),
}

/// Takes the turn `key` if nobody has it.
fn claim(store: &Store, key: &str) -> Claim {
    static TAKEN: AtomicU64 = AtomicU64::new(0);
    let n = TAKEN.fetch_add(1, Ordering::Relaxed);
    let at = now();
    let holder = format!("{}/{at}/{n}", std::process::id());
    // Read first, so that those who wait write nothing.
    let row = store.0.query_row(
        "SELECT holder, until FROM checking WHERE key = ?1",
        [key],
        |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, i64>(1)?)),
    );
    match row {
        Ok((None, _)) => return Claim::Refused,
        Ok((Some(_), until)) if (at..=at + millis(LEASE)).contains(&until) => {
            return Claim::Another;
        }
        _ => {}
    }
    // One that ends later than any taken now would is of a clock that was set back.
    let taken = store.0.execute(
        "INSERT INTO checking (key, holder, until) VALUES (?1, ?2, ?3 + ?4)
         ON CONFLICT (key) DO UPDATE SET holder = excluded.holder, until = excluded.until
         WHERE holder IS NOT NULL AND until NOT BETWEEN ?3 AND ?3 + ?4",
        (key, &holder, at, millis(LEASE)),
    );
    match taken {
        Ok(0) => Claim::Another,
        // A database that cannot be written has no turns: each process makes its own.
        Ok(_) | Err(_) => Claim::Ours(holder),
    }
}

impl Held {
    fn new(dir: &Path, key: &str, holder: String) -> Held {
        let (stop, stopped) = channel::<()>();
        let (path, of, by) = (dir.to_path_buf(), key.to_string(), holder.clone());
        let renews = std::thread::Builder::new().spawn(move || {
            // Opened only for a check that is not over at once.
            let mut store = None;
            while stopped.recv_timeout(RENEWED_EVERY) == Err(RecvTimeoutError::Timeout) {
                if store.is_none() {
                    store = Store::open(&path);
                }
                if let Some(store) = &store {
                    let _ = store.0.execute(
                        "UPDATE checking SET until = ?1 WHERE key = ?2 AND holder = ?3",
                        (now() + millis(LEASE), &of, &by),
                    );
                }
            }
        });
        Held {
            path: dir.to_path_buf(),
            key: key.to_string(),
            holder,
            renews: renews.ok().map(|thread| (stop, thread)),
        }
    }

    /// Ends the turn with nothing made, and says so to those who wait and who come later.
    pub(super) fn refuse(self) {
        if let Some(store) = Store::open(&self.path) {
            let _ = store.0.execute(
                "UPDATE checking SET holder = NULL, until = ?1 WHERE key = ?2 AND holder = ?3",
                (now(), &self.key, &self.holder),
            );
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some((stop, thread)) = self.renews.take() {
            drop(stop);
            let _ = thread.join();
        }
        if let Some(store) = Store::open(&self.path) {
            let _ = store.0.execute(
                "DELETE FROM checking WHERE key = ?1 AND holder = ?2",
                (&self.key, &self.holder),
            );
        }
    }
}

/// The time, in milliseconds.
fn now() -> i64 {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    since.map_or(0, millis)
}

fn millis(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    fn dir(name: &str) -> PathBuf {
        let name = format!("moddil-turn-{name}-{}", std::process::id());
        moddil_test_support::fresh_dir(std::env::temp_dir().join(name))
    }

    fn rows(store: &Store) -> i64 {
        let n = store
            .0
            .query_row("SELECT COUNT(*) FROM checking", [], |r| r.get(0));
        n.expect("a count")
    }

    /// Many at once want what takes longer to make than a turn lasts unrenewed: one makes it.
    #[test]
    fn one_makes_it_and_the_others_read_it() {
        let dir = dir("one");
        let made = AtomicUsize::new(0);
        let there = || (made.load(Ordering::SeqCst) > 0).then_some(());
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    let store = Store::open(&dir).expect("a database");
                    if let Turn::Ours(_held) = wait(&dir, &store, "k", there) {
                        std::thread::sleep(LEASE + RENEWED_EVERY);
                        made.fetch_add(1, Ordering::SeqCst);
                    }
                });
            }
        });
        assert_eq!(made.load(Ordering::SeqCst), 1);
        assert_eq!(rows(&Store::open(&dir).expect("a database")), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_turn_with_nothing_to_keep_is_not_taken_again() {
        let dir = dir("refused");
        let store = Store::open(&dir).expect("a database");
        let take = || wait(&dir, &store, "k", || None::<()>);
        let Turn::Ours(held) = take() else {
            panic!("nobody has it")
        };
        held.refuse();
        assert!(matches!(take(), Turn::Refused));
        prune(&store);
        assert_eq!(rows(&store), 1);
        let _ = store.0.execute("UPDATE checking SET until = 0", []);
        prune(&store);
        assert!(matches!(take(), Turn::Ours(_)));
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A process that was killed renews nothing and removes nothing.
    #[test]
    fn a_turn_nobody_renews_is_taken() {
        let dir = dir("killed");
        let store = Store::open(&dir).expect("a database");
        for until in [now() + 300, now() + 1_000_000] {
            let left = "INSERT INTO checking (key, holder, until) VALUES ('k', 'gone', ?1)";
            store.0.execute(left, [until]).expect("a row");
            let turn = wait(&dir, &store, "k", || None::<()>);
            assert!(matches!(turn, Turn::Ours(_)));
            assert!(until > now() + millis(LEASE) || until < now());
            drop(turn);
            assert_eq!(rows(&store), 0);
        }
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
