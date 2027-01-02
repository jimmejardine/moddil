//! The cache of checked mods (layer 2 of `specs/build-times.md`: Cached builds): what checking
//! a mod's bodies found, kept on disk under a key of all it could depend on, so a later
//! command, in any worktree, does not check them again.
//!
//! A mod's key is a hash of the target, the mod's
//! manifest settings and files (each module's path and text, not where it is on disk) and the
//! keys of the mods it depends on. An entry is the diagnostics in the mod's files of a program
//! that was checked whole and had no errors: its warnings. A mod with an entry is one the
//! program trusts (`moddil_sema::Program::trusted`): its bodies are not checked, and the
//! entry's diagnostics are shown. A method made from a derive function's template for another
//! mod's type is checked in every program, and a mod with a diagnostic in such a method (or
//! in any made from a template) gets no entry: it is checked each time. What a check of the whole
//! program finds (the items, the effects, what is reached from the mods that are checked) is found
//! either way.
//!
//! A program checked whole with no errors is kept whole as well ([`moddil_sema::Kept`]: its
//! items, its effects, its diagnostics), under a key of all its mods: a later command on
//! the program as it is collects and checks nothing of it. The `PROGRAMS` states of the
//! same mods read last are kept.
//!
//! The mods a program's own depends on are kept as a program too
//! ([`moddil_sema::Kept::of_beneath`]), under a key of them: a program that changed is
//! collected on top of them, from its own mod's files.
//!
//! What a build of a program generated is kept the same way ([`made`], [`keep_made`]):
//! the objects, under the program whole, where its files are and how they were built.
//!
//! Processes that want the same mods checked at once take turns ([`turn`]), in the database too.
//!
//! Entries are in `checked/` of the per-user cache (`moddil_project::cache_dir`), in one
//! SQLite database a compiler (a compiler built again starts another), which the commands
//! that run at once read and write together. An entry not read for `KEPT_FOR` is removed,
//! and so is the database of a compiler that no command ran for as long.
//! `MODDIL_CACHE_CHECKED=off` reads and writes none.
//!
//! [`diagnostics`] is a project's check through it: what `moddil`'s commands, its cache process and
//! the language server show.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime};

use moddil_sema::{Checks, Code, Database, Diagnostic, FileId, ModId, Program, Severity};
use moddil_syntax::TextRange;
use sha2::{Digest, Sha256};

use turn::Turn;

mod turn;

/// How long an entry nothing read is kept, and a database no command opened.
const KEPT_FOR: Duration = Duration::from_secs(14 * 24 * 60 * 60);
/// How often a command that stores an entry looks for what to remove, and how often an
/// entry read is marked as read.
const PRUNED_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// How long a command waits for another that writes the database.
const BUSY_FOR: Duration = Duration::from_secs(5);

/// How many programs of the same mods are kept whole: the states of a project a developer
/// goes between (its worktrees, a change and its undoing), not each one it was ever in.
const PROGRAMS: u32 = 4;

/// Where the databases are, or `None` with the cache off.
fn dir() -> Option<PathBuf> {
    if moddil_env::CACHE_CHECKED.is("off") {
        return None;
    }
    Some(moddil_project::cache_dir().join("checked"))
}

fn now() -> i64 {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    since.map_or(0, |d| d.as_secs().cast_signed())
}

/// This compiler's database: the entries of the mods it checked (`mods`: a mod's key, what
/// was found, when it was last read), and what each mod was made of when it was last
/// checked whole (`seen`). Several commands read and write it at once.
struct Store(rusqlite::Connection);

impl Store {
    /// The database's file: named for the compiler.
    fn path(dir: &std::path::Path) -> PathBuf {
        let id = hex(Sha256::new().chain_update(compiler()));
        dir.join(format!("{}.db", &id[..16]))
    }

