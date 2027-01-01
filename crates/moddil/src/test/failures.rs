//! The values that broke a property, kept beside the project and tried first in later runs
//! (`test.property.6`).
//!
//! What is kept of a value is what it was drawn with, the seed and the size `prop` made its
//! generator with: so it is made again whatever its type, and no value needs reading back.
//! `prop` says them at the end of the line its failing property writes to the log.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::program::Checked;

/// What the file starts with.
const HEAD: &str = "\
# Values that broke a property: `moddil test` tries them first. Keep this file with the
# project. Each line is the value's draw (its seed and its size) and the property's name, and
# then what was found.
";

/// The file for the program at `path`: a mod's `moddil.failures`, beside its manifest, or a
/// file's own (`x.moddil`'s is `x.failures`).
fn file(path: &Path) -> PathBuf {
    if path.is_dir() {
        path.join("moddil.failures")
    } else {
        path.with_extension("failures")
    }
}

/// A draw of property `name` in the line `line`, if it is one of its.
fn draw(line: &str, name: &str) -> Option<(i64, i64)> {
    let mut parts = line.trim_end().splitn(3, ' ');
    let (seed, size) = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
    let rest = parts.next()?.strip_prefix(&format!("{name:?}"))?;
    (rest.is_empty() || rest.starts_with("  # ")).then_some((seed, size))
}

/// What `prop` makes of a property's name (`prop::kept`).
fn number(name: &str) -> i64 {
    name.bytes()
        .fold(7, |id, b| (id * 131 + i64::from(b)) % 2_147_483_647)
}

/// What the run's properties are told (`__test_setting`): how many values each is to hold for,
/// or 0, and the draws kept for them, three numbers each.
pub(crate) fn settings(checked: &Checked, path: &Path, cases: i64) -> &'static [i64] {
    let kept = std::fs::read_to_string(file(path)).unwrap_or_default();
    let items = checked.items();
    let mut names: Vec<&str> = checked
        .tests()
        .into_iter()
        .map(|i| &items.tests[i as usize])
        .filter(|t| t.property)
        .map(|t| t.name.as_str())
        .collect();
    names.sort_unstable();
    names.dedup();
    let mut out = vec![cases];
    for line in kept.lines() {
        for name in &names {
            if let Some((seed, size)) = draw(line, name) {
                // One more than it is: a 0 ends them.
                out.extend([number(name) + 1, seed, size]);
            }
        }
    }
    // For as long as the command runs.
    Box::leak(out.into_boxed_slice())
}

/// What a failing property's log says of its value: its draw, and what was found.
fn found<'a>(name: &str, said: &'a str) -> Option<(i64, i64, &'a str)> {
    let start = format!("property {name:?} does not hold for ");
    let said = &said[said.find(&start)? + start.len()..];
    let (what, rest) = said.rsplit_once("drawn with seed ")?;
    let (seed, rest) = rest.split_once(", size ")?;
    let (size, _) = rest.split_once(')')?;
    let what = what.rsplit_once(" (").map_or(what, |(what, _)| what);
    Some((seed.parse().ok()?, size.parse().ok()?, what))
}

/// Keeps the draws of the properties that failed, `broken`, each by its name and what it wrote
/// to standard error, and gives the line that says so, if there is a new one.
pub(super) fn keep<'a>(
    path: &Path,
    broken: impl Iterator<Item = (&'a str, &'a [u8])>,
) -> Option<String> {
    let at = file(path);
    let kept = std::fs::read_to_string(&at).unwrap_or_default();
    let mut new = String::new();
    for (name, said) in broken {
        let said = String::from_utf8_lossy(said);
        let Some((seed, size, what)) = found(name, &said) else {
            continue;
        };
        if kept.lines().any(|l| draw(l, name) == Some((seed, size))) {
            continue;
        }
        // On one line, and not without end.
        let what: String = (what.chars())
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(200)
            .collect();
        new.push_str(&format!("{seed} {size} {name:?}  # {what}\n"));
    }
    if new.is_empty() {
        return None;
    }
    let n = new.lines().count();
    let head = if kept.is_empty() { HEAD } else { "" };
    let gap = if kept.is_empty() || kept.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let wrote = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&at)
        .and_then(|mut f| f.write_all(format!("{gap}{head}{new}").as_bytes()));
    let values = if n == 1 { "value" } else { "values" };
    Some(match wrote {
        Ok(()) => format!("{n} failing {values} kept in {}", at.display()),
        Err(e) => format!("{n} failing {values} not kept: {}: {e}", at.display()),
    })
}

#[cfg(test)]
mod tests {
    use super::{draw, found};

    #[test]
    fn a_draw_is_read_back() {
        let said = "ERROR property \"a \\\"b\\\"\" does not hold for \"(drawn)\": trap (3 \
                    held before it, made smaller 2 times, drawn with seed 12, size 7)\n";
        let name = "a \"b\"";
        assert_eq!(found(name, said), Some((12, 7, "\"(drawn)\": trap")));
        let line = format!("12 7 {name:?}  # what");
        assert_eq!(draw(&line, name), Some((12, 7)));
        assert_eq!(draw(&line, "a"), None);
        assert_eq!(draw("# a comment", name), None);
    }
}
