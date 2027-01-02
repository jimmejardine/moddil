//! What a body requires of the types still being inferred: the traits they implement, what
//! their associated types are, and the dimensions of their units. Each is recorded where it is
//! met, and settled when enough is known: most once, where checking the body ends.

use moddil_syntax::TextRange;

use crate::traits::{Answer, Solver};
use crate::ty::{ClosureKind, TraitRef};
use crate::units::Dim;
use crate::{Code, Diagnostic, TraitId, Ty};

/// A bound a type must meet, found while checking.
pub(super) struct Obligation {
    pub(super) ty: Ty,
    pub(super) trait_ref: TraitRef,
    pub(super) range: TextRange,
}

/// What is required so far.
#[derive(Default)]
pub(super) struct Requirements {
    bounds: Vec<Obligation>,
    kinds: Vec<(Ty, TraitId, TextRange)>,
    captured: Vec<(Ty, TraitRef, TextRange)>,
    fixed: Vec<(Ty, Ty, TextRange)>,
    dims: Vec<(Ty, Dim, TextRange)>,
}

impl Requirements {
    /// `ty` implements `trait_ref`, which is the closure trait `closure`, if it is one. What a
    /// closure implements is known only once its captures are, so what may be asked of one is
    /// kept to be asked again: its kind ([`Requirements::take_kinds`]), and the traits it has by
    /// what it holds ([`Requirements::take_captured`]).
    pub(super) fn bound(
        &mut self,
        ty: Ty,
        trait_ref: TraitRef,
        range: TextRange,
        closure: Option<ClosureKind>,
    ) {
        match closure {
            Some(ClosureKind::Fn | ClosureKind::FnMut) => {
                self.kinds.push((ty.clone(), trait_ref.trait_, range));
            }
            Some(ClosureKind::FnOnce) => {}
            None => self.captured.push((ty.clone(), trait_ref.clone(), range)),
        }
        self.bounds.push(Obligation {
            ty,
            trait_ref,
            range,
        });
    }

    /// The associated type `assoc` is `t` (a bound's `Output = R`).
    pub(super) fn fix(&mut self, assoc: Ty, t: Ty, range: TextRange) {
        self.fixed.push((assoc, t, range));
    }

    /// The units `units`, given for a unit parameter, are of dimension `dim` (`unit.param.3`).
    pub(super) fn dimension(&mut self, units: Ty, dim: Dim, range: TextRange) {
        self.dims.push((units, dim, range));
    }

    /// The units required to be of a dimension, which are then required no more.
    pub(super) fn take_dimensions(&mut self) -> Vec<(Ty, Dim, TextRange)> {
        std::mem::take(&mut self.dims)
    }

    /// Whether a closure of a kind is required anywhere.
    pub(super) fn asks_kinds(&self) -> bool {
        !self.kinds.is_empty()
    }

    /// The closure traits required (`F: Fn(…)`), which are then required no more.
    pub(super) fn take_kinds(&mut self) -> Vec<(Ty, TraitId, TextRange)> {
        std::mem::take(&mut self.kinds)
    }

    /// Whether a type that one of the other traits is required of is one `of` picks.
    pub(super) fn asks_captured(&self, solver: &mut Solver, of: impl Fn(&Ty) -> bool) -> bool {
        (self.captured.iter()).any(|(t, _, _)| of(&solver.deep(t)))
    }

    /// The other traits required, which are then required no more: a closure is `Copy`, `Clone`
    /// or `Owned` by what it captures (`expr.closure.copy.1`, `alloc.owned.1`), and so has a
    /// trait an impl gives each type that is one.
    pub(super) fn take_captured(&mut self) -> Vec<(Ty, TraitRef, TextRange)> {
        std::mem::take(&mut self.captured)
    }

    /// The trait arguments of the first bound on `ty` (a variable) of a trait `pick` picks: what
    /// a closure passed for a type parameter is expected to take.
    pub(super) fn closure_args(
        &self,
        solver: &mut Solver,
        ty: &Ty,
        pick: impl Fn(TraitId) -> bool,
    ) -> Option<Ty> {
        if !matches!(ty, Ty::Infer(_)) {
            return None;
        }
        (self.bounds.iter())
            .find(|o| pick(o.trait_ref.trait_) && solver.norm(&o.ty) == *ty)
            .and_then(|o| o.trait_ref.args.first().cloned())
    }

