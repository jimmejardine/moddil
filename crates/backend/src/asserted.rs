//! What a failed `assert` shows: the parts of its condition, each with its value, which the code
//! gives one at a time as it fails, before its trap.

use std::collections::HashMap;

use moddil_mir::Site;
use moddil_rt::Trapped;
use moddil_sema::FileId;
use moddil_syntax::TextRange;

/// A part of an `assert`'s condition, with its value if it was evaluated.
type Part = (TextRange, Option<String>);

/// The `assert` that failed last in each task, with its parts. Most are of traps an isolated
/// scope took: the one that ended the run is asked for with [`Asserted::take`].
#[derive(Debug, Default)]
pub struct Asserted {
    /// By the task's number: where the `assert` is, and its parts.
    last: HashMap<usize, ((FileId, TextRange), Vec<Part>)>,
}

impl Asserted {
    /// Task `task` gives a part of the `assert` at `of`, its `first` or another, which is at
    /// `range` and has the value `text`.
    pub fn part(
        &mut self,
        task: usize,
        of: (FileId, TextRange),
        first: bool,
        range: TextRange,
        text: Option<String>,
    ) {
        let (at, parts) = self.last.entry(task).or_insert_with(|| (of, Vec::new()));
        if first || *at != of {
            *at = of;
            parts.clear();
        }
        parts.push((range, text));
    }

    /// The parts to show with trap `t`, which ended the run: those of the `assert` it is of, if
    /// it is one's and is reported there (not in its caller). Any other trap shows none, though
    /// an `assert` failed in its task before it.
    pub fn take(&mut self, sites: &[Site], t: &Trapped) -> Vec<Part> {
        let Some(Site::Trap(_, file, range, _)) = sites.get(t.site as usize) else {
            return Vec::new();
        };
        match self.last.remove(&t.task) {
            Some((of, parts)) if !t.tracked && of == (*file, *range) => parts,
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use moddil_mir::TrapClass;

    fn at(start: u32) -> (FileId, TextRange) {
        (
            FileId::new(0),
            TextRange {
                start,
                end: start + 5,
            },
        )
    }

    fn trap(site: u32, task: usize) -> Trapped {
        Trapped {
            site,
            task,
            tracked: false,
            stack: Vec::new(),
            note: None,
        }
    }

    fn sites() -> [Site; 2] {
        [10, 20].map(|k| Site::Trap(TrapClass::Assertion, at(k).0, at(k).1, None))
    }

    #[test]
    fn a_trap_shows_its_own_assert_s_parts_alone() {
        let mut a = Asserted::default();
        let value = Some("1".to_string());
        a.part(1, at(10), true, at(11).1, value.clone());
        a.part(1, at(10), false, at(12).1, None);
        // Another trap of the task, after the first was contained.
        assert_eq!(a.take(&sites(), &trap(1, 1)), []);
        a.part(1, at(10), true, at(11).1, value.clone());
        a.part(1, at(10), false, at(12).1, None);
        let parts = [(at(11).1, value), (at(12).1, None)];
        assert_eq!(a.take(&sites(), &trap(0, 1)), parts);
    }

    #[test]
    fn a_task_s_parts_are_not_another_s() {
        let mut a = Asserted::default();
        for (task, v) in [(1, "1"), (2, "2")] {
            a.part(task, at(10), true, at(11).1, Some(v.to_string()));
        }
        a.part(1, at(10), false, at(12).1, None);
        assert_eq!(
            a.take(&sites(), &trap(0, 2)),
            [(at(11).1, Some("2".into()))]
        );
        assert_eq!(a.take(&sites(), &trap(0, 1)).len(), 2);
    }
}