    /// The database, made if it is not there; `None` if it cannot be opened, and then
    /// nothing is read or kept.
    fn open(dir: &std::path::Path) -> Option<Store> {
        std::fs::create_dir_all(dir).ok()?;
        let db = rusqlite::Connection::open(Store::path(dir)).ok()?;
        db.busy_timeout(BUSY_FOR).ok()?;
        // Readers do not wait for a writer, and a command that is killed loses at most
        // what it was writing.
        Store::write_ahead(&db)?;
        db.pragma_update(None, "synchronous", "NORMAL").ok()?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS mods (
                 key TEXT PRIMARY KEY, name TEXT NOT NULL, found TEXT NOT NULL,
                 used INTEGER NOT NULL
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS seen (
                 id TEXT PRIMARY KEY, parts TEXT NOT NULL
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS programs (
                 key TEXT PRIMARY KEY, named TEXT NOT NULL, kept BLOB NOT NULL,
                 used INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS programs_named ON programs (named, used);
             CREATE TABLE IF NOT EXISTS made (
                 key TEXT PRIMARY KEY, named TEXT NOT NULL, parts BLOB NOT NULL,
                 used INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS made_named ON made (named, used);
             CREATE TABLE IF NOT EXISTS units (
                 key TEXT PRIMARY KEY, name TEXT NOT NULL, parts BLOB NOT NULL,
                 used INTEGER NOT NULL
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS checking (
                 key TEXT PRIMARY KEY, holder TEXT, until INTEGER NOT NULL
             ) WITHOUT ROWID;",
        )
        .ok()?;
        Some(Store(db))
    }

    /// Has the database keep a write-ahead log. SQLite does not wait for the others that open a
    /// new database at the same time, whatever its timeout, but fails: this tries again.
    fn write_ahead(db: &rusqlite::Connection) -> Option<()> {
        let until = Instant::now() + BUSY_FOR;
        loop {
            match db.pragma_update(None, "journal_mode", "WAL") {
                Ok(()) => return Some(()),
                Err(e)
                    if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy)
                        && Instant::now() < until =>
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => return None,
            }
        }
    }

    /// The entry under `key`, and whether it was last marked as read long enough ago to be
    /// marked again.
    fn entry(&self, key: &str) -> Option<(String, bool)> {
        let row = self
            .0
            .query_row("SELECT found, used FROM mods WHERE key = ?1", [key], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            });
        let (found, used) = row.ok()?;
        Some((found, now() - used > PRUNED_EVERY.as_secs().cast_signed()))
    }

    /// Marks the entries under `keys` as read now.
    fn used(&self, keys: &[&str]) {
        for key in keys {
            let _ = self
                .0
                .execute("UPDATE mods SET used = ?1 WHERE key = ?2", (now(), key));
        }
    }

    /// What was kept of the program under `key` ([`moddil_sema::Kept`]'s bytes), marked as
    /// read now.
    fn program(&self, key: &str) -> Option<Vec<u8>> {
        let row = self.0.query_row(
            "SELECT kept, used FROM programs WHERE key = ?1",
            [key],
            |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, i64>(1)?)),
        );
        let (kept, used) = row.ok()?;
        if now() - used > 60 {
            let _ = self
                .0
                .execute("UPDATE programs SET used = ?1 WHERE key = ?2", (now(), key));
        }
        Some(kept)
    }

    /// Whether a program is kept under `key`.
    fn has_program(&self, key: &str) -> bool {
        let row = self
            .0
            .query_row("SELECT 1 FROM programs WHERE key = ?1", [key], |_| Ok(()));
        row.is_ok()
    }

    /// Keeps `kept` of the program under `key`, one of those `named` names: with the
    /// [`PROGRAMS`] of them read last, the others going.
    fn keep_program(&mut self, key: &str, named: &str, kept: &[u8]) -> Option<()> {
        let tx = self.0.transaction().ok()?;
        tx.execute(
            "INSERT OR REPLACE INTO programs (key, named, kept, used) VALUES (?1, ?2, ?3, ?4)",
            (key, named, kept, now()),
        )
        .ok()?;
        tx.execute(
            "DELETE FROM programs WHERE named = ?1 AND key NOT IN (
                 SELECT key FROM programs WHERE named = ?1 ORDER BY used DESC, key LIMIT ?2
             )",
            (named, PROGRAMS),
        )
        .ok()?;
        tx.commit().ok()
    }

    /// What a build made under `key`, marked as read now.
    fn made(&self, key: &str) -> Option<Vec<u8>> {
        let row = self
            .0
            .query_row("SELECT parts, used FROM made WHERE key = ?1", [key], |r| {
                Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, i64>(1)?))
            });
        let (parts, used) = row.ok()?;
        if now() - used > 60 {
            let _ = self
                .0
                .execute("UPDATE made SET used = ?1 WHERE key = ?2", (now(), key));
        }
        Some(parts)
    }

    /// Keeps what a build made under `key`, one of those `named` names: with the
    /// [`PROGRAMS`] of them read last, the others going.
    fn keep_made(&mut self, key: &str, named: &str, parts: &[u8]) -> Option<()> {
        let tx = self.0.transaction().ok()?;
        tx.execute(
            "INSERT OR REPLACE INTO made (key, named, parts, used) VALUES (?1, ?2, ?3, ?4)",
            (key, named, parts, now()),
        )
        .ok()?;
        tx.execute(
            "DELETE FROM made WHERE named = ?1 AND key NOT IN (
                 SELECT key FROM made WHERE named = ?1 ORDER BY used DESC, key LIMIT ?2
             )",
            (named, PROGRAMS),
        )
        .ok()?;
        tx.commit().ok()
    }

    /// The code kept under `key`, a part of a program's ([`made_unit`]), marked as read now.
    fn unit(&self, key: &str) -> Option<Vec<u8>> {
        let row = self
            .0
            .query_row("SELECT parts, used FROM units WHERE key = ?1", [key], |r| {
                Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, i64>(1)?))
            });
        let (parts, used) = row.ok()?;
        if now() - used > PRUNED_EVERY.as_secs().cast_signed() {
            let _ = self
                .0
                .execute("UPDATE units SET used = ?1 WHERE key = ?2", (now(), key));
        }
        Some(parts)
    }

    /// Keeps `parts` under `key`, the part of a program's code that is of the mod `name`.
    fn keep_unit(&self, key: &str, name: &str, parts: &[u8]) -> Option<()> {
        self.0
            .execute(
                "INSERT OR REPLACE INTO units (key, name, parts, used) VALUES (?1, ?2, ?3, ?4)",
                (key, name, parts, now()),
            )
            .ok()
            .map(|_| ())
    }

    /// What the mod `id` names was made of when it was last checked whole.
    fn seen(&self, id: &str) -> Option<Parts> {
        let row = self
            .0
            .query_row("SELECT parts FROM seen WHERE id = ?1", [id], |r| {
                r.get::<_, String>(0)
            });
        serde_json::from_str(&row.ok()?).ok()
    }

    /// Keeps `entries`, each a mod's key, its name, what was found in it, what names it in
    /// `seen` and what it is made of: all of them or none.
    fn keep(&mut self, entries: &[(&str, &str, String, String, &Parts)]) -> Option<()> {
        let tx = self.0.transaction().ok()?;
        for (key, name, found, id, parts) in entries {
            tx.execute(
                "INSERT OR REPLACE INTO mods (key, name, found, used) VALUES (?1, ?2, ?3, ?4)",
                (key, name, found, now()),
            )
            .ok()?;
            let parts = serde_json::to_string(parts).ok()?;
            tx.execute(
                "INSERT OR REPLACE INTO seen (id, parts) VALUES (?1, ?2)",
                (id, parts),
            )
            .ok()?;
        }
        tx.commit().ok()
    }
}