    /// What the bounds on `ty` (a variable) say a closure given for it gives.
    pub(super) fn closure_output(&self, solver: &mut Solver, ty: &Ty) -> Option<Ty> {
        if !matches!(ty, Ty::Infer(_)) {
            return None;
        }
        (self.fixed.iter().rev())
            .find(|(a, _, _)| {
                matches!(a, Ty::Assoc(x)
                    if x.name.as_ref() == "Output" && solver.norm(&x.self_ty) == *ty)
            })
            .map(|(_, t, _)| t.clone())
    }

    /// Solves what can be solved, until nothing changes: the errors for bounds that do not
    /// hold, and the bounds still ambiguous.
    pub(super) fn solve(&mut self, solver: &mut Solver) -> (Vec<Diagnostic>, Vec<Obligation>) {
        let mut errors = Vec::new();
        let mut pending = std::mem::take(&mut self.bounds);
        loop {
            let before = pending.len();
            let mut still = Vec::new();
            for o in pending {
                let ty = solver.deep(&o.ty);
                let tr = o.trait_ref.map(&mut |t| solver.deep(t));
                match solver.implements(&ty, &tr) {
                    Answer::Yes(_) => {}
                    Answer::No => {
                        if !ty.has_error() {
                            let why = match solver.why_not_inherited(&ty, &tr) {
                                Some(why) => format!(" ({why})"),
                                None => String::new(),
                            };
                            errors.push(Diagnostic::error(
                                Code::E0402,
                                o.range,
                                format!(
                                    "`{}` does not implement `{tr}`{why}",
                                    solver.tree.named(&ty)
                                ),
                            ));
                        }
                    }
                    Answer::Maybe => still.push(o),
                }
            }
            pending = still;
            if pending.len() == before || pending.is_empty() {
                break;
            }
        }
        (errors, pending)
    }

    /// Settles the bounds' fixed associated types (`F: FnOnce<…, Output = R>` makes the
    /// closure's result `R`) once their types are known.
    pub(super) fn settle_fixed(&mut self, solver: &mut Solver) -> Vec<Diagnostic> {
        let mut errors = Vec::new();
        let eqs = std::mem::take(&mut self.fixed);
        let mut keep = Vec::new();
        for (a, b, range) in eqs {
            let n = solver.norm(&a);
            if let Ty::Assoc(x) = &n
                && matches!(solver.norm(&x.self_ty), Ty::Infer(_))
            {
                keep.push((a, b, range));
                continue;
            }
            // A closure's errors fit a bound that names them when each is among them
            // (`expr.closure.effects.2`); an effect variable takes them as they are.
            if matches!(&a, Ty::Assoc(x) if x.name.as_ref() == "Fails") {
                let b = solver.deep(&b);
                let n = solver.deep(&n);
                if !b.any(&|t| matches!(t, Ty::Infer(_))) {
                    let allowed = b.members();
                    let extra: Vec<String> = n
                        .members()
                        .iter()
                        .filter(|m| !allowed.contains(m) && !m.has_error())
                        .map(|m| format!("`{}`", solver.deep(m)))
                        .collect();
                    if !extra.is_empty() {
                        let most = if b == Ty::Never {
                            "it cannot fail".to_string()
                        } else {
                            format!("it fails with `{}` at most", solver.deep(&b))
                        };
                        errors.push(Diagnostic::error(
                            Code::E0502,
                            range,
                            format!(
                                "this closure can fail with {}, which its bound's effects do not \
                                 list: {most}",
                                extra.join(", ")
                            ),
                        ));
                    }
                    continue;
                }
            }
            if !solver.unify(&n, &b) {
                let (n, b) = (solver.deep(&n), solver.deep(&b));
                errors.push(Diagnostic::error(
                    Code::E0201,
                    range,
                    format!("expected `{b}`, as the bound says, found `{n}`"),
                ));
            }
        }
        self.fixed.extend(keep);
        errors
    }
}
