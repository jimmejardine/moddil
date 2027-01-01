//! What a C compiler reads to compile a source, for the key of what it makes: the source and
//! each file it includes that is in the mod or in its include directories, followed from one
//! to the next. The system's own headers are the compiler's.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::build::{Fetched, Key, place};

/// Adds to `key` what compiling `sources` reads, with the headers in the directories
/// `include`. Every `#include` is followed, whatever `#if` it is under, so the key may hold
/// more than is read, and not less. Where one is a macro (`#include CONFIG_H`), what it names
/// is not known: the key then has where the files are, and the headers the directories hold.
///
/// # Errors
///
/// A source that cannot be read.
pub(crate) fn add(
    key: &mut Key,
    sources: &[PathBuf],
    include: &[PathBuf],
    fetched: &mut Fetched<'_>,
) -> Result<(), String> {
    let of_mod = include.iter().any(|d| fetched.inside(d).is_none());
    let mut read = Reads {
        key,
        include,
        fetched,
        of_mod,
        seen: HashMap::new(),
        computed: false,
    };
    for s in sources {
        let text = std::fs::read(s).map_err(|e| format!("reading {}: {e}", s.display()))?;
        let name = s.file_name().unwrap_or_default().to_string_lossy();
        read.key.add(name.as_bytes());
        read.file(s, Some(text));
    }
    if read.computed {
        for p in sources.iter().chain(include) {
            read.key.add(place(p).to_string_lossy().as_bytes());
        }
        for d in include {
            let found = std::fs::read_dir(d).into_iter().flatten().flatten();
            let mut headers: Vec<PathBuf> = found
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "h"))
                .collect();
            headers.sort();
            for h in headers {
                read.key.add(std::fs::read(h).unwrap_or_default());
            }
        }
    }
    Ok(())
}

struct Reads<'a, 'f> {
    key: &'a mut Key,
    include: &'a [PathBuf],
    fetched: &'a mut Fetched<'f>,
    /// An include directory is not a fetched source's: what a fetched file includes may be
    /// the mod's (a `config.h` of its own).
    of_mod: bool,
    /// The files read, each by its number.
    seen: HashMap<PathBuf, usize>,
    /// An `#include` names a macro.
    computed: bool,
}

impl Reads<'_, '_> {
    /// Adds the file at `p` (its `text`, if it was read) and what it includes.
    fn file(&mut self, p: &Path, text: Option<Vec<u8>>) {
        let n = self.seen.len();
        let first = *self.seen.entry(place(p)).or_insert(n);
        if first != n {
            self.key.add("again");
            self.key.add(first.to_le_bytes());
            return;
        }
        let inside = self.fetched.inside(p);
        if let Some(inside) = &inside {
            self.key.add(inside);
            if !self.of_mod {
                return;
            }
        }
        let text = text.unwrap_or_else(|| std::fs::read(p).unwrap_or_default());
        if inside.is_none() {
            self.key.add(&text);
        }
        for line in text.split(|b| *b == b'\n') {
            let Some(included) = included(line) else {
                continue;
            };
            let Some((name, quoted, every)) = included else {
                self.computed = true;
                continue;
            };
            let beside = p.parent().filter(|_| quoted);
            let mut found = beside
                .into_iter()
                .chain(self.include.iter().map(PathBuf::as_path))
                .map(|d| d.join(&name))
                .filter(|p| p.is_file())
                .collect::<Vec<_>>();
            if !every {
                found.truncate(1);
            }
            // How many, so that one that is not there is not one that is.
            self.key.add(found.len().to_le_bytes());
            for f in found {
                self.file(&f, None);
            }
        }
    }
}

/// What `line` includes, if it does: the name, whether it is quoted, so looked for beside the
/// file first, and whether any file of the name may be meant, not the first (`include_next`);
/// `Some(None)` if it is not a name but a macro.
#[allow(clippy::type_complexity)]
fn included(line: &[u8]) -> Option<Option<(String, bool, bool)>> {
    let line = line.trim_ascii_start().strip_prefix(b"#")?;
    let line = String::from_utf8_lossy(line.trim_ascii_start());
    let end = line
        .find(|c: char| !c.is_ascii_alphabetic() && c != '_')
        .unwrap_or(line.len());
    let (word, rest) = line.split_at(end);
    if !matches!(word, "include" | "include_next" | "import" | "embed") {
        return None;
    }
    let named = |open: char, close: char| {
        let (name, _) = rest.trim_start().strip_prefix(open)?.split_once(close)?;
        Some(name.to_string())
    };
    let every = word == "include_next";
    Some(match (named('"', '"'), named('<', '>')) {
        (Some(name), _) => Some((name, true, every)),
        (None, Some(name)) => Some((name, false, every)),
        (None, None) => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The key of `a.c` in `mod`, with the headers in its `inc`, and in `fetched`'s archive.
    fn key(of: &Path, fetched: &Path) -> Key {
        let mut key = Key::new("test");
        let include = [of.join("inc"), fetched.join("5a/lib/include")];
        let mut fetched = Fetched::new(Some(fetched));
        add(&mut key, &[of.join("a.c")], &include, &mut fetched).expect("read");
        key
    }

    #[test]
    fn a_key_is_of_what_is_read_not_of_where_it_is() {
        let root = moddil_test_support::fresh_dir(
            std::env::temp_dir().join(format!("moddil-includes-{}", std::process::id())),
        );
        let write = |at: &str, text: &str| {
            let p = root.join(at);
            std::fs::create_dir_all(p.parent().expect("in a directory")).expect("made");
            std::fs::write(p, text).expect("written");
        };
        for m in ["one", "two"] {
            write(
                &format!("{m}/a.c"),
                "#include <stdio.h>\n  # include \"beside.h\"\n#include <lib.h>\nint a;\n",
            );
            write(&format!("{m}/beside.h"), "#include \"deep/er.h\"\n");
            write(&format!("{m}/inc/deep/er.h"), "#include \"../loop.h\"\n");
            write(&format!("{m}/inc/loop.h"), "#include \"deep/er.h\"\n");
            write(&format!("{m}/inc/unread.h"), m);
            write(
                &format!("{m}-src/5a/lib/include/lib.h"),
                "#include <cfg.h>\n",
            );
        }
        let of = |m: &str| key(&root.join(m), &root.join(format!("{m}-src")));
        assert_eq!(of("one"), of("two"));
        // Each file that is read changes it: beside the source, below an include directory,
        // and one of the mod's that a fetched header includes.
        let mut last = of("one");
        for (at, text) in [
            ("one/beside.h", "#include \"deep/er.h\"\n#define B\n"),
            ("one/inc/deep/er.h", "#include \"../loop.h\"\n#define D\n"),
            ("one/inc/cfg.h", "#define C\n"),
        ] {
            write(at, text);
            let now = of("one");
            assert_ne!(now, last, "{at}");
            last = now;
        }
        write("one/inc/unread.h", "changed");
        assert_eq!(of("one"), last);
        // A macro's file is not known: where the mod is counts, and so does each header.
        for m in ["one", "two"] {
            write(&format!("{m}/a.c"), "#include CONFIG_H\n");
            write(&format!("{m}/inc/unread.h"), "same");
        }
        let macros = of("two");
        assert_ne!(of("one"), macros);
        write("two/inc/unread.h", "changed");
        assert_ne!(of("two"), macros);
        let _ = std::fs::remove_dir_all(root);
    }
}
