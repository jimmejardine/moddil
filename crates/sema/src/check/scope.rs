//! What is around the code being checked, for the effects it needs (`effects.md`): the handlers
//! installed, the closures it is in, and the function's own effects. Each call records here what
//! it needs, and once the body's types are known each need is met from what was around its call.

use std::collections::HashMap;

use moddil_syntax::TextRange;

use super::needs::{Evidence, Mode};
use crate::hir::ExprId;
use crate::{Control, Ty};

/// The effects around what is being checked, and the needs of the calls checked so far.
pub(super) struct EffectScope {
    /// How the body's needs are met.
    mode: Mode,
    /// The function's own effects, in order.
    own: Vec<Ty>,
    /// The function's own control effects.
    own_control: Control,
    /// The `with` expressions around what is being checked, innermost last, with the effects
    /// each installs.
    installs: Vec<(ExprId, Vec<Ty>)>,
    /// The closures whose bodies are being checked, innermost last.
    closures: Vec<Around>,
    /// The needs of the calls checked so far.
    needs: Vec<Need>,
    /// Each call's control effects that are the function's to have, with where it is.
    control: Vec<(Control, TextRange)>,
    /// Those of `control` that are of a closure's calls, by the closure: one bound to a local and
    /// boxed later takes them with it ([`EffectScope::boxed`]).
    closure_control: HashMap<u32, Vec<(Control, TextRange)>>,
    /// Each `with Runtime = …` (`task.runtime.1`): where, and whether a `with` is around it.
    runtimes: Vec<(TextRange, bool)>,
}

/// A closure whose body is being checked.
struct Around {
    /// The closure, by the index of its expression.
    closure: u32,
    /// For one whose type or bound says which control effects its calls may have (a stored
    /// closure, `expr.closure.stored.1`, or one passed for a bound that lists some,
    /// `expr.closure.control.1`): those, and how many handlers are installed around it.
    lists: Option<(Control, usize)>,
}

/// A call's needs, recorded until the body's types are known.
pub(super) struct Need {
    /// The call.
    pub call: ExprId,
    /// The effects it needs.
    pub effects: Vec<Ty>,
    /// Where it is.
    pub range: TextRange,
    /// The handlers installed around the call, innermost last: the `with`, the handler's index
    /// and its effect.
    installs: Vec<(ExprId, usize, Ty)>,
    /// Inside a closure whose type lists its control: how many of `installs` are around the
    /// closure rather than in it.
    around: Option<usize>,
}

/// How a need is met: by what, and the effects of the handlers installed between it and the call
/// where that matters (none for a handler in the stored closure that the call is in).
pub(super) struct Met<'a> {
    pub by: Evidence,
    pub inside: &'a [(ExprId, usize, Ty)],
}

impl EffectScope {
    /// The scope of a body whose function's own effects are `own` and `own_control`.
    pub(super) fn new(mode: Mode, own: Vec<Ty>, own_control: Control) -> EffectScope {
        EffectScope {
            mode,
            own,
            own_control,
            installs: Vec::new(),
            closures: Vec::new(),
            needs: Vec::new(),
            control: Vec::new(),
            closure_control: HashMap::new(),
            runtimes: Vec::new(),
        }
    }

    /// How the needs nothing in the body meets are met.
    pub(super) fn mode(&self) -> Mode {
        self.mode
    }

    /// The function's own effect `i`, if it has so many.
    pub(super) fn own_effect(&self, i: usize) -> Option<&Ty> {
        self.own.get(i)
    }

    /// Goes into the body of `closure`, whose type or bound lists the control effects `lists`, if
    /// it is the one to say.
    pub(super) fn enter_closure(&mut self, closure: u32, lists: Option<Control>) {
        let depth = self.installs.iter().map(|(_, fx)| fx.len()).sum();
        self.closures.push(Around {
            closure,
            lists: lists.map(|c| (c, depth)),
        });
    }

    /// Leaves the closure entered last.
    pub(super) fn leave_closure(&mut self) {
        self.closures.pop();
    }