/// This compiler, as a key knows it: its version and the file it runs from, by its size and
/// when it was written. A compiler built again checks again.
pub fn compiler() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(identity)
}

/// [`compiler`], as the file is now.
pub fn identity() -> String {
    let file = std::env::current_exe()
        .and_then(std::fs::metadata)
        .map(|m| {
            let at = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            format!("{}/{at}", m.len())
        })
        .unwrap_or_default();
    format!("{} {file}", env!("CARGO_PKG_VERSION"))
}

/// What a mod's key is made of, each part with its hash: this compiler, the mod's settings
/// (the target and its manifest's), each file by its module, each dependency by its name.
/// A part's first letter says which it is.
type Parts = Vec<(String, String)>;

fn hex(hash: Sha256) -> String {
    hash.finalize().iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// The key of each mod of `program`, by its index, and what it is made of.
fn keys(db: &Database, program: Program) -> Vec<(String, Parts)> {
    let mods = program.mods(db).len();
    let mut keys: Vec<Option<(String, Parts)>> = vec![None; mods];
    // A mod's key is made after those of the mods it depends on: the loader refuses a cycle,
    // and one met here anyway gets no key, so is checked.
    fn key(
        db: &Database,
        program: Program,
        m: usize,
        keys: &mut Vec<Option<(String, Parts)>>,
        open: &mut Vec<usize>,
    ) -> String {
        if let Some((k, _)) = &keys[m] {
            return k.clone();
        }
        if open.contains(&m) {
            return String::new();
        }
        open.push(m);
        let (mods, files) = (program.mods(db), program.files(db));
        let mut parts: Parts = Vec::new();
        let mut own = mods[m].clone();
        let deps = std::mem::take(&mut own.deps);
        let settings = Sha256::new().chain_update(format!("{:?}\n{own:?}", program.target(db)));
        parts.push(("s".to_string(), hex(settings)));
        for f in files.iter().filter(|f| f.mod_.index() == m) {
            let text = f.source.text(db);
            let hash = Sha256::new()
                .chain_update(format!("{} {:?}\0", f.exe, f.compiler_from))
                .chain_update(text.as_bytes());
            let module = match f.module.is_empty() {
                true => "its root module".to_string(),
                false => format!("module `{}`", f.module.join("::")),
            };
            parts.push((format!("f{module}"), hex(hash)));
        }
        for (name, dep) in deps {
            let k = key(db, program, dep.index(), keys, open);
            parts.push((format!("d{name}"), k));
        }
        open.pop();
        let mut hash = Sha256::new();
        for (part, of) in &parts {
            hash.update(format!("{part}\0{of}\0").as_bytes());
        }
        let k = hex(hash);
        keys[m] = Some((k.clone(), parts));
        k
    }
    for m in 0..mods {
        key(db, program, m, &mut keys, &mut Vec::new());
    }
    keys.into_iter().map(Option::unwrap_or_default).collect()
}

/// The key of the whole of `program`, whose mods have `keys`, and what names the programs of
/// the same mods: a program is its mods as they are and its files in their order.
fn whole(db: &Database, program: Program, keys: &[(String, Parts)]) -> (String, String) {
    let (mods, files) = (program.mods(db), program.files(db));
    let mut key = Sha256::new().chain_update(format!("{:?}\0", program.target(db)));
    let mut named = key.clone();
    for (m, (k, _)) in mods.iter().zip(keys) {
        key.update(format!("{}\0{k}\0", m.name).as_bytes());
        named.update(format!("{}\0", m.name).as_bytes());
    }
    for f in files {
        key.update(format!("{} {}\0", f.mod_, f.module.join("::")).as_bytes());
    }
    (hex(key), hex(named))
}

/// The key of `under`, the mods a program's own depends on as a program
/// ([`Program::under`]), and what names such programs of the same mods.
fn beneath_key(db: &Database, under: Program) -> (String, String) {
    let (key, named) = whole(db, under, &keys(db, under));
    (format!("{key}-beneath"), format!("{named}-beneath"))
}

/// Where what mod `m` was made of when it was last checked whole is recorded: a file for the
/// mod's name and target, beside the entries.
fn seen_at(db: &Database, program: Program, m: usize) -> String {
    let name = &program.mods(db)[m].name;
    let hash = Sha256::new().chain_update(format!("{name}\n{:?}", program.target(db)));
    format!("seen-{}", &hex(hash)[..16])
}

/// Why a mod made of `now` is checked, `before` being what it was made of when a mod of its
/// name was last checked.
fn why(before: Option<&Parts>, now: &Parts) -> String {
    let Some(before) = before else {
        return "not checked before by this compiler".to_string();
    };
    let differs = |kind: char| -> Vec<&str> {
        let of = |ps: &'_ Parts| -> Vec<(String, String)> {
            ps.iter()
                .filter(|p| p.0.starts_with(kind))
                .cloned()
                .collect()
        };
        let (b, n) = (of(before), of(now));
        let mut names: Vec<&str> = Vec::new();
        for (part, hash) in now.iter().filter(|p| p.0.starts_with(kind)) {
            if !b.iter().any(|(p, h)| p == part && h == hash) {
                names.push(&part[1..]);
            }
        }
        for (part, _) in before.iter().filter(|p| p.0.starts_with(kind)) {
            if !n.iter().any(|(p, _)| p == part) {
                names.push(&part[1..]);
            }
        }
        names
    };
    let one_of = |names: &[&str]| match names {
        [one] => (*one).to_string(),
        [one, rest @ ..] => format!("{one} and {} more", rest.len()),
        [] => String::new(),
    };
    let (files, deps) = (differs('f'), differs('d'));
    if !files.is_empty() {
        return format!("{} changed", one_of(&files));
    }
    if !differs('s').is_empty() {
        return "its settings or the target changed".to_string();
    }
    if !deps.is_empty() {
        return match deps[..] {
            [one] => format!("it depends on `{one}`, which changed"),
            _ => format!(
                "it depends on `{}` and {} more that changed",
                deps[0],
                deps.len() - 1
            ),
        };
    }
    "it had errors, or its entry was removed".to_string()
}

