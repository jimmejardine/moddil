//! The sites of a program as compiled: each check that can fail, each call, each `// =>`
//! observation, each `fail` and each step of an error's trace is numbered as it is lowered,
//! and the number is what the runtime is given. [`tables`] is the list as the data a built
//! program reports a trap from.

use moddil_cast::Fit;
use moddil_layout::Data;
use moddil_sema::{FileId, Ty};
use moddil_syntax::TextRange;

use crate::TrapClass;

/// What a site is.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum Site {
    /// A check: its class, the file and where, and the reason the trap is written with
    /// (`?! "reason"`, `unreachable("reason")`, `todo("reason")`), if it is.
    Trap(TrapClass, FileId, TextRange, Option<String>),
    /// A call: the file, where, and whether the code that makes it is tracked
    /// (`#[track_caller]`, the prelude's or derived code). Too deep a call traps here, and a
    /// trap in tracked code is reported at the innermost call untracked code makes.
    Call(FileId, TextRange, bool),
    /// A `// =>` observation: the file, the expression, and its type.
    Observe(FileId, TextRange, Ty),
    /// A `fail`: the file and where (the error of a run is reported at the last one).
    Fail(FileId, TextRange),
    /// A step of an error's trace (`err.trace.1`): the file, the `fail` or `?`, and the note
    /// written after the `?` if it is known when compiling (the runtime records the text).
    Trace(FileId, TextRange, Option<String>),
    /// A part of a failed `assert`'s condition: where the `assert` is, as its [`Site::Trap`]
    /// says, where the part is, its type if it was evaluated, and whether it is the first part.
    Part((FileId, TextRange), TextRange, Option<Ty>, bool),
    /// Where errors the runtime may keep are made (a suppressed one, a task's), and their set,
    /// by which one of them is shown from its id (`err.suppressed.1`). The code never gives its
    /// number.
    Kept(FileId, TextRange, Ty),
}

/// The tables a built program reports a trap from, for `sites` in `files` (each one's path
/// and text), exported under the names its entry reads them by: `moddil_site_count` (a
/// `u64`); `moddil_sites`, eight `u32`s a site (its kind: 0 a check, 1 a call, 2 an
/// observation, a part or kept errors, 3 a `fail`, 4 a trace's step; of a call, whether it is
/// tracked, and of a check, the length of what its reason adds to its class's text, which it
/// follows; its class's text, or a trace's note, and its file's path, each an offset and a length
/// in the strings; its line and column); and `moddil_strings`. Each is aligned to 8 and ends with
/// a 0.
pub fn tables<R>(sites: &[Site], files: &[(String, String)]) -> [Data<R>; 3] {
    let mut strings: Vec<u8> = Vec::new();
    let mut intern = |s: &str| -> (u32, u32) {
        let at = strings.len().fit::<u32>();
        strings.extend_from_slice(s.as_bytes());
        (at, s.len().fit::<u32>())
    };
    let mut table: Vec<u8> = Vec::new();
    for site in sites {
        let (kind, tracked, class, file, range) = match site {
            Site::Trap(class, file, range, _) => (0u32, false, class.to_string(), *file, *range),
            Site::Call(file, range, tracked) => (
                1,
                *tracked,
                TrapClass::StackOverflow.to_string(),
                *file,
                *range,
            ),
            Site::Observe(file, range, _)
            | Site::Part((file, _), range, ..)
            | Site::Kept(file, range, _) => (2, false, String::new(), *file, *range),
            Site::Fail(file, range) => (3, false, String::new(), *file, *range),
            // A trace's step: its note where a trap's class is.
            Site::Trace(file, range, note) => {
                (4, false, note.clone().unwrap_or_default(), *file, *range)
            }
        };
        let (path, text) = files
            .get(file.index())
            .map_or(("", ""), |(p, t)| (p.as_str(), t.as_str()));
        let (line, col) = moddil_syntax::line_col(text, range.start);
        let (co, cl) = intern(&class);
        // A written reason follows its class, where only a report of the trap reads on.
        let second = match site {
            Site::Trap(class, _, _, reason) => {
                let whole = class.with_reason(reason.as_deref());
                intern(&whole[cl as usize..]).1
            }
            _ => u32::from(tracked),
        };
        let (po, pl) = intern(path);
        for w in [kind, second, co, cl, po, pl, line, col] {
            table.extend_from_slice(&w.to_le_bytes());
        }
    }
    let count = (sites.len() as u64).to_le_bytes().to_vec();
    [
        ("moddil_site_count", count),
        ("moddil_sites", table),
        ("moddil_strings", strings),
    ]
    .map(|(name, mut bytes)| {
        bytes.push(0);
        Data::new(bytes, 8).named(name)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use moddil_layout::Init;

    /// A site is eight words: its kind, its class and path in the strings, its line and column.
    #[test]
    fn a_site_is_eight_words_and_its_texts_are_in_the_strings() {
        let files = [(
            "src/a.moddil".to_string(),
            "fn f() {\n    g();\n}\n".to_string(),
        )];
        let at = TextRange { start: 13, end: 16 };
        let sites = [
            Site::Trap(TrapClass::Overflow, FileId::new(0), at, None),
            Site::Call(FileId::new(0), at, true),
            Site::Trap(
                TrapClass::Unreachable,
                FileId::new(0),
                at,
                Some("never".to_string()),
            ),
        ];
        let [count, table, strings]: [Data<()>; 3] = tables(&sites, &files);
        let bytes = |d: &Data<()>| match d.init() {
            Init::Bytes(b) => b.clone(),
            Init::Zero(_) => panic!("bytes"),
        };
        assert_eq!(count.name(), Some("moddil_site_count"));
        assert_eq!(bytes(&count)[..8], 3u64.to_le_bytes());
        let words: Vec<u32> = (bytes(&table).as_chunks::<4>().0.iter())
            .map(|w| u32::from_le_bytes(*w))
            .collect();
        assert_eq!(words.len(), 24);
        let text = bytes(&strings);
        let of = |at: u32, n: u32| {
            String::from_utf8(text[at as usize..(at + n) as usize].to_vec()).expect("text")
        };
        // The check: its class, its path, and line 2, column 5.
        assert_eq!(words[..2], [0, 0]);
        assert_eq!(of(words[2], words[3]), TrapClass::Overflow.to_string());
        assert_eq!(of(words[4], words[5]), "src/a.moddil");
        assert_eq!(words[6..8], [2, 5]);
        // The call, tracked: too deep a call is a stack overflow.
        assert_eq!(words[8..10], [1, 1]);
        assert_eq!(
            of(words[10], words[11]),
            TrapClass::StackOverflow.to_string()
        );
        // The check with a reason: its class alone, and the reason after it.
        assert_eq!(words[16], 0);
        assert_eq!(of(words[18], words[19]), "unreachable");
        assert_eq!(of(words[18], words[19] + words[17]), "unreachable: never");
        // Each ends with a 0, for a reader of C strings.
        assert_eq!(text.last(), Some(&0));
    }
}
