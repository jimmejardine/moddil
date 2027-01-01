//! The closure bounds of the calls checked so far (`F: Fn(&S) -> &T with suspend`): what each
//! says of the type it is on, for the closure that is checked as that type.

use crate::traits::Solver;
use crate::{Control, Seen, Ty};

/// What the calls' closure bounds say of the types they are on.
#[derive(Default)]
pub(super) struct ClosureBounds {
    /// The control effects bounds list (`expr.closure.control.1`).
    control: Vec<(Ty, Control)>,
    /// What bounds declare of the closure's parameters, and whether each is `FnOnce`.
    seen: Vec<(Ty, Vec<Seen>, bool)>,
}

impl ClosureBounds {
    /// A bound on `ty` lists the control effects `control`, which its closure may then have.
    pub(super) fn lists(&mut self, ty: Ty, control: Control) {
        self.control.push((ty, control));
    }

    /// A bound on `ty` declares `seen` of its closure's parameters. `once` is whether it is
    /// `FnOnce`: one that is `Fn` or `FnMut` too may call the closure again (`view.borrow.7`).
    pub(super) fn declares(&mut self, ty: Ty, seen: Vec<Seen>, once: bool) {
        self.seen.push((ty, seen, once));
    }

    /// The control effects the bounds on `ty` list, if any.
    pub(super) fn control_of(&self, ty: &Ty, solver: &mut Solver<'_>) -> Option<Control> {
        let t = solver.norm(ty);
        let found = (self.control.iter())
            .filter(|(x, _)| solver.norm(x) == t)
            .fold(0, |c, (_, more)| c | more);
        (found != 0).then_some(found)
    }

    /// What the bounds on `ty` declare of a closure of `n` parameters, and whether all of them
    /// are `FnOnce`. Each bound says a part: `Fn(&S) -> &T` is one for the parameters and one,
    /// `FnOnce`'s, for the result.
    pub(super) fn seen_of(
        &self,
        ty: &Ty,
        n: usize,
        solver: &mut Solver<'_>,
    ) -> Option<(Vec<Seen>, bool)> {
        let t = solver.norm(ty);
        let of: Vec<_> = (self.seen.iter())
            .filter(|(x, ..)| solver.norm(x) == t)
            .collect();
        let once = of.iter().all(|(.., once)| *once);
        (of.iter().find(|(_, seen, _)| seen.len() == n)).map(|(_, seen, _)| (seen.clone(), once))
    }
}