/// The files of mod `m`, by their indices in the program: an entry names a file by its place
/// among them.
fn files_of(db: &Database, program: Program, m: usize) -> Vec<FileId> {
    let files = program.files(db).iter().enumerate();
    files
        .filter(|(_, f)| f.mod_.index() == m)
        .map(|(i, _)| FileId::new(i))
        .collect()
}

fn range(v: &serde_json::Value) -> Option<TextRange> {
    Some(TextRange {
        start: u32::try_from(v.get(0)?.as_u64()?).ok()?,
        end: u32::try_from(v.get(1)?.as_u64()?).ok()?,
    })
}

/// An entry's diagnostics, in the files `files`; `None` if it is not one this compiler wrote.
fn read(text: &str, files: &[FileId]) -> Option<Vec<Diagnostic>> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let mut out = Vec::new();
    for d in v.as_array()? {
        let labels = d.get("labels")?.as_array()?;
        out.push(Diagnostic {
            code: Code::of(d.get("code")?.as_str()?)?,
            severity: match d.get("severity")?.as_str()? {
                "warning" => Severity::Warning,
                _ => return None,
            },
            range: range(d.get("range")?)?,
            message: d.get("message")?.as_str()?.to_string(),
            labels: labels
                .iter()
                .map(|l| Some((range(l.get(0)?)?, l.get(1)?.as_str()?.to_string())))
                .collect::<Option<_>>()?,
            file: *files.get(usize::try_from(d.get("file")?.as_u64()?).ok()?)?,
        });
    }
    Some(out)
}

fn written(ds: &[&Diagnostic], files: &[FileId]) -> String {
    let pair = |r: TextRange| serde_json::json!([r.start, r.end]);
    let all: Vec<serde_json::Value> = ds
        .iter()
        .map(|d| {
            serde_json::json!({
                "code": d.code.as_str(),
                "severity": "warning",
                "range": pair(d.range),
                "message": d.message,
                "labels": d.labels.iter().map(|(r, m)| serde_json::json!([pair(*r), m])).collect::<Vec<_>>(),
                "file": files.iter().position(|f| *f == d.file),
            })
        })
        .collect();
    serde_json::Value::Array(all).to_string()
}

/// What the cache knows of a program's mods: each one's key, and what was kept for those
/// that were checked before.
pub struct Mods {
    program: Program,
    keys: Vec<(String, Parts)>,
    /// For each mod, its entry's diagnostics if it has one.
    kept: Vec<Option<Vec<Diagnostic>>>,
    /// For each mod without one, why (with the cache on).
    whys: Vec<String>,
    /// The key of the program whole, and what names the programs of the same mods.
    whole: (String, String),
    /// What a check of this very program found, if it was kept: the program's items and
    /// effects are then the kept ones, and nothing of it is checked.
    found: Option<Vec<Diagnostic>>,
}