    /// Goes into the body of `with`, which installs handlers for `effects`.
    pub(super) fn install(&mut self, with: ExprId, effects: Vec<Ty>) {
        self.installs.push((with, effects));
    }

    /// Leaves the `with` entered last.
    pub(super) fn uninstall(&mut self) {
        self.installs.pop();
    }

    /// Records that a handler at `range` of the `with` about to be entered is a runtime.
    pub(super) fn runtime(&mut self, range: TextRange) {
        self.runtimes.push((range, !self.installs.is_empty()));
    }

    /// The runtimes installed, each with whether a `with` is around it.
    pub(super) fn take_runtimes(&mut self) -> Vec<(TextRange, bool)> {
        std::mem::take(&mut self.runtimes)
    }

    /// Records that the call `call` at `range` has the control effects `control` and the needs
    /// `effects`. Gives the control effects that the closure it is in should list and does not.
    pub(super) fn call(
        &mut self,
        call: ExprId,
        control: Control,
        effects: Vec<Ty>,
        range: TextRange,
    ) -> Control {
        let lists = self.closures.iter().rev().find_map(|c| c.lists);
        let mut missing = 0;
        if control != 0 {
            match lists {
                Some((listed, _)) => missing = control & !listed,
                None => {
                    self.control.push((control, range));
                    for c in &self.closures {
                        let uses = self.closure_control.entry(c.closure).or_default();
                        uses.push((control, range));
                    }
                }
            }
        }
        if !effects.is_empty() {
            let installs = (self.installs.iter())
                .flat_map(|(w, fx)| fx.iter().enumerate().map(|(k, t)| (*w, k, t.clone())))
                .collect();
            self.needs.push(Need {
                call,
                effects,
                range,
                installs,
                around: lists.map(|(_, depth)| depth),
            });
        }
        missing
    }

    /// `closure`, bound to a local first, is kept as a type that lists the control effects
    /// `listed`: its calls' are that type's to list, and no longer the function's
    /// (`expr.closure.stored.1`). Gives those it does not list, each with its call's place.
    pub(super) fn boxed(&mut self, closure: u32, listed: Control) -> Vec<(Control, TextRange)> {
        let uses = self.closure_control.remove(&closure).unwrap_or_default();
        self.control
            .retain(|(_, r)| !uses.iter().any(|(_, at)| at == r));
        uses.into_iter()
            .map(|(c, at)| (c & !listed, at))
            .filter(|(missing, _)| *missing != 0)
            .collect()
    }

    /// The control effects of the body's calls that the function does not have, each with its
    /// call's place.
    pub(super) fn take_missing_control(&mut self) -> Vec<(Control, TextRange)> {
        std::mem::take(&mut self.control)
            .into_iter()
            .map(|(c, at)| (c & !self.own_control, at))
            .filter(|(missing, _)| *missing != 0)
            .collect()
    }

    /// The needs of the body's calls, to be met each with [`EffectScope::meet`].
    pub(super) fn take_needs(&mut self) -> Vec<Need> {
        std::mem::take(&mut self.needs)
    }

    /// What meets the effect `t` of need `n`: the innermost handler installed for exactly it, or
    /// else the function's own effect.
    pub(super) fn meet<'a>(&self, n: &'a Need, t: &Ty) -> Option<Met<'a>> {
        // In a stored closure, a handler installed in it meets the need first; one around it
        // would be borrowed, which its owning what it captures refuses
        // (`expr.closure.stored.1`).
        let within = (n.around).and_then(|depth| n.installs.get(depth..));
        if let Some(&(w, k, _)) = (within.unwrap_or_default().iter().rev()).find(|(.., x)| x == t) {
            return Some(Met {
                by: Evidence::Install(w, k),
                inside: &[],
            });
        }
        if let Some(at) = n.installs.iter().rposition(|(.., x)| x == t) {
            let (w, k, _) = n.installs[at];
            return Some(Met {
                by: Evidence::Install(w, k),
                inside: &n.installs[at + 1..],
            });
        }
        let i = self.own.iter().position(|x| x == t)?;
        Some(Met {
            by: Evidence::Param(i),
            inside: &[],
        })
    }
}