impl Mods {
    /// The mods of `program`, those the cache has an entry for trusted in it from here on.
    /// A program of one file is checked as it is: nothing of it would be found again.
    pub fn trusted(db: &mut Database, program: Program) -> Mods {
        let mods = program.mods(db).len();
        let dir = dir().filter(|_| program.files(db).len() > 1);
        let Some(dir) = dir else {
            if !program.trusted(db).is_empty() {
                program.trust(db, Vec::new());
            }
            if program.kept(db).is_some() {
                program.keep(db, None);
            }
            return Mods {
                program,
                keys: Vec::new(),
                kept: vec![None; mods],
                whys: Vec::new(),
                whole: Default::default(),
                found: None,
            };
        };
        let keys = keys(db, program);
        let store = Store::open(&dir);
        let whole = whole(db, program, &keys);
        // The program as it was checked before: the one the database holds already, or the
        // store's.
        let found = match program.kept(db) {
            Some(kept) if kept.name == whole.0 => Some(kept.found.clone()),
            before => {
                let kept = store.as_ref().and_then(|s| s.program(&whole.0));
                let kept = kept.and_then(|bytes| moddil_sema::Kept::read(&bytes));
                let kept = kept.filter(|k| k.name == whole.0);
                let found = kept.as_ref().map(|k| k.found.clone());
                if kept.is_some() || before.is_some() {
                    program.keep(db, kept.map(std::sync::Arc::new));
                }
                found
            }
        };
        // And the mods its own depends on, as they were collected before: a program that
        // changed is collected from that and the files of its own mod.
        if let Some(under) = program.under(db) {
            let (key, _) = beneath_key(db, under);
            let stored = || store.as_ref().and_then(|s| s.program(&key));
            let has = under.kept(db).as_ref().is_some_and(|k| k.name == key);
            let has_later = under.later(db).as_ref().is_some_and(|k| k.name == key);
            if found.is_none() && !has {
                // Collected on now: read at once.
                let kept = stored().and_then(|bytes| moddil_sema::Kept::read(&bytes));
                let kept = kept.filter(|k| k.name == key);
                if kept.is_some() || under.kept(db).is_some() {
                    under.keep(db, kept.map(std::sync::Arc::new));
                }
            } else if found.is_some() && !has && !has_later {
                // The program was found whole, and nothing is collected: what looks into
                // a body of those mods (code generated for it, a run on the interpreter)
                // reads them then, and would collect them from their files without.
                if under.kept(db).is_some() {
                    under.keep(db, None);
                }
                let later = stored().map(|b| moddil_sema::KeptLater::new(key.clone(), b));
                if later.is_some() || under.later(db).is_some() {
                    under.keep_later(db, later);
                }
            }
            // One of other mods is of no use.
            if under.later(db).as_ref().is_some_and(|k| k.name != key) {
                under.keep_later(db, None);
            }
        }
        let mut read_long_ago: Vec<&str> = Vec::new();
        let kept: Vec<Option<Vec<Diagnostic>>> = (0..mods)
            .map(|m| {
                let (found, long_ago) = store.as_ref()?.entry(&keys[m].0)?;
                let found = read(&found, &files_of(db, program, m))?;
                // Read now: kept longer.
                if long_ago {
                    read_long_ago.push(&keys[m].0);
                }
                Some(found)
            })
            .collect();
        if let Some(store) = &store {
            store.used(&read_long_ago);
        }
        let trusted: Vec<ModId> = (0..mods)
            .filter(|m| kept[*m].is_some())
            .map(ModId::new)
            .collect();
        if *program.trusted(db) != trusted {
            program.trust(db, trusted);
        }
        let whys = (0..mods)
            .map(|m| {
                if kept[m].is_some() {
                    return String::new();
                }
                let before = store
                    .as_ref()
                    .and_then(|s| s.seen(&seen_at(db, program, m)));
                why(before.as_ref(), &keys[m].1)
            })
            .collect();
        Mods {
            program,
            keys,
            kept,
            whys,
            whole,
            found,
        }
    }

    /// How many mods had an entry, and the names of those that were checked, each with
    /// why.
    pub fn counts(&self, db: &Database) -> (usize, Vec<String>) {
        let mods = self.program.mods(db);
        if self.found.is_some() {
            return (mods.len(), Vec::new());
        }
        let missed = (0..mods.len()).filter(|m| self.kept[*m].is_none());
        (
            self.kept.iter().flatten().count(),
            missed
                .map(|m| match self.whys.get(m) {
                    Some(why) => format!("{} ({why})", mods[m].name),
                    None => mods[m].name.clone(),
                })
                .collect(),
        )
    }

    /// The program's diagnostics, `found` being what checking it with its trusted mods
    /// found: with what was kept for those, in the order a check gives. If there are no
    /// errors, each mod that was checked gets its entry.
    pub fn settled(&self, db: &Database, mut found: Vec<Diagnostic>) -> Vec<Diagnostic> {
        if self.kept.iter().any(Option::is_some) {
            found = with_kept(found, self.kept.iter().flatten().flatten());
        }
        if self.keys.is_empty() || found.iter().any(|d| d.severity == Severity::Error) {
            return found;
        }
        let Some(dir) = dir() else { return found };
        let Some(mut store) = Store::open(&dir) else {
            return found;
        };
        let files = self.program.files(db);
        let mut entries = Vec::new();
        for (m, _) in self.kept.iter().enumerate().filter(|(_, k)| k.is_none()) {
            let own = files_of(db, self.program, m);
            let ds: Vec<&Diagnostic> = found
                .iter()
                .filter(|d| {
                    files
                        .get(d.file.index())
                        .is_some_and(|f| f.mod_.index() == m)
                })
                .collect();
            // What a template's method found may be of another mod's type.
            if ds.iter().any(|d| d.of_template()) {
                continue;
            }
            let (key, parts) = &self.keys[m];
            // With what it is made of, for a later check that finds it changed to say how.
            let id = seen_at(db, self.program, m);
            let name = self.program.mods(db)[m].name.as_str();
            entries.push((key.as_str(), name, written(&ds, &own), id, parts));
        }
        let kept = !entries.is_empty() && store.keep(&entries).is_some();
        // The program whole, for the next command on it as it is.
        let whole = moddil_sema::Kept::of(db, self.program, self.whole.0.clone(), found.clone());
        let whole = whole.bytes();
        let whole = whole.and_then(|b| store.keep_program(&self.whole.0, &self.whole.1, &b));
        // And the mods its own depends on, if it was collected on top of them.
        let mut named = String::new();
        let name = |under| {
            let (key, of) = beneath_key(db, under);
            named = of;
            key
        };
        if let Some((_, Some(beneath))) = moddil_sema::Kept::of_beneath(db, self.program, name)
            && let Some(bytes) = beneath.bytes()
        {
            store.keep_program(&beneath.name, &named, &bytes);
        }
        if kept || whole.is_some() {
            prune(&dir, &store);
        }
        found
    }
}

/// Removes this compiler's entries nothing read for [`KEPT_FOR`], and the databases of the
/// compilers no command ran for as long, and the built C code and the fetched sources nothing
/// reads any more ([`moddil_ffi::sweep`]): once in [`PRUNED_EVERY`], as a file in the
/// directory records.
fn prune(dir: &std::path::Path, store: &Store) {
    let now_at = SystemTime::now();
    let age = |t: SystemTime| now_at.duration_since(t).unwrap_or_default();
    let mark = dir.join("pruned");
    let last = std::fs::metadata(&mark).and_then(|m| m.modified());
    if last.is_ok_and(|t| age(t) < PRUNED_EVERY) {
        return;
    }
    let _ = std::fs::write(&mark, "");
    moddil_ffi::sweep(
        &moddil_project::cache_dir().join("c"),
        &moddil_project::sources_dir(),
    );
    let _ = store.0.execute(
        "DELETE FROM mods WHERE used < ?1",
        [now() - KEPT_FOR.as_secs().cast_signed()],
    );
    let _ = store.0.execute(
        "DELETE FROM programs WHERE used < ?1",
        [now() - KEPT_FOR.as_secs().cast_signed()],
    );
    let _ = store.0.execute(
        "DELETE FROM made WHERE used < ?1",
        [now() - KEPT_FOR.as_secs().cast_signed()],
    );
    let _ = store.0.execute(
        "DELETE FROM units WHERE used < ?1",
        [now() - KEPT_FOR.as_secs().cast_signed()],
    );
    turn::prune(store);
    // This compiler ran now, whatever its database's file says.
    let own = Store::path(dir);
    if let Ok(f) = std::fs::File::options().write(true).open(&own) {
        let _ = f.set_modified(now_at);
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| age(t) > KEPT_FOR);
        if old && e.file_name() != "pruned" && !e.path().starts_with(&own) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// What the cache holds.
#[derive(Default)]
pub struct Held {
    /// How many databases there are: a compiler each.
    pub compilers: usize,
    /// How long ago the oldest of them was written.
    pub oldest: Duration,
    /// The mods checked: how many entries, and their bytes.
    pub mods: (u64, u64),
    /// The programs kept whole, and the dependencies of programs: likewise.
    pub programs: (u64, u64),
    /// What builds, runs and tests made (objects, modules, what is read beside them, and
    /// the code of each mod a run or a test reached): likewise.
    pub made: (u64, u64),
    /// Each mod by its name: how many states of it were checked, and how many bytes what was
    /// found in them and its code are.
    pub by_mod: std::collections::BTreeMap<String, (u64, u64)>,
}

/// What the cache holds, in every compiler's database.
pub fn held() -> Held {
    let dir = moddil_project::cache_dir().join("checked");
    let mut held = Held::default();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return held;
    };
    for e in entries.flatten() {
        if e.path().extension().is_none_or(|x| x != "db") {
            continue;
        }
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY;
        let Ok(db) = rusqlite::Connection::open_with_flags(e.path(), flags) else {
            continue;
        };
        // A table's entries and their bytes: none for a database made before it had one.
        let of = |table: &str, bytes: &str| {
            let sql = format!("SELECT COUNT(*), COALESCE(SUM(LENGTH({bytes})), 0) FROM {table}");
            db.query_row(&sql, [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
                .map_or((0, 0), |(n, b)| (n.cast_unsigned(), b.cast_unsigned()))
        };
        for (sum, table, bytes) in [
            (&mut held.mods, "mods", "found"),
            (&mut held.programs, "programs", "kept"),
            (&mut held.made, "made", "parts"),
        ] {
            let (n, b) = of(table, bytes);
            *sum = (sum.0 + n, sum.1 + b);
        }
        let (n, b) = of("units", "parts");
        held.made = (held.made.0 + n, held.made.1 + b);
        for (table, bytes, states) in [("mods", "found", 1), ("units", "parts", 0)] {
            let sql =
                format!("SELECT name, COUNT(*), SUM(LENGTH({bytes})) FROM {table} GROUP BY name");
            // None of a database made before it had the names.
            let Ok(mut rows) = db.prepare(&sql) else {
                continue;
            };
            let rows = rows.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            });
            for (name, n, b) in rows.into_iter().flatten().flatten() {
                let of = held.by_mod.entry(name).or_default();
                *of = (of.0 + n.cast_unsigned() * states, of.1 + b.cast_unsigned());
            }
        }
        held.compilers += 1;
        let at = e.metadata().and_then(|m| m.modified());
        let age = at
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok());
        held.oldest = held.oldest.max(age.unwrap_or_default());
    }
    held
}

/// The key of what a build of `program` makes as `how` says (its options, what generates the
/// code), and what names the builds of the same mods made the same way: the program whole,
/// and where its files are, which a built program names when it traps.
fn made_key(db: &Database, program: Program, how: &str) -> (String, String) {
    let (key, named) = whole(db, program, &keys(db, program));
    let mut key = Sha256::new().chain_update(format!("{key}\0{how}\0"));
    for f in program.files(db) {
        key.update(format!("{}\0", f.source.path(db)).as_bytes());
    }
    let named = Sha256::new().chain_update(format!("{named}\0{how}"));
    (hex(key), hex(named))
}

/// Whether what a compiler made is kept: unless `MODDIL_CACHE_CHECKED` is `off`.
pub fn keeps() -> bool {
    dir().is_some()
}

/// The objects a build of `program` made before as `how` says, if they were kept
/// ([`keep_made`]): of this very program, by this compiler. The program is one that checked.
pub fn made(db: &Database, program: Program, how: &str) -> Option<Vec<Vec<u8>>> {
    let store = Store::open(&dir()?)?;
    parts_of(&store.made(&made_key(db, program, how).0)?)
}

/// The parts `bytes` hold, each after its length.
fn parts_of(bytes: &[u8]) -> Option<Vec<Vec<u8>>> {
    let (mut parts, mut rest) = (Vec::new(), bytes);
    while !rest.is_empty() {
        let (n, after) = rest.split_first_chunk::<8>()?;
        let n = usize::try_from(u64::from_le_bytes(*n)).ok()?;
        let (part, after) = after.split_at_checked(n)?;
        parts.push(part.to_vec());
        rest = after;
    }
    Some(parts)
}

/// `parts`, each after its length.
fn joined(parts: &[Vec<u8>]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(parts.iter().map(|p| p.len() + 8).sum());
    for p in parts {
        bytes.extend_from_slice(&(p.len() as u64).to_le_bytes());
        bytes.extend_from_slice(p);
    }
    bytes
}

/// The parts of programs' code this compiler kept under `keys` ([`keep_unit`]), each `None`
/// if it has none: a part is a mod's code, and its key is of all the code is made from, so
/// every program whose part is made from the same has the same.
pub fn made_units(keys: &[String]) -> Vec<Option<Vec<Vec<u8>>>> {
    let store = dir().and_then(|dir| Store::open(&dir));
    keys.iter()
        .map(|key| parts_of(&store.as_ref()?.unit(key)?))
        .collect()
}

/// What a build of `program` kept as `how` says ([`made`]: its one part), with the parts of
/// programs' code kept under the keys it names (`keys`, [`made_units`]: the one part of
/// each): all of them, or `None`. Read from the database opened once.
pub fn made_of_units(
    db: &Database,
    program: Program,
    how: &str,
    keys: &dyn Fn(&[u8]) -> Option<Vec<String>>,
) -> Option<(Vec<u8>, Vec<Vec<u8>>)> {
    let store = Store::open(&dir()?)?;
    let [whole] =
        <[Vec<u8>; 1]>::try_from(parts_of(&store.made(&made_key(db, program, how).0)?)?).ok()?;
    let units = (keys(&whole)?.iter())
        .map(|key| {
            let [unit] = <[Vec<u8>; 1]>::try_from(parts_of(&store.unit(key)?)?).ok()?;
            Some(unit)
        })
        .collect::<Option<Vec<_>>>()?;
    Some((whole, units))
}

/// Keeps `parts`, code of the mod `name`, under `key`, for [`made_units`].
pub fn keep_unit(key: &str, name: &str, parts: &[Vec<u8>]) {
    if let Some(store) = dir().and_then(|dir| Store::open(&dir)) {
        let _ = store.keep_unit(key, name, &joined(parts));
    }
}

/// Keeps the objects `parts` that a build of `program` made as `how` says, for [`made`].
pub fn keep_made(db: &Database, program: Program, how: &str, parts: &[Vec<u8>]) {
    let Some(dir) = dir() else { return };
    let Some(mut store) = Store::open(&dir) else {
        return;
    };
    let bytes = joined(parts);
    let (key, named) = made_key(db, program, how);
    if store.keep_made(&key, &named, &bytes).is_some() {
        prune(&dir, &store);
    }
}

/// The diagnostics of each setting of a project (`checks`), for one that trusts the cache for
/// its mods `theirs` and checks the rest itself each time: the conformance suite, whose tests
/// are of the compiler, and depend on the standard mods. `theirs` are not the project's own
/// mod (0), and depend on none of the others.
///
/// Those with no entry are checked first, as the program beneath the project's, so that
/// they have entries whatever errors the project has: by one process, while the others that
/// want them wait. An entry is made only if `sound` says of that program, beneath the one it
/// is given first, that what else is asked of it holds.
pub fn diagnostics_trusting(
    db: &mut Database,
    checks: &Checks,
    theirs: &[ModId],
    sound: impl Fn(&Database, Program, Program) -> bool,
) -> Vec<(Program, Vec<Diagnostic>)> {
    let programs = checks.programs().to_vec();
    let kept: Vec<Vec<Diagnostic>> = (programs.iter())
        .map(|p| trust_theirs(db, *p, theirs, &sound).unwrap_or_default())
        .collect();
    let db = &*db;
    let each = programs.into_iter().zip(kept);
    each.map(|(p, kept)| {
        let found = crate::diagnostics(db, p);
        (p, with_kept(found, kept.iter()))
    })
    .collect()
}

/// Has `program` trust its mods `theirs`, as [`diagnostics_trusting`] says: what was found in
/// them. `None` if it trusts none: with the cache off, or if they do not check.
fn trust_theirs(
    db: &mut Database,
    program: Program,
    theirs: &[ModId],
    sound: &impl Fn(&Database, Program, Program) -> bool,
) -> Option<Vec<Diagnostic>> {
    let under = program.under(db).filter(|_| !theirs.is_empty())?;
    let dir = dir()?;
    let mut store = Store::open(&dir)?;
    let keys = keys(db, program);
    let entries = |db: &Database, store: &Store| -> Option<Vec<Diagnostic>> {
        let mut all = Vec::new();
        let mut long_ago = Vec::new();
        for &m in theirs {
            let key = &keys[m.index()].0;
            let (found, old) = store.entry(key)?;
            all.extend(read(&found, &files_of(db, program, m.index()))?);
            if old {
                long_ago.push(key.as_str());
            }
        }
        store.used(&long_ago);
        Some(all)
    };
    // One process checks them, while the others wait for its entries. If they get none, the
    // others check them with the program, side by side. The turn is named for the mods,
    // whatever program depends on them.
    let mut of: Vec<&str> = theirs.iter().map(|m| keys[m.index()].0.as_str()).collect();
    of.sort_unstable();
    let of = hex(Sha256::new().chain_update(of.concat()));
    let found = match turn::wait(&dir, &store, &of, || entries(db, &store)) {
        Turn::Made(found) => found,
        Turn::Refused => return None,
        Turn::Ours(held) => {
            let found = crate::diagnostics(db, under);
            let refused = |d: &Diagnostic| d.severity == Severity::Error || d.of_template();
            if found.iter().any(refused) || !sound(db, program, under) {
                held.refuse();
                return None;
            }
            let mut made = Vec::new();
            let mut all = Vec::new();
            for &m in theirs {
                let (key, parts) = &keys[m.index()];
                let own = files_of(db, program, m.index());
                let ds: Vec<&Diagnostic> = found.iter().filter(|d| own.contains(&d.file)).collect();
                all.extend(ds.iter().map(|d| (*d).clone()));
                let name = program.mods(db)[m.index()].name.as_str();
                let id = seen_at(db, program, m.index());
                made.push((key.as_str(), name, written(&ds, &own), id, parts));
            }
            store.keep(&made)?;
            all
        }
    };
    // If all the program is collected on top of is theirs, as it was collected before.
    if program.mods(db).len() == theirs.len() + 1 && under.kept(db).is_none() {
        let (key, named) = beneath_key(db, under);
        let kept = store.program(&key);
        let kept = kept.and_then(|bytes| moddil_sema::Kept::read(&bytes));
        if let Some(kept) = kept.filter(|k| k.name == key) {
            under.keep(db, Some(std::sync::Arc::new(kept)));
        } else if let Some((_, Some(kept))) =
            moddil_sema::Kept::of_beneath(db, program, |_| key.clone())
            && let Some(bytes) = kept.bytes()
            && store.keep_program(&key, &named, &bytes).is_some()
        {
            prune(&dir, &store);
        }
    }
    program.trust(db, theirs.to_vec());
    Some(found)
}

/// Whether [`diagnostics`] of `checks` would check anything a process that keeps the project
/// checked could spare it (`moddil`'s cache process): not if each of its programs is kept
/// whole as it is now, nor if nothing of them is kept at all (the cache off, a program of one
/// file), since what that process found reaches a command only through the cache.
pub fn checks_anew(db: &Database, checks: &Checks) -> bool {
    let Some(store) = dir().and_then(|dir| Store::open(&dir)) else {
        return false;
    };
    let mut anew = false;
    for &p in checks.programs() {
        if p.files(db).len() <= 1 {
            return false;
        }
        anew |= !store.has_program(&whole(db, p, &keys(db, p)).0);
    }
    anew
}

/// What a check found, with what was kept of the mods it trusted, in the order a check gives.
fn with_kept<'a>(
    mut found: Vec<Diagnostic>,
    kept: impl Iterator<Item = &'a Diagnostic>,
) -> Vec<Diagnostic> {
    for d in kept {
        if !found.contains(d) {
            found.push(d.clone());
        }
    }
    moddil_sema::settle(&mut found);
    found
}

/// The diagnostics of every setting of a project (`checks`), and how many of its mods were
/// found in the cache with the names of those that were checked, each with why: a mod checked
/// before, as it is now, is not checked again.
pub fn diagnostics(db: &mut Database, checks: &Checks) -> (Vec<Diagnostic>, (usize, Vec<String>)) {
    let programs = checks.programs().to_vec();
    let mods: Vec<Mods> = programs.iter().map(|p| Mods::trusted(db, *p)).collect();
    let db = &*db;
    let all = checks.diagnostics(|p| {
        let of = programs.iter().position(|q| *q == p).map(|i| &mods[i]);
        // A program kept whole is not checked: what its check found is known.
        if let Some(found) = of.and_then(|m| m.found.clone()) {
            return found;
        }
        let found = crate::diagnostics(db, p);
        match of {
            Some(mods) => mods.settled(db, found),
            None => found,
        }
    });
    (all, mods[0].counts(db))
}
